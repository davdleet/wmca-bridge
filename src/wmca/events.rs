//! Typed WMCA events.
//!
//! Events are decoded from raw `CA_WMCAEVENT` Win32 messages in `session::wnd_proc`
//! and broadcast on the bridge-wide `tokio::broadcast` channel. A parallel
//! thread-local queue (see `session.rs`) lets the WMCA thread's synchronous
//! command handlers observe the same events inline.
//!
//! All string fields are decoded from cp949 (NH is ANSI MBCS on the wire).

use serde::Serialize;

// ---------- Windows message IDs ----------
// WMCA posts every event as `CA_WMCAEVENT` with wparam = one of these codes.

pub const WM_USER: u32 = 0x0400;
pub const CA_WMCAEVENT: u32 = WM_USER + 8400;

pub const CA_CONNECTED: u32 = WM_USER + 110;
pub const CA_DISCONNECTED: u32 = WM_USER + 120;
pub const CA_SOCKETERROR: u32 = WM_USER + 130;
pub const CA_RECEIVEDATA: u32 = WM_USER + 210;
pub const CA_RECEIVESISE: u32 = WM_USER + 220;
pub const CA_RECEIVEMESSAGE: u32 = WM_USER + 230;
pub const CA_RECEIVECOMPLETE: u32 = WM_USER + 240;
pub const CA_RECEIVEERROR: u32 = WM_USER + 250;

// ---------- Typed event enum ----------

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum Event {
    ThreadStarted,
    ThreadStopping,

    /// Login succeeded. Payload is the parsed LOGINBLOCK.
    CaConnected {
        session: SessionInfo,
    },

    /// Session ended (clean disconnect from either side).
    CaDisconnected,

    /// Network/transport error. `code` is a DLL-internal int.
    CaSocketError {
        code: i32,
    },

    /// TR query response chunk. There may be 0..N of these per query.
    CaReceiveData {
        tr_index: i32,
        block_name: String,
        bytes_b64: String,
    },

    /// Real-time subscription data (from `wmcaAttach`).
    CaReceiveSise {
        block_name: String,
        bytes_b64: String,
    },

    /// Progress / validation message. `msg_cd == "00000"` is success status;
    /// other codes are internal (per FAQ, don't branch on specific values).
    CaReceiveMessage {
        tr_index: i32,
        msg_cd: String,
        user_msg: String,
    },

    /// TR query finished successfully (paired with prior CaReceiveData chunks).
    CaReceiveComplete {
        tr_index: i32,
    },

    /// TR query failed.
    CaReceiveError {
        tr_index: i32,
        text: String,
    },
}

// ---------- Session / account info (parsed from LOGINBLOCK) ----------

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub user_id: String,
    pub server_name: String,
    /// Login time as received: `YYYYMMDDHHMMSS`.
    pub login_time: String,
    pub accounts: Vec<AccountSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountSummary {
    pub index: i32,           // 1-based, matches wmcaQuery's nAccountIndex
    pub account_no: String,   // 11 chars
    pub account_name: String, // 40 chars (usually the holder's name)
    pub product_code: String, // 3 chars — distinguishes 종합/해외/CMA/etc.
    pub granted: bool,        // true when 일괄주문 is enabled on this account
}

// ---------- cp949 decoding helpers ----------

/// Decode a fixed-width ANSI/cp949 field, stripping trailing nulls & spaces.
///
/// NH pads unused bytes with `0x20` (space) or `0x00` (null). We strip both
/// from the right. Empty result is returned as-is (empty String).
pub fn cp949_field(bytes: &[u8]) -> String {
    // Find last byte that isn't padding.
    let end = bytes
        .iter()
        .rposition(|&b| b != 0 && b != b' ')
        .map(|i| i + 1)
        .unwrap_or(0);
    let trimmed = &bytes[..end];
    if trimmed.is_empty() {
        return String::new();
    }
    let (cow, _enc, _had_errors) = encoding_rs::EUC_KR.decode(trimmed);
    cow.into_owned()
}

/// Parse a space-padded decimal field (e.g. `szAccountCount = "  3"` -> 3).
pub fn parse_padded_int(bytes: &[u8]) -> i32 {
    let s = cp949_field(bytes);
    s.trim().parse::<i32>().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp949_korean_name() {
        // 이성원 in EUC-KR/cp949 encoding
        let bytes = b"\xc0\xcc\xbc\xba\xbf\xf8                                       ";
        let decoded = cp949_field(bytes);
        assert_eq!(decoded, "이성원");
    }

    #[test]
    fn cp949_strips_trailing_space_and_null() {
        let bytes = b"005930 \0\0";
        assert_eq!(cp949_field(bytes), "005930");
    }

    #[test]
    fn cp949_all_padding_returns_empty() {
        let bytes = b"          ";
        assert_eq!(cp949_field(bytes), "");
    }

    #[test]
    fn cp949_ascii_passthrough() {
        let bytes = b"trader01";
        assert_eq!(cp949_field(bytes), "trader01");
    }

    #[test]
    fn padded_int_parses() {
        assert_eq!(parse_padded_int(b"  3"), 3);
        assert_eq!(parse_padded_int(b"999"), 999);
        assert_eq!(parse_padded_int(b"   "), 0);
    }

    #[test]
    fn cp949_variable_length_msg_not_truncated() {
        // Realistic CA_RECEIVEMESSAGE payload: just the used bytes, not padded to 85.
        // "처리중입니다" in cp949 = 12 bytes.
        let user_msg_bytes = b"\xc3\xb3\xb8\xae\xc1\xdf\xc0\xd4\xb4\xcf\xb4\xd9";
        let decoded = cp949_field(user_msg_bytes);
        assert_eq!(decoded, "처리중입니다");
    }

    #[test]
    fn event_serializes_with_type_tag() {
        let e = Event::CaConnected {
            session: SessionInfo {
                user_id: "x".into(),
                server_name: "s".into(),
                login_time: "20260418232144".into(),
                accounts: vec![],
            },
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"CaConnected\""));
    }
}
