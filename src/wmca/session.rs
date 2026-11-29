//! Session state owned by the WMCA thread.
//!
//! Everything in this module runs on the WMCA thread. `wnd_proc` is called
//! by Win32 dispatch on the same thread that owns the window; our command
//! handlers (like `do_connect`) also run there and interleave message pumps.
//!
//! State is held in `thread_local!`s because:
//!   (a) the WMCA thread is the only thread that ever touches it, and
//!   (b) `wnd_proc` cannot receive a user pointer via a WinDLL-posted message
//!       (we don't control `PostMessage` from inside wmca.dll), so a plain
//!       thread-local is the clean way to share state between wnd_proc and
//!       the command handlers.
//!
//! `wnd_proc` decodes each `CA_*` event into a typed `Event`, and does two
//! things with it:
//!   1. Pushes onto `PENDING_EVENTS` (a synchronous queue for the command
//!      handler currently pumping messages to observe).
//!   2. Broadcasts on `EVENT_BROADCAST` (the async `tokio::broadcast::Sender`
//!      that WS subscribers and other async consumers receive from).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{c_char, CStr};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;
use tracing::{debug, trace, warn};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW;

use crate::wmca::dll::Dll;
use crate::wmca::events::{
    cp949_field, parse_padded_int, AccountSummary, Event, SessionInfo, CA_CONNECTED,
    CA_DISCONNECTED, CA_RECEIVECOMPLETE, CA_RECEIVEDATA, CA_RECEIVEERROR, CA_RECEIVEMESSAGE,
    CA_RECEIVESISE, CA_SOCKETERROR, CA_WMCAEVENT,
};
use crate::wmca::structs::{LoginBlock, MsgHeader, OutDataBlock};
use crate::wmca::window::HiddenWindow;

// ---------- Thread-local state ----------

thread_local! {
    static PENDING_EVENTS: RefCell<VecDeque<Event>> = RefCell::new(VecDeque::new());
    static EVENT_BROADCAST: RefCell<Option<broadcast::Sender<Event>>> = const { RefCell::new(None) };
}

/// Called once during WMCA-thread startup. Stores the broadcast sender so
/// `wnd_proc` can forward decoded events without an extra channel.
pub fn install_event_broadcaster(sender: broadcast::Sender<Event>) {
    EVENT_BROADCAST.with(|cell| {
        *cell.borrow_mut() = Some(sender);
    });
}

/// Drain any events that `wnd_proc` has enqueued.
/// Called by command handlers between message pumps.
pub fn drain_pending_events() -> Vec<Event> {
    PENDING_EVENTS.with(|cell| {
        let mut q = cell.borrow_mut();
        q.drain(..).collect()
    })
}

fn push_event(event: Event) {
    // 1. Local queue for the currently-running command handler.
    PENDING_EVENTS.with(|cell| cell.borrow_mut().push_back(event.clone()));

    // 2. Broadcast for async subscribers. `send` returns Err if there are zero
    // receivers — that's fine, nobody's listening. We ignore the error.
    EVENT_BROADCAST.with(|cell| {
        if let Some(sender) = cell.borrow().as_ref() {
            let _ = sender.send(event);
        }
    });
}

// ---------- Window proc (runs on WMCA thread) ----------

