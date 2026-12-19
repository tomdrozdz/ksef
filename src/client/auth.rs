use super::KsefClient;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChallengeResponse {
    challenge: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthToken {
    pub(super) token: String,
    pub(super) valid_until: chrono::DateTime<chrono::Utc>,
}

impl AuthToken {
    pub(super) fn is_valid(&self) -> bool {
        self.valid_until > chrono::Utc::now() + chrono::Duration::seconds(30)
    }
}

#[derive(Deserialize)]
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
    status: AuthStatus,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthRedeemResponse {
    pub(super) access_token: AuthToken,
    pub(super) refresh_token: AuthToken,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthRefreshResponse {
    pub(super) access_token: AuthToken,
}

impl KsefClient {
    pub(super) fn token_service(&self, kind: &str) -> Result<String> {
        use std::fmt::Write;

        let mut service = format!("ksef-{kind}-");

        for byte in openssl::sha::sha256(self.certificate_bytes()?) {
            write!(service, "{byte:02x}")?;
        }

        Ok(service)
    }

    fn token_entry(&self, kind: &str) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(
            &self.token_service(kind)?,
            &self.inner.nip,
        )?)
    }

    fn load_tokens(&self) -> Result<Option<AuthRedeemResponse>> {
        let load = |kind| -> Result<Option<AuthToken>> {
            match self.token_entry(kind)?.get_secret() {
                Ok(value) => Ok(Some(serde_json::from_slice(&value)?)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error.into()),
            }
        };

        match (load("access")?, load("refresh")?) {
            (Some(access_token), Some(refresh_token)) => Ok(Some(AuthRedeemResponse {
                access_token,
                refresh_token,
            })),
            _ => Ok(None),
        }
    }

    fn save_tokens(&self, tokens: &AuthRedeemResponse) -> Result<()> {
        self.token_entry("refresh")?
            .set_secret(&serde_json::to_vec(&tokens.refresh_token)?)?;
        self.token_entry("access")?
            .set_secret(&serde_json::to_vec(&tokens.access_token)?)?;

        Ok(())
    }

    async fn authenticate(&self) -> Result<AuthRedeemResponse> {
        let challenge = self
            .inner
            .client
            .post(format!("{}/auth/challenge", self.inner.base_url))
            .send()
            .await?
            .error_for_status()?
            .json::<ChallengeResponse>()
            .await?;

        let signed_xml = self.xades_enveloped_challenge(&challenge.challenge)?;
        let xades_response = self
            .inner
            .client
            .post(format!("{}/auth/xades-signature", self.inner.base_url))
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
        let status_url = format!(
            "{}/auth/{}",
            self.inner.base_url, signature.reference_number
        );
        let redeem_token = format!("Bearer {}", signature.authentication_token.token);

        let mut authenticated = false;

        for _ in 0..30 {
            let auth_status = self
                .inner
                .client
                .get(&status_url)
                .header("Authorization", &redeem_token)
                .header("X-Error-Format", "problem-details")
                .send()
                .await?
                .error_for_status()?
                .json::<AuthStatusResponse>()
                .await?;

            match auth_status.status.code {
                100 => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
                200 => {
                    authenticated = true;
                    break;
                }
                _ => {
                    return Err(anyhow!(
                        "Authentication failed ({}): {}",
                        auth_status.status.code,
                        auth_status.status.description
                    ));
                }
            }
        }

        if !authenticated {
            return Err(anyhow!("Authentication timed out"));
        }

        let redeem = self
            .inner
            .client
            .post(format!("{}/auth/token/redeem", self.inner.base_url))
            .header("Authorization", &redeem_token)
            .header("X-Error-Format", "problem-details")
            .send()
            .await?
            .error_for_status()?
            .json::<AuthRedeemResponse>()
            .await?;

        Ok(redeem)
    }

    pub async fn access_token(&self) -> Result<String> {
        // Serialize authentication only. Downloads can use the same session concurrently.
        let mut session = self.inner.tokens.lock().await;
        if session.is_none() {
            *session = self.load_tokens()?;
        }

        if let Some(tokens) = session.as_mut() {
            if tokens.access_token.is_valid() {
                return Ok(tokens.access_token.token.clone());
            }

            if tokens.refresh_token.is_valid() {
                let response = self
                    .inner
                    .client
                    .post(format!("{}/auth/token/refresh", self.inner.base_url))
                    .bearer_auth(&tokens.refresh_token.token)
                    .header("X-Error-Format", "problem-details")
                    .send()
                    .await?;

                if response.status() != reqwest::StatusCode::UNAUTHORIZED {
                    let refreshed = response
                        .error_for_status()?
                        .json::<AuthRefreshResponse>()
                        .await?;
                    tokens.access_token = refreshed.access_token;
                    self.save_tokens(tokens)?;
                    return Ok(tokens.access_token.token.clone());
                }
            }
        }

        *session = None;
        let tokens = self.authenticate().await?;
        self.save_tokens(&tokens)?;
        let token = tokens.access_token.token.clone();
        *session = Some(tokens);
        Ok(token)
    }
}
