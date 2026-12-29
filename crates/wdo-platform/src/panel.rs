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
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
const WM_MOUSELEAVE: u32 = 0x02A3;
use std::path::PathBuf;
use windows::Win32::Graphics::Gdi::{MapWindowPoints, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetParent,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HTCAPTION, HWND_TOP, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    KillTimer, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassExW, SM_CXDRAG, SM_CYDRAG, SW_HIDE,
    SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOWPOS, WM_APP, WM_CONTEXTMENU, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
    WM_NCLBUTTONDOWN, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WM_WINDOWPOSCHANGED,
    WM_WINDOWPOSCHANGING, WM_XBUTTONUP, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_VISIBLE,
};
use windows_core::{PCWSTR, w};

use wdo_core::Rect;

use crate::host::DesktopWindows;
use crate::portal::{self, PortalConfig, PortalView};
use crate::render::{CompositionSurface, GraphicsDevice, Rgba};
use crate::scroll::{Extent, Scroll};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};

/// Posted to the main window while a title strip moves. `wParam` = title HWND.
pub const WM_APP_TITLE_MOVED: u32 = WM_APP + 1;
/// Posted to the main window when a title-strip drag ends. `wParam` = title HWND.
pub const WM_APP_TITLE_DROPPED: u32 = WM_APP + 2;
/// Resize grip pressed. `wParam` = grip HWND. The main window then tracks the cursor until the
/// mouse button is released.
pub const WM_APP_RESIZE_BEGIN: u32 = WM_APP + 3;
/// Right-click on a title strip (or on empty space in a folder view). `wParam` = title HWND,
/// `lParam` = screen point (x low word, y high word, signed).
pub const WM_APP_GROUP_MENU: u32 = WM_APP + 6;
/// Double-click on a title strip. `wParam` = title HWND.
pub const WM_APP_TITLE_RENAME: u32 = WM_APP + 7;
/// Mouse pressed on a title strip. `wParam` = title HWND, `lParam` = 1 with Ctrl (toggle the
/// group in the multi-selection, no move), 0 without (a move may follow).
pub const WM_APP_TITLE_SELECT: u32 = WM_APP + 8;
/// Double-click on a note: edit its text. `wParam` = title HWND.
pub const WM_APP_NOTE_EDIT: u32 = WM_APP + 9;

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

thread_local! {
    /// body HWND -> panel state, for the window procedure (folder views handle their own input).
    static REGISTRY: RefCell<HashMap<isize, Weak<Shared>>> = RefCell::new(HashMap::new());
}

/// Snapping while a title strip is dragged (set by the app; `None` = off).
#[derive(Debug, Clone)]
pub struct SnapContext {
    pub cfg: wdo_core::engine::SnapConfig,
    /// Monitor work areas (virtual px).
    pub work_areas: Vec<Rect>,
}

thread_local! {
    static SNAP: RefCell<Option<SnapContext>> = const { RefCell::new(None) };
    /// Title strip currently in a move loop (0 = none).
    static MOVING: Cell<isize> = const { Cell::new(0) };
}

/// Title strip the user is dragging right now (0 = none).
pub fn moving_title() -> isize {
    MOVING.with(Cell::get)
}

/// Enable/disable and configure snapping of dragged panels.
pub fn set_snap(ctx: Option<SnapContext>) {
    SNAP.with(|s| *s.borrow_mut() = ctx);
}

fn screen_rect_of(sh: &Shared) -> Rect {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(sh.title, &mut r);
    }
    let (w, h) = sh.size.get();
    Rect::new(r.left, r.top, w, h)
}

