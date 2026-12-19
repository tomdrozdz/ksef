use super::{InvoiceSubject, KsefClient};
use anyhow::{Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use openssl::hash::MessageDigest;
use openssl::x509::X509;

impl KsefClient {
    /// Download the XML files in a `KSeF` export for one subject and time window.
    pub async fn export_invoices(
        &self,
        subject: InvoiceSubject,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
        date_type: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        use openssl::{
            encrypt::Encrypter,
            rand::rand_bytes,
            rsa::Padding,
            symm::{Cipher, decrypt},
        };
        use std::io::{Cursor, Read};

        // Select the newest valid KSeF certificate for wrapping the export key.
        let certificates: Vec<serde_json::Value> = self
            .inner
            .client
            .get(format!(
                "{}/security/public-key-certificates",
                self.inner.base_url
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let now = chrono::Utc::now();
        let certificate = certificates
            .iter()
            .filter(|cert| {
                let date = |key| {
                    cert[key]
                        .as_str()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|d| d.with_timezone(&chrono::Utc))
                };
                cert["usage"]
                    .as_array()
                    .is_some_and(|usage| usage.iter().any(|u| u == "SymmetricKeyEncryption"))
                    && date("validFrom").is_some_and(|d| d <= now)
                    && date("validTo").is_some_and(|d| d > now)
            })
            .max_by_key(|cert| cert["validFrom"].as_str().unwrap_or_default())
            .ok_or_else(|| anyhow!("No valid KSeF export encryption certificate"))?;

        // Keep the AES key locally and send only its encrypted form to KSeF.
        let cert_data = BASE64.decode(
            certificate["certificate"]
                .as_str()
                .ok_or_else(|| anyhow!("Missing certificate"))?,
        )?;
        let public_key = X509::from_der(&cert_data)?.public_key()?;

        let mut key = [0u8; 32];
        let mut iv = [0u8; 16];
        rand_bytes(&mut key)?;
        rand_bytes(&mut iv)?;

        let mut encrypter = Encrypter::new(&public_key)?;
        encrypter.set_rsa_padding(Padding::PKCS1_OAEP)?;
        encrypter.set_rsa_oaep_md(MessageDigest::sha256())?;
        encrypter.set_rsa_mgf1_md(MessageDigest::sha256())?;
        let mut wrapped = vec![0; encrypter.encrypt_len(&key)?];
        let len = encrypter.encrypt(&key, &mut wrapped)?;
        wrapped.truncate(len);

        // Start the asynchronous export for this role and date range.
        let token = self.access_token().await?;
        let request = serde_json::json!({
            "encryption": {
                "encryptedSymmetricKey": BASE64.encode(&wrapped),
                "initializationVector": BASE64.encode(iv),
                "publicKeyId": certificate["publicKeyId"],
            },
            "filters": {
                "subjectType": subject,
                "dateRange": {"dateType": date_type, "from": from, "to": to},
            },
        });

        let started: serde_json::Value = self
            .inner
            .client
            .post(format!("{}/invoices/exports", self.inner.base_url))
            .bearer_auth(&token)
            .json(&request)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        // Poll until the export is ready or KSeF reports a failure.
        let reference = started["referenceNumber"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing export reference"))?;

        let mut status_url =
            reqwest::Url::parse(&format!("{}/invoices/exports/", self.inner.base_url))?;
        status_url
            .path_segments_mut()
            .map_err(|()| anyhow!("Invalid KSeF base URL"))?
            .pop_if_empty()
            .push(reference);

        let mut package = None;

        for _ in 0..120 {
            let token = self.access_token().await?;
            let status: serde_json::Value = self
                .inner
                .client
                .get(status_url.clone())
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            match status["status"]["code"].as_u64() {
                Some(200) => {
                    package = status.get("package").cloned();
                    break;
                }
                Some(100..=199) => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                _ => return Err(anyhow!("KSeF invoice export failed: {}", status["status"])),
            }
        }

        let package = package.ok_or_else(|| anyhow!("KSeF export timed out or has no package"))?;

        // Never treat a partial export as a complete sync.
        if package["isTruncated"].as_bool() != Some(false) {
            return Err(anyhow!(
                "KSeF export is truncated; retry with a narrower date range"
            ));
        }

        // Decrypt each part separately, then join them in archive order.
        let mut parts = package["parts"]
            .as_array()
            .ok_or_else(|| anyhow!("Missing export parts"))?
            .clone();
        parts.sort_by_key(|part| part["ordinalNumber"].as_u64().unwrap_or(0));

        let mut archive = Vec::new();

        for part in parts {
            let url = part["url"]
                .as_str()
                .ok_or_else(|| anyhow!("Missing export part URL"))?;

            if part["method"].as_str().unwrap_or("GET") != "GET" {
                return Err(anyhow!("Unexpected export download method"));
            }

            let bytes = self
                .inner
                .client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;

            archive.extend(decrypt(Cipher::aes_256_cbc(), &key, Some(&iv), &bytes)?);
        }

        // Read invoice XML by its KSeF number without extracting paths to disk.
        let mut zip = zip::ZipArchive::new(Cursor::new(archive))?;
        let mut invoices = std::collections::BTreeMap::new();

        for index in 0..zip.len() {
            let mut file = zip.by_index(index)?;
            let name = file.name()?.into_owned();

            if let Some(number) = name.strip_suffix(".xml") {
                crate::validate_invoice_number(number)
                    .map_err(|_| anyhow!("Invalid invoice filename in export"))?;

                let mut xml = String::new();
                file.read_to_string(&mut xml)?;

                if xml.is_empty() || invoices.insert(number.to_owned(), xml).is_some() {
                    return Err(anyhow!("Invalid or duplicate invoice in export"));
                }
            }
        }

        Ok(invoices)
    }
}
