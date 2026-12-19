mod auth;
mod export;
mod models;
mod signature;

use anyhow::{Context, Result, anyhow};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

use auth::AuthRedeemResponse;
pub use models::*;

const KSEF_BASE_URL: &str = "https://api.ksef.mf.gov.pl/v2";

#[derive(Clone)]
pub struct KsefClient {
    inner: Arc<KsefClientInner>,
}

struct KsefClientInner {
    client: reqwest::Client,
    base_url: String,

    nip: String,
    crt_path: PathBuf,
    key_path: PathBuf,
    key_password: String,

    certificate: OnceLock<Vec<u8>>,
    tokens: Mutex<Option<AuthRedeemResponse>>,
}

impl KsefClient {
    pub fn new(
        client: reqwest::Client,
        nip: String,
        crt_path: PathBuf,
        key_path: PathBuf,
        key_password: String,
    ) -> Self {
        Self {
            inner: Arc::new(KsefClientInner {
                client,
                base_url: KSEF_BASE_URL.to_string(),

                nip,
                crt_path,
                key_path,
                key_password,

                certificate: OnceLock::new(),
                tokens: Mutex::new(None),
            }),
        }
    }

    // Use the same file contents for token lookup, signing and token storage.
    fn certificate_bytes(&self) -> Result<&[u8]> {
        if let Some(bytes) = self.inner.certificate.get() {
            return Ok(bytes);
        }

        let bytes =
            std::fs::read(&self.inner.crt_path).context("Could not read KSeF certificate")?;

        Ok(self.inner.certificate.get_or_init(|| bytes))
    }

    pub async fn query_metadata(
        &self,
        subject: InvoiceSubject,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
        page_offset: u32,
        date_type: &str,
    ) -> Result<InvoicePage> {
        let token = self.access_token().await?;
        let filters = serde_json::json!({
            "subjectType": subject,
            "dateRange": {
                "dateType": date_type,
                "from": from,
                "to": to,
            },
        });

        let response = self
            .inner
            .client
            .post(format!("{}/invoices/query/metadata", self.inner.base_url))
            .query(&[("sortOrder", "Asc")])
            .query(&[("pageSize", 250), ("pageOffset", page_offset)])
            .bearer_auth(token)
            .header("X-Error-Format", "problem-details")
            .json(&filters)
            .send()
            .await?
            .error_for_status()?;

        Ok(response.json().await?)
    }

    pub async fn invoice_details(
        &self,
        invoice: &InvoiceMetadata,
    ) -> Result<Option<InvoiceMetadata>> {
        let token = self.access_token().await?;
        let date = invoice.permanent_storage_date;

        for subject in InvoiceSubject::ALL {
            let filters = serde_json::json!({
                "subjectType": subject,
                "ksefNumber": invoice.ksef_number,
                "dateRange": {
                    "dateType": "PermanentStorage",
                    "from": date - chrono::Duration::seconds(1),
                    "to": date + chrono::Duration::seconds(1)
                }
            });

            let page: InvoicePage = self
                .inner
                .client
                .post(format!("{}/invoices/query/metadata", self.inner.base_url))
                .query(&[("pageSize", 250), ("pageOffset", 0)])
                .bearer_auth(&token)
                .header("X-Error-Format", "problem-details")
                .json(&filters)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;

            if let Some(found) = page
                .invoices
                .into_iter()
                .find(|item| item.ksef_number == invoice.ksef_number)
            {
                return Ok(Some(found));
            }
        }

        Ok(None)
    }

    pub async fn invoice_xml(&self, ksef_number: &str) -> Result<String> {
        let token = self.access_token().await?;
        let mut url = reqwest::Url::parse(&format!("{}/invoices/ksef/", self.inner.base_url))?;
        url.path_segments_mut()
            .map_err(|()| anyhow!("Invalid KSeF base URL"))?
            .pop_if_empty()
            .push(ksef_number);

        let response = self
            .inner
            .client
            .get(url)
            .bearer_auth(token)
            .header("X-Error-Format", "problem-details")
            .send()
            .await?
            .error_for_status()?;

        Ok(response.text().await?)
    }
}

#[cfg(test)]
mod tests;
