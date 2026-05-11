use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use openssl::ecdsa::EcdsaSig;
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::sign::Signer;
use openssl::x509::X509;
use serde::Deserialize;
use std::path::PathBuf;
use xmloxide::{
    Document,
    serial::c14n::{C14nOptions, canonicalize},
};

const KSEF_BASE_URL: &str = "https://api.ksef.mf.gov.pl/v2";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChallengeResponse {
    challenge: String,
    // timestamp: String,
    // timestamp_ms: u64,
    // client_ip: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthToken {
    token: String,
    valid_until: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignatureResponse {
    reference_number: String,
    authentication_token: AuthToken,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatus {
    code: u32,
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatusResponse {
    // start_date: String,
    // authentication_method: String,
    status: AuthStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthRedeemResponse {
    access_token: AuthToken,
    refresh_token: AuthToken,
}

fn canonicalize_xml(xml: &str) -> Result<String> {
    let xml = xml.lines().map(str::trim).collect::<String>();

    let doc = Document::parse_str(&xml)?;
    let options = C14nOptions {
        with_comments: false,
        exclusive: true,
        ..Default::default()
    };

    Ok(canonicalize(&doc, &options))
}

#[derive(Debug)]
pub struct KsefClient {
    client: reqwest::Client,
    nip: String,
    crt_path: PathBuf,
    key_path: PathBuf,
    key_password: String,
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
            client,
            nip,
            crt_path,
            key_path,
            key_password,
        }
    }

    pub async fn authenticate(&self) -> Result<()> {
        let challenge = self
            .client
            .post(format!("{KSEF_BASE_URL}/auth/challenge"))
            .send()
            .await?
            .error_for_status()?
            .json::<ChallengeResponse>()
            .await?;

        let signed_xml = self.xades_enveloped_challenge(&challenge.challenge)?;
        let xades_response = self
            .client
            .post(format!("{KSEF_BASE_URL}/auth/xades-signature"))
            .header("Content-Type", "application/xml")
            .header("X-Error-Format", "problem-details")
            .body(signed_xml)
            .send()
            .await?;

        if !xades_response.status().is_success() {
            let status = xades_response.status();
            let text = xades_response.text().await.unwrap_or_default();
            return Err(anyhow!("XAdES signature failed ({status:?}): {text}"));
        }

        let signature = xades_response.json::<SignatureResponse>().await?;
        let status_url = format!("{KSEF_BASE_URL}/auth/{}", signature.reference_number);
        let redeem_token = format!("Bearer {}", signature.authentication_token.token);

        for _ in 0..30 {
            let auth_status = self
                .client
                .get(&status_url)
                .header("Authorization", &redeem_token)
                .header("X-Error-Format", "problem-details")
                .send()
                .await?
                .error_for_status()?
                .json::<AuthStatusResponse>()
                .await?;

            // In progress

            match auth_status.status.code {
                100 => tokio::time::sleep(std::time::Duration::from_secs(1)).await, // In progress
                200 => break,                                                       // Success
                _ => {
                    return Err(anyhow!(
                        "Authentication failed ({}): {}",
                        auth_status.status.code,
                        auth_status.status.description
                    ));
                }
            }
        }

        let redeem = self
            .client
            .post(format!("{KSEF_BASE_URL}/auth/token/redeem"))
            .header("Authorization", &redeem_token)
            .header("X-Error-Format", "problem-details")
            .send()
            .await?
            .error_for_status()?
            .json::<AuthRedeemResponse>()
            .await?;

        dbg!("Response: {:?}", redeem);
        // TODO: Store tokens, add refresh logic.

        Ok(())
    }

    pub fn xades_enveloped_challenge(&self, challenge: &str) -> Result<String> {
        let xml_content = canonicalize_xml(&format!(
            r#"
            <?xml version="1.0" encoding="utf-8"?>
            <AuthTokenRequest xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns="http://ksef.mf.gov.pl/auth/token/2.0">
                <Challenge>{challenge}</Challenge>
                <ContextIdentifier>
                    <Nip>{nip}</Nip>
                </ContextIdentifier>
                <SubjectIdentifierType>certificateSubject</SubjectIdentifierType>
            </AuthTokenRequest>
            "#,
            nip = self.nip
        ))?;

        let crt_pem = std::fs::read_to_string(&self.crt_path)?;
        let key_pem = std::fs::read_to_string(&self.key_path)?;

        let pkey = PKey::private_key_from_pem_passphrase(
            key_pem.as_bytes(),
            self.key_password.as_bytes(),
        )?;

        let cert = X509::from_pem(crt_pem.as_bytes())?;
        let cert_der = cert.to_der()?;
        let cert_base64 = BASE64.encode(&cert_der);

        let mut hasher = openssl::sha::Sha256::new();
        hasher.update(&cert_der);
        let cert_digest_base64 = BASE64.encode(hasher.finish());

        let signing_time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let sig_id = "Signature-1";
        let prop_id = "SignedProperties-1";

        let xml_digest = BASE64.encode(openssl::hash::hash(
            MessageDigest::sha256(),
            xml_content.as_bytes(),
        )?);

        let serial_number = cert.serial_number().to_bn()?.to_dec_str()?;
        let issuer_name = cert
            .issuer_name()
            .entries()
            .map(|entry| {
                let nid = entry.object().nid().short_name().unwrap_or("");
                let val = entry.data().as_utf8().unwrap();
                format!("{nid}={val}")
            })
            .collect::<Vec<_>>()
            .join(", ");

        let signed_properties_xml = canonicalize_xml(&format!(
            r#"
            <xades:SignedProperties xmlns:xades="http://uri.etsi.org/01903/v1.3.2#" xmlns:ds="http://www.w3.org/2000/09/xmldsig#" Id="{prop_id}">
                <xades:SignedSignatureProperties>
                    <xades:SigningTime>{signing_time}</xades:SigningTime>
                    <xades:SigningCertificate>
                        <xades:Cert>
                            <xades:CertDigest>
                                <ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/>
                                <ds:DigestValue>{cert_digest_base64}</ds:DigestValue>
                            </xades:CertDigest>
                            <xades:IssuerSerial>
                                <ds:X509IssuerName>{issuer_name}</ds:X509IssuerName>
                                <ds:X509SerialNumber>{serial_number}</ds:X509SerialNumber>
                            </xades:IssuerSerial>
                        </xades:Cert>
                    </xades:SigningCertificate>
                </xades:SignedSignatureProperties>
            </xades:SignedProperties>
            "#
        ))?;

        let props_digest = BASE64.encode(openssl::hash::hash(
            MessageDigest::sha256(),
            canonicalize_xml(&signed_properties_xml)?.as_bytes(),
        )?);

        let signed_info_xml = canonicalize_xml(&format!(
            r##"
            <ds:SignedInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#">
                <ds:CanonicalizationMethod Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/>
                <ds:SignatureMethod Algorithm="http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256"/>
                <ds:Reference URI="">
                    <ds:Transforms>
                        <ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/>
                        <ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/>
                    </ds:Transforms>
                    <ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/>
                    <ds:DigestValue>{xml_digest}</ds:DigestValue>
                </ds:Reference>
                <ds:Reference URI="#{prop_id}" Type="http://uri.etsi.org/01903#SignedProperties">
                    <ds:Transforms>
                        <ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/>
                    </ds:Transforms>
                    <ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/>
                    <ds:DigestValue>{props_digest}</ds:DigestValue>
                </ds:Reference>
            </ds:SignedInfo>
            "##
        ))?;

        let mut signer = Signer::new(MessageDigest::sha256(), &pkey)?;
        signer.update(signed_info_xml.as_bytes())?;
        let der_signature = signer.sign_to_vec()?;

        let ecdsa_sig =
            EcdsaSig::from_der(&der_signature).context("Failed to parse DER signature")?;
        let r = ecdsa_sig.r();
        let s = ecdsa_sig.s();

        // For P-256 (prime256v1), R and S must be 32 bytes each.
        // to_vec_padded ensures leading zeros are kept if the number is small.
        let mut raw_sig = r.to_vec_padded(32)?;
        raw_sig.extend_from_slice(&s.to_vec_padded(32)?);

        let signature_value = BASE64.encode(raw_sig);

        let signature_node = canonicalize_xml(&format!(
            r##"
            <ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#" Id="{sig_id}">
                {signed_info_xml}
                <ds:SignatureValue>{signature_value}</ds:SignatureValue>
                <ds:KeyInfo>
                    <ds:X509Data>
                        <ds:X509Certificate>{cert_base64}</ds:X509Certificate>
                    </ds:X509Data>
                </ds:KeyInfo>
                <ds:Object>
                    <xades:QualifyingProperties xmlns:xades="http://uri.etsi.org/01903/v1.3.2#" Target="#{sig_id}">
                        {signed_properties_xml}
                    </xades:QualifyingProperties>
                </ds:Object>
            </ds:Signature>"##
        ))?;

        let xml_with_signature = xml_content.replace(
            "</AuthTokenRequest>",
            &format!("{signature_node}\n</AuthTokenRequest>"),
        );

        let final_xml = canonicalize_xml(&xml_with_signature)?;
        println!("Final signed XML:\n{}", &final_xml);
        Ok(final_xml)
    }
}