/// Adjust a title strip's proposed position (parent-client coordinates) while it is dragged.
fn snap_dragged(title: HWND, pos: &mut WINDOWPOS) {
    let Some(ctx) = SNAP.with(|s| s.borrow().clone()) else { return };
    let panels: Vec<Rc<Shared>> = REGISTRY.with(|r| r.borrow().values().filter_map(Weak::upgrade).collect());
    let Some(me) = panels.iter().find(|p| p.title == title) else { return };
    let (w, h) = me.size.get();
    let parent = unsafe { GetParent(title) }.unwrap_or_default();
    let mut pt = [POINT { x: pos.x, y: pos.y }];
    unsafe {
        MapWindowPoints(Some(parent), None, &mut pt);
    }
    let r = Rect::new(pt[0].x, pt[0].y, w, h);
    let overlap = |a: &Rect| -> i64 {
        let x = (r.right().min(a.right()) - r.x.max(a.x)).max(0) as i64;
        let y = (r.bottom().min(a.bottom()) - r.y.max(a.y)).max(0) as i64;
        x * y
    };
    let Some(bounds) = ctx.work_areas.iter().max_by_key(|a| overlap(a)).copied() else { return };
    // Groups moving along with this one (multi-selection) are not snap targets.
    let others: Vec<Rect> =
        panels.iter().filter(|p| p.title != title && !p.selected.get()).map(|p| screen_rect_of(p)).collect();
    let s = wdo_core::engine::snap_move(r, bounds, &others, &ctx.cfg);
    pos.x += s.x - r.x;
    pos.y += s.y - r.y;
}

const SCROLL_TIMER: usize = 1;

/// Primary (usually left) mouse button is down (respects swapped buttons).
fn primary_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    let swapped = unsafe { GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_SWAPBUTTON) } != 0;
    let vk = if swapped { VK_RBUTTON } else { VK_LBUTTON };
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

fn shared_for(body: HWND) -> Option<Rc<Shared>> {
    REGISTRY.with(|r| r.borrow().get(&(body.0 as isize)).and_then(Weak::upgrade))
}

pub fn main_window() -> HWND {
    HWND(MAIN_HWND.load(Ordering::SeqCst) as *mut _)
}

fn pack_point(p: POINT) -> LPARAM {
    LPARAM(((p.x as i16 as u16 as u32) | ((p.y as i16 as u16 as u32) << 16)) as isize)
}

/// Unpack a point packed by [`WM_APP_GROUP_MENU`].
pub fn unpack_point(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 }
}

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
    post_main_lp(msg, hwnd, LPARAM(0));
}

fn post_main_lp(msg: u32, hwnd: HWND, lp: LPARAM) {
    let main = MAIN_HWND.load(Ordering::SeqCst);
    if main != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(main as *mut _)), msg, WPARAM(hwnd.0 as usize), lp);
        }
    }
}

fn client_point(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 }
}

