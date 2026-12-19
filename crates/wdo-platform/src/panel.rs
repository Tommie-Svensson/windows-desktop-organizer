//! Group panel windows on the desktop.
//!
//! Each group is a set of layered child windows of `Progman` (24H2+ desktop host):
//! * **body**: z-ordered directly *below* `SHELLDLL_DefView`, so the real icons draw on top of it and
//!   clicks fall through to Explorer's list view (native icon behaviour);
//! * **title**: *above* DefView so it receives the mouse (HTCAPTION → native drag to move);
//! * **resize grips** (right edge, bottom edge, bottom-right corner): thin windows *above* DefView.
//!
//! Content is drawn with Direct2D into DirectComposition swap chains (see [`crate::render`]).
//! Panel windows never touch application state from their window procedure; they post
//! `WM_APP_*` messages with their HWND to the main window instead.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MapWindowPoints, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, GetWindowRect, HTCAPTION,
    HWND_TOP, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, PostMessageW,
    RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, WINDOWPOS, WM_APP, WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WM_SETCURSOR, WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_VISIBLE,
};
use windows_core::{PCWSTR, w};

use wdo_core::Rect;

use crate::host::DesktopWindows;
use crate::render::{CompositionSurface, GraphicsDevice, Rgba};

/// Posted to the main window while a title strip moves. `wParam` = title HWND.
pub const WM_APP_TITLE_MOVED: u32 = WM_APP + 1;
/// Posted to the main window when a title-strip drag ends. `wParam` = title HWND.
pub const WM_APP_TITLE_DROPPED: u32 = WM_APP + 2;
/// Resize grip pressed. `wParam` = grip HWND. The main window then tracks the cursor until the
/// mouse button is released.
pub const WM_APP_RESIZE_BEGIN: u32 = WM_APP + 3;

const ROLE_TITLE: isize = 1;
const ROLE_BODY: isize = 2;
const ROLE_GRIP_RIGHT: isize = 3;
const ROLE_GRIP_BOTTOM: isize = 4;
const ROLE_GRIP_CORNER: isize = 5;
const CLASS: PCWSTR = w!("WDO.GroupPanel");
/// Thickness of the invisible edge grips and size of the corner grip (px).
pub const EDGE: i32 = 7;
pub const CORNER: i32 = 18;

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// Which edges a resize grip moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GripKind {
    Right,
    Bottom,
    Corner,
}

impl GripKind {
    pub fn moves_right(self) -> bool {
        matches!(self, GripKind::Right | GripKind::Corner)
    }
    pub fn moves_bottom(self) -> bool {
        matches!(self, GripKind::Bottom | GripKind::Corner)
    }
}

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
    let is_grip = matches!(role, ROLE_GRIP_RIGHT | ROLE_GRIP_BOTTOM | ROLE_GRIP_CORNER);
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
        WM_SETCURSOR if is_grip => {
            let id = match role {
                ROLE_GRIP_RIGHT => IDC_SIZEWE,
                ROLE_GRIP_BOTTOM => IDC_SIZENS,
                _ => IDC_SIZENWSE,
            };
            unsafe {
                if let Ok(c) = LoadCursorW(None, id) {
                    SetCursor(Some(c));
                }
            }
            return LRESULT(1);
        }
        WM_LBUTTONDOWN if is_grip => {
            // Tracking happens on the main window (cursor polling): mouse capture is unreliable for
            // child windows of another process's window (Progman belongs to Explorer).
            post_main(WM_APP_RESIZE_BEGIN, hwnd);
            return LRESULT(0);
        }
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

struct Surfaces {
    body: CompositionSurface,
    title: CompositionSurface,
    right: CompositionSurface,
    bottom: CompositionSurface,
    corner: CompositionSurface,
}

pub struct Panel {
    pub title: HWND,
    pub body: HWND,
    grips: [HWND; 3],
    progman: HWND,
    size: Cell<(i32, i32)>,
    /// Last rectangle that was accepted/saved (used to revert invalid moves).
    committed: Cell<Rect>,
    style: PanelStyle,
    surfaces: RefCell<Surfaces>,
}

