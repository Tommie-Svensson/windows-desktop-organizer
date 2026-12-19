//! Desktop host discovery and the desktop-panel spike.
//!
//! Windows 11 24H2+ ("raised desktop with layered shell view"):
//! `Progman` (WS_EX_NOREDIRECTIONBITMAP) ├─ `SHELLDLL_DefView` (WS_EX_LAYERED, icons) ├─ `WorkerW` (wallpaper)
//! Microsoft's guidance (quoted in Lively's WinDesktopCore): create your own WS_EX_LAYERED child of
//! Progman, z-ordered under DefView and above WorkerW, with SetLayeredWindowAttributes(alpha=255),
//! and present with DirectX.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW, GW_HWNDNEXT,
    GWL_EXSTYLE, GetClassNameW, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowRect, HTCAPTION, HWND_BOTTOM,
    HWND_TOP, IsWindow, IsWindowVisible, KillTimer, LWA_ALPHA, MSG, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SMTO_NORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, TranslateMessage, WINDOW_EX_STYLE, WM_EXITSIZEMOVE,
    WM_LBUTTONDOWN, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE, WindowFromPoint,
};
use windows_core::{PCWSTR, w};

use crate::render::{CompositionSurface, GraphicsDevice, Rgba};

fn ctx<T>(what: &str, r: crate::Result<T>) -> crate::Result<T> {
    r.inspect_err(|e| eprintln!("spike step failed: {what}: {e}"))
}

/// Handles of the Explorer desktop windows.
#[derive(Debug, Clone, Copy)]
pub struct DesktopWindows {
    pub progman: HWND,
    pub defview: HWND,
    pub workerw: Option<HWND>,
    /// 24H2+ layout detected (Progman has WS_EX_NOREDIRECTIONBITMAP).
    pub layered_shell_view: bool,
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Locate Progman / DefView / WorkerW. `raise` sends the undocumented 0x052C message that makes
/// Explorer create the wallpaper WorkerW (what wallpaper engines do).
pub fn find_desktop_windows(raise: bool) -> Option<DesktopWindows> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;
        if raise {
            let mut res = 0usize;
            SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, Some(&mut res));
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32);
        let layered_shell_view = ex.contains(WS_EX_NOREDIRECTIONBITMAP);
        let defview = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), PCWSTR::null()).ok()?;
        let workerw = FindWindowExW(Some(progman), None, w!("WorkerW"), PCWSTR::null()).ok();
        Some(DesktopWindows { progman, defview, workerw, layered_shell_view })
    }
}