/// Mouse input of a folder-view body. Returns `Some` if handled.
fn portal_input(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let sh = shared_for(hwnd)?;
    sh.portal.as_ref()?;
    let (w, h) = sh.size.get();
    let pt = client_point(lp);
    let screen = || {
        let mut p = [pt];
        unsafe {
            MapWindowPoints(Some(hwnd), None, &mut p);
        }
        p[0]
    };
    match msg {
        WM_MOUSEMOVE => {
            let (changed, drag) = {
                let mut pv = sh.portal.as_ref()?.borrow_mut();
                if !pv.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    pv.tracking_leave = true;
                }
                let bar = pv.on_scrollbar(pt, w, h);
                let hov = if bar { None } else { pv.hit(pt, w, h) };
                let changed = hov != pv.hover || bar != pv.sb_hover;
                pv.hover = hov;
                pv.sb_hover = bar;
                let mut drag = None;
                if let Some((p0, i)) = pv.press
                    && ((pt.x - p0.x).abs() > unsafe { GetSystemMetrics(SM_CXDRAG) }
                        || (pt.y - p0.y).abs() > unsafe { GetSystemMetrics(SM_CYDRAG) })
                {
                    pv.press = None;
                    drag = pv.entry(i).map(|e| e.path.clone());
                }
                (changed, drag)
            };
            if changed {
                sh.redraw_body();
            }
            if let Some(path) = drag {
                // Modal shell drag loop; no RefCell borrows are held here.
                if let Err(e) = portal::drag_out(hwnd, &path) {
                    tracing::warn!(error = %e, "drag out failed");
                }
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            {
                let mut pv = sh.portal.as_ref()?.borrow_mut();
                pv.tracking_leave = false;
                pv.hover = None;
                pv.sb_hover = false;
                pv.press = None;
            }
            sh.redraw_body();
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            let on_bar = sh.portal.as_ref()?.borrow().on_scrollbar(pt, w, h);
            if on_bar {
                let grabbed = sh.portal.as_ref()?.borrow_mut().scrollbar_press(pt, w, h);
                if grabbed {
                    // Track with a timer (mouse capture is unreliable for children of Progman).
                    unsafe {
                        SetTimer(Some(hwnd), SCROLL_TIMER, 15, None);
                    }
                }
                sh.redraw_body();
                return Some(LRESULT(0));
            }
            {
                let mut pv = sh.portal.as_ref()?.borrow_mut();
                let i = pv.hit(pt, w, h);
                pv.selected = i;
                // The "Back" tile can't be dragged.
                pv.press = i.filter(|&i| pv.entry(i).is_some_and(|e| !e.up)).map(|i| (pt, i));
            }
            sh.redraw_body();
            Some(LRESULT(0))
        }
        // Mouse "back" button: one folder up.
        WM_XBUTTONUP => {
            let back = (wp.0 >> 16) as u16 == 1 && sh.portal.as_ref()?.borrow_mut().back();
            if back {
                let _ = sh.redraw_all();
            }
            Some(LRESULT(1))
        }
        WM_TIMER => {
            let dragging = sh.portal.as_ref()?.borrow().sb_drag.is_some();
            if dragging && primary_button_down() {
                let mut c = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut c);
                    let _ = ScreenToClient(hwnd, &mut c);
                }
                let changed = sh.portal.as_ref()?.borrow_mut().scrollbar_drag(c.y, w, h);
                if changed {
                    sh.redraw_body();
                }
            } else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), SCROLL_TIMER);
                }
                sh.portal.as_ref()?.borrow_mut().sb_drag = None;
                sh.redraw_body();
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            sh.portal.as_ref()?.borrow_mut().press = None;
            Some(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            let entry = {
                let pv = sh.portal.as_ref()?.borrow();
                pv.hit(pt, w, h).and_then(|i| pv.entry(i)).map(|e| (e.path.clone(), e.is_dir, e.up))
            };
            // Folders open inside the view (Ctrl+double-click: in Explorer instead).
            let ctrl = wp.0 & MK_CONTROL.0 as usize != 0;
            match entry {
                Some((p, true, up)) if up || !ctrl => {
                    let moved = sh.portal.as_ref()?.borrow_mut().navigate(p);
                    if moved {
                        let _ = sh.redraw_all();
                    }
                }
                Some((p, _, _)) => portal::open_item(&p),
                None => {}
            }
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let path = {
                let mut pv = sh.portal.as_ref()?.borrow_mut();
                let i = pv.hit(pt, w, h).filter(|&i| pv.entry(i).is_some_and(|e| !e.up));
                pv.selected = i;
                i.and_then(|i| pv.entry(i)).map(|e| e.path.clone())
            };
            sh.redraw_body();
            match path {
                Some(p) => {
                    if let Err(e) = portal::shell_context_menu(main_window(), &p, screen()) {
                        tracing::warn!(error = %e, "context menu failed");
                    }
                }
                None => post_main_lp(WM_APP_GROUP_MENU, sh.title, pack_point(screen())),
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Mouse input of a note body: double-click edits, right-click opens the group menu, the
/// scrollbar (when the text overflows) can be dragged or clicked to page.
fn note_input(hwnd: HWND, msg: u32, lp: LPARAM) -> Option<LRESULT> {
    let sh = shared_for(hwnd)?;
    sh.style.borrow().note.as_ref()?;
    let (w, _) = sh.size.get();
    let pt = client_point(lp);
    let th = sh.style.borrow().title_height;
    let on_bar = |s: &Scroll, e: &Extent| {
        s.thumb(e).is_some()
            && pt.x >= w - portal::SB_RIGHT - portal::SB_HIT
            && pt.x < w - portal::SB_RIGHT + 4
            && pt.y > th
    };
    match msg {
        WM_MOUSEMOVE => {
            let mut sc = sh.note_scroll.get();
            if !sc.tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                sc.tracking = true;
                sh.note_scroll.set(sc);
            }
            sh.with_note_scroll(|s, e| {
                let hov = on_bar(s, e);
                let changed = hov != s.hover;
                s.hover = hov;
                changed
            });
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            sh.with_note_scroll(|s, _| {
                s.tracking = false;
                std::mem::take(&mut s.hover)
            });
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            let mut grabbed = false;
            let mut hit = false;
            sh.with_note_scroll(|s, e| {
                hit = on_bar(s, e);
                if hit {
                    grabbed = s.press(pt.y as f32, e);
                }
                hit
            });
            if grabbed {
                // Track with a timer (mouse capture is unreliable for children of Progman).
                unsafe {
                    SetTimer(Some(hwnd), SCROLL_TIMER, 15, None);
                }
            }
            hit.then_some(LRESULT(0))
        }
        WM_TIMER => {
            if sh.note_scroll.get().grab.is_some() && primary_button_down() {
                let mut c = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut c);
                    let _ = ScreenToClient(hwnd, &mut c);
                }
                sh.with_note_scroll(|s, e| s.drag_to(c.y as f32, e));
            } else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), SCROLL_TIMER);
                }
                sh.with_note_scroll(|s, _| s.grab.take().is_some());
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            post_main(WM_APP_NOTE_EDIT, sh.title);
            Some(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let mut p = [client_point(lp)];
            unsafe {
                MapWindowPoints(Some(hwnd), None, &mut p);
            }
            post_main_lp(WM_APP_GROUP_MENU, sh.title, pack_point(p[0]));
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Scroll the folder view under screen point `pt` (if any). Returns true if handled.
pub fn wheel_at(pt: POINT, delta: i32) -> bool {
    let target = REGISTRY.with(|r| {
        r.borrow().values().filter_map(Weak::upgrade).find(|sh| {
            (sh.portal.is_some() || sh.style.borrow().note.is_some()) && {
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(sh.body, &mut rc);
                }
                pt.x >= rc.left
                    && pt.x < rc.right
                    && pt.y >= rc.top + sh.style.borrow().title_height
                    && pt.y < rc.bottom
            }
        })
    });
    let Some(sh) = target else { return false };
    let note_step = sh.style.borrow().note.as_ref().map(|n| n.font_px * 1.35 * 3.0);
    if let Some(step) = note_step {
        // Three lines per notch.
        sh.with_note_scroll(|s, e| s.wheel(delta, step, e));
        return true;
    }
    let (w, h) = sh.size.get();
    let changed = sh.portal.as_ref().is_some_and(|p| p.borrow_mut().wheel(delta, w, h));
    if changed {
        sh.redraw_body();
    }
    true
}

