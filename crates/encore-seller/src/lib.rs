pub mod agent_protocols;
pub mod config;
pub mod handlers;
pub mod tenant_auth;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::{delete, get, patch, post};
use encore_db::EncoreDb;
use encore_receipt::PayloadCipher;
use encore_stellar::{FacilitatorCompatibility, Rail402Client, StellarRpcClient};
use reqwest::Client;
use reqwest::redirect::Policy;
use tower_http::cors::CorsLayer;

pub use config::{ConfigError, SellerConfig};

pub const RATE_LIMIT_WINDOW_SECONDS: u64 = 600;
pub const DEMO_RUN_RATE_LIMIT_MAX: usize = 10;
pub const AUTH_GUEST_RATE_LIMIT_MAX: usize = 20;
pub const RATE_LIMIT_MAX_TRACKED_IPS: usize = 4_096;

#[derive(Debug, Clone)]
pub struct IpRateLimiter {
    max_requests: usize,
    window: Duration,
    max_entries: usize,
    buckets: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl IpRateLimiter {
    pub fn new(max_requests: usize, window: Duration, max_entries: usize) -> Self {
        Self {
            max_requests,
            window,
            max_entries: max_entries.max(1),
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check_and_record(&self, key: &str) -> Result<(), u64> {
        self.check_and_record_at(key, Instant::now())
    }

    pub fn check_and_record_at(&self, key: &str, now: Instant) -> Result<(), u64> {
        if self.max_requests == 0 {
            return Err(self.window.as_secs().max(1));
        }

        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(deque) = buckets.get_mut(key) {
            prune_expired(deque, now, self.window);
            if deque.len() >= self.max_requests {
                let retry_after = retry_after_seconds(deque, now, self.window);
                return Err(retry_after);
            }
            deque.push_back(now);
            return Ok(());
        }

        if buckets.len() >= self.max_entries {
            // First drop all expired buckets to reclaim space cleanly.
            buckets.retain(|_, deque| {
                prune_expired(deque, now, self.window);
                !deque.is_empty()
            });

            // If still at capacity under active flood, evict the least-recently-active key
            // to guarantee O(max_entries) memory bound (prevents CWE-770 exhaustion).
            while buckets.len() >= self.max_entries {
                let oldest_key = buckets
                    .iter()
                    .min_by_key(|(_, deque)| deque.back().copied())
                    .map(|(k, _)| k.clone());
                let Some(evict_key) = oldest_key else {
                    break;
                };
                buckets.remove(&evict_key);
            }
        }

        let mut deque = VecDeque::with_capacity(self.max_requests.min(32));
        deque.push_back(now);
        buckets.insert(key.to_owned(), deque);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn tracked_ip_count(&self) -> usize {
        self.buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

fn prune_expired(deque: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while let Some(&front) = deque.front() {
        if now.saturating_duration_since(front) >= window {
            deque.pop_front();
        } else {
            break;
        }
    }
}

fn retry_after_seconds(deque: &VecDeque<Instant>, now: Instant, window: Duration) -> u64 {
    let oldest = deque.front().copied().unwrap_or(now);
    let elapsed = now.saturating_duration_since(oldest);
    let remaining = window.saturating_sub(elapsed);
    let ceil_secs = remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    ceil_secs.max(1)
}

/// One stored A2A task plus the tenant that owns it (`None` for public
/// offer tasks). Live-run/recovery tasks are only returned by `tasks/get`
/// to their owning tenant.
#[derive(Debug, Clone)]
pub struct A2aStoredTask {
    pub task: serde_json::Value,
    pub owner_tenant_id: Option<String>,
}

/// Bounded in-memory store of completed A2A tasks so `tasks/get` can return
/// a task previously created by `tasks/send`/`message/send` in this process.
/// Tasks complete synchronously; the store only retains recent results.
/// Decrypted payload fields are stripped before storage so `tasks/get`
/// can never serve an escrowed payload past its retention window.
#[derive(Debug, Clone, Default)]
pub struct A2aTaskStore {
    tasks: Arc<Mutex<HashMap<String, A2aStoredTask>>>,
}

pub const A2A_TASK_STORE_MAX: usize = 256;

fn strip_payload_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("payload");
            map.remove("payload_raw");
            for child in map.values_mut() {
                strip_payload_fields(child);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                strip_payload_fields(child);
            }
        }
        _ => {}
    }
}

impl A2aTaskStore {
    pub fn insert(&self, mut task: serde_json::Value, owner_tenant_id: Option<String>) {
        let Some(id) = task
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        strip_payload_fields(&mut task);
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if tasks.len() >= A2A_TASK_STORE_MAX
            && !tasks.contains_key(&id)
            && let Some(evict) = tasks.keys().next().cloned()
        {
            tasks.remove(&evict);
        }
        tasks.insert(
            id,
            A2aStoredTask {
                task,
                owner_tenant_id,
            },
        );
    }

    pub fn get(&self, id: &str) -> Option<A2aStoredTask> {
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .cloned()
    }
}

/// One asynchronous demo run. `POST /api/demo/run` used to hold the HTTP
/// request open for the whole live Testnet execution (10-35s, longer when
/// queued behind another run on the single demo wallet). Any transport
/// hiccup in that window (proxy/Cloudflare close, client IncompleteRead)
/// surfaced in the UI as a failed run even though the server was still
/// processing and had already settled. Runs are now jobs: POST returns
/// 202 immediately with a client-supplied idempotent `run_id`, execution
/// continues server-side, and the UI polls `GET /api/demo/run/{run_id}`.
/// If the POST response itself is lost, the client polls the same
/// `run_id` instead of re-running (and never double-charges).
#[derive(Debug, Clone)]
pub struct DemoJobEntry {
    pub completed: bool,
    pub result_status: u16,
    pub result: Option<serde_json::Value>,
    pub owner_tenant_id: Option<String>,
    pub created_at: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct DemoJobStore {
    jobs: Arc<Mutex<HashMap<String, DemoJobEntry>>>,
}

pub const DEMO_JOB_STORE_MAX: usize = 256;
pub const DEMO_JOB_TTL: Duration = Duration::from_secs(600);

impl DemoJobStore {
    /// Registers a running job. Returns false when the id already exists
    /// (idempotent replay: caller must not execute again).
    pub fn insert_running(&self, id: &str, owner_tenant_id: Option<String>) -> bool {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jobs.retain(|_, entry| entry.created_at.elapsed() < DEMO_JOB_TTL);
        if jobs.contains_key(id) {
            return false;
        }
        if jobs.len() >= DEMO_JOB_STORE_MAX
            && let Some(evict) = jobs
                .iter()
                .filter(|(_, entry)| entry.completed)
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(key, _)| key.clone())
        {
            jobs.remove(&evict);
        }
        if jobs.len() >= DEMO_JOB_STORE_MAX {
            return false;
        }
        jobs.insert(
            id.to_string(),
            DemoJobEntry {
                completed: false,
                result_status: 202,
                result: None,
                owner_tenant_id,
                created_at: Instant::now(),
            },
        );
        true
    }

    pub fn complete(&self, id: &str, result_status: u16, result: serde_json::Value) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(id) {
            entry.completed = true;
            entry.result_status = result_status;
            entry.result = Some(result);
        }
    }

    pub fn get(&self, id: &str) -> Option<DemoJobEntry> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .filter(|entry| entry.created_at.elapsed() < DEMO_JOB_TTL)
            .cloned()
    }
}

#[derive(Clone)]
pub struct SellerState {
    pub config: Arc<SellerConfig>,
    pub db: EncoreDb,
    pub cipher: Arc<PayloadCipher>,
    pub session_mac_key: [u8; 32],
    pub rpc: StellarRpcClient,
    pub facilitator: Rail402Client,
    pub facilitator_compat: FacilitatorCompatibility,
    pub http: Client,
    pub demo_run_limiter: IpRateLimiter,
    pub auth_guest_limiter: IpRateLimiter,
    pub a2a_tasks: A2aTaskStore,
    pub demo_jobs: DemoJobStore,
}

impl SellerState {
    pub async fn from_config(config: SellerConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let cipher = PayloadCipher::from_hex_key(&config.encryption_key)?;
        let key_bytes = hex::decode(config.encryption_key.trim())?;
        let session_mac_key = tenant_auth::derive_session_mac_key(&key_bytes);
        let db = EncoreDb::connect(&config.database_url).await?;
        db.migrate().await?;
        let rpc = StellarRpcClient::new(&config.stellar_rpc_url)?;
        let facilitator = Rail402Client::new(&config.facilitator_url)?;
        let facilitator_compat = match tokio::time::timeout(
            Duration::from_secs(2),
            facilitator.supported(),
        )
        .await
        {
            Ok(Ok(supported)) => FacilitatorCompatibility::from_supported(&supported),
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "facilitator /supported unavailable; using encore_local idempotency mode");
                FacilitatorCompatibility::encore_local()
            }
            Err(_) => {
                tracing::warn!(
                    "facilitator /supported timed out; using encore_local idempotency mode"
                );
                FacilitatorCompatibility::encore_local()
            }
        };
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(60))
            .build()?;

        Ok(Self {
            config: Arc::new(config),
            db,
            cipher: Arc::new(cipher),
            session_mac_key,
            rpc,
            facilitator,
            facilitator_compat,
            http,
            demo_run_limiter: IpRateLimiter::new(
                DEMO_RUN_RATE_LIMIT_MAX,
                Duration::from_secs(RATE_LIMIT_WINDOW_SECONDS),
                RATE_LIMIT_MAX_TRACKED_IPS,
            ),
            auth_guest_limiter: IpRateLimiter::new(
                AUTH_GUEST_RATE_LIMIT_MAX,
                Duration::from_secs(RATE_LIMIT_WINDOW_SECONDS),
                RATE_LIMIT_MAX_TRACKED_IPS,
            ),
            a2a_tasks: A2aTaskStore::default(),
            demo_jobs: DemoJobStore::default(),
        })
    }

    pub fn new(
        config: SellerConfig,
        db: EncoreDb,
        cipher: PayloadCipher,
        rpc: StellarRpcClient,
        facilitator: Rail402Client,
        http: Client,
    ) -> Self {
        let session_mac_key = match hex::decode(config.encryption_key.trim()) {
            Ok(bytes) if bytes.len() == 32 => tenant_auth::derive_session_mac_key(&bytes),
            _ => tenant_auth::derive_session_mac_key(config.encryption_key.as_bytes()),
        };
        Self {
            config: Arc::new(config),
            db,
            cipher: Arc::new(cipher),
            session_mac_key,
            rpc,
            facilitator,
            facilitator_compat: FacilitatorCompatibility::encore_local(),
            http,
            demo_run_limiter: IpRateLimiter::new(
                DEMO_RUN_RATE_LIMIT_MAX,
                Duration::from_secs(RATE_LIMIT_WINDOW_SECONDS),
                RATE_LIMIT_MAX_TRACKED_IPS,
            ),
            auth_guest_limiter: IpRateLimiter::new(
                AUTH_GUEST_RATE_LIMIT_MAX,
                Duration::from_secs(RATE_LIMIT_WINDOW_SECONDS),
                RATE_LIMIT_MAX_TRACKED_IPS,
            ),
            a2a_tasks: A2aTaskStore::default(),
            demo_jobs: DemoJobStore::default(),
        }
    }

    pub fn with_rate_limiters(
        mut self,
        demo_run_limiter: IpRateLimiter,
        auth_guest_limiter: IpRateLimiter,
    ) -> Self {
        self.demo_run_limiter = demo_run_limiter;
        self.auth_guest_limiter = auth_guest_limiter;
        self
    }
}