pub unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == CA_WMCAEVENT {
        // wparam = CA_* event code; lparam = pointer to payload struct
        let event_code = wparam as u32;
        let event = unsafe { decode_ca_event(event_code, lparam) };
        if let Some(ev) = event {
            trace!(?ev, "decoded CA event");
            push_event(ev);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// SAFETY: `lparam` points at a WMCA payload whose type is determined by
/// `event_code` per NH SDK.doc. Caller must guarantee this invariant.
unsafe fn decode_ca_event(event_code: u32, lparam: LPARAM) -> Option<Event> {
    match event_code {
        CA_CONNECTED => unsafe { decode_connected(lparam).map(|session| Event::CaConnected { session }) },
        CA_DISCONNECTED => Some(Event::CaDisconnected),
        CA_SOCKETERROR => Some(Event::CaSocketError { code: lparam as i32 }),
        CA_RECEIVEDATA => unsafe { decode_receive_data(lparam) },
        CA_RECEIVESISE => unsafe { decode_receive_sise(lparam) },
        CA_RECEIVEMESSAGE => unsafe { decode_receive_message(lparam) },
        CA_RECEIVECOMPLETE => unsafe { decode_receive_complete(lparam) },
        CA_RECEIVEERROR => unsafe { decode_receive_error(lparam) },
        other => {
            warn!(code = format!("0x{other:x}"), "unknown CA event");
            None
        }
    }
}

unsafe fn decode_connected(lparam: LPARAM) -> Option<SessionInfo> {
    if lparam == 0 {
        return None;
    }
    // SAFETY: CA_CONNECTED's lparam is a LOGINBLOCK*.
    let block = unsafe { &*(lparam as *const LoginBlock) };
    if block.p_login_info.is_null() {
        return None;
    }
    // We copy only the fields we care about; LOGININFO is 255 KB.
    // SAFETY: p_login_info was provided by the DLL and is valid for reads
    // of sizeof(LoginInfo) until we release control back to the DLL.
    let info = unsafe { &*block.p_login_info };
    let user_id     = cp949_field(&info.sz_user_id);
    let server_name = cp949_field(&info.sz_server_name);
    let login_time  = cp949_field(&info.sz_date);
    let count       = parse_padded_int(&info.sz_account_count).max(0).min(999) as usize;

    let mut accounts = Vec::with_capacity(count);
    for i in 0..count {
        let a = &info.account_list[i];
        let granted = a.granted == b'G';
        accounts.push(AccountSummary {
            index: (i + 1) as i32,
            account_no: cp949_field(&a.sz_account_no),
            account_name: cp949_field(&a.sz_account_name),
            product_code: cp949_field(&a.act_pdt_cd),
            granted,
        });
    }
    debug!(user_id, %server_name, login_time, acct_count = accounts.len(), "CA_CONNECTED parsed");
    Some(SessionInfo { user_id, server_name, login_time, accounts })
}

unsafe fn decode_receive_data(lparam: LPARAM) -> Option<Event> {
    unsafe { extract_received(lparam) }.map(|(tr_index, block_name, bytes)| Event::CaReceiveData {
        tr_index,
        block_name,
        bytes_b64: encode_b64(&bytes),
    })
}

unsafe fn decode_receive_sise(lparam: LPARAM) -> Option<Event> {
    unsafe { extract_received(lparam) }.map(|(_, block_name, bytes)| Event::CaReceiveSise {
        block_name,
        bytes_b64: encode_b64(&bytes),
    })
}

unsafe fn decode_receive_message(lparam: LPARAM) -> Option<Event> {
    // SAFETY: CA_RECEIVEMESSAGE lparam is OUTDATABLOCK*.
    let (tr_index, _block_name, bytes) = unsafe { extract_received(lparam) }?;
    // NH sends only the used portion of the MSGHEADER — not a padded 85-byte
    // buffer. The 5-byte msg_cd is always present; user_msg is the remaining
    // bytes and may be 0..80 long (never extends past MSGHEADER's 85).
    // Confirmed via the Python probes on 2026-04-18.
    if bytes.len() < 5 {
        warn!(len = bytes.len(), "CA_RECEIVEMESSAGE payload too short for msg_cd");
        return None;
    }
    let msg_cd = cp949_field(&bytes[..5]);
    let user_msg = if bytes.len() > 5 {
        cp949_field(&bytes[5..])
    } else {
        String::new()
    };
    Some(Event::CaReceiveMessage { tr_index, msg_cd, user_msg })
}

unsafe fn decode_receive_complete(lparam: LPARAM) -> Option<Event> {
    if lparam == 0 {
        return Some(Event::CaReceiveComplete { tr_index: 0 });
    }
    // SAFETY: lparam is OUTDATABLOCK*.
    let block = unsafe { &*(lparam as *const OutDataBlock) };
    Some(Event::CaReceiveComplete { tr_index: block.tr_index })
}

unsafe fn decode_receive_error(lparam: LPARAM) -> Option<Event> {
    let (tr_index, _block_name, bytes) = unsafe { extract_received(lparam) }?;
    let text = cp949_field(&bytes);
    Some(Event::CaReceiveError { tr_index, text })
}

/// Common decode for `CA_RECEIVEDATA/SISE/MESSAGE/ERROR`: copy `szData` bytes
/// and the block name out of the DLL-owned buffers before returning control.
///
/// Returns (tr_index, block_name, data_bytes).
unsafe fn extract_received(lparam: LPARAM) -> Option<(i32, String, Vec<u8>)> {
    if lparam == 0 {
        return None;
    }
    // SAFETY: caller guarantees lparam is OUTDATABLOCK*.
    let block = unsafe { &*(lparam as *const OutDataBlock) };
    if block.p_data.is_null() {
        return None;
    }
    // SAFETY: p_data points at a DLL-owned RECEIVED struct.
    let recv = unsafe { &*block.p_data };

    let block_name = if recv.sz_block_name.is_null() {
        String::new()
    } else {
        // SAFETY: NH always null-terminates block names (confirmed by probe).
        let cs = unsafe { CStr::from_ptr(recv.sz_block_name) };
        cp949_field(cs.to_bytes())
    };

    let n_len = recv.n_len.max(0) as usize;
    let bytes = if recv.sz_data.is_null() || n_len == 0 {
        Vec::new()
    } else {
        // SAFETY: we were told the buffer is n_len bytes; copy before returning.
        unsafe { std::slice::from_raw_parts(recv.sz_data as *const u8, n_len) }.to_vec()
    };

    Some((block.tr_index, block_name, bytes))
}

fn encode_b64(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(bytes)
}

// Silence "unused" warnings on the otherwise-unused c_char import; it's part
// of the unsafe block API even if we don't name it directly today.
const _: *const c_char = std::ptr::null();

// ---------- TR-index allocator ----------
//
// wmcaQuery takes a user-assigned nTRID; the DLL echoes it back as TrIndex
// on every response event. We need one per outstanding query to correlate
// responses. Since the WMCA thread processes one Command at a time (serialized
// by the mpsc receiver), a simple monotonic counter is race-free.

use std::sync::atomic::{AtomicI32, Ordering};
static NEXT_TR_INDEX: AtomicI32 = AtomicI32::new(1);

fn alloc_tr_index() -> i32 {
    // Wrap on overflow to stay positive (WMCA docs say 0..=4_294_967_296 but
    // we use i32 to match `int` on 32-bit Windows).
    loop {
        let v = NEXT_TR_INDEX.fetch_add(1, Ordering::Relaxed);
        if v > 0 {
            return v;
        }
        NEXT_TR_INDEX.store(1, Ordering::Relaxed);
    }
}

// ---------- Connect command handler ----------

pub struct ConnectArgs<'a> {
    pub media_type: u8,
    pub user_type: u8,
    pub id: &'a [u8],      // null-terminated cp949
    pub pw: &'a [u8],      // null-terminated cp949
    pub cert_pw: &'a [u8], // null-terminated cp949
    pub timeout: Duration,
}

#[derive(Debug)]
pub enum ConnectOutcome {
    Connected(SessionInfo),
    /// `wmcaConnect` returned FALSE immediately — invalid params or the DLL refused to try.
    CallRejected,
    /// Server accepted creds, then dropped us (cert mismatch, dual-session kick, etc.).
    /// The last informational `user_msg` is included when available.
    DisconnectedBeforeConnected { last_message: Option<String> },
    /// No terminal event within the timeout window.
    Timeout,
    /// Underlying socket/transport error.
    SocketError(i32),
}

/// Blocks the WMCA thread while calling `wmcaConnect` and pumping messages
/// until we observe a terminal event (CaConnected / CaDisconnected /
/// CaSocketError) or hit the timeout.
///
/// Must be called from the WMCA thread (the one that owns `window`).
pub fn do_connect(dll: &Dll, window: &HiddenWindow, args: ConnectArgs<'_>) -> ConnectOutcome {
    // Clear any stale events.
    let _ = drain_pending_events();

    // SAFETY: `wmcaConnect` requires null-terminated C strings for id/pw/cert_pw.
    // Caller (http handler) guarantees this via `ensure_null_terminated`.
    let rc = unsafe {
        (dll.connect)(
            window.hwnd() as _,
            CA_WMCAEVENT,
            args.media_type as i8,
            args.user_type as i8,
            args.id.as_ptr() as *const i8,
            args.pw.as_ptr() as *const i8,
            args.cert_pw.as_ptr() as *const i8,
        )
    };
    if rc == 0 {
        return ConnectOutcome::CallRejected;
    }

    let deadline = Instant::now() + args.timeout;
    let mut last_message: Option<String> = None;
    loop {
        window.pump_once();
        for ev in drain_pending_events() {
            match ev {
                Event::CaConnected { session } => return ConnectOutcome::Connected(session),
                Event::CaDisconnected => {
                    return ConnectOutcome::DisconnectedBeforeConnected { last_message };
                }
                Event::CaSocketError { code } => return ConnectOutcome::SocketError(code),
                Event::CaReceiveMessage { msg_cd, user_msg, .. } => {
                    last_message = Some(format!("[{msg_cd}] {user_msg}"));
                }
                _ => {} // ignore unrelated events during connect
            }
        }
        if Instant::now() >= deadline {
            return ConnectOutcome::Timeout;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------- Query (TR) command handler ----------

pub struct QueryArgs<'a> {
    pub tr_code: &'a [u8],   // null-terminated; first 5 bytes are the TR code
    pub input: &'a [u8],     // cp949 InBlock, exactly nInputLen bytes
    pub account_index: i32,  // 0 = no account required; 1+ = account list index
    pub timeout: Duration,
}

#[derive(Debug)]
pub enum QueryOutcome {
    Ok {
        tr_index: i32,
        blocks: Vec<(String, Vec<u8>)>,
        messages: Vec<(String, String)>,
    },
    /// `wmcaQuery` returned FALSE immediately.
    CallRejected,
    /// CA_RECEIVEERROR for our tr_index.
    ServerError { tr_index: i32, text: String },
    /// Session dropped mid-query.
    Disconnected,
    /// No terminal event (CaReceiveComplete / CaReceiveError) within timeout.
    Timeout,
}

pub fn do_query(dll: &Dll, window: &HiddenWindow, args: QueryArgs<'_>) -> QueryOutcome {
    let _ = drain_pending_events();
    let tr_index = alloc_tr_index();

    let rc = unsafe {
        (dll.query)(
            window.hwnd() as _,
            tr_index,
            args.tr_code.as_ptr() as *const i8,
            args.input.as_ptr() as *const i8,
            args.input.len() as i32,
            args.account_index,
        )
    };
    if rc == 0 {
        return QueryOutcome::CallRejected;
    }

    let deadline = Instant::now() + args.timeout;
    let mut blocks: Vec<(String, Vec<u8>)> = Vec::new();
    let mut messages: Vec<(String, String)> = Vec::new();

    loop {
        window.pump_once();
        for ev in drain_pending_events() {
            match ev {
                Event::CaReceiveData { tr_index: ti, block_name, bytes_b64 } if ti == tr_index => {
                    // The bytes_b64 was encoded for the broadcast consumers; decode back.
                    // This is wasteful (encode then decode) but keeps the Event type clean.
                    // Optimize later by separating wire-format from internal types.
                    match decode_b64(&bytes_b64) {
                        Ok(raw) => blocks.push((block_name, raw)),
                        Err(e) => warn!(?e, "CaReceiveData base64 decode failed"),
                    }
                }
                Event::CaReceiveMessage { tr_index: ti, msg_cd, user_msg } if ti == tr_index => {
                    messages.push((msg_cd, user_msg));
                }
                Event::CaReceiveComplete { tr_index: ti } if ti == tr_index => {
                    return QueryOutcome::Ok { tr_index, blocks, messages };
                }
                Event::CaReceiveError { tr_index: ti, text } if ti == tr_index => {
                    return QueryOutcome::ServerError { tr_index, text };
                }
                Event::CaDisconnected | Event::CaSocketError { .. } => {
                    return QueryOutcome::Disconnected;
                }
                _ => {} // other TR's events or unrelated notifications — ignore
            }
        }
        if Instant::now() >= deadline {
            return QueryOutcome::Timeout;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn decode_b64(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.decode(s)
}
