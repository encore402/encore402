use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use stellar_xdr::{Limits, ScSymbol, ScVal, StringM, WriteXdr};

use crate::error::StellarError;
use crate::xdr_auth::{strkey_account_to_sc_address, strkey_contract_to_sc_address};

/// Total attempts for one JSON-RPC call, including the first try. Every
/// method on this client is a read or a simulation, so replaying the exact
/// same request after a transient gateway/transport failure is safe and
/// cannot double-charge or double-settle anything.
const RPC_MAX_ATTEMPTS: u32 = 4;

fn rpc_retry_backoff(attempt: u32) -> Duration {
    match attempt {
        1 => Duration::from_millis(300),
        2 => Duration::from_millis(800),
        _ => Duration::from_millis(2_000),
    }
}

/// Gateway/rate-limit statuses worth replaying: the public Testnet RPC
/// intermittently answers 502/503/504 under load, and one such reply must
/// not fail a whole demo run or reconciliation scan.
fn is_retryable_rpc_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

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

        let mut attempt = 1;
        let resp: JsonRpcResponse<T> = loop {
            match self.http.post(&self.rpc_url).json(&body).send().await {
                Ok(resp) if resp.status().is_success() => {
                    break resp.json().await?;
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if is_retryable_rpc_status(status) && attempt < RPC_MAX_ATTEMPTS {
                        tokio::time::sleep(rpc_retry_backoff(attempt)).await;
                        attempt += 1;
                        continue;
                    }
                    // Preserve the reqwest status error for the caller.
                    // Redirects are disabled on this client, so a 3xx lands
                    // here too and error_for_status() would return Ok for
                    // it: surface it as an explicit error, never panic.
                    return Err(match resp.error_for_status() {
                        Err(err) => err.into(),
                        Ok(_) => StellarError::MalformedRpcResponse(format!(
                            "RPC endpoint returned HTTP {status} for method {method}; redirects are not followed"
                        )),
                    });
                }
                Err(err) => {
                    let transient = err.is_connect() || err.is_timeout() || err.is_request();
                    if transient && attempt < RPC_MAX_ATTEMPTS {
                        tokio::time::sleep(rpc_retry_backoff(attempt)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(err.into());
                }
            }
        };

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

    /// Fetches SAC `transfer` events for one exact payer -> recipient pair.
    ///
    /// The unfiltered contract scan returns every USDC event on Testnet
    /// (~5-6 per ledger), so a pending receipt needed up to 10 pages of
    /// 100 events plus a sequential `getTransaction` per candidate tx.
    /// That made one never-settling twin receipt block the whole worker
    /// batch for seconds per cycle and pushed real recovery polling to
    /// 30s+. Filtering server-side on the event topics
    /// (`transfer`, from, to, asset) leaves only this pair's transfers;
    /// exact auth-XDR verification still happens per candidate afterwards.
    pub async fn get_transfer_events(
        &self,
        start_ledger: u32,
        contract_id: &str,
        payer: &str,
        recipient: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<GetEventsResponse, StellarError> {
        let topics = transfer_event_topics(payer, recipient)?;
        let mut params = json!({
            "filters": [
                {
                    "type": "contract",
                    "contractIds": [contract_id],
                    "topics": [topics]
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

fn scval_topic_base64(val: &ScVal) -> Result<String, StellarError> {
    val.to_xdr_base64(Limits::none())
        .map_err(|e| StellarError::MalformedRpcResponse(format!("encode event topic: {e}")))
}

fn address_topic_base64(address: &str) -> Result<String, StellarError> {
    let sc_address = strkey_account_to_sc_address(address)
        .or_else(|_| strkey_contract_to_sc_address(address))?;
    scval_topic_base64(&ScVal::Address(sc_address))
}

/// SAC transfer event topics: `[symbol "transfer", from, to, asset]`.
/// The asset topic is wildcarded; contract id already pins the asset.
pub fn transfer_event_topics(payer: &str, recipient: &str) -> Result<Vec<String>, StellarError> {
    let symbol = ScSymbol(
        StringM::try_from("transfer")
            .map_err(|e| StellarError::MalformedRpcResponse(format!("transfer symbol: {e}")))?,
    );
    Ok(vec![
        scval_topic_base64(&ScVal::Symbol(symbol))?,
        address_topic_base64(payer)?,
        address_topic_base64(recipient)?,
        "*".to_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn transfer_topics_encode_symbol_and_addresses() {
        // Buyer/seller demo pair shape: G-account payer and recipient.
        let topics = transfer_event_topics(
            "GB5GLEJT7M7IQLETJ2AEELC734F2FELI2D6DKSNU37TOQGC7Q44UBAUY",
            "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK",
        )
        .unwrap();
        assert_eq!(topics.len(), 4);
        // ScVal::Symbol("transfer") XDR, as observed on live Testnet SAC events.
        assert_eq!(topics[0], "AAAADwAAAAh0cmFuc2Zlcg==");
        assert_ne!(topics[1], topics[2]);
        assert_eq!(topics[3], "*");
        assert!(transfer_event_topics("not-an-address", "also-not").is_err());
    }

    #[test]
    fn retryable_statuses_are_gateway_and_rate_limit_only() {
        for status in [429, 502, 503, 504] {
            assert!(is_retryable_rpc_status(status), "{status} must retry");
        }
        for status in [200, 400, 401, 403, 404, 409, 422, 500] {
            assert!(!is_retryable_rpc_status(status), "{status} must not retry");
        }
    }

    /// Serves `failures` HTTP 502 replies, then one JSON-RPC success.
    /// Returns the base URL and the request counter.
    async fn flaky_rpc_server(failures: usize) -> (String, Arc<AtomicUsize>) {
        flaky_rpc_server_with_status(failures, 502).await
    }

    async fn flaky_rpc_server_with_status(
        failures: usize,
        fail_status: u16,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = if n <= failures {
                    format!(
                        "HTTP/1.1 {fail_status} Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    )
                } else {
                    let body = r#"{"jsonrpc":"2.0","id":1,"result":{"id":"abc","protocolVersion":30,"sequence":4242}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), count)
    }

    #[tokio::test]
    async fn rpc_call_retries_transient_502_then_succeeds() {
        let (url, count) = flaky_rpc_server(2).await;
        let client = StellarRpcClient::new(url).unwrap();
        let ledger = client.get_latest_ledger().await.unwrap();
        assert_eq!(ledger.sequence, 4242);
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn rpc_call_redirect_is_error_not_panic() {
        let (url, count) = flaky_rpc_server_with_status(usize::MAX, 302).await;
        let client = StellarRpcClient::new(url).unwrap();
        let err = client.get_latest_ledger().await.unwrap_err();
        assert!(err.to_string().contains("302"), "unexpected error: {err}");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rpc_call_gives_up_after_max_attempts() {
        let (url, count) = flaky_rpc_server(usize::MAX).await;
        let client = StellarRpcClient::new(url).unwrap();
        assert!(client.get_latest_ledger().await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), RPC_MAX_ATTEMPTS as usize);
    }
}
