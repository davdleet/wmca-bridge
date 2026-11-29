//! `GET /v1/status` — sanity check on the WMCA thread + connection state.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::{timeout, Duration};

use super::AppState;
use crate::wmca::Command;

#[derive(Serialize)]
pub struct StatusResponse {
    pub dll_loaded: bool,
    pub dll_version_hint: String,
    pub window_handle: String,
    pub is_connected: bool,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/status", get(status))
}

async fn status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StatusResponse>, (StatusCode, String)> {
    let (reply_tx, reply_rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Ping { reply: reply_tx })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;

    match timeout(Duration::from_secs(2), reply_rx).await {
        Ok(Ok(ping)) => Ok(Json(StatusResponse {
            dll_loaded: ping.dll_loaded,
            dll_version_hint: ping.wmca_dll_version.unwrap_or_default(),
            window_handle: ping.window_handle.map(|h| format!("0x{h:x}")).unwrap_or_default(),
            is_connected: ping.is_connected,
        })),
        Ok(Err(_)) => Err((StatusCode::SERVICE_UNAVAILABLE, "wmca thread dropped reply".into())),
        Err(_) => Err((StatusCode::GATEWAY_TIMEOUT, "wmca thread did not reply in 2s".into())),
    }
}