/// Hand finished background thumbnails to their folder views (on `WM_APP_THUMBS_READY`).
pub fn deliver_thumbnails() {
    let done = portal::take_thumbnails();
    let mut redraw: Vec<Rc<Shared>> = Vec::new();
    for d in done {
        let Some(sh) = shared_for(HWND(d.body as *mut _)) else { continue };
        let Some(p) = &sh.portal else { continue };
        let changed = {
            let Ok(surf) = sh.surfaces.try_borrow() else { continue };
            let Ok(mut pv) = p.try_borrow_mut() else { continue };
            pv.accept_thumbnail(d, &surf.body)
        };
        if changed && !redraw.iter().any(|r| Rc::ptr_eq(r, &sh)) {
            redraw.push(sh);
        }
    }
    for sh in redraw {
        sh.redraw_body();
    }
}

/// Folder a drop at screen point `pt` on the folder view `body` would go into; highlights a
/// hovered subfolder. `None` if `body` is not a folder view.
pub(crate) fn drop_folder(body: HWND, pt: POINT) -> Option<PathBuf> {
    let sh = shared_for(body)?;
    let (w, h) = sh.size.get();
    let mut c = pt;
    unsafe {
        let _ = ScreenToClient(body, &mut c);
    }
    let (folder, hover, changed) = {
        let mut pv = sh.portal.as_ref()?.try_borrow_mut().ok()?;
        let (folder, hover) = pv.drop_folder_at(c, w, h);
        let changed = pv.hover != hover;
        pv.hover = hover;
        (folder, hover, changed)
    };
    let _ = hover;
    if changed {
        sh.redraw_body();
    }
    Some(folder)
}

/// Drag left the folder view: clear the drop highlight.
pub(crate) fn drop_leave(body: HWND) {
    if let Some(sh) = shared_for(body)
        && let Some(p) = &sh.portal
    {
        if let Ok(mut pv) = p.try_borrow_mut() {
            pv.hover = None;
        }
        sh.redraw_body();
    }
}

