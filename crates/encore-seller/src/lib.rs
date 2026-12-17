pub mod config;
pub mod handlers;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::{get, post};
use encore_db::EncoreDb;
use encore_receipt::PayloadCipher;
use encore_stellar::{Rail402Client, StellarRpcClient};
use reqwest::Client;
use reqwest::redirect::Policy;
use tower_http::cors::CorsLayer;

pub use config::{ConfigError, SellerConfig};

#[derive(Clone)]
pub struct SellerState {
    pub config: Arc<SellerConfig>,
    pub db: EncoreDb,
    pub cipher: Arc<PayloadCipher>,
    pub rpc: StellarRpcClient,
    pub facilitator: Rail402Client,
    pub http: Client,
}

impl SellerState {
    pub async fn from_config(config: SellerConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let cipher = PayloadCipher::from_hex_key(&config.encryption_key)?;
        let db = EncoreDb::connect(&config.database_url).await?;
        db.migrate().await?;
        let rpc = StellarRpcClient::new(&config.stellar_rpc_url)?;
        let facilitator = Rail402Client::new(&config.facilitator_url)?;
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(60))
            .build()?;

        Ok(Self {
            config: Arc::new(config),
            db,
            cipher: Arc::new(cipher),
            rpc,
            facilitator,
            http,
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
        Self {
            config: Arc::new(config),
            db,
            cipher: Arc::new(cipher),
            rpc,
            facilitator,
            http,
        }
    }
}

pub fn build_router(state: SellerState) -> Router {
    Router::new()
        .route("/", get(handlers::demo_index))
        .route("/styles.css", get(handlers::demo_styles))
        .route("/app.js", get(handlers::demo_app_js))
        .route("/encore402-icon.svg", get(handlers::demo_icon_svg))
        .route("/healthz", get(handlers::healthz))
        .route(
            "/api/evidence/manifest",
            get(handlers::get_evidence_manifest),
        )
        .route("/api/demo/status", get(handlers::demo_status))
        .route("/api/demo/run", post(handlers::demo_run))
        .route("/api/demo/recover", post(handlers::demo_recover))
        .route("/api/fee-stats", get(handlers::get_fee_stats))
        .route("/api/ledger-head", get(handlers::get_ledger_head))
        .route("/api/receipts/{payment_id}", get(handlers::get_receipt))
        .route(
            "/api/recovery/challenge",
            post(handlers::create_recovery_challenge),
        )
        .route("/api/recovery/claim", post(handlers::claim_recovery))
        .layer(CorsLayer::permissive())
        .with_state(state)
}
