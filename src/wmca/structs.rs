//! Rust mirrors of WMCA's C structs.
//!
//! Layout fidelity matters: every struct here must match the byte layout the
//! DLL writes to memory. All fields are `u8` or `[u8; N]` (ANSI/cp949 bytes)
//! plus a couple of pointer/int fields. Alignment-1 layout means `#[repr(C)]`
//! (no padding) is equivalent to `#[repr(C, packed)]` — we use plain `repr(C)`
//! and verify sizes at compile time with `static_assert_size!`.
//!
//! Source: `WmcaIntf.h` in the SDK's VC++ samples (LOGIN/MSG/OUTDATA)
//! and `trio_ord.h` (TR-specific; TR structs live in separate modules later).

use std::ffi::c_char;

// ---------- Helper: compile-time size assertions ----------

macro_rules! static_assert_size {
    ($t:ty, $n:expr) => {
        const _: [(); $n] = [(); std::mem::size_of::<$t>()];
    };
}

// ---------- ACCOUNTINFO (256 bytes, one per account returned at login) ----------

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AccountInfoRaw {
    pub sz_account_no:   [u8; 11],   // 계좌번호
    pub sz_account_name: [u8; 40],   // 계좌명
    pub act_pdt_cd:      [u8; 3],    // 상품코드 (01 = 종합, 42/45 = 해외, etc.)
    pub amn_tab_cd:      [u8; 4],    // 관리부점코드
    pub expr_date:       [u8; 8],    // 약정만료일
    pub granted:         u8,         // 'G' = 일괄주문 수혜
    pub filler:          [u8; 189],
}
static_assert_size!(AccountInfoRaw, 256);

// ---------- LOGININFO (255784 bytes — 14+15+8+3+999*256) ----------

#[repr(C)]
pub struct LoginInfo {
    pub sz_date:          [u8; 14],  // 접속시각 YYYYMMDDHHMMSS
    pub sz_server_name:   [u8; 15],  // 접속서버
    pub sz_user_id:       [u8; 8],   // 사용자ID
    pub sz_account_count: [u8; 3],   // 계좌수 (space-padded decimal)
    pub account_list:     [AccountInfoRaw; 999],
}
static_assert_size!(LoginInfo, 14 + 15 + 8 + 3 + 999 * 256);

/// CA_CONNECTED lParam points at this struct.
#[repr(C)]
pub struct LoginBlock {
    pub tr_index:      i32,
    pub p_login_info:  *mut LoginInfo,
}

// ---------- OUTDATABLOCK / RECEIVED / MSGHEADER ----------

/// CA_RECEIVEDATA / CA_RECEIVEMESSAGE / CA_RECEIVESISE lParam points here.
#[repr(C)]
pub struct OutDataBlock {
    pub tr_index: i32,
    pub p_data:   *mut Received,
}

#[repr(C)]
pub struct Received {
    pub sz_block_name: *const c_char,
    pub sz_data:       *const c_char,
    pub n_len:         i32,
}

/// Fixed header at the start of every CA_RECEIVEMESSAGE payload.
/// 5 + 80 = 85 bytes. `msg_cd == "00000"` means success; anything else is an
/// internal NH code (per FAQ.doc, don't hardcode branches on specific codes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct MsgHeader {
    pub msg_cd:   [u8; 5],
    pub user_msg: [u8; 80],
}
static_assert_size!(MsgHeader, 85);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_info_size() {
        assert_eq!(std::mem::size_of::<AccountInfoRaw>(), 256);
    }

    #[test]
    fn login_info_size() {
        // Matches Python probe's ctypes.sizeof(LOGININFO) = 255784.
        assert_eq!(std::mem::size_of::<LoginInfo>(), 255_784);
    }

    #[test]
    fn msg_header_size() {
        assert_eq!(std::mem::size_of::<MsgHeader>(), 85);
    }

    #[test]
    fn login_block_32bit_size() {
        // int (4) + pointer (4 on 32-bit, 8 on 64-bit). Test must pass on both
        // so we can run unit tests under x64 `cargo test` but ship 32-bit.
        let sz = std::mem::size_of::<LoginBlock>();
        assert!(sz == 8 || sz == 16, "unexpected LoginBlock size: {sz}");
    }
}
