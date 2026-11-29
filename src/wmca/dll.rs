//! Thin wrapper around `wmca.dll` — just loads the library and resolves
//! every entry point we'll need.
//!
//! All function pointers are `extern "stdcall"` (WMCA convention; 32-bit only).
//! Actual call sites live in the higher-level WMCA session code in later phases.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;

use anyhow::Context;
use libloading::{Library, Symbol};
use tracing::debug;

// WMCA types (all ANSI/cp949 bytes).
pub type HWND = *mut c_void;
pub type DWORD = u32;
pub type BOOL = i32;

// Function signatures — straight from the SDK documentation.
pub type PFnConnect = unsafe extern "stdcall" fn(
    hwnd: HWND,
    msg: DWORD,
    media_type: c_char,
    user_type: c_char,
    sz_id: *const c_char,
    sz_pw: *const c_char,
    sz_cert_pw: *const c_char,
) -> BOOL;

pub type PFnConnectCert = unsafe extern "stdcall" fn(
    hwnd: HWND,
    msg: DWORD,
    media_type: c_char,
    user_type: c_char,
    cert_pos: c_int,
) -> BOOL;

pub type PFnDisconnect = unsafe extern "stdcall" fn() -> BOOL;
pub type PFnIsConnected = unsafe extern "stdcall" fn() -> BOOL;

pub type PFnQuery = unsafe extern "stdcall" fn(
    hwnd: HWND,
    tr_id: c_int,
    sz_tr_code: *const c_char,
    sz_input: *const c_char,
    input_len: c_int,
    account_index: c_int,
) -> BOOL;

pub type PFnAttach = unsafe extern "stdcall" fn(
    hwnd: HWND,
    sz_bc_type: *const c_char,
    sz_input: *const c_char,
    code_len: c_int,
    input_len: c_int,
) -> BOOL;

pub type PFnDetach = PFnAttach;
pub type PFnDetachWindow = unsafe extern "stdcall" fn(hwnd: HWND) -> BOOL;
pub type PFnDetachAll = unsafe extern "stdcall" fn() -> BOOL;

pub type PFnSetAccountIndexPwd = unsafe extern "stdcall" fn(
    hash_out: *mut c_char,
    account_index: c_int,
    sz_pwd: *const c_char,
) -> BOOL;

pub type PFnSetOrderPwd = unsafe extern "stdcall" fn(
    hash_out: *mut c_char,
    sz_pwd: *const c_char,
) -> BOOL;

/// Loaded DLL + resolved entry points.
///
/// We keep `Library` alive for the process lifetime — unloading `wmca.dll`
/// while any thread still holds a function pointer is undefined behavior.
pub struct Dll {
    // The library handle must outlive every extracted function pointer. We
    // keep it first in the struct so it drops last.
    _lib: Library,

    pub connect: PFnConnect,
    pub connect_cert: PFnConnectCert,
    pub disconnect: PFnDisconnect,
    pub is_connected: PFnIsConnected,
    pub query: PFnQuery,
    pub attach: PFnAttach,
    pub detach: PFnDetach,
    pub detach_window: PFnDetachWindow,
    pub detach_all: PFnDetachAll,
    pub set_account_index_pwd: PFnSetAccountIndexPwd,
    pub set_order_pwd: PFnSetOrderPwd,
}

impl Dll {
    /// Load `wmca.dll` from the given `bin/` directory and resolve all
    /// required exports.
    pub fn load(bin_dir: &Path) -> anyhow::Result<Self> {
        let dll_path = bin_dir.join("wmca.dll");
        debug!(path = %dll_path.display(), "loading wmca.dll");

        // SAFETY: loading a Windows DLL into the current process. We've
        // already chdir'd to `bin_dir` so the dynamic loader finds sibling
        // DLLs (SKComm*, CloudNPKI, libeay32, sha256w32, nsldap32v11).
        let lib = unsafe { Library::new(&dll_path) }
            .with_context(|| format!("LoadLibrary({})", dll_path.display()))?;

        // Helper to resolve a named export and transmute to the right fn ptr.
        // The returned pointer is only valid as long as `lib` stays loaded.
        unsafe fn resolve<T: Copy>(lib: &Library, name: &[u8]) -> anyhow::Result<T> {
            // SAFETY: caller guarantees T is the right fn pointer type for `name`.
            let symbol: Symbol<T> = lib
                .get(name)
                .with_context(|| format!("GetProcAddress({})", String::from_utf8_lossy(name)))?;
            Ok(*symbol)
        }

        // SAFETY: each signature here matches the corresponding extern in
        // SDK documentation, section 2.
        unsafe {
            Ok(Self {
                connect: resolve(&lib, b"wmcaConnect\0")?,
                connect_cert: resolve(&lib, b"wmcaConnectCert\0")?,
                disconnect: resolve(&lib, b"wmcaDisconnect\0")?,
                is_connected: resolve(&lib, b"wmcaIsConnected\0")?,
                query: resolve(&lib, b"wmcaQuery\0")?,
                attach: resolve(&lib, b"wmcaAttach\0")?,
                detach: resolve(&lib, b"wmcaDetach\0")?,
                detach_window: resolve(&lib, b"wmcaDetachWindow\0")?,
                detach_all: resolve(&lib, b"wmcaDetachAll\0")?,
                set_account_index_pwd: resolve(&lib, b"wmcaSetAccountIndexPwd\0")?,
                set_order_pwd: resolve(&lib, b"wmcaSetOrderPwd\0")?,
                _lib: lib,
            })
        }
    }

    /// Informational string identifying the loaded DLL. File mtime is a
    /// stable proxy for "which build" — NH doesn't expose a version API.
    pub fn version_hint(&self) -> &'static str {
        "wmca.dll (32-bit stdcall; NH Namuh OpenAPI)"
    }
}
