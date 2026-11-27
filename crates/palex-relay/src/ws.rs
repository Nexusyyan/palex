//! WebSocket sync handler (`GET /v1/ws`) speaking `palex_protocol` JSON frames.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use palex_protocol::{ClientFrame, DevicePlatform, ServerFrame};
use tokio::sync::mpsc;

use crate::storage::{DeleteOutcome, PushOutcome, now_unix_ms};
use crate::{RelayState, wait_for_shutdown};

/// Hard WebSocket frame/message memory cap (1 MiB, ample for oversized validation errors).
const MAX_WS_MESSAGE_BYTES: usize = 1024 * 1024;

/// Upgrades an authenticated `/v1/ws` HTTP request into a clipboard sync WebSocket session.
pub(crate) async fn ws_handler(
    State(state): State<Arc<RelayState>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_socket(state, socket))
}

async fn handle_socket(state: Arc<RelayState>, socket: WebSocket) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut shutdown_rx = state.subscribe_shutdown();

    let hello = match read_hello(&mut ws_tx, &mut ws_rx, &mut shutdown_rx, &state).await {
        Some(hello) => hello,
        None => return,
    };

    // Register in the hub BEFORE querying SQLite so live broadcasts during catch-up cannot be missed.
    let (registration, mut hub_rx) = state.hub.register(hello.device_id.clone());
    let conn_id = registration.conn_id();

    tracing::info!(
        device_id = %hello.device_id,
        platform = ?hello.platform,
        last_seq = hello.last_seq,
        "ws client connected"
    );

    let store = Arc::clone(&state.store);
    let last_seq = hello.last_seq;
    let catchup = tokio::task::spawn_blocking(move || store.items_since(last_seq, now_unix_ms()))
        .await;

    let (items, latest_seq) = match catchup {
        Ok(Ok(batch)) => batch,
        Ok(Err(err)) => {
            tracing::error!(error = %err, "failed to query sync batch");
            let _ = send_server_frame(
                &mut ws_tx,
                &ServerFrame::Error {
                    code: "internal_error".to_string(),
                    message: "failed to load sync history".to_string(),
                },
            )
            .await;
            let _ = ws_tx.send(Message::Close(None)).await;
            return;
        }
        Err(err) => {
            tracing::error!(error = %err, "sync batch worker panicked");
            let _ = ws_tx.send(Message::Close(None)).await;
            return;
        }
    };

    if send_server_frame(&mut ws_tx, &ServerFrame::SyncBatch { items, latest_seq })
        .await
        .is_err()
    {
        return;
    }

    let sync_batch_latest_seq = latest_seq;

    loop {
        tokio::select! {
            biased;
            () = wait_for_shutdown(&mut shutdown_rx) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            maybe_frame = hub_rx.recv() => {
                let Some(frame) = maybe_frame else {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                };
                if let ServerFrame::ItemEvent { ref item } = frame
                    && item.seq <= sync_batch_latest_seq
                {
                    continue;
                }
                if send_server_frame(&mut ws_tx, &frame).await.is_err() {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        if !handle_client_text(
                            &state,
                            conn_id,
                            text.as_str(),
                            &mut ws_tx,
                            &mut hub_rx,
                            sync_batch_latest_seq,
                        ).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {
                        let frame = ServerFrame::Error {
                            code: "unsupported_frame".to_string(),
                            message: "binary websocket frames are not supported".to_string(),
                        };
                        if send_server_frame(&mut ws_tx, &frame).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "ws receive error");
                        break;
                    }
                }
            }
        }
    }

    tracing::info!(device_id = %hello.device_id, "ws client disconnected");
    drop(registration);
}

struct HelloInfo {
    device_id: String,
    platform: DevicePlatform,
    last_seq: u64,
}

