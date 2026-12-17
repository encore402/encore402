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
    let state = ProxyState::with_demo_fault_header(
        &cfg.upstream_url,
        cfg.drop_settle_reply,
        cfg.allow_demo_fault_header,
    )?;
    let upstream_host = state.upstream_host_for_log();
    let app = build_router(state);

    let listener = TcpListener::bind(&cfg.bind_addr).await?;
    info!(
        bind_addr = %cfg.bind_addr,
        upstream_host = %upstream_host,
        drop_settle_reply = cfg.drop_settle_reply,
        allow_demo_fault_header = cfg.allow_demo_fault_header,
        "encore-proxy listening"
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
    info!("encore-proxy shutting down gracefully");
}
