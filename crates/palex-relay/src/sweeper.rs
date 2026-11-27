//! Background TTL and orphan-blob sweeper with cooperative shutdown.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::storage::{RelayStore, now_unix_ms};

/// Spawns the periodic background sweeper task until `shutdown_rx` signals true.
pub fn spawn_sweeper(
    store: Arc<RelayStore>,
    interval: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate first tick so startup does not stall waiting on disk cleanup.
        ticker.tick().await;

        loop {
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let store_clone = Arc::clone(&store);
                    match tokio::task::spawn_blocking(move || store_clone.sweep_expired(now_unix_ms())).await {
                        Ok(Ok(report)) => {
                            if report.expired_items > 0 || report.deleted_blobs > 0 {
                                tracing::info!(
                                    expired_items = report.expired_items,
                                    deleted_blobs = report.deleted_blobs,
                                    "ttl sweep completed"
                                );
                            }
                        }
                        Ok(Err(err)) => {
                            tracing::error!(error = %err, "ttl sweep failed");
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "ttl sweep worker panicked");
                        }
                    }
                }
            }
        }
    })
}
