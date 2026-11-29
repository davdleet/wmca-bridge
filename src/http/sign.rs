//! `POST /v1/sign/account-pwd` — hashes the bridge's stored 계좌비밀번호 for a
//! given account index via `wmcaSetAccountIndexPwd` and returns the 44-byte
//! hash as base64.
//!
//! The plaintext password never leaves the bridge. Strategy side embeds the
//! hash into the appropriate field of each TR's InBlock.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::{timeout, Duration};

use super::AppState;
use crate::wmca::Command;

#[derive(Deserialize)]
pub struct SignAccountPwdRequest {
    pub account_index: i32,
}

#[derive(Serialize)]
pub struct SignAccountPwdResponse {
    pub hash_b64: String,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/v1/sign/account-pwd", post(sign_account_pwd))
}

async fn sign_account_pwd(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SignAccountPwdRequest>,
) -> Result<Json<SignAccountPwdResponse>, (StatusCode, String)> {
    if req.account_index < 1 {
        return Err((StatusCode::BAD_REQUEST, "account_index must be >= 1".into()));
    }
    let (tx, rx) = oneshot::channel();
    state
        .cmd_tx
        .send(Command::HashAccountPwd {
            account_index: req.account_index,
            password: state.creds.account_pw.as_bytes().to_vec(),
            reply: tx,
        })
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, format!("wmca thread gone: {e}")))?;
    let result = timeout(Duration::from_secs(2), rx)
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "hash timed out".into()))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "reply dropped".into()))?;
    match result {
        Some(hash) => Ok(Json(SignAccountPwdResponse {
            hash_b64: STANDARD.encode(hash),
        })),
        None => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "wmcaSetAccountIndexPwd returned FALSE (bad account_index or session state)".into(),
        )),
    }
}
