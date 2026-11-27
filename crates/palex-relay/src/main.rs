//! Standalone private clipboard relay binary for Palex NetBird mesh sync.

use std::process::ExitCode;

use palex_relay::{RelayConfig, start_server};
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    init_tracing();

    let config = match RelayConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("palex-relay startup failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let running = match start_server(config.clone()).await {
        Ok(running) => running,
        Err(err) => {
            tracing::error!(error = %err, "failed to bind or initialize palex-relay");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        addr = %running.addr(),
        data_dir = %config.data_dir.display(),
        max_blob_bytes = config.max_blob_bytes,
        ttl_secs = config.ttl.as_secs(),
        "palex-relay listening"
    );

    wait_for_shutdown_signal().await;
    tracing::info!("shutdown signal received, draining connections");

    if let Err(err) = running.shutdown().await {
        tracing::error!(error = %err, "graceful shutdown encountered an error");
        return ExitCode::FAILURE;
    }

    tracing::info!("palex-relay stopped cleanly");
    ExitCode::SUCCESS
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(sig) => sig,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
