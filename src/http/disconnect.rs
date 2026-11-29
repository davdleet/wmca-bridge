//! `POST /v1/disconnect` — calls `wmcaDisconnect`, returns immediately.
//! The bridge does NOT block waiting for `CA_DISCONNECTED` — that arrives on
//! the event stream afterwards.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::{timeout, Duration};
use tracing::info;

use super::AppState;
use crate::wmca::Command;

#[derive(Serialize)]
pub struct DisconnectResponse {
    pub ok: bool,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/disconnect", post(disconnect))
}

async fn disconnect(
    State(state): State<Arc<AppState>>,
) -> Result<Json<DisconnectResponse>, (StatusCode, String)> {
    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Disconnect { reply: tx })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;
    timeout(Duration::from_secs(5), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "disconnect ack timed out".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "reply dropped".into()))?;
    info!("wmcaDisconnect issued");
    Ok(Json(DisconnectResponse { ok: true }))
}
