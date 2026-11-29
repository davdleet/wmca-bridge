//! `POST /v1/connect` — trigger `wmcaConnect` with credentials loaded at bridge startup.
//!
//! Request body: empty (the bridge owns the credentials).
//! Response: session info on success, structured error on any failure mode.

use std::sync::Arc;
use std::time::Duration;

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tracing::{info, warn};

use super::AppState;
use crate::wmca::{Command, ConnectReply, SessionInfo};

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/connect", post(connect))
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectResponse {
    Connected {
        session: SessionInfo,
    },
    /// `wmcaConnect` refused the call synchronously (usually bad params).
    CallRejected,
    /// Server accepted then kicked. Most commonly a cert-registration mismatch.
    ServerRejected {
        last_message: Option<String>,
    },
    Timeout,
    SocketError {
        code: i32,
    },
}

async fn connect(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ConnectResponse>, (StatusCode, String)> {
    // Pre-flight: if already connected, short-circuit.
    // (Cheap synchronous check via the Ping command.)
    if is_already_connected(&state).await? {
        // We don't cache the session info, so just return a generic "already".
        // The status endpoint can give richer detail.
        return Ok(Json(ConnectResponse::ServerRejected {
            last_message: Some("already connected — disconnect first".into()),
        }));
    }

    // Move credentials into the command. They get zeroed after the command runs.
    let creds = state.creds.clone();
    let (reply_tx, reply_rx) = oneshot::channel();

    state
        .cmd_tx
        .send(Command::Connect {
            media_type: state.config_media_type,
            user_type: state.config_user_type,
            id: creds.id.into_bytes(),
            pw: creds.pw.into_bytes(),
            cert_pw: creds.cert_pw.into_bytes(),
            // 30s matches NH's TR timeout; login is usually <1s.
            timeout: Duration::from_secs(30),
            reply: reply_tx,
        })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;

    // Add a small buffer on top of the WMCA-thread timeout so we always get
    // a reply rather than a transport-level timeout.
    let reply = timeout(Duration::from_secs(35), reply_rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "wmca thread did not reply".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "wmca thread dropped reply".into()))?;

    let resp = match reply {
        ConnectReply::Ok(session) => {
            info!(user = %session.user_id, accounts = session.accounts.len(), "login ok");
            ConnectResponse::Connected { session }
        }
        ConnectReply::CallRejected => ConnectResponse::CallRejected,
        ConnectReply::ServerRejected { last_message } => {
            warn!(?last_message, "server rejected login");
            ConnectResponse::ServerRejected { last_message }
        }
        ConnectReply::Timeout => ConnectResponse::Timeout,
        ConnectReply::SocketError(code) => ConnectResponse::SocketError { code },
    };
    Ok(Json(resp))
}

async fn is_already_connected(state: &AppState) -> Result<bool, (StatusCode, String)> {
    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Ping { reply: tx })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;
    let ping = timeout(Duration::from_secs(2), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "ping timeout".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "ping reply dropped".into()))?;
    Ok(ping.is_connected)
}
