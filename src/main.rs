//! WMCA bridge — 32-bit Windows service wrapping NH's `wmca.dll`.

use std::sync::Arc;

use anyhow::Context;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

mod config;
mod http;
mod wmca;

use wmca::{Command, Event};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let (cfg, creds) = config::Config::load().context("loading bridge config")?;
    info!(?cfg.bind_addr, dll = %cfg.wmca_bin_dir.display(), "wmca-bridge starting");

    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>(32);
    let (event_tx, _event_rx0) = broadcast::channel::<Event>(1024);

    let wmca_bin_dir = cfg.wmca_bin_dir.clone();
    let event_tx_thread = event_tx.clone();
    let wmca_thread_handle = std::thread::Builder::new()
        .name("wmca".into())
        .spawn(move || {
            if let Err(e) = wmca::run(wmca_bin_dir, cmd_rx, event_tx_thread) {
                tracing::error!(error = ?e, "wmca thread exited with error");
            }
        })
        .context("spawning wmca thread")?;

    let state = Arc::new(http::AppState {
        cmd_tx,
        event_tx,
        creds,
        auth_token: cfg.auth_token.clone(),
        config_media_type: cfg.media_type,
        config_user_type: cfg.user_type,
    });

    http::serve(cfg.bind_addr, state, shutdown()).await?;

    drop(wmca_thread_handle);
    info!("bridge stopped");
    Ok(())
}

fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,wmca_bridge=debug"));
    fmt().with_env_filter(filter).with_target(false).compact().init();
}

async fn shutdown() {
    match tokio::signal::ctrl_c().await {
        Ok(()) => info!("shutdown signal received"),
        Err(e) => warn!(error = ?e, "failed to install Ctrl+C handler"),
    }
}