/// Children of `parent` in z-order (top first).
pub fn child_z_order(parent: HWND) -> Vec<HWND> {
    let mut v = Vec::new();
    unsafe {
        let mut h = FindWindowExW(Some(parent), None, PCWSTR::null(), PCWSTR::null()).ok();
        while let Some(c) = h {
            v.push(c);
            h = GetWindow(c, GW_HWNDNEXT).ok();
        }
    }
    v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpikeMode {
    /// Layered child of Progman between DefView and WorkerW (+ title strip above DefView).
    Child,
    /// Top-level tool window pinned to HWND_BOTTOM.
    TopLevel,
}

#[derive(Default)]
struct SpikeState {
    title: Option<HWND>,
    body: Option<HWND>,
    clicks_title: u32,
    clicks_body: u32,
    moves: u32,
    taskbar_created: u32,
    msg_taskbar_created: u32,
}

thread_local! {
    static STATE: RefCell<SpikeState> = RefCell::new(SpikeState::default());
}

unsafe extern "system" fn spike_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (title, body, tbc) = STATE.with(|s| {
        let s = s.borrow();
        (s.title, s.body, s.msg_taskbar_created)
    });
    match msg {
        WM_NCHITTEST if Some(hwnd) == title => return LRESULT(HTCAPTION as isize),
        WM_NCLBUTTONDOWN | WM_LBUTTONDOWN => STATE.with(|s| {
            let mut s = s.borrow_mut();
            if Some(hwnd) == title {
                s.clicks_title += 1
            } else if Some(hwnd) == body {
                s.clicks_body += 1
            }
        }),
        WM_EXITSIZEMOVE => STATE.with(|s| s.borrow_mut().moves += 1),
        m if m == tbc && tbc != 0 => STATE.with(|s| s.borrow_mut().taskbar_created += 1),
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn register_class() -> crate::Result<PCWSTR> {
    let class = w!("WDO.SpikePanel");
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(spike_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc); // ignore "already registered"
    }
    Ok(class)
}

fn describe(h: HWND, ours: &[(HWND, &str)]) -> String {
    if let Some((_, n)) = ours.iter().find(|(o, _)| *o == h) {
        return format!("OURS:{n}");
    }
    class_name(h)
}

/// Run the desktop-panel spike: show a panel at `rect` (virtual-screen px) for `secs` seconds and
/// print diagnostics (z-order, hit-testing, visibility, clicks/moves, Explorer restarts).
pub fn run_spike(mode: SpikeMode, rect: RECT, secs: u64, raise: bool) -> crate::Result<()> {
    let dw = find_desktop_windows(raise).ok_or_else(windows_core::Error::from_thread)?;
    println!(
        "Progman={:?} DefView={:?} WorkerW={:?} layered_shell_view(24H2+)={}",
        dw.progman, dw.defview, dw.workerw, dw.layered_shell_view
    );
    let class = register_class()?;
    let hinst = unsafe { GetModuleHandleW(None)? };
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let title_h = 34;
    let tbc = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    STATE.with(|s| s.borrow_mut().msg_taskbar_created = tbc);

    let (body, title) = unsafe {
        match mode {
            SpikeMode::Child => {
                let mut tl = POINT { x: rect.left, y: rect.top };
                let _ = ScreenToClient(dw.progman, &mut tl);
                let body = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    class,
                    w!("WDO body"),
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                    tl.x,
                    tl.y,
                    w,
                    h,
                    Some(dw.progman),
                    None,
                    Some(hinst.into()),
                    None,
                );
                let body = ctx("CreateWindowEx body (child of Progman)", body)?;
                ctx("SLWA body", SetLayeredWindowAttributes(body, COLORREF(0), 255, LWA_ALPHA))?;
                // directly below DefView (=> above WorkerW)
                ctx(
                    "z body below DefView",
                    SetWindowPos(body, Some(dw.defview), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE),
                )?;
                let title = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    class,
                    w!("WDO title"),
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                    tl.x,
                    tl.y,
                    w,
                    title_h,
                    Some(dw.progman),
                    None,
                    Some(hinst.into()),
                    None,
                )?;
                ctx("SLWA title", SetLayeredWindowAttributes(title, COLORREF(0), 255, LWA_ALPHA))?;
                ctx(
                    "z title top",
                    SetWindowPos(title, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE),
                )?;
                (body, Some(title))
            }
            SpikeMode::TopLevel => {
                let body = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                    class,
                    w!("WDO body"),
                    WS_POPUP | WS_VISIBLE,
                    rect.left,
                    rect.top,
                    w,
                    h,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )?;
                SetWindowPos(body, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
                (body, None)
            }
        }
    };
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.body = Some(body);
        s.title = title;
    });

    let dev = GraphicsDevice::new()?;
    let body_surface = ctx("composition body", CompositionSurface::new(&dev, body, w as u32, h as u32))?;
    let accent = Rgba::from_hex("#159B62", 0.85).unwrap();
    let fill = Rgba::from_hex(&std::env::var("WDO_SPIKE_FILL").unwrap_or_else(|_| "#2E7DFF".into()), 0.45).unwrap();
    match title {
        Some(t) => {
            body_surface.draw_panel(fill, None, "", 10.0)?;
            let ts = ctx("composition title", CompositionSurface::new(&dev, t, w as u32, title_h as u32))?;
            ts.draw_panel(accent, None, "Spike group — drag me", 10.0)?;
            std::mem::forget(ts); // keep alive for the spike's lifetime
        }
        None => body_surface.draw_panel(fill, Some((accent, title_h as f32)), "Spike group (top-level)", 10.0)?,
    }

    let ours: Vec<(HWND, &str)> = [(body, "body")].into_iter().chain(title.map(|t| (t, "title"))).collect();
    let probe = |label: &str| unsafe {
        let z: Vec<String> = child_z_order(dw.progman).into_iter().map(|c| describe(c, &ours)).collect();
        let at = |x: i32, y: i32| describe(WindowFromPoint(POINT { x, y }), &ours);
        let mut r = RECT::default();
        let _ = GetWindowRect(body, &mut r);
        println!(
            "[{label}] alive={} visible={} body_rect=({},{} {}x{}) progman_children={:?}\n          hit(title)={} hit(body)={}",
            IsWindow(Some(body)).as_bool(),
            IsWindowVisible(body).as_bool(),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            z,
            at(rect.left + w / 2, rect.top + title_h / 2),
            at(rect.left + w / 2, rect.top + h / 2),
        );
    };
    probe("start");

    let started = Instant::now();
    let timer = unsafe { SetTimer(None, 0, 2000, None) };
    let mut msg = MSG::default();
    let mut last_probe = Instant::now();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                if started.elapsed() >= Duration::from_secs(secs) {
                    PostQuitMessage(0);
                } else if last_probe.elapsed() >= Duration::from_secs(5) {
                    probe(&format!("t={}s", started.elapsed().as_secs()));
                    last_probe = Instant::now();
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(None, timer);
    }
    probe("end");
    STATE.with(|s| {
        let s = s.borrow();
        println!(
            "clicks: title={} body={}  drags(moves)={}  TaskbarCreated={}",
            s.clicks_title, s.clicks_body, s.moves, s.taskbar_created
        );
    });
    unsafe {
        if let Some(t) = title {
            let _ = DestroyWindow(t);
        }
        let _ = DestroyWindow(body);
    }
    Ok(())
}
