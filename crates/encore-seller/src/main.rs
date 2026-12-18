use std::net::SocketAddr;

use encore_seller::{SellerConfig, SellerState, build_router};
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("encore_seller=info,info")),
        )
        .init();

    let config = SellerConfig::from_env()?;
    let bind_addr = config.bind_addr.clone();
    let domain = config.domain.clone();
    let facilitator_host = reqwest::Url::parse(&config.facilitator_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "<invalid>".to_string());
    let seller_pay_to = config.seller_pay_to.clone();
    let price_stroops = config.price_stroops;
    let payload_retention_seconds = config.payload_retention_seconds;

    let state = SellerState::from_config(config).await?;
    let app = build_router(state);

    let listener = TcpListener::bind(&bind_addr).await?;
    info!(
        bind_addr = %bind_addr,
        domain = %domain,
        facilitator_host = %facilitator_host,
        seller_pay_to = %seller_pay_to,
        price_stroops,
        payload_retention_seconds,
        "encore-seller listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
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
    info!("encore-seller shutting down gracefully");
}
