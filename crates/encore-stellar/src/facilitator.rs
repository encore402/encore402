use reqwest::Client;
use reqwest::redirect::Policy;
use serde::Deserialize;
use std::time::Duration;

use crate::error::StellarError;
use crate::types::{
    PaymentPayload, PaymentRequirements, SettleRequest, SettleResponse, SupportedResponse,
    VerifyRequest, VerifyResponse,
};

#[derive(Debug, Clone)]
pub struct Rail402Client {
    http: Client,
    base_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettleStatusOnly {
    success: bool,
    #[serde(default)]
    error_reason: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
}

impl Rail402Client {
    pub fn new(base_url: impl Into<String>) -> Result<Self, StellarError> {
        let url = base_url.into().trim().trim_end_matches('/').to_string();
        let parsed = reqwest::Url::parse(&url).map_err(|_| {
            StellarError::MalformedRpcResponse(
                "facilitator base_url must be a valid URL".to_string(),
            )
        })?;
        if parsed.cannot_be_a_base()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(StellarError::MalformedRpcResponse(
                "facilitator base_url must not include credentials, query, or fragment".to_string(),
            ));
        }
        let host = parsed.host_str().unwrap_or("");
        let allowed = match parsed.scheme() {
            "https" => !host.is_empty(),
            "http" => host == "localhost" || host == "127.0.0.1" || host == "proxy",
            _ => false,
        };
        if !allowed {
            return Err(StellarError::MalformedRpcResponse(
                "facilitator base_url must use https:// or local http:// (localhost, 127.0.0.1, proxy)".to_string(),
            ));
        }
        // Never follow redirects so signed payment payloads cannot be leaked to third-party origins (CWE-201).
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            http,
            base_url: url,
        })
    }

    pub async fn supported(&self) -> Result<SupportedResponse, StellarError> {
        let resp = self
            .http
            .get(format!("{}/supported", self.base_url))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(StellarError::FacilitatorHttp {
                status: status.as_u16(),
                body,
            });
        }
        Ok(resp.json().await?)
    }

    pub async fn verify(
        &self,
        payment_payload: &PaymentPayload,
        payment_requirements: &PaymentRequirements,
    ) -> Result<VerifyResponse, StellarError> {
        let req = VerifyRequest {
            x402_version: payment_payload.x402_version,
            payment_payload: payment_payload.clone(),
            payment_requirements: payment_requirements.clone(),
        };
        let resp = self
            .http
            .post(format!("{}/verify", self.base_url))
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(StellarError::FacilitatorHttp {
                status: status.as_u16(),
                body,
            });
        }
        Ok(resp.json().await?)
    }

    pub async fn settle(
        &self,
        payment_payload: &PaymentPayload,
        payment_requirements: &PaymentRequirements,
    ) -> Result<SettleResponse, StellarError> {
        let req = SettleRequest {
            x402_version: payment_payload.x402_version,
            payment_payload: payment_payload.clone(),
            payment_requirements: payment_requirements.clone(),
        };
        let resp = self
            .http
            .post(format!("{}/settle", self.base_url))
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(StellarError::FacilitatorHttp {
                status: status.as_u16(),
                body,
            });
        }
        Ok(resp.json().await?)
    }

    /// Demo / fault-injection helper: submits the real `/settle` request to the facilitator,
    /// verifies that the facilitator did not reject settlement (`success == true`), and
    /// INTENTIONALLY DISCARDS `transaction` (`txHash`) without returning or persisting it.
    pub async fn settle_and_drop_reply(
        &self,
        payment_payload: &PaymentPayload,
        payment_requirements: &PaymentRequirements,
    ) -> Result<(), StellarError> {
        let req = SettleRequest {
            x402_version: payment_payload.x402_version,
            payment_payload: payment_payload.clone(),
            payment_requirements: payment_requirements.clone(),
        };
        let resp = self
            .http
            .post(format!("{}/settle", self.base_url))
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(StellarError::FacilitatorHttp {
                status: status.as_u16(),
                body,
            });
        }
        // Deserialize ONLY success/error fields — `transaction` (txHash) is ignored and dropped immediately.
        let status_only: SettleStatusOnly = resp.json().await?;
        if !status_only.success {
            return Err(StellarError::FacilitatorHttp {
                status: status.as_u16(),
                body: format!(
                    "settlement returned success=false ({:?}: {:?})",
                    status_only.error_reason, status_only.error_message
                ),
            });
        }
        Ok(())
    }
}
