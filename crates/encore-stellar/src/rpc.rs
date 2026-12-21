use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use crate::error::StellarError;

#[derive(Debug, Clone)]
pub struct StellarRpcClient {
    http: Client,
    rpc_url: String,
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse<T> {
    result: Option<T>,
    error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestLedgerResponse {
    pub id: String,
    pub protocol_version: u32,
    pub sequence: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeDistribution {
    pub max: String,
    pub min: String,
    pub mode: String,
    pub p10: String,
    pub p20: String,
    pub p30: String,
    pub p40: String,
    pub p50: String,
    pub p60: String,
    pub p70: String,
    pub p80: String,
    pub p90: String,
    pub p95: String,
    pub p99: String,
    pub transaction_count: String,
    pub ledger_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeStatsResponse {
    pub soroban_inclusion_fee: FeeDistribution,
    pub inclusion_fee: FeeDistribution,
    pub latest_ledger: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulateResultEntry {
    #[serde(default)]
    pub auth: Vec<String>,
    #[serde(default)]
    pub xdr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulateTransactionResponse {
    pub latest_ledger: u32,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub transaction_data: Option<String>,
    #[serde(default)]
    pub min_resource_fee: Option<String>,
    #[serde(default)]
    pub results: Vec<SimulateResultEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub ledger: u32,
    pub ledger_closed_at: String,
    #[serde(default)]
    pub contract_id: Option<String>,
    pub id: String,
    #[serde(default)]
    pub tx_hash: Option<String>,
    #[serde(default)]
    pub topic: Vec<String>,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetEventsResponse {
    #[serde(default)]
    pub events: Vec<RpcEvent>,
    pub latest_ledger: u32,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTransactionResponse {
    pub status: String,
    #[serde(default)]
    pub tx_hash: Option<String>,
    #[serde(default)]
    pub ledger: Option<u32>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub envelope_xdr: Option<String>,
    #[serde(default)]
    pub result_xdr: Option<String>,
    #[serde(default)]
    pub latest_ledger: Option<u32>,
    #[serde(default)]
    pub oldest_ledger: Option<u32>,
}

impl StellarRpcClient {
    pub fn new(rpc_url: impl Into<String>) -> Result<Self, StellarError> {
        let url = rpc_url.into().trim().to_string();
        if !(url.starts_with("https://") || url.starts_with("http://")) || url.len() <= 8 {
            return Err(StellarError::MalformedRpcResponse(format!(
                "invalid RPC URL '{url}': expected http:// or https:// URL"
            )));
        }
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { http, rpc_url: url })
    }

    async fn call<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, StellarError> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        });

        let resp: JsonRpcResponse<T> = self
            .http
            .post(&self.rpc_url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        if let Some(err) = resp.error {
            return Err(StellarError::RpcError {
                code: err.code,
                message: err.message,
            });
        }
        resp.result.ok_or_else(|| {
            StellarError::MalformedRpcResponse(format!("missing result for method {method}"))
        })
    }

    pub async fn get_latest_ledger(&self) -> Result<LatestLedgerResponse, StellarError> {
        self.call("getLatestLedger", json!({})).await
    }

    pub async fn get_fee_stats(&self) -> Result<FeeStatsResponse, StellarError> {
        self.call("getFeeStats", json!({})).await
    }

    pub async fn simulate_transaction(
        &self,
        tx_xdr_b64: &str,
        auth_mode: Option<&str>,
    ) -> Result<SimulateTransactionResponse, StellarError> {
        let mut params = json!({
            "transaction": tx_xdr_b64
        });
        if let Some(mode) = auth_mode {
            params["authMode"] = json!(mode);
        }
        let res: SimulateTransactionResponse = self.call("simulateTransaction", params).await?;

        if let Some(err) = &res.error {
            return Err(StellarError::SimulationFailed(err.clone()));
        }
        Ok(res)
    }

    pub async fn simulate_transaction_enforced(
        &self,
        tx_xdr_b64: &str,
    ) -> Result<SimulateTransactionResponse, StellarError> {
        let res = self
            .simulate_transaction(tx_xdr_b64, Some("enforce"))
            .await?;
        if res.results.is_empty() {
            return Err(StellarError::SimulationFailed(
                "simulation returned no result entries".to_string(),
            ));
        }
        Ok(res)
    }

    pub async fn get_events_for_contract(
        &self,
        start_ledger: u32,
        contract_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<GetEventsResponse, StellarError> {
        let mut params = json!({
            "filters": [
                {
                    "type": "contract",
                    "contractIds": [contract_id]
                }
            ],
            "pagination": {
                "limit": limit
            }
        });

        if let Some(cur) = cursor {
            params["pagination"]["cursor"] = json!(cur);
        } else {
            params["startLedger"] = json!(start_ledger);
        }

        self.call("getEvents", params).await
    }

    pub async fn get_transaction(
        &self,
        tx_hash: &str,
    ) -> Result<GetTransactionResponse, StellarError> {
        self.call("getTransaction", json!({ "hash": tx_hash }))
            .await
    }
}
