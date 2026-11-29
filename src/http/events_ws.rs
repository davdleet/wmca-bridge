//! `GET /v1/events` — WebSocket stream of every decoded CA_* event.
//!
//! Each subscriber spawns a task that reads from a `broadcast::Receiver<Event>`
//! and forwards each event as a JSON text frame. If the subscriber can't keep
//! up, the broadcast channel returns `RecvError::Lagged` — we forward a marker
//! frame and continue rather than close the socket.

use std::sync::Arc;

use axum::{
    extract::{ws::{Message, WebSocket}, State, WebSocketUpgrade},
    response::IntoResponse,
    routing::get,
    Router,
};
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

use super::AppState;
use crate::wmca::Event;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/events", get(ws_handler))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let rx = state.event_tx.subscribe();
    ws.on_upgrade(move |socket| handle_socket(socket, rx))
}

#[derive(Serialize)]
struct LagFrame {
    #[serde(rename = "type")]
    ty: &'static str,
    dropped: u64,
}

async fn handle_socket(
    socket: WebSocket,
    mut rx: tokio::sync::broadcast::Receiver<Event>,
) {
    let (mut tx, mut incoming) = socket.split();

    loop {
        tokio::select! {
            // Forward events to the client.
            msg = rx.recv() => {
                match msg {
                    Ok(ev) => {
                        let json = match serde_json::to_string(&ev) {
                            Ok(s) => s,
                            Err(e) => {
                                warn!(?e, "event serialize failed — dropping");
                                continue;
                            }
                        };
                        if tx.send(Message::Text(json.into())).await.is_err() {
                            debug!("ws client send failed — disconnecting");
                            return;
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        let frame = LagFrame { ty: "Lag", dropped: n };
                        if let Ok(s) = serde_json::to_string(&frame) {
                            let _ = tx.send(Message::Text(s.into())).await;
                        }
                    }
                    Err(RecvError::Closed) => {
                        debug!("broadcast channel closed — ending ws session");
                        return;
                    }
                }
            }
            // Drain incoming frames; we don't expect any, but handle Close cleanly.
            frame = incoming.next() => {
                match frame {
                    Some(Ok(Message::Close(_))) | None => return,
                    Some(Ok(Message::Ping(p))) => {
                        let _ = tx.send(Message::Pong(p)).await;
                    }
                    Some(Ok(_)) => {} // ignore Text/Binary/Pong from client
                    Some(Err(e)) => {
                        debug!(?e, "ws recv error — ending session");
                        return;
                    }
                }
            }
        }
    }
}
