use encore_buyer::{BuyerConfig, BuyerState, build_router, refresh_funded_status};
use std::time::Duration;
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("encore_buyer=info,info")),
        )
        .init();

    let config = BuyerConfig::from_env()?;
    let bind_addr = config.bind_addr.clone();
    let seller_host = config.seller_host_for_log();
    let rpc_host = config.stellar_rpc_host_for_log();
    let buyer_address = config.buyer_address();

    let state = BuyerState::from_config(config)?;

    // Keep the public funded label truthful from boot: probe the real
    // Horizon balance immediately, then periodically, instead of waiting
    // for the first demo run to flip the flag.
    let probe_state = state.clone();
    tokio::spawn(async move {
        loop {
            let funded = refresh_funded_status(&probe_state).await;
            tokio::time::sleep(if funded {
                Duration::from_secs(30)
            } else {
                Duration::from_secs(5)
            })
            .await;
        }
    });

    let app = build_router(state);

    let listener = TcpListener::bind(&bind_addr).await?;
    info!(
        bind_addr = %bind_addr,
        seller_host = %seller_host,
        rpc_host = %rpc_host,
        buyer_address = %buyer_address,
        "encore-buyer listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    info!("encore-buyer shutting down gracefully");
}