/// Show or hide all panels (quick-hide follows the desktop icons).
impl Panel {
    pub fn set_visible(&self, visible: bool) {
        let cmd = if visible { SW_SHOWNA } else { SW_HIDE };
        unsafe {
            for h in [self.body, self.title, self.grips[0], self.grips[1], self.grips[2]] {
                let _ = ShowWindow(h, cmd);
            }
        }
    }
}

/// True if `hwnd` is the body of a folder view.
pub fn is_portal_body(hwnd: HWND) -> bool {
    shared_for(hwnd).is_some_and(|s| s.portal.is_some())
}

/// Re-read a folder view after its watcher reported a change. `body` from `WM_APP_PORTAL_CHANGED`.
pub fn refresh_portal(body: HWND) {
    if let Some(sh) = shared_for(body)
        && let Some(p) = &sh.portal
    {
        p.borrow_mut().reload();
        sh.redraw_body();
    }
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let role = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let is_grip = matches!(role, ROLE_GRIP_RIGHT | ROLE_GRIP_BOTTOM | ROLE_GRIP_CORNER);
    match msg {
        WM_NCHITTEST if role == ROLE_TITLE => return LRESULT(HTCAPTION as isize),
        WM_ENTERSIZEMOVE if role == ROLE_TITLE => MOVING.with(|m| m.set(hwnd.0 as isize)),
        WM_WINDOWPOSCHANGING if role == ROLE_TITLE && MOVING.with(Cell::get) == hwnd.0 as isize => {
            // SAFETY: lParam of WM_WINDOWPOSCHANGING points at a mutable WINDOWPOS.
            let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
            if pos.flags.0 & SWP_NOMOVE.0 == 0 {
                snap_dragged(hwnd, pos);
            }
        }
        WM_NCLBUTTONDOWN if role == ROLE_TITLE => {
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            post_main_lp(WM_APP_TITLE_SELECT, hwnd, LPARAM(ctrl as isize));
            if ctrl {
                return LRESULT(0); // Ctrl+click only (de)selects
            }
        }
        WM_NCLBUTTONDBLCLK if role == ROLE_TITLE => {
            // Also prevents DefWindowProc from "maximizing" the child on a caption double-click.
            post_main(WM_APP_TITLE_RENAME, hwnd);
            return LRESULT(0);
        }
        WM_NCRBUTTONUP if role == ROLE_TITLE => {
            post_main_lp(WM_APP_GROUP_MENU, hwnd, lp); // lParam already holds screen coordinates
            return LRESULT(0);
        }
        WM_NCRBUTTONDOWN | WM_CONTEXTMENU if role == ROLE_TITLE => return LRESULT(0),
        _ if role == ROLE_BODY => {
            if let Some(r) = portal_input(hwnd, msg, wp, lp) {
                return r;
            }
            if let Some(r) = note_input(hwnd, msg, lp) {
                return r;
            }
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGED if role == ROLE_TITLE => {
            // SAFETY: lParam of WM_WINDOWPOSCHANGED points at a WINDOWPOS.
            let wp_ = unsafe { &*(lp.0 as *const WINDOWPOS) };
            if wp_.flags.0 & SWP_NOMOVE.0 == 0 {
                post_main(WM_APP_TITLE_MOVED, hwnd);
            }
        }
        WM_EXITSIZEMOVE if role == ROLE_TITLE => {
            MOVING.with(|m| m.set(0));
            post_main(WM_APP_TITLE_DROPPED, hwnd);
        }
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
            style: CS_DBLCLKS,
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
    pub radius: f32,
    pub title_height: i32,
    /// `Some` = live folder view in the body (the body then sits above the icons and takes input).
    pub portal: Option<PortalConfig>,
    /// `Some` = sticky note (body above the icons, double-click to edit).
    pub note: Option<NoteStyle>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoteStyle {
    pub text: String,
    pub font_px: f32,
}

/// State shared with the window procedure.
struct Shared {
    title: HWND,
    body: HWND,
    size: Cell<(i32, i32)>,
    style: RefCell<PanelStyle>,
    surfaces: RefCell<Surfaces>,
    portal: Option<RefCell<PortalView>>,
    /// Part of the multi-selection (title highlighted, moves together).
    selected: Cell<bool>,
    /// Scroll state of a sticky note's text.
    note_scroll: Cell<Scroll>,
}

/// Note text insets (client px): left/right margin, gap below the title strip and at the bottom.
const NOTE_MARGIN: f32 = 14.0;
const NOTE_TOP: f32 = 10.0;
/// Extra right margin while the note shows a scrollbar.
const NOTE_BAR: f32 = 12.0;

impl Shared {
    fn redraw_body(&self) {
        let Ok(s) = self.surfaces.try_borrow() else { return };
        let style = self.style.borrow();
        let r = match &self.portal {
            Some(p) => match p.try_borrow_mut() {
                Ok(mut pv) => pv.draw(&s.body, style.fill, style.radius),
                Err(_) => Ok(()),
            },
            None => match &style.note {
                Some(n) => match self.note_extent(&s.body, &style) {
                    Some((e, right)) => {
                        let mut sc = self.note_scroll.get();
                        sc.clamp(&e);
                        self.note_scroll.set(sc);
                        let bar = sc.thumb(&e).map(|(t, l)| (t, l, sc.grab.is_some() || sc.hover));
                        s.body.draw_note(
                            style.fill,
                            style.radius,
                            style.title_height as f32,
                            &n.text,
                            n.font_px,
                            sc.offset,
                            right,
                            bar,
                        )
                    }
                    None => Ok(()),
                },
                None => s.body.draw_body(style.fill, style.radius, None),
            },
        };
        if let Err(e) = r {
            tracing::warn!(error = %e, "drawing panel body failed");
        }
    }

    /// Scroll extent of a note's text and the text's right edge (narrower when it overflows,
    /// to make room for the scrollbar).
    fn note_extent(&self, body: &CompositionSurface, style: &PanelStyle) -> Option<(Extent, f32)> {
        let n = style.note.as_ref()?;
        let (w, h) = self.size.get();
        let (w, h, th) = (w as f32, h as f32, style.title_height as f32);
        let view = h - th - 2.0 * NOTE_TOP;
        let measure = |right: f32| body.measure_note(&n.text, n.font_px, right - NOTE_MARGIN).unwrap_or(0.0);
        let mut right = w - NOTE_MARGIN;
        let mut content = measure(right);
        if content > view + 0.5 {
            right -= NOTE_BAR;
            content = measure(right);
        }
        let track_len = h - th - 8.0 - 14.0;
        Some((Extent { content, view, track_top: th + 4.0, track_len }, right))
    }

    /// Run `f` on the note's scroll state with its current extent; redraws if `f` returns true.
    fn with_note_scroll(&self, f: impl FnOnce(&mut Scroll, &Extent) -> bool) -> bool {
        let e = {
            let Ok(s) = self.surfaces.try_borrow() else { return false };
            let style = self.style.borrow();
            match self.note_extent(&s.body, &style) {
                Some((e, _)) => e,
                None => return false,
            }
        };
        let mut sc = self.note_scroll.get();
        let r = f(&mut sc, &e);
        self.note_scroll.set(sc);
        if r {
            self.redraw_body();
        }
        r
    }

    fn redraw_all(&self) -> crate::Result<()> {
        {
            let s = self.surfaces.borrow();
            let style = self.style.borrow();
            // Folder views browsing a subfolder show the path: "Downloads › photos › 2026".
            let crumbs = self.portal.as_ref().map(|p| p.borrow().breadcrumb()).unwrap_or_default();
            let title =
                std::iter::once(style.title.as_str()).chain(crumbs.iter().map(String::as_str)).collect::<Vec<_>>();
            let mut text = title.join("  ›  ");
            let mut fill = style.title_fill;
            if self.selected.get() {
                // Selected for a multi-move: brighter, opaque strip with a check mark.
                let t = 0.45;
                fill = Rgba(fill.0 + (1.0 - fill.0) * t, fill.1 + (1.0 - fill.1) * t, fill.2 + (1.0 - fill.2) * t, 1.0);
                text = format!("✓  {text}");
            }
            s.title.draw_title(fill, &text, style.radius)?;
            s.right.fill(INVISIBLE)?;
            s.bottom.fill(INVISIBLE)?;
            s.corner.draw_grip(Rgba(1.0, 1.0, 1.0, 0.75))?;
        }
        self.redraw_body();
        Ok(())
    }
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
    /// Last rectangle that was accepted/saved (used to revert invalid moves).
    committed: Cell<Rect>,
    shared: Rc<Shared>,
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
            // Icon groups: body below the icons. Folder views: above them (they take mouse input).
            let after = if style.portal.is_some() || style.note.is_some() { HWND_TOP } else { host.defview };
            SetWindowPos(body, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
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
        let portal = style.portal.clone().map(|cfg| {
            let mut pv = PortalView::new(cfg);
            pv.start_watching(main_window(), body);
            RefCell::new(pv)
        });
        let shared = Rc::new(Shared {
            title,
            body,
            size: Cell::new((rect.w, rect.h)),
            style: RefCell::new(style.clone()),
            surfaces: RefCell::new(surfaces),
            portal,
            selected: Cell::new(false),
            note_scroll: Cell::new(Scroll::default()),
        });
        REGISTRY.with(|r| r.borrow_mut().insert(body.0 as isize, Rc::downgrade(&shared)));
        if shared.portal.is_some() {
            // Files dragged onto a folder view are moved/copied into the folder (like Explorer).
            crate::droptarget::register(body);
        }
        shared.redraw_all()?;
        Ok(Panel {
            title,
            body,
            grips: [right, bottom, corner],
            progman: host.progman,
            committed: Cell::new(rect),
            shared,
        })
    }

    /// Current panel rectangle (virtual-screen px), derived from the title strip position.
    pub fn rect(&self) -> Rect {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.title, &mut r);
        }
        let (w, h) = self.shared.size.get();
        Rect::new(r.left, r.top, w, h)
    }

    /// Change colours / title / folder-view settings and redraw.
    pub fn restyle(&self, style: &PanelStyle) -> crate::Result<()> {
        if let (Some(p), Some(cfg)) = (&self.shared.portal, &style.portal) {
            let mut pv = p.borrow_mut();
            if pv.cfg != *cfg {
                let folder_changed = pv.cfg.folder != cfg.folder;
                if pv.cfg.icon_px != cfg.icon_px {
                    pv.clear_icons();
                }
                pv.cfg = cfg.clone();
                if folder_changed || !pv.current().starts_with(&cfg.folder) {
                    pv.reset_to_root();
                }
                pv.scroll = 0;
                pv.reload();
                if folder_changed {
                    pv.start_watching(main_window(), self.body);
                }
            }
        }
        *self.shared.style.borrow_mut() = style.clone();
        self.shared.redraw_all()
    }

    pub fn is_portal(&self) -> bool {
        self.shared.portal.is_some()
    }

    /// Mark as part of the multi-selection (redraws the title strip).
    pub fn set_selected(&self, on: bool) {
        if self.shared.selected.replace(on) != on {
            let _ = self.shared.redraw_all();
        }
    }

    pub fn is_selected(&self) -> bool {
        self.shared.selected.get()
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
        let (w, h) = self.shared.size.get();
        let l = layout(self.client_tl(r.x, r.y), w, h, self.shared.style.borrow().title_height);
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
        let (w, h) = self.shared.size.get();
        let resized = (w, h) != (r.w, r.h);
        let l = layout(self.client_tl(r.x, r.y), r.w, r.h, self.shared.style.borrow().title_height);
        if resized {
            {
                let mut s = self.shared.surfaces.borrow_mut();
                s.body.resize(l.body.w as u32, l.body.h as u32)?;
                s.title.resize(l.title.w as u32, l.title.h as u32)?;
                s.right.resize(l.right.w as u32, l.right.h as u32)?;
                s.bottom.resize(l.bottom.w as u32, l.bottom.h as u32)?;
            }
            self.shared.size.set((r.w, r.h));
            self.shared.redraw_all()?;
        }
        self.place(&l, resized);
        Ok(())
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        REGISTRY.with(|r| r.borrow_mut().remove(&(self.body.0 as isize)));
        if self.shared.portal.is_some() {
            crate::droptarget::revoke(self.body);
        }
        unsafe {
            for h in [self.title, self.body, self.grips[0], self.grips[1], self.grips[2]] {
                let _ = DestroyWindow(h);
            }
        }
    }
}
