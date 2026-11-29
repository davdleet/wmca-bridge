//! Bridge HTTP smoke test — starts the bridge binary and checks:
//!   * /healthz is public and returns "ok"
//!   * /v1/status without token returns 401
//!   * /v1/status with wrong token returns 401
//!   * /v1/status with correct token returns 200 + expected JSON shape
//!   * POST /v1/tr/{bad_code} with correct token returns 400 (validation)
//!
//! Does NOT test against real NH — that requires live creds and a real
//! cert, and we don't want accidental live-account connects from CI.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn find_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    let port = l.local_addr().unwrap().port();
    drop(l);
    port
}

fn bridge_binary_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_wmca-bridge"))
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

const AUTH: &str = "testtoken-0123456789-abcdef";

async fn spawn_bridge() -> (ChildGuard, String, reqwest::Client) {
    let port = find_free_port();
    let bind = format!("127.0.0.1:{port}");

    let child = Command::new(bridge_binary_path())
        .env("BRIDGE_BIND_ADDR", &bind)
        .env("BRIDGE_AUTH_TOKEN", AUTH)
        .env("NH_OPENAPI_ID", "testid")
        .env("NH_OPENAPI_PW", "testpw")
        .env("NH_CERT_PW", "testcert")
        .env("NH_ACCOUNT_PW", "0000")
        .env("RUST_LOG", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bridge");
    let guard = ChildGuard(child);

    // Wait for /healthz.
    let client = reqwest::Client::new();
    let url = format!("http://{bind}/healthz");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() >= deadline {
            panic!("bridge did not start listening within 10s");
        }
        match client.get(&url).send().await {
            Ok(r) if r.status().is_success() => break,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }

    (guard, bind, client)
}

#[tokio::test]
async fn healthz_is_public_and_ok() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client.get(format!("http://{bind}/healthz")).send().await.unwrap();
    assert!(r.status().is_success());
    assert_eq!(r.text().await.unwrap().trim(), "ok");
}

#[tokio::test]
async fn status_requires_auth() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client.get(format!("http://{bind}/v1/status")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
}

#[tokio::test]
async fn status_rejects_wrong_token() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client
        .get(format!("http://{bind}/v1/status"))
        .header("Authorization", "Bearer not-the-right-token")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
}

#[tokio::test]
async fn status_accepts_correct_token() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client
        .get(format!("http://{bind}/v1/status"))
        .header("Authorization", format!("Bearer {AUTH}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let j: serde_json::Value = r.json().await.unwrap();
    assert_eq!(j["dll_loaded"], true);
    assert_eq!(j["is_connected"], false);
    assert!(j["window_handle"].as_str().unwrap().starts_with("0x"));
}

#[tokio::test]
async fn tr_rejects_overlong_tr_code() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client
        .post(format!("http://{bind}/v1/tr/toolongTRcode"))
        .header("Authorization", format!("Bearer {AUTH}"))
        .json(&serde_json::json!({ "account_index": 1, "input_b64": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
}

#[tokio::test]
async fn sign_rejects_negative_account_index() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client
        .post(format!("http://{bind}/v1/sign/account-pwd"))
        .header("Authorization", format!("Bearer {AUTH}"))
        .json(&serde_json::json!({ "account_index": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
}

#[tokio::test]
async fn subscribe_validates_bc_code_length() {
    let (_g, bind, client) = spawn_bridge().await;
    let r = client
        .post(format!("http://{bind}/v1/subscribe/toolong"))
        .header("Authorization", format!("Bearer {AUTH}"))
        .json(&serde_json::json!({ "inputs": ["005930"], "code_len": 6 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
}
