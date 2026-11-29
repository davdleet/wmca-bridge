//! `POST /v1/tr/{tr_code}` — generic TR (transaction/inquiry) passthrough.
//!
//! Request body (JSON):
//!   {
//!     "account_index": 1,     // 0 = no account; 1+ = LOGINBLOCK account index
//!     "input_b64": "..."      // base64 of the cp949 InBlock bytes
//!   }
//!
//! Response body (JSON) — one of:
//!   {"status":"ok","tr_index":42,"blocks":[{"name":"c8201OutBlock","bytes_b64":"..."}],"messages":[["00000","처리 완료"]]}
//!   {"status":"call_rejected"}
//!   {"status":"server_error","tr_index":42,"text":"..."}
//!   {"status":"disconnected"}
//!   {"status":"timeout"}

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::AppState;
use crate::wmca::{Command, QueryReply};

#[derive(Deserialize)]
pub struct TrRequest {
    pub account_index: i32,
    pub input_b64: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TrResponse {
    Ok {
        tr_index: i32,
        blocks: Vec<BlockOut>,
        messages: Vec<(String, String)>,
    },
    CallRejected,
    ServerError { tr_index: i32, text: String },
    Disconnected,
    Timeout,
}

#[derive(Serialize)]
pub struct BlockOut {
    pub name: String,
    pub bytes_b64: String,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/tr/:tr_code", post(tr))
}

async fn tr(
    Path(tr_code): Path<String>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<TrRequest>,
) -> Result<Json<TrResponse>, (StatusCode, String)> {
    // TR codes are 5-char ASCII ("c8201", "c8102", etc.). Reject early if not.
    if tr_code.is_empty() || tr_code.len() > 5 || !tr_code.is_ascii() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("tr_code must be 1-5 ASCII chars, got {tr_code:?}"),
        ));
    }
    if req.account_index < 0 {
        return Err((StatusCode::BAD_REQUEST, "account_index must be >= 0".into()));
    }

    let input = STANDARD
        .decode(&req.input_b64)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid base64: {e}")))?;

    // Encode the null-terminated TR code into an 8-byte fixed array (TR codes
    // are always <= 5 chars; 8 is future-proofed with safe margin).
    let mut tr_code_buf = [0u8; 8];
    tr_code_buf[..tr_code.len()].copy_from_slice(tr_code.as_bytes());

    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Query {
            tr_code: tr_code_buf,
            input,
            account_index: req.account_index,
            timeout: Duration::from_secs(30), // NH's TR timeout
            reply: tx,
        })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;

    let reply = timeout(Duration::from_secs(35), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "query did not complete in 35s".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "reply dropped".into()))?;

    let resp = match reply {
        QueryReply::Ok { tr_index, blocks, messages } => TrResponse::Ok {
            tr_index,
            blocks: blocks
                .into_iter()
                .map(|(name, bytes)| BlockOut { name, bytes_b64: STANDARD.encode(bytes) })
                .collect(),
            messages,
        },
        QueryReply::CallRejected => TrResponse::CallRejected,
        QueryReply::ServerError { tr_index, text } => TrResponse::ServerError { tr_index, text },
        QueryReply::Disconnected => TrResponse::Disconnected,
        QueryReply::Timeout => TrResponse::Timeout,
    };
    Ok(Json(resp))
}
