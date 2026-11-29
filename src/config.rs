//! Bridge configuration — loaded from `.env` (dev) or env vars (VPS).
//!
//! **Secrets:** NH credentials are loaded here at startup because the bridge
//! is the only component that needs them — the strategy triggers `/v1/connect`
//! with no body and the bridge uses its pre-loaded creds. On Vultr we'll
//! replace `.env` with a DPAPI-encrypted blob in a follow-up.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;

/// Non-secret runtime config.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub wmca_bin_dir: PathBuf,
    pub auth_token: String,
    /// Defaults: Namuh → 'T' / 'W'.
    pub media_type: u8,
    pub user_type: u8,
}

/// NH credentials — kept OUT of `Config` so it's easy to reason about lifetime.
/// Loaded alongside the config but consumed by the connect command.
#[derive(Debug, Clone)]
pub struct NhCredentials {
    pub id: String,
    pub pw: String,
    pub cert_pw: String,
    /// 계좌비밀번호 — the 4-digit trading-account PIN. Required for any TR that
    /// reads/writes an account (balance, order, fill history). Hashed via
    /// `wmcaSetAccountIndexPwd` at call time; never sent in plaintext over HTTP.
    pub account_pw: String,
}

impl Config {
    pub fn load() -> anyhow::Result<(Self, NhCredentials)> {
        // Load .env from the repo root. Silent if absent.
        let _ = dotenvy::from_path(repo_root().join(".env"));

        let bind_addr: SocketAddr = std::env::var("BRIDGE_BIND_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:7801".into())
            .parse()
            .context("BRIDGE_BIND_ADDR must be host:port")?;

        let wmca_bin_dir = std::env::var("WMCA_BIN_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root().join("bin"));
        if !wmca_bin_dir.join("wmca.dll").is_file() {
            anyhow::bail!(
                "wmca.dll not found at {}. Set WMCA_BIN_DIR, or copy the Open API bin folder to ./bin.",
                wmca_bin_dir.display()
            );
        }

        let auth_token = std::env::var("BRIDGE_AUTH_TOKEN").context(
            "BRIDGE_AUTH_TOKEN must be set (>=16 chars). Generate with `openssl rand -hex 32`.",
        )?;
        if auth_token.len() < 16 {
            anyhow::bail!("BRIDGE_AUTH_TOKEN is too short (need >= 16 chars)");
        }

        let media_type = single_byte_char("BRIDGE_MEDIA_TYPE", b'T')?;
        let user_type = single_byte_char("BRIDGE_USER_TYPE", b'W')?;

        let creds = NhCredentials {
            id: required_env("NH_OPENAPI_ID")?,
            pw: required_env("NH_OPENAPI_PW")?,
            cert_pw: required_env("NH_CERT_PW")?,
            account_pw: required_env("NH_ACCOUNT_PW")?,
        };

        Ok((
            Self { bind_addr, wmca_bin_dir, auth_token, media_type, user_type },
            creds,
        ))
    }
}

fn required_env(name: &str) -> anyhow::Result<String> {
    std::env::var(name).with_context(|| format!("{name} must be set in .env or environment"))
}

fn single_byte_char(var: &str, default: u8) -> anyhow::Result<u8> {
    match std::env::var(var) {
        Ok(s) => {
            let bytes = s.as_bytes();
            if bytes.len() != 1 {
                anyhow::bail!("{var} must be exactly one ASCII byte, got {s:?}");
            }
            Ok(bytes[0])
        }
        Err(_) => Ok(default),
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
