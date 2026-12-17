use encore_proxy::{ProxyConfig, ProxyState, build_router};
use tokio::net::TcpListener;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("encore_proxy=info,info")),
        )
        .init();

    let cfg = ProxyConfig::from_env();
    let state = ProxyState::new(&cfg.upstream_url, cfg.drop_settle_reply)?;
    let app = build_router(state);

    let listener = TcpListener::bind(&cfg.bind_addr).await?;
    info!(
        bind_addr = %cfg.bind_addr,
        upstream_url = %cfg.upstream_url,
        drop_settle_reply = cfg.drop_settle_reply,
        "encore-proxy listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("encore-proxy shutting down");
}
