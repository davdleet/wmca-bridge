//! WMCA thread — owns the DLL and the Win32 message pump.
//!
//! Runs on a dedicated OS thread. NEVER call anything in this module from
//! async code directly; instead send a `Command` through the mpsc channel
//! and await the oneshot reply inside the command variant.

mod dll;
pub mod events;
pub mod session;
pub mod structs;
mod window;

use std::path::PathBuf;
use std::time::Duration;

pub use dll::Dll;
pub use events::{AccountSummary, Event, SessionInfo};

use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{error, info};

use crate::wmca::session::{do_connect, do_query, ConnectArgs, ConnectOutcome, QueryArgs, QueryOutcome};

/// A command sent from async-land to the WMCA thread.
#[derive(Debug)]
pub enum Command {
    /// Liveness + DLL-loaded probe.
    Ping {
        reply: oneshot::Sender<PingResult>,
    },
    /// `wmcaConnect` with ID + PW + cert-password. Unattended path.
    /// Credentials are moved so they're dropped once the command completes
    /// (and the DLL has already copied them internally by then).
    Connect {
        media_type: u8,
        user_type: u8,
        id: Vec<u8>,          // cp949, will be null-terminated by us
        pw: Vec<u8>,
        cert_pw: Vec<u8>,
        timeout: Duration,
        reply: oneshot::Sender<ConnectReply>,
    },
    /// Graceful `wmcaDisconnect`.
    Disconnect {
        reply: oneshot::Sender<()>,
    },
    /// `wmcaQuery` with a TR code + account index + cp949 input bytes.
    /// The bridge collects all CA_RECEIVEDATA chunks until CA_RECEIVECOMPLETE
    /// (success) or CA_RECEIVEERROR (failure) arrives with the matching TrIndex.
    Query {
        tr_code: [u8; 8], // null-terminated; TR codes are always <= 5 ASCII chars
        input: Vec<u8>,   // cp949 InBlock bytes, already in NH's wire format
        account_index: i32,
        timeout: Duration,
        reply: oneshot::Sender<QueryReply>,
    },
    /// `wmcaAttach` — register a real-time subscription. Data arrives as
    /// CaReceiveSise events on the broadcast channel; no inline response here.
    Attach {
        bc_type: [u8; 3], // 2-byte BC code + null
        input: Vec<u8>,   // concatenated input codes (e.g. "000660005930")
        code_len: i32,    // per-code length (e.g. 6 for stock codes)
        input_len: i32,   // total input byte length
        reply: oneshot::Sender<bool>,
    },
    /// `wmcaDetach` — unsubscribe. Same shape as Attach.
    Detach {
        bc_type: [u8; 3],
        input: Vec<u8>,
        code_len: i32,
        input_len: i32,
        reply: oneshot::Sender<bool>,
    },
    /// Ask the DLL to hash the already-stored `NH_ACCOUNT_PW` for a specific
    /// account index. Returns 44 bytes (cp949, the NH hash format) on success.
    HashAccountPwd {
        account_index: i32,
        /// plaintext password, hashed and zeroed by the command handler
        password: Vec<u8>,
        reply: oneshot::Sender<Option<[u8; 44]>>,
    },
    /// Shut the thread down.
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct PingResult {
    pub dll_loaded: bool,
    pub wmca_dll_version: Option<String>,
    pub window_handle: Option<usize>,
    pub is_connected: bool,
}

#[derive(Debug)]
pub enum ConnectReply {
    Ok(SessionInfo),
    CallRejected,
    ServerRejected { last_message: Option<String> },
    Timeout,
    SocketError(i32),
}

#[derive(Debug)]
pub enum QueryReply {
    /// Query completed. `blocks` is the ordered list of `(block_name, bytes)`
    /// that arrived via CA_RECEIVEDATA before CA_RECEIVECOMPLETE.
    Ok {
        tr_index: i32,
        blocks: Vec<(String, Vec<u8>)>,
        messages: Vec<(String, String)>, // (msg_cd, user_msg) — informational
    },
    /// wmcaQuery returned FALSE immediately (usually bad params).
    CallRejected,
    /// CA_RECEIVEERROR received.
    ServerError {
        tr_index: i32,
        text: String,
    },
    /// Session dropped while waiting for the response.
    Disconnected,
    /// No terminal event within the timeout window.
    Timeout,
}

pub fn run(
    wmca_bin_dir: PathBuf,
    mut cmd_rx: mpsc::Receiver<Command>,
    event_tx: broadcast::Sender<Event>,
) -> anyhow::Result<()> {
    info!(dir = %wmca_bin_dir.display(), "wmca thread starting");
    let _ = event_tx.send(Event::ThreadStarted);

    // NH's own sample requires the current dir to be the bin/ folder so the
    // loader finds sibling DLLs (CloudNPKI, SKComm*, libeay32, ...).
    std::env::set_current_dir(&wmca_bin_dir)
        .map_err(|e| anyhow::anyhow!("chdir to {}: {e}", wmca_bin_dir.display()))?;

    let dll = Dll::load(&wmca_bin_dir)?;
    info!("wmca.dll loaded; all required entry points resolved");

    // Wire the thread-local broadcaster BEFORE creating the window (otherwise
    // the first posted event after CreateWindow could race).
    session::install_event_broadcaster(event_tx.clone());

    let window = window::HiddenWindow::create()?;
    info!(hwnd = format!("0x{:x}", window.hwnd_usize()), "message-only window created");

    run_loop(&dll, &window, &mut cmd_rx, &event_tx);

    info!("wmca thread stopping");
    let _ = event_tx.send(Event::ThreadStopping);
    Ok(())
}

fn run_loop(
    dll: &Dll,
    window: &window::HiddenWindow,
    cmd_rx: &mut mpsc::Receiver<Command>,
    _event_tx: &broadcast::Sender<Event>,
) {
    loop {
        // 1. Process at most one command per tick to keep latency bounded.
        //    (Connect/Disconnect block for their duration — that's intended.)
        match cmd_rx.try_recv() {
            Ok(cmd) => {
                if handle_command(cmd, dll, window) == ControlFlow::Stop {
                    return;
                }
            }
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => {
                info!("command channel closed; exiting wmca thread");
                return;
            }
        }

        // 2. Pump Win32 messages (non-blocking). wnd_proc pushes events onto
        //    the thread-local queue and broadcasts them on event_tx.
        window.pump_once();

        // 3. Briefly sleep to avoid burning CPU on idle.
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(PartialEq, Eq)]
enum ControlFlow {
    Continue,
    Stop,
}

fn handle_command(cmd: Command, dll: &Dll, window: &window::HiddenWindow) -> ControlFlow {
    match cmd {
        Command::Ping { reply } => {
            let is_connected = unsafe { (dll.is_connected)() } != 0;
            let result = PingResult {
                dll_loaded: true,
                wmca_dll_version: Some(dll.version_hint().to_string()),
                window_handle: Some(window.hwnd_usize()),
                is_connected,
            };
            let _ = reply.send(result);
            ControlFlow::Continue
        }

        Command::Connect { media_type, user_type, id, pw, cert_pw, timeout, reply } => {
            let id_z = null_terminate(&id);
            let pw_z = null_terminate(&pw);
            let cp_z = null_terminate(&cert_pw);

            let outcome = do_connect(
                dll,
                window,
                ConnectArgs {
                    media_type,
                    user_type,
                    id: &id_z,
                    pw: &pw_z,
                    cert_pw: &cp_z,
                    timeout,
                },
            );

            let mapped = match outcome {
                ConnectOutcome::Connected(s) => ConnectReply::Ok(s),
                ConnectOutcome::CallRejected => ConnectReply::CallRejected,
                ConnectOutcome::DisconnectedBeforeConnected { last_message } => {
                    ConnectReply::ServerRejected { last_message }
                }
                ConnectOutcome::Timeout => ConnectReply::Timeout,
                ConnectOutcome::SocketError(code) => ConnectReply::SocketError(code),
            };

            if reply.send(mapped).is_err() {
                error!("connect reply channel dropped (client went away)");
            }

            // Best-effort: zero the credential buffers we owned.
            // (The DLL has already copied internally.)
            secure_clear(id_z);
            secure_clear(pw_z);
            secure_clear(cp_z);

            ControlFlow::Continue
        }

        Command::Disconnect { reply } => {
            unsafe { (dll.disconnect)() };
            // NH posts CA_DISCONNECTED back through the message pump; we
            // don't block waiting for it here — the broadcast stream carries it.
            let _ = reply.send(());
            ControlFlow::Continue
        }

        Command::Query { tr_code, input, account_index, timeout, reply } => {
            let outcome = do_query(
                dll,
                window,
                QueryArgs { tr_code: &tr_code, input: &input, account_index, timeout },
            );
            let mapped = match outcome {
                QueryOutcome::Ok { tr_index, blocks, messages } => {
                    QueryReply::Ok { tr_index, blocks, messages }
                }
                QueryOutcome::CallRejected => QueryReply::CallRejected,
                QueryOutcome::ServerError { tr_index, text } => {
                    QueryReply::ServerError { tr_index, text }
                }
                QueryOutcome::Disconnected => QueryReply::Disconnected,
                QueryOutcome::Timeout => QueryReply::Timeout,
            };
            if reply.send(mapped).is_err() {
                error!("query reply channel dropped");
            }
            ControlFlow::Continue
        }

        Command::Attach { bc_type, input, code_len, input_len, reply } => {
            // SAFETY: bc_type is null-terminated; input is plain bytes the DLL copies.
            let rc = unsafe {
                (dll.attach)(
                    window.hwnd() as _,
                    bc_type.as_ptr() as *const i8,
                    input.as_ptr() as *const i8,
                    code_len,
                    input_len,
                )
            };
            let _ = reply.send(rc != 0);
            ControlFlow::Continue
        }

        Command::Detach { bc_type, input, code_len, input_len, reply } => {
            let rc = unsafe {
                (dll.detach)(
                    window.hwnd() as _,
                    bc_type.as_ptr() as *const i8,
                    input.as_ptr() as *const i8,
                    code_len,
                    input_len,
                )
            };
            let _ = reply.send(rc != 0);
            ControlFlow::Continue
        }

        Command::HashAccountPwd { account_index, password, reply } => {
            let mut out = [0u8; 44];
            let pw_z = null_terminate(&password);
            // SAFETY: wmcaSetAccountIndexPwd writes exactly 44 bytes into the
            // hash-out buffer per SDK.doc. `pw_z` is null-terminated cp949.
            let rc = unsafe {
                (dll.set_account_index_pwd)(
                    out.as_mut_ptr() as *mut i8,
                    account_index,
                    pw_z.as_ptr() as *const i8,
                )
            };
            let result = if rc != 0 { Some(out) } else { None };
            let _ = reply.send(result);
            secure_clear(pw_z);
            ControlFlow::Continue
        }

        Command::Shutdown => ControlFlow::Stop,
    }
}

/// Copy `s` into a fresh Vec<u8> ending with `0u8`.
fn null_terminate(s: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s);
    v.push(0);
    v
}

/// Best-effort zeroization of a credential buffer. Not cryptographically strong —
/// the kernel may have paged out to disk already — but reduces memory exposure.
fn secure_clear(mut buf: Vec<u8>) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    drop(buf);
}
