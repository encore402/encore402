use reqwest::Client;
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

impl Rail402Client {
    pub fn new(base_url: impl Into<String>) -> Result<Self, StellarError> {
        let http = Client::builder().timeout(Duration::from_secs(60)).build()?;
        let url = base_url.into().trim_end_matches('/').to_string();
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
    /// waits for settlement transmission, then INTENTIONALLY DROPS the response body & txHash
    /// so the caller receives zero transaction hash information.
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
        // Intentionally drop response body without reading or returning txHash.
        drop(resp);
        Ok(())
    }
}
