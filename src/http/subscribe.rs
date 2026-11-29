//! Real-time subscription endpoints.
//!
//!   POST /v1/subscribe/{bc_code}   -> wmcaAttach
//!   POST /v1/unsubscribe/{bc_code} -> wmcaDetach
//!
//! These return immediately. The real-time data stream flows via
//! `CA_RECEIVESISE` events on the broadcast channel, consumable over `/v1/events`.
//!
//! Request body:
//!   { "inputs": ["005930","000660"], "code_len": 6 }
//!
//! `code_len` defaults to 6 for stock codes. We concatenate inputs into
//! `input_concat` (`"005930000660"`) and pass `input_concat.len()` as `input_len`
//! per NH's spec.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::{timeout, Duration};

use super::AppState;
use crate::wmca::Command;

#[derive(Deserialize)]
pub struct SubscribeRequest {
    pub inputs: Vec<String>,
    #[serde(default = "default_code_len")]
    pub code_len: i32,
}

fn default_code_len() -> i32 {
    6
}

#[derive(Serialize)]
pub struct SubscribeResponse {
    pub ok: bool,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/subscribe/:bc_code", post(subscribe))
        .route("/v1/unsubscribe/:bc_code", post(unsubscribe))
}

fn validate_bc(bc_code: &str) -> Result<[u8; 3], (StatusCode, String)> {
    // BC codes are 2 ASCII chars (j8, h1, oc, ob, oa, etc.).
    if bc_code.len() != 2 || !bc_code.is_ascii() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("bc_code must be exactly 2 ASCII chars, got {bc_code:?}"),
        ));
    }
    let mut buf = [0u8; 3];
    buf[..2].copy_from_slice(bc_code.as_bytes());
    Ok(buf)
}

fn validate_inputs(req: &SubscribeRequest) -> Result<Vec<u8>, (StatusCode, String)> {
    if req.inputs.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "inputs must be non-empty".into()));
    }
    if req.code_len <= 0 {
        return Err((StatusCode::BAD_REQUEST, "code_len must be positive".into()));
    }
    let expected = req.code_len as usize;
    for s in &req.inputs {
        if !s.is_ascii() {
            return Err((StatusCode::BAD_REQUEST, format!("non-ASCII input: {s:?}")));
        }
        if s.len() != expected {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("input {s:?} len {} != code_len {}", s.len(), req.code_len),
            ));
        }
    }
    Ok(req.inputs.concat().into_bytes())
}

async fn subscribe(
    Path(bc_code): Path<String>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubscribeRequest>,
) -> Result<Json<SubscribeResponse>, (StatusCode, String)> {
    let bc_type = validate_bc(&bc_code)?;
    let input = validate_inputs(&req)?;
    let input_len = input.len() as i32;

    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Attach {
            bc_type,
            input,
            code_len: req.code_len,
            input_len,
            reply: tx,
        })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;

    let ok = timeout(Duration::from_secs(5), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "attach ack timed out".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "reply dropped".into()))?;
    Ok(Json(SubscribeResponse { ok }))
}

async fn unsubscribe(
    Path(bc_code): Path<String>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SubscribeRequest>,
) -> Result<Json<SubscribeResponse>, (StatusCode, String)> {
    let bc_type = validate_bc(&bc_code)?;
    let input = validate_inputs(&req)?;
    let input_len = input.len() as i32;

    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::Detach {
            bc_type,
            input,
            code_len: req.code_len,
            input_len,
            reply: tx,
        })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;

    let ok = timeout(Duration::from_secs(5), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "detach ack timed out".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "reply dropped".into()))?;
    Ok(Json(SubscribeResponse { ok }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(inputs: &[&str], code_len: i32) -> SubscribeRequest {
        SubscribeRequest {
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            code_len,
        }
    }

    #[test]
    fn bc_code_accepts_valid() {
        assert!(validate_bc("j8").is_ok());
        assert!(validate_bc("h1").is_ok());
        assert!(validate_bc("oc").is_ok());
    }

    #[test]
    fn bc_code_rejects_bad_length() {
        assert!(validate_bc("").is_err());
        assert!(validate_bc("x").is_err());
        assert!(validate_bc("xyz").is_err());
    }

    #[test]
    fn inputs_must_match_code_len() {
        assert!(validate_inputs(&req(&["005930"], 6)).is_ok());
        assert!(validate_inputs(&req(&["005930", "000660"], 6)).is_ok());
        assert!(validate_inputs(&req(&["12345"], 6)).is_err()); // wrong length
        assert!(validate_inputs(&req(&[], 6)).is_err()); // empty
    }

    #[test]
    fn concatenated_bytes_correct() {
        let bytes = validate_inputs(&req(&["005930", "000660"], 6)).unwrap();
        assert_eq!(&bytes, b"005930000660");
    }
}
