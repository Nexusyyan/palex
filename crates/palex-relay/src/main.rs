//! Standalone private clipboard relay binary for Palex NetBird mesh sync.

use std::path::Path;
use std::process::ExitCode;

use palex_relay::{RelayConfig, start_server};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

const LOG_RETENTION_DAYS: usize = 14;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let config = match RelayConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("palex-relay startup failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let _log_guard = init_tracing(&config.data_dir.join("logs"));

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
        upload_idle_timeout_secs = config.upload_idle_timeout.as_secs(),
        upload_total_timeout_secs = config.upload_total_timeout.as_secs(),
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

/// Initializes structured daily-rolling JSONL file logs plus stderr-only human output.
/// Logs are never written to stdout.
fn init_tracing(log_dir: &Path) -> Option<WorkerGuard> {
    let file_filter = EnvFilter::try_from_env("PALEX_RELAY_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_filter = EnvFilter::try_from_env("PALEX_RELAY_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("warn"));

    let _ = std::fs::create_dir_all(log_dir);
    if let Ok(appender) = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("relay.jsonl")
        .max_log_files(LOG_RETENTION_DAYS)
        .build(log_dir)
    {
        let (non_blocking, guard) = tracing_appender::non_blocking(appender);
        let _ = tracing_subscriber::registry()
            .with(fmt::layer().json().with_writer(non_blocking).with_filter(file_filter))
            .with(
                fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_target(false)
                    .with_filter(stderr_filter),
            )
            .try_init();
        Some(guard)
    } else {
        let _ = tracing_subscriber::registry()
            .with(
                fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_target(false)
                    .with_filter(LevelFilter::WARN),
            )
            .try_init();
        None
    }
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
