use std::env;
use std::error::Error;
use std::time::Duration;

use encore_db::EncoreDb;
use encore_stellar::{DEFAULT_TESTNET_RPC_URL, StellarRpcClient};
use encore_worker::reconcile_once;
use tokio::time::MissedTickBehavior;
use tracing_subscriber::EnvFilter;

const DEFAULT_RECONCILE_INTERVAL_MS: u64 = 2000;
const DEFAULT_RECONCILE_MAX_PAGES: u32 = 10;

fn env_u64(key: &str, default: u64) -> Result<u64, Box<dyn Error>> {
    match env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => {
            let parsed = raw
                .trim()
                .parse::<u64>()
                .map_err(|err| format!("invalid {key}='{raw}': {err}"))?;
            if parsed == 0 {
                return Err(format!("{key} must be greater than 0").into());
            }
            Ok(parsed)
        }
        _ => Ok(default),
    }
}

fn env_u32(key: &str, default: u32) -> Result<u32, Box<dyn Error>> {
    match env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => {
            let parsed = raw
                .trim()
                .parse::<u32>()
                .map_err(|err| format!("invalid {key}='{raw}': {err}"))?;
            if parsed == 0 {
                return Err(format!("{key} must be greater than 0").into());
            }
            Ok(parsed)
        }
        _ => Ok(default),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to install Ctrl+C signal handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to install SIGTERM signal handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let database_url = env::var("DATABASE_URL")
        .ok()
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty())
        .ok_or("DATABASE_URL environment variable is required")?;

    let stellar_rpc_url = env::var("STELLAR_RPC_URL")
        .ok()
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| DEFAULT_TESTNET_RPC_URL.to_string());

    let interval_ms = env_u64("RECONCILE_INTERVAL_MS", DEFAULT_RECONCILE_INTERVAL_MS)?;
    let max_pages = env_u32("RECONCILE_MAX_PAGES", DEFAULT_RECONCILE_MAX_PAGES)?;

    let db = EncoreDb::connect(&database_url).await?;
    db.migrate().await?;

    let rpc = StellarRpcClient::new(stellar_rpc_url.clone())?;

    let cipher = match env::var("ENCORE_ENCRYPTION_KEY") {
        Ok(key) if !key.trim().is_empty() => {
            match encore_receipt::PayloadCipher::from_hex_key(key.trim()) {
                Ok(cipher) => Some(cipher),
                Err(err) => {
                    tracing::warn!(error = %err, "ENCORE_ENCRYPTION_KEY is invalid; settle-before-compute execution disabled");
                    None
                }
            }
        }
        _ => {
            tracing::warn!(
                "ENCORE_ENCRYPTION_KEY not set; settle-before-compute execution disabled"
            );
            None
        }
    };

    tracing::info!(
        rpc_url = %stellar_rpc_url,
        interval_ms,
        max_pages,
        execution_enabled = cipher.is_some(),
        "encore-worker started"
    );

    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => {
                tracing::info!("shutdown signal received; stopping encore-worker");
                break;
            }
            _ = ticker.tick() => {
                match reconcile_once(&db, &rpc, cipher.as_ref(), max_pages).await {
                    Ok(stats) => {
                        if stats.checked > 0
                            || stats.purged_payloads > 0
                            || stats.executed > 0
                            || stats.execution_failed > 0
                        {
                            tracing::info!(
                                checked = stats.checked,
                                marked_paid = stats.marked_paid,
                                paid_pending_execution = stats.paid_pending_execution,
                                executed = stats.executed,
                                execution_failed = stats.execution_failed,
                                stale_claimed = stats.stale_claimed,
                                escalated = stats.escalated,
                                still_pending = stats.still_pending,
                                purged_payloads = stats.purged_payloads,
                                "reconciliation cycle complete"
                            );
                        } else {
                            tracing::debug!("reconciliation cycle idle");
                        }
                    }
                    Err(err) => {
                        tracing::error!(
                            error = %err,
                            "reconciliation cycle failed; will retry on next interval"
                        );
                    }
                }
            }
        }
    }

    Ok(())
}