pub fn build_router(state: SellerState) -> Router {
    let public_api = Router::new()
        .route("/healthz", get(handlers::healthz))
        .route(
            "/.well-known/agent.json",
            get(agent_protocols::a2a_agent_card),
        )
        .route("/a2a", post(agent_protocols::a2a_rpc))
        .route("/mcp", post(agent_protocols::mcp_rpc))
        .route("/sdk/encore402.mjs", get(handlers::demo_sdk_mjs))
        .route(
            "/api/evidence/manifest",
            get(handlers::get_evidence_manifest),
        )
        .route("/api/fee-stats", get(handlers::get_fee_stats))
        .route("/api/ledger-head", get(handlers::get_ledger_head))
        .route("/api/jobs", post(handlers::create_job))
        .route("/api/receipts/{payment_id}", get(handlers::get_receipt))
        .route(
            "/api/recovery/challenge",
            post(handlers::create_recovery_challenge),
        )
        .route("/api/recovery/claim", post(handlers::claim_recovery))
        .layer(CorsLayer::permissive());

    // Keep demo UI, demo-buyer orchestration, and tenant auth/dashboard routes strictly same-origin (no wildcard CORS).
    let same_origin_ui = Router::new()
        .route("/", get(handlers::demo_index))
        .route("/dashboard", get(handlers::demo_dashboard))
        .route("/docs", get(handlers::demo_docs))
        .route("/pitch", get(handlers::demo_pitch))
        .route("/styles.css", get(handlers::demo_styles))
        .route("/app.js", get(handlers::demo_app_js))
        .route("/landing-motion.js", get(handlers::demo_landing_motion_js))
        .route("/encore402-icon.svg", get(handlers::demo_icon_svg))
        .route("/api/demo/status", get(handlers::demo_status))
        .route("/api/demo/run", post(handlers::demo_run))
        .route("/api/demo/run/{run_id}", get(handlers::demo_run_status))
        .route("/api/demo/recover", post(handlers::demo_recover))
        .route("/api/auth/challenge", post(handlers::auth_challenge))
        .route("/api/auth/verify", post(handlers::auth_verify))
        .route("/api/auth/guest", post(handlers::auth_guest))
        .route("/api/auth/me", get(handlers::auth_me))
        .route("/api/auth/logout", post(handlers::auth_logout))
        .route("/api/tenant/receipts", get(handlers::tenant_receipts))
        .route(
            "/api/tenant/settings",
            patch(handlers::tenant_update_settings),
        )
        .route(
            "/api/tenant/api-keys",
            get(handlers::tenant_list_api_keys).post(handlers::tenant_create_api_key),
        )
        .route(
            "/api/tenant/api-keys/{key_id}",
            delete(handlers::tenant_revoke_api_key),
        );

    same_origin_ui.merge(public_api).with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_rate_limiter_enforces_sliding_window_and_memory_bound() {
        let limiter = IpRateLimiter::new(3, Duration::from_secs(600), 4);
        let t0 = Instant::now();

        // First 3 requests for IP A succeed; 4th is rejected with Retry-After.
        assert!(limiter.check_and_record_at("203.0.113.1", t0).is_ok());
        assert!(
            limiter
                .check_and_record_at("203.0.113.1", t0 + Duration::from_secs(10))
                .is_ok()
        );
        assert!(
            limiter
                .check_and_record_at("203.0.113.1", t0 + Duration::from_secs(20))
                .is_ok()
        );
        let retry = limiter
            .check_and_record_at("203.0.113.1", t0 + Duration::from_secs(25))
            .expect_err("4th request within window must be rejected");
        assert_eq!(retry, 575);

        // Distinct IP B is isolated and still succeeds.
        assert!(
            limiter
                .check_and_record_at("203.0.113.2", t0 + Duration::from_secs(25))
                .is_ok()
        );

        // Once oldest entry for IP A expires at t0 + 600s, IP A is admitted again.
        assert!(
            limiter
                .check_and_record_at("203.0.113.1", t0 + Duration::from_secs(600))
                .is_ok()
        );

        // Flooding distinct IPs stays strictly bounded to max_entries (CWE-770 protection).
        for idx in 0..50 {
            let ip = format!("198.51.100.{idx}");
            assert!(
                limiter
                    .check_and_record_at(&ip, t0 + Duration::from_secs(601 + idx))
                    .is_ok()
            );
            assert!(limiter.tracked_ip_count() <= 4);
        }
        assert_eq!(limiter.tracked_ip_count(), 4);
    }

    #[test]
    fn demo_job_store_is_idempotent_per_run_id() {
        let store = DemoJobStore::default();
        assert!(store.insert_running("run-12345678", None));
        // Replay with the same run_id must not execute twice.
        assert!(!store.insert_running("run-12345678", None));
        let running = store.get("run-12345678").unwrap();
        assert!(!running.completed);
        store.complete("run-12345678", 200, serde_json::json!({"ok": true}));
        let done = store.get("run-12345678").unwrap();
        assert!(done.completed);
        assert_eq!(done.result_status, 200);
        assert_eq!(done.result.unwrap()["ok"], true);
        assert!(store.get("run-unknown").is_none());
    }
}