fn create_child(progman: HWND, role: isize, r: Rect) -> crate::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let name = match role {
            ROLE_TITLE => w!("WDO group title"),
            ROLE_BODY => w!("WDO group body"),
            _ => w!("WDO group resize"),
        };
        let hwnd = CreateWindowExW(
            // No GDI redirection surface: content comes only from DirectComposition. Otherwise
            // Windows re-allocates that surface (black) on every resize and it shows through.
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            name,
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            r.x,
            r.y,
            r.w.max(1),
            r.h.max(1),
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

/// Child rectangles (Progman-client coordinates) for a panel whose top-left is `tl`.
struct Layout {
    body: Rect,
    title: Rect,
    right: Rect,
    bottom: Rect,
    corner: Rect,
}

fn layout(tl: POINT, w: i32, h: i32, th: i32) -> Layout {
    let (x, y) = (tl.x, tl.y);
    Layout {
        body: Rect::new(x, y, w, h),
        title: Rect::new(x, y, w, th.min(h)),
        right: Rect::new(x + w - EDGE, y + th, EDGE, (h - th - CORNER).max(1)),
        bottom: Rect::new(x, y + h - EDGE, (w - CORNER).max(1), EDGE),
        corner: Rect::new(x + w - CORNER, y + h - CORNER, CORNER, CORNER),
    }
}

const INVISIBLE: Rgba = Rgba(1.0, 1.0, 1.0, 0.01);

fn draw_all(s: &Surfaces, style: &PanelStyle) -> crate::Result<()> {
    s.body.draw_body(style.fill, style.radius, style.body_text.as_deref())?;
    s.title.draw_title(style.title_fill, &style.title, style.radius)?;
    s.right.fill(INVISIBLE)?;
    s.bottom.fill(INVISIBLE)?;
    s.corner.draw_grip(Rgba(1.0, 1.0, 1.0, 0.75))?;
    Ok(())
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
        let l = layout(tl, rect.w, rect.h, style.title_height);
        let body = create_child(host.progman, ROLE_BODY, l.body)?;
        let title = create_child(host.progman, ROLE_TITLE, l.title)?;
        let right = create_child(host.progman, ROLE_GRIP_RIGHT, l.right)?;
        let bottom = create_child(host.progman, ROLE_GRIP_BOTTOM, l.bottom)?;
        let corner = create_child(host.progman, ROLE_GRIP_CORNER, l.corner)?;
        unsafe {
            SetWindowPos(body, Some(host.defview), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
            for h in [title, right, bottom, corner] {
                SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
            }
        }
        let surf = |h: HWND, r: Rect| CompositionSurface::new(dev, h, r.w.max(1) as u32, r.h.max(1) as u32);
        let surfaces = Surfaces {
            body: surf(body, l.body)?,
            title: surf(title, l.title)?,
            right: surf(right, l.right)?,
            bottom: surf(bottom, l.bottom)?,
            corner: surf(corner, l.corner)?,
        };
        draw_all(&surfaces, style)?;
        Ok(Panel {
            title,
            body,
            grips: [right, bottom, corner],
            progman: host.progman,
            size: Cell::new((rect.w, rect.h)),
            committed: Cell::new(rect),
            style: style.clone(),
            surfaces: RefCell::new(surfaces),
        })
    }

    /// Current panel rectangle (virtual-screen px), derived from the title strip position.
    pub fn rect(&self) -> Rect {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.title, &mut r);
        }
        let (w, h) = self.size.get();
        Rect::new(r.left, r.top, w, h)
    }

    pub fn committed(&self) -> Rect {
        self.committed.get()
    }

    pub fn set_committed(&self, r: Rect) {
        self.committed.set(r);
    }

    /// Which grip (if any) `hwnd` is.
    pub fn grip_kind(&self, hwnd: HWND) -> Option<GripKind> {
        match self.grips.iter().position(|g| *g == hwnd)? {
            0 => Some(GripKind::Right),
            1 => Some(GripKind::Bottom),
            _ => Some(GripKind::Corner),
        }
    }

    fn place(&self, l: &Layout, resize: bool) {
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | if resize { Default::default() } else { SWP_NOSIZE };
        let mv = |h: HWND, r: Rect| unsafe {
            let _ = SetWindowPos(h, None, r.x, r.y, r.w.max(1), r.h.max(1), flags);
        };
        mv(self.body, l.body);
        mv(self.title, l.title);
        mv(self.grips[0], l.right);
        mv(self.grips[1], l.bottom);
        mv(self.grips[2], l.corner);
    }

    fn client_tl(&self, x: i32, y: i32) -> POINT {
        let mut pts = [POINT { x, y }];
        unsafe {
            MapWindowPoints(None, Some(self.progman), &mut pts);
        }
        pts[0]
    }

    /// Move the body and grips under the (dragged) title strip.
    pub fn follow_title(&self) {
        let r = self.rect();
        let (w, h) = self.size.get();
        let l = layout(self.client_tl(r.x, r.y), w, h, self.style.title_height);
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        unsafe {
            let _ = SetWindowPos(self.body, None, l.body.x, l.body.y, 0, 0, flags);
            let _ = SetWindowPos(self.grips[0], None, l.right.x, l.right.y, 0, 0, flags);
            let _ = SetWindowPos(self.grips[1], None, l.bottom.x, l.bottom.y, 0, 0, flags);
            let _ = SetWindowPos(self.grips[2], None, l.corner.x, l.corner.y, 0, 0, flags);
        }
    }

    /// Move and/or resize the whole panel to `r` (virtual-screen px) and redraw.
    pub fn set_rect(&self, r: Rect) -> crate::Result<()> {
        let (w, h) = self.size.get();
        let resized = (w, h) != (r.w, r.h);
        let l = layout(self.client_tl(r.x, r.y), r.w, r.h, self.style.title_height);
        if resized {
            let mut s = self.surfaces.borrow_mut();
            s.body.resize(l.body.w as u32, l.body.h as u32)?;
            s.title.resize(l.title.w as u32, l.title.h as u32)?;
            s.right.resize(l.right.w as u32, l.right.h as u32)?;
            s.bottom.resize(l.bottom.w as u32, l.bottom.h as u32)?;
            draw_all(&s, &self.style)?;
            self.size.set((r.w, r.h));
        }
        self.place(&l, resized);
        Ok(())
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            for h in [self.title, self.body, self.grips[0], self.grips[1], self.grips[2]] {
                let _ = DestroyWindow(h);
            }
        }
    }
}