async fn read_hello(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    ws_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    state: &RelayState,
) -> Option<HelloInfo> {
    let deadline = tokio::time::sleep(state.config.hello_timeout);
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            biased;
            () = wait_for_shutdown(shutdown_rx) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return None;
            }
            () = &mut deadline => {
                let _ = send_invalid_hello(ws_tx, "timed out waiting for hello frame").await;
                return None;
            }
            maybe_msg = ws_rx.next() => {
                match maybe_msg {
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            return None;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ClientFrame>(text.as_str()) {
                            Ok(ClientFrame::Hello {
                                device_id,
                                platform,
                                last_seq,
                            }) => {
                                let trimmed = device_id.trim();
                                if trimmed.is_empty() {
                                    let _ = send_invalid_hello(
                                        ws_tx,
                                        "hello device_id must not be empty",
                                    ).await;
                                    return None;
                                }
                                return Some(HelloInfo {
                                    device_id: trimmed.to_string(),
                                    platform,
                                    last_seq,
                                });
                            }
                            Ok(_) => {
                                let _ = send_invalid_hello(
                                    ws_tx,
                                    "first websocket frame must be hello",
                                ).await;
                                return None;
                            }
                            Err(_) => {
                                let _ = send_invalid_hello(
                                    ws_tx,
                                    "invalid json in hello frame",
                                ).await;
                                return None;
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        let _ = send_invalid_hello(
                            ws_tx,
                            "first websocket frame must be a json text hello frame",
                        ).await;
                        return None;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        return None;
                    }
                }
            }
        }
    }
}

async fn handle_client_text(
    state: &Arc<RelayState>,
    conn_id: crate::hub::ConnId,
    text: &str,
    ws_tx: &mut SplitSink<WebSocket, Message>,
    hub_rx: &mut mpsc::Receiver<ServerFrame>,
    sync_batch_latest_seq: u64,
) -> bool {
    let frame = match serde_json::from_str::<ClientFrame>(text) {
        Ok(frame) => frame,
        Err(_) => {
            let err_frame = ServerFrame::Error {
                code: "invalid_frame".to_string(),
                message: "malformed client frame json".to_string(),
            };
            return send_server_frame(ws_tx, &err_frame).await.is_ok();
        }
    };

    match frame {
        ClientFrame::Hello { .. } => {
            let err_frame = ServerFrame::Error {
                code: "unexpected_hello".to_string(),
                message: "hello handshake already completed".to_string(),
            };
            send_server_frame(ws_tx, &err_frame).await.is_ok()
        }
        ClientFrame::Ping { ts_ms } => {
            send_server_frame(ws_tx, &ServerFrame::Pong { ts_ms })
                .await
                .is_ok()
        }
        ClientFrame::PushItem { item } => {
            if let Err(err) = item.validate() {
                let err_frame = ServerFrame::Error {
                    code: "invalid_item".to_string(),
                    message: err.to_string(),
                };
                return send_server_frame(ws_tx, &err_frame).await.is_ok();
            }
            if item.id.trim().is_empty() {
                let err_frame = ServerFrame::Error {
                    code: "invalid_item".to_string(),
                    message: "item id must not be empty".to_string(),
                };
                return send_server_frame(ws_tx, &err_frame).await.is_ok();
            }

            let item_id = item.id.clone();
            let store = Arc::clone(&state.store);
            let hub = Arc::clone(&state.hub);
            let res = tokio::task::spawn_blocking(move || {
                store.push_item_with_hook(item, now_unix_ms(), |stored| {
                    hub.broadcast_except(conn_id, ServerFrame::ItemEvent { item: stored.clone() });
                })
            })
            .await;

            match res {
                Ok(Ok(PushOutcome::Stored { item: stored })) => {
                    let seq = stored.seq;
                    tracing::debug!(
                        item_id = %stored.id,
                        seq,
                        kind = ?stored.kind,
                        byte_size = stored.byte_size,
                        "stored clip item"
                    );
                    // Flush all earlier remote broadcasts before sending Ack(seq=k) so a client
                    // persisting last_seq=k on Ack can never miss an earlier seq < k event.
                    if !drain_hub_rx(hub_rx, sync_batch_latest_seq, ws_tx).await {
                        return false;
                    }
                    send_server_frame(
                        ws_tx,
                        &ServerFrame::Ack {
                            id: stored.id,
                            seq,
                        },
                    )
                    .await
                    .is_ok()
                }
                Ok(Ok(PushOutcome::Idempotent { seq })) => {
                    if !drain_hub_rx(hub_rx, sync_batch_latest_seq, ws_tx).await {
                        return false;
                    }
                    send_server_frame(ws_tx, &ServerFrame::Ack { id: item_id, seq })
                        .await
                        .is_ok()
                }
                Ok(Err(err)) => {
                    tracing::error!(error = %err, "failed to store pushed clip item");
                    let err_frame = ServerFrame::Error {
                        code: "internal_error".to_string(),
                        message: "failed to persist clip item".to_string(),
                    };
                    send_server_frame(ws_tx, &err_frame).await.is_ok()
                }
                Err(err) => {
                    tracing::error!(error = %err, "push_item blocking worker panicked");
                    false
                }
            }
        }
        ClientFrame::DeleteItem { id } => {
            if id.trim().is_empty() {
                let err_frame = ServerFrame::Error {
                    code: "invalid_item".to_string(),
                    message: "delete item id must not be empty".to_string(),
                };
                return send_server_frame(ws_tx, &err_frame).await.is_ok();
            }

            let store = Arc::clone(&state.store);
            let hub = Arc::clone(&state.hub);
            let delete_id = id.clone();
            let res = tokio::task::spawn_blocking(move || {
                store.delete_item_with_hook(&delete_id, now_unix_ms(), |tombstone| {
                    hub.broadcast_except(
                        conn_id,
                        ServerFrame::ItemEvent {
                            item: tombstone.clone(),
                        },
                    );
                })
            })
            .await;

            match res {
                Ok(Ok(DeleteOutcome::Deleted { tombstone })) => {
                    let seq = tombstone.seq;
                    tracing::debug!(item_id = %tombstone.id, seq, "deleted clip item");
                    if !drain_hub_rx(hub_rx, sync_batch_latest_seq, ws_tx).await {
                        return false;
                    }
                    send_server_frame(
                        ws_tx,
                        &ServerFrame::Ack {
                            id: tombstone.id,
                            seq,
                        },
                    )
                    .await
                    .is_ok()
                }
                Ok(Ok(DeleteOutcome::AlreadyDeleted { seq })) => {
                    if !drain_hub_rx(hub_rx, sync_batch_latest_seq, ws_tx).await {
                        return false;
                    }
                    send_server_frame(ws_tx, &ServerFrame::Ack { id, seq })
                        .await
                        .is_ok()
                }
                Ok(Ok(DeleteOutcome::NotFound { latest_seq })) => {
                    if !drain_hub_rx(hub_rx, sync_batch_latest_seq, ws_tx).await {
                        return false;
                    }
                    send_server_frame(ws_tx, &ServerFrame::Ack { id, seq: latest_seq })
                        .await
                        .is_ok()
                }
                Ok(Err(err)) => {
                    tracing::error!(error = %err, "failed to delete clip item");
                    let err_frame = ServerFrame::Error {
                        code: "internal_error".to_string(),
                        message: "failed to delete clip item".to_string(),
                    };
                    send_server_frame(ws_tx, &err_frame).await.is_ok()
                }
                Err(err) => {
                    tracing::error!(error = %err, "delete_item blocking worker panicked");
                    false
                }
            }
        }
    }
}

