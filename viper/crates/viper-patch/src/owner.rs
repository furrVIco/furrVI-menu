//! The window that VIper's dialogs (file picker, messages, the update prompt) belong to: the
//! launcher's progress window when there is one, otherwise the console window, if any.

use std::sync::atomic::{AtomicIsize, Ordering};

static OWNER: AtomicIsize = AtomicIsize::new(0);

/// Makes `hwnd` (0 for none) the owner of VIper's dialogs from now on.
pub fn set(hwnd: isize) {
    OWNER.store(hwnd, Ordering::Relaxed);
}

/// The owner window for a dialog, as a raw `HWND` (null when there is none).
pub fn hwnd() -> *mut core::ffi::c_void {
    let h = OWNER.load(Ordering::Relaxed);
    if h != 0 {
        return h as *mut core::ffi::c_void;
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetConsoleWindow() -> *mut core::ffi::c_void;
        }
        // SAFETY: a plain query.
        unsafe { GetConsoleWindow() }
    }
    #[cfg(not(windows))]
    core::ptr::null_mut()
}
