//! Global low-level mouse hook on a dedicated thread.
//!
//! The hook callback only posts a message to the main window, so a busy main thread (COM calls
//! into Explorer) can never stall system-wide mouse input (Windows silently drops slow LL hooks).

use std::sync::RwLock;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, WM_RBUTTONDOWN, WM_RBUTTONUP, WindowFromPoint,
};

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

/// Empty space of an icon group: right-clicks there open the group menu instead of Explorer's
/// desktop menu. Screen coordinates `(left, top, right, bottom)`.
#[derive(Debug, Clone)]
pub struct Zone {
    /// Title HWND of the group (sent with `WM_APP_GROUP_MENU`).
    pub title: isize,
    pub body: (i32, i32, i32, i32),
    /// Icon cells inside the body (right-clicks on icons keep Explorer's menu).
    pub icons: Vec<(i32, i32, i32, i32)>,
}

static ZONES: RwLock<Vec<Zone>> = RwLock::new(Vec::new());
static PROGMAN: AtomicIsize = AtomicIsize::new(0);
/// Title HWND whose zone swallowed the last right-button press (0 = none).
static SWALLOWED: AtomicIsize = AtomicIsize::new(0);

/// Replace the right-click zones (call after panels/icons moved). `progman` = desktop host.
pub fn set_zones(progman: isize, zones: Vec<Zone>) {
    PROGMAN.store(progman, Ordering::SeqCst);
    if let Ok(mut z) = ZONES.write() {
        *z = zones;
    }
}

fn inside(r: &(i32, i32, i32, i32), x: i32, y: i32) -> bool {
    x >= r.0 && x < r.2 && y >= r.1 && y < r.3
}

/// Zone title for a right-click at (x, y), if the click lands on empty group space on the
/// desktop itself (not on an icon, not on a window covering the desktop). Hold Shift for
/// Explorer's normal desktop menu.
fn zone_at(x: i32, y: i32) -> Option<isize> {
    if unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0 {
        return None;
    }
    let title = {
        let zones = ZONES.try_read().ok()?;
        let z = zones.iter().find(|z| inside(&z.body, x, y))?;
        if z.icons.iter().any(|r| inside(r, x, y)) {
            return None;
        }
        z.title
    };
    // Only when the desktop is what's under the cursor (no other window covers the group).
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.is_invalid() {
            return None;
        }
        let root = GetAncestor(hit, GA_ROOT);
        if root.0 as isize != PROGMAN.load(Ordering::Relaxed) {
            return None;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hit, &mut buf) as usize;
        let cls = String::from_utf16_lossy(&buf[..n]);
        matches!(cls.as_str(), "SysListView32" | "SHELLDLL_DefView").then_some(title)
    }
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(wp.0 as u32, WM_RBUTTONDOWN | WM_RBUTTONUP) {
        // SAFETY: for WH_MOUSE_LL lParam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if wp.0 as u32 == WM_RBUTTONDOWN {
            if let Some(title) = zone_at(info.pt.x, info.pt.y) {
                SWALLOWED.store(title, Ordering::SeqCst);
                return LRESULT(1); // Explorer never sees the click
            }
        } else {
            let title = SWALLOWED.swap(0, Ordering::SeqCst);
            let target = TARGET.load(Ordering::Relaxed);
            if title != 0 {
                if target != 0 {
                    let packed = (info.pt.x as i16 as u16 as u32) | ((info.pt.y as i16 as u16 as u32) << 16);
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(target as *mut _)),
                            crate::panel::WM_APP_GROUP_MENU,
                            WPARAM(title as usize),
                            LPARAM(packed as isize),
                        );
                    }
                }
                return LRESULT(1);
            }
        }
    }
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
