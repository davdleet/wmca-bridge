//! HTTP / WebSocket surface.

mod auth;
mod connect;
mod disconnect;
mod events_ws;
mod healthz;
mod sign;
mod status;
mod subscribe;
mod tr;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{middleware, Router};
use tokio::sync::{broadcast, mpsc};
use tracing::info;

use crate::config::NhCredentials;
use crate::wmca::{Command, Event};

pub struct AppState {
    pub cmd_tx: mpsc::Sender<Command>,
    pub event_tx: broadcast::Sender<Event>,
    pub creds: NhCredentials,
    pub auth_token: String,
    pub config_media_type: u8,
    pub config_user_type: u8,
}

pub async fn serve<F>(
    bind_addr: SocketAddr,
    state: Arc<AppState>,
    shutdown: F,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    // /healthz is public (for uptime probes); everything else requires Bearer auth.
    let public = Router::new().merge(healthz::router());
    let private = Router::new()
        .merge(status::router())
        .merge(connect::router())
        .merge(disconnect::router())
        .merge(tr::router())
        .merge(subscribe::router())
        .merge(sign::router())
        .merge(events_ws::router())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_bearer,
        ));

    let app = public.merge(private).with_state(state);

    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    info!(%bind_addr, "http listening");
    axum::serve(listener, app).with_graceful_shutdown(shutdown).await?;
    Ok(())
}
