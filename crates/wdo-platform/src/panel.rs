//! Group panel windows on the desktop.
//!
//! Each group is two layered child windows of `Progman` (24H2+ desktop host):
//! * **body**: z-ordered directly *below* `SHELLDLL_DefView`, so the real icons draw on top of it and
//!   clicks fall through to Explorer's list view (native icon behaviour);
//! * **title**: z-ordered *above* DefView so it receives the mouse (HTCAPTION → native drag).
//!
//! Content is drawn with Direct2D into DirectComposition swap chains (see [`crate::render`]).
//! Panel windows never touch application state from their window procedure; they post
//! [`WM_APP_TITLE_MOVED`] / [`WM_APP_TITLE_DROPPED`] to the main window instead.

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MapWindowPoints, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, GetWindowRect, HTCAPTION,
    HWND_TOP, LWA_ALPHA, MA_NOACTIVATE, PostMessageW, RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, WINDOWPOS, WM_APP, WM_EXITSIZEMOVE,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_VISIBLE,
};
use windows_core::{PCWSTR, w};

use wdo_core::Rect;

use crate::host::DesktopWindows;
use std::rc::Rc;

use crate::render::{CompositionSurface, GraphicsDevice, Rgba};

/// Posted to the main window while a title strip moves. `wParam` = title HWND.
pub const WM_APP_TITLE_MOVED: u32 = WM_APP + 1;
/// Posted to the main window when a title-strip drag ends. `wParam` = title HWND.
pub const WM_APP_TITLE_DROPPED: u32 = WM_APP + 2;

const ROLE_TITLE: isize = 1;
const ROLE_BODY: isize = 2;
const CLASS: PCWSTR = w!("WDO.GroupPanel");

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Register the window that receives panel notifications.
pub fn set_main_window(hwnd: HWND) {
    MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
}

fn post_main(msg: u32, hwnd: HWND) {
    let main = MAIN_HWND.load(Ordering::SeqCst);
    if main != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(main as *mut _)), msg, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    }
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let role = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    match msg {
        WM_NCHITTEST if role == ROLE_TITLE => return LRESULT(HTCAPTION as isize),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGED if role == ROLE_TITLE => {
            // SAFETY: lParam of WM_WINDOWPOSCHANGED points at a WINDOWPOS.
            let wp_ = unsafe { &*(lp.0 as *const WINDOWPOS) };
            if wp_.flags.0 & SWP_NOMOVE.0 == 0 {
                post_main(WM_APP_TITLE_MOVED, hwnd);
            }
        }
        WM_EXITSIZEMOVE if role == ROLE_TITLE => post_main(WM_APP_TITLE_DROPPED, hwnd),
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn register() -> crate::Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(panel_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc); // 0 if already registered — fine
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PanelStyle {
    pub fill: Rgba,
    pub title_fill: Rgba,
    pub title: String,
    pub body_text: Option<String>,
    pub radius: f32,
    pub title_height: i32,
}

pub struct Panel {
    pub title: HWND,
    pub body: HWND,
    progman: HWND,
    size: (i32, i32),
    _body_surface: CompositionSurface,
    _title_surface: CompositionSurface,
}

fn create_child(progman: HWND, role: isize, x: i32, y: i32, w: i32, h: i32) -> crate::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE,
            CLASS,
            if role == ROLE_TITLE { w!("WDO group title") } else { w!("WDO group body") },
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            x,
            y,
            w,
            h,
            Some(progman),
            None,
            Some(hinst.into()),
            None,
        )?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, role);
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        Ok(hwnd)
    }
}

impl Panel {
    /// Create a panel at `rect` (virtual-screen px). `rect` includes the title strip.
    pub fn create(
        dev: &Rc<GraphicsDevice>,
        host: &DesktopWindows,
        rect: Rect,
        style: &PanelStyle,
    ) -> crate::Result<Panel> {
        register()?;
        let mut tl = POINT { x: rect.x, y: rect.y };
        unsafe {
            let _ = ScreenToClient(host.progman, &mut tl);
        }
        let th = style.title_height.min(rect.h);
        let body = create_child(host.progman, ROLE_BODY, tl.x, tl.y, rect.w, rect.h)?;
        let title = create_child(host.progman, ROLE_TITLE, tl.x, tl.y, rect.w, th)?;
        unsafe {
            SetWindowPos(body, Some(host.defview), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
            SetWindowPos(title, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
        }
        let body_surface = CompositionSurface::new(dev, body, rect.w as u32, rect.h as u32)?;
        body_surface.draw_body(style.fill, style.radius, style.body_text.as_deref())?;
        let title_surface = CompositionSurface::new(dev, title, rect.w as u32, th as u32)?;
        title_surface.draw_title(style.title_fill, &style.title, style.radius)?;
        Ok(Panel {
            title,
            body,
            progman: host.progman,
            size: (rect.w, rect.h),
            _body_surface: body_surface,
            _title_surface: title_surface,
        })
    }

    /// Current panel rectangle (virtual-screen px), derived from the title strip position.
    pub fn rect(&self) -> Rect {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.title, &mut r);
        }
        Rect::new(r.left, r.top, self.size.0, self.size.1)
    }

    /// Move the body under the (dragged) title strip.
    pub fn follow_title(&self) {
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.title, &mut r);
            let mut pts = [POINT { x: r.left, y: r.top }];
            MapWindowPoints(None, Some(self.progman), &mut pts);
            let _ = SetWindowPos(self.body, None, pts[0].x, pts[0].y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.title);
            let _ = DestroyWindow(self.body);
        }
    }
}
