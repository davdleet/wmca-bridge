//! The hidden message-only window that receives WMCA events.
//!
//! The thread that creates the window also owns its message queue. WMCA's
//! `HWND_MESSAGE` parent keeps the window invisible and non-enumerable.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, PeekMessageW, RegisterClassW, TranslateMessage,
    HWND_MESSAGE, MSG, PM_REMOVE, WNDCLASSW,
};

use crate::wmca::session::wnd_proc;

const WNDCLASS_NAME: &str = "WmcaBridgeWindow";

pub struct HiddenWindow {
    hwnd: HWND,
}

impl HiddenWindow {
    /// Must be called on the thread that will pump this window's messages.
    pub fn create() -> anyhow::Result<Self> {
        // SAFETY: Win32 API sequence; all params validated per docs.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class_name = wide(WNDCLASS_NAME);

            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(wnd_proc);
            wc.hInstance = instance as _;
            wc.lpszClassName = class_name.as_ptr();

            // RegisterClassW returns 0 if the class already exists — that's
            // OK; we only fail if CreateWindowExW below also fails.
            let _atom = RegisterClassW(&wc);

            let window_name = wide("WmcaBridge");
            let hwnd: HWND = CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_name.as_ptr(),
                0,
                0, 0, 0, 0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance as _,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                anyhow::bail!("CreateWindowExW returned NULL");
            }
            Ok(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn hwnd_usize(&self) -> usize {
        self.hwnd as usize
    }

    /// Drain any pending messages in the thread's queue. Non-blocking.
    pub fn pump_once(&self) {
        // SAFETY: MSG is a POD; we zero-init it before PeekMessage populates it.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}
