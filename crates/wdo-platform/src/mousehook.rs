//! Global low-level mouse hook on a dedicated thread.
//!
//! The hook callback only posts a message to the main window, so a busy main thread (COM calls
//! into Explorer) can never stall system-wide mouse input (Windows silently drops slow LL hooks).

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, MSG, MSLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_APP, WM_LBUTTONUP, WM_MOUSEWHEEL,
};

/// Posted to the target window after a left-button release anywhere. wParam = x, lParam = y (screen px).
pub const WM_APP_MOUSE_UP: u32 = WM_APP + 20;
/// Posted for every mouse-wheel notch. wParam = delta (signed), lParam = x | y << 16 (signed 16-bit).
pub const WM_APP_MOUSE_WHEEL: u32 = WM_APP + 21;

static TARGET: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wp.0 as u32 == WM_MOUSEWHEEL {
        // SAFETY: for WH_MOUSE_LL lParam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let target = TARGET.load(Ordering::Relaxed);
        if target != 0 {
            let delta = (info.mouseData >> 16) as u16 as i16 as isize;
            let packed = (info.pt.x as i16 as u16 as u32) | ((info.pt.y as i16 as u16 as u32) << 16);
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_MOUSE_WHEEL,
                    WPARAM(delta as usize),
                    LPARAM(packed as isize),
                );
            }
        }
    }
    if code == HC_ACTION as i32 && wp.0 as u32 == WM_LBUTTONUP {
        // SAFETY: for WH_MOUSE_LL lParam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let target = TARGET.load(Ordering::Relaxed);
        if target != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_MOUSE_UP,
                    WPARAM(info.pt.x as isize as usize),
                    LPARAM(info.pt.y as isize),
                );
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Start the hook thread; notifications go to `target`. Lives until the process exits.
pub fn start(target: HWND) {
    TARGET.store(target.0 as isize, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("mouse-hook".into())
        .spawn(|| unsafe {
            let hinst = GetModuleHandleW(None).ok();
            let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), hinst.map(Into::into), 0) {
                Ok(h) => h,
                Err(e) => {
                    tracing::error!(error = %e, "installing mouse hook failed");
                    return;
                }
            };
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        })
        .expect("spawning mouse hook thread");
}

/// Stop delivering notifications (e.g. during shutdown).
pub fn stop() {
    TARGET.store(0, Ordering::SeqCst);
}