/// Drains all already-queued broadcasts from `hub_rx` onto `ws_tx` before emitting `Ack`.
async fn drain_hub_rx(
    hub_rx: &mut mpsc::Receiver<ServerFrame>,
    sync_batch_latest_seq: u64,
    ws_tx: &mut SplitSink<WebSocket, Message>,
) -> bool {
    loop {
        match hub_rx.try_recv() {
            Ok(frame) => {
                if let ServerFrame::ItemEvent { ref item } = frame
                    && item.seq <= sync_batch_latest_seq
                {
                    continue;
                }
                if send_server_frame(ws_tx, &frame).await.is_err() {
                    return false;
                }
            }
            Err(mpsc::error::TryRecvError::Empty) => return true,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return false;
            }
        }
    }
}

async fn send_invalid_hello(ws_tx: &mut SplitSink<WebSocket, Message>, message: &str) -> Result<(), ()> {
    let _ = send_server_frame(
        ws_tx,
        &ServerFrame::Error {
            code: "invalid_hello".to_string(),
            message: message.to_string(),
        },
    )
    .await;
    let _ = ws_tx.send(Message::Close(None)).await;
    Ok(())
}

async fn send_server_frame(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    frame: &ServerFrame,
) -> Result<(), ()> {
    let encoded = serde_json::to_string(frame).map_err(|_| ())?;
    ws_tx.send(Message::Text(encoded.into())).await.map_err(|_| ())
}
