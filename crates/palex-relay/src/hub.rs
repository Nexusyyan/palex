//! Connected WebSocket client registry and fan-out broadcast hub.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use palex_protocol::ServerFrame;
use tokio::sync::mpsc;

/// Bounded per-connection outbound queue capacity to prevent unbounded memory growth.
const CLIENT_QUEUE_CAPACITY: usize = 256;

/// Opaque per-connection identifier assigned by [`Hub`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnId(u64);

struct HubClient {
    device_id: String,
    tx: mpsc::Sender<ServerFrame>,
}

/// Thread-safe registry of active WebSocket connections for live event fan-out.
#[derive(Default)]
pub struct Hub {
    next_id: AtomicU64,
    clients: RwLock<HashMap<ConnId, HubClient>>,
}

impl Hub {
    /// Creates an empty hub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an authenticated device connection and returns an RAII guard plus its receiver.
    pub fn register(
        self: &Arc<Self>,
        device_id: String,
    ) -> (HubRegistration, mpsc::Receiver<ServerFrame>) {
        let conn_id = ConnId(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let (tx, rx) = mpsc::channel(CLIENT_QUEUE_CAPACITY);

        if let Ok(mut guard) = self.clients.write() {
            guard.insert(conn_id, HubClient { device_id, tx });
        }

        let registration = HubRegistration {
            hub: Arc::clone(self),
            conn_id,
        };
        (registration, rx)
    }

    /// Broadcasts `frame` to every connected client except `exclude_conn_id`.
    ///
    /// Lagging clients whose bounded queue is full are evicted from the hub so
    /// their outbound receiver closes and they reconnect via `SyncBatch` rather
    /// than silently skipping events.
    pub fn broadcast_except(&self, exclude_conn_id: ConnId, frame: ServerFrame) {
        let recipients: Vec<(ConnId, mpsc::Sender<ServerFrame>)> = match self.clients.read() {
            Ok(guard) => guard
                .iter()
                .filter(|&(&id, _)| id != exclude_conn_id)
                .map(|(&id, client)| (id, client.tx.clone()))
                .collect(),
            Err(_) => return,
        };

        let mut remove_ids = Vec::new();
        for (id, tx) in recipients {
            match tx.try_send(frame.clone()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        conn_id = id.0,
                        "disconnecting lagging client after outbound queue overflow"
                    );
                    remove_ids.push(id);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    remove_ids.push(id);
                }
            }
        }

        if !remove_ids.is_empty()
            && let Ok(mut guard) = self.clients.write()
        {
            for id in remove_ids {
                guard.remove(&id);
            }
        }
    }

    /// Returns the number of distinct currently connected `device_id`s.
    pub fn connected_devices(&self) -> usize {
        match self.clients.read() {
            Ok(guard) => guard
                .values()
                .map(|client| client.device_id.as_str())
                .collect::<HashSet<_>>()
                .len(),
            Err(_) => 0,
        }
    }

    /// Returns the total number of active registered WebSocket connections.
    pub fn active_connections(&self) -> usize {
        self.clients.read().map(|guard| guard.len()).unwrap_or(0)
    }

    fn unregister(&self, conn_id: ConnId) {
        if let Ok(mut guard) = self.clients.write() {
            guard.remove(&conn_id);
        }
    }
}

/// RAII guard that removes a WebSocket connection from [`Hub`] on drop.
pub struct HubRegistration {
    hub: Arc<Hub>,
    conn_id: ConnId,
}

impl HubRegistration {
    pub fn conn_id(&self) -> ConnId {
        self.conn_id
    }
}

impl Drop for HubRegistration {
    fn drop(&mut self) {
        self.hub.unregister(self.conn_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_tracks_devices_and_excludes_sender_on_broadcast() {
        let hub = Arc::new(Hub::new());
        assert_eq!(hub.connected_devices(), 0);

        let (reg_a, mut rx_a) = hub.register("dev-a".to_string());
        let (reg_b, mut rx_b) = hub.register("dev-b".to_string());
        assert_eq!(hub.connected_devices(), 2);

        hub.broadcast_except(reg_a.conn_id(), ServerFrame::Pong { ts_ms: 42 });
        assert!(rx_a.try_recv().is_err());
        assert_eq!(
            rx_b.try_recv().expect("dev-b receives"),
            ServerFrame::Pong { ts_ms: 42 }
        );

        drop(reg_a);
        assert_eq!(hub.connected_devices(), 1);
        drop(reg_b);
        assert_eq!(hub.connected_devices(), 0);
    }

    #[test]
    fn hub_evicts_lagging_client_when_outbound_queue_overflows() {
        let hub = Arc::new(Hub::new());
        let (reg_sender, _rx_sender) = hub.register("sender".to_string());
        let (_reg_slow, mut rx_slow) = hub.register("slow".to_string());
        assert_eq!(hub.connected_devices(), 2);

        // Fill the bounded queue completely.
        for i in 0..CLIENT_QUEUE_CAPACITY {
            hub.broadcast_except(reg_sender.conn_id(), ServerFrame::Pong { ts_ms: i as i64 });
        }
        assert_eq!(hub.connected_devices(), 2);

        // One more frame overflows slow client and removes it from hub, closing its channel.
        hub.broadcast_except(reg_sender.conn_id(), ServerFrame::Pong { ts_ms: 9999 });
        assert_eq!(hub.connected_devices(), 1);

        let mut drained = 0;
        while rx_slow.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, CLIENT_QUEUE_CAPACITY);
        assert_eq!(
            rx_slow.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        );
    }
}
