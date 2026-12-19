//! The resident desktop organizer: draws group panels, positions icons, reacts to drags,
//! Explorer restarts and display changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW, KillTimer,
    MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetTimer, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

use wdo_core::engine::{self, Metrics};
use wdo_core::store::{Retention, Store};
use wdo_core::{Document, GroupId, GroupKind, Size, Topology};
use wdo_platform::com::ComApartment;
use wdo_platform::desktop::DesktopView;
use wdo_platform::host::{DesktopWindows, find_desktop_windows};
use wdo_platform::monitors;
use wdo_platform::panel::{Panel, PanelStyle, WM_APP_TITLE_DROPPED, WM_APP_TITLE_MOVED, set_main_window};
use wdo_platform::render::{GraphicsDevice, Rgba};
use wdo_platform::tray::{self, TrayIcon, WM_APP_TRAY};

const MAIN_CLASS: PCWSTR = w!("WDO.Main");
const TIMER_DISPLAY: usize = 1;
const TIMER_EXPLORER: usize = 2;
const TIMER_TRAY_PROMOTE: usize = 3;
const CMD_ABOUT: u32 = 1001;
const CMD_QUIT: u32 = 1002;
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("WindowsDesktopOrganizer")
}

/// Metrics matching the previous Fences look (91 px icon pitch).
pub fn metrics() -> Metrics {
    Metrics { icon_cell: Size::new(91, 98), title_height: 30, padding: 12, parked_width: 300 }
}

struct App {
    store: Store,
    doc: Document,
    topo: Topology,
    host: Option<DesktopWindows>,
    /// title HWND -> (group, panel)
    panels: HashMap<isize, (GroupId, Panel)>,
    msg_taskbar_created: u32,
    gfx: Rc<GraphicsDevice>,
    tray: Option<TrayIcon>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn lighten(c: Rgba, t: f32) -> Rgba {
    Rgba(c.0 + (1.0 - c.0) * t, c.1 + (1.0 - c.1) * t, c.2 + (1.0 - c.2) * t, c.3)
}

impl App {
    fn rebuild(&mut self) -> Result<()> {
        self.panels.clear(); // Drop destroys the windows
        self.topo = monitors::current_topology().context("reading monitor topology")?;
        let resolved = engine::resolve(&self.doc, &self.topo, &metrics());
        tracing::info!(topology = %self.topo.id().short_hash(), source = ?resolved.source, groups = resolved.groups.len(), "rebuild");
        let host = find_desktop_windows(true).context("desktop host (Progman/DefView) not found")?;
        if !host.layered_shell_view {
            tracing::warn!("pre-24H2 desktop layout detected; panels may not render behind icons");
        }
        self.host = Some(host);
        let m = metrics();
        for rg in &resolved.groups {
            let Some(g) = self.doc.group(rg.id) else { continue };
            let fill = Rgba::from_hex(&g.style.color, g.style.opacity).unwrap_or(Rgba(0.2, 0.2, 0.2, g.style.opacity));
            let body_text = match &g.kind {
                GroupKind::FolderPortal { path, .. } => {
                    Some(format!("Folder portal\n{path}\n\n(live folder view comes in the next step)"))
                }
                GroupKind::Icons => None,
            };
            let mut rect = rg.rect;
            if rg.collapsed {
                rect.h = m.title_height;
            }
            let style = PanelStyle {
                fill,
                title_fill: lighten(fill, 0.18),
                title: g.title.clone(),
                body_text,
                radius: 8.0,
                title_height: m.title_height,
            };
            match Panel::create(&self.gfx, &host, rect, &style) {
                Ok(p) => {
                    self.panels.insert(p.title.0 as isize, (g.id, p));
                }
                Err(e) => tracing::error!(group = %g.title, error = %e, "creating panel failed"),
            }
        }
        let ids: Vec<GroupId> = self.panels.values().map(|(id, _)| *id).collect();
        if let Err(e) = self.arrange_icons(&ids) {
            tracing::error!(error = %e, "arranging icons failed");
        }
        Ok(())
    }

    /// Position the member icons of `groups` inside their panels.
    fn arrange_icons(&self, groups: &[GroupId]) -> Result<()> {
        let view = DesktopView::open().context("opening desktop view")?;
        if view.auto_arrange()? || view.snap_to_grid()? {
            tracing::info!("turning off desktop auto-arrange / align-to-grid");
            view.set_auto_arrange(false)?;
        }
        let icons = view.icons()?;
        let by_name: HashMap<String, &wdo_platform::desktop::DesktopIcon> =
            icons.iter().map(|i| (i.parsing_name.to_lowercase(), i)).collect();
        let m = metrics();
        let mut moves = Vec::new();
        for (gid, panel) in self.panels.values() {
            if !groups.contains(gid) {
                continue;
            }
            let Some(g) = self.doc.group(*gid) else { continue };
            if g.kind != GroupKind::Icons {
                continue;
            }
            let present: Vec<_> = g.items.iter().filter_map(|it| by_name.get(&it.0.to_lowercase()).copied()).collect();
            let slots = engine::icon_slots(panel.rect(), present.len(), &m);
            moves.extend(present.into_iter().zip(slots));
        }
        tracing::info!(count = moves.len(), "positioning icons");
        view.set_positions(&moves)?;
        Ok(())
    }

    fn on_title_moved(&self, title: HWND) {
        if let Some((_, p)) = self.panels.get(&(title.0 as isize)) {
            p.follow_title();
        }
    }

    fn on_title_dropped(&mut self, title: HWND) -> Result<()> {
        let Some((gid, p)) = self.panels.get(&(title.0 as isize)) else { return Ok(()) };
        let (gid, rect) = (*gid, p.rect());
        engine::capture_group(&mut self.doc, &self.topo, gid, rect, false);
        self.save("change")?;
        self.arrange_icons(&[gid])
    }

    fn save(&mut self, reason: &str) -> Result<()> {
        self.store.save_document(&self.doc)?;
        self.store.backup(&self.doc, reason)?;
        self.store.prune_backups(Retention::default())?;
        Ok(())
    }
}

fn with_app(f: impl FnOnce(&mut App) -> Result<()>) {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(app) = guard.as_mut()
                && let Err(e) = f(app)
            {
                tracing::error!(error = %e, "handler failed");
            }
        }
        Err(_) => tracing::warn!("re-entrant message ignored"),
    });
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tbc = APP.with(|a| a.try_borrow().ok().and_then(|g| g.as_ref().map(|a| a.msg_taskbar_created)).unwrap_or(0));
    match msg {
        WM_APP_TITLE_MOVED => {
            APP.with(|a| {
                if let Ok(g) = a.try_borrow()
                    && let Some(app) = g.as_ref()
                {
                    app.on_title_moved(HWND(wp.0 as *mut _));
                }
            });
            return LRESULT(0);
        }
        WM_APP_TITLE_DROPPED => {
            with_app(|app| app.on_title_dropped(HWND(wp.0 as *mut _)));
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            if tray::wants_menu(lp) {
                let header = format!("Windows Desktop Organizer {VERSION}");
                let cmd = tray::show_menu(
                    hwnd,
                    Some(tray::anchor(wp)),
                    &[
                        Some((0, header.as_str(), false)),
                        None,
                        Some((CMD_ABOUT, "About…", true)),
                        None,
                        Some((CMD_QUIT, "Quit", true)),
                    ],
                );
                match cmd {
                    CMD_ABOUT => show_about(hwnd),
                    CMD_QUIT => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            tracing::info!("display change; debouncing");
            unsafe { SetTimer(Some(hwnd), TIMER_DISPLAY, 2500, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_TRAY_PROMOTE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app(|app| {
                if let Some(t) = &app.tray
                    && t.promote_if_unset()
                {
                    tracing::info!("tray icon promoted to the visible notification area");
                }
                Ok(())
            });
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_DISPLAY || wp.0 == TIMER_EXPLORER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app(|app| app.rebuild());
            return LRESULT(0);
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            with_app(|app| {
                app.panels.clear();
                app.tray = None; // removes the notification icon
                Ok(())
            });
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        m if tbc != 0 && m == tbc => {
            tracing::info!("Explorer restarted (TaskbarCreated); rebuilding shortly");
            with_app(|app| {
                if let Some(t) = &app.tray {
                    t.readd();
                }
                Ok(())
            });
            unsafe { SetTimer(Some(hwnd), TIMER_EXPLORER, 1500, None) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn show_about(owner: HWND) {
    let text = format!(
        "Windows Desktop Organizer {VERSION}\n\n\
         Organises desktop icons into groups and remembers a layout for every monitor setup.\n\n\
         Data: {}\n\
         Source: https://github.com/Tommie-Svensson/windows-desktop-organizer\n\n\
         Licensed under MIT OR Apache-2.0.",
        data_dir().display()
    );
    unsafe {
        MessageBoxW(
            Some(owner),
            &HSTRING::from(text),
            w!("About Windows Desktop Organizer"),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

pub fn running_instance() -> Option<HWND> {
    unsafe { FindWindowW(MAIN_CLASS, PCWSTR::null()).ok() }
}

/// Ask a running instance to exit.
pub fn quit() -> Result<()> {
    match running_instance() {
        Some(h) => {
            unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0))? };
            println!("asked the running organizer to quit");
        }
        None => println!("not running"),
    }
    Ok(())
}

pub fn run() -> Result<()> {
    if running_instance().is_some() {
        bail!("WindowsDesktopOrganizer is already running");
    }
    let _com = ComApartment::ole()?;
    let store = Store::open(data_dir())?;
    let doc = store.load_document()?;
    if doc.groups.is_empty() {
        tracing::warn!(path = %store.document_path().display(), "document has no groups");
    }

    let main = unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_proc),
            hInstance: hinst.into(),
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Hidden *top-level* window: message-only windows don't get TaskbarCreated / WM_DISPLAYCHANGE.
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            MAIN_CLASS,
            w!("WindowsDesktopOrganizer"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )?
    };
    set_main_window(main);
    let msg_taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let gfx = GraphicsDevice::new().context("creating Direct3D/Direct2D device")?;
    let tray = match TrayIcon::add(main, &format!("Windows Desktop Organizer {VERSION}")) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::error!(error = %e, "adding tray icon failed");
            None
        }
    };
    let mut app = App {
        store,
        doc,
        topo: Topology::default(),
        host: None,
        panels: HashMap::new(),
        msg_taskbar_created,
        gfx,
        tray,
    };
    app.rebuild()?;
    APP.with(|a| *a.borrow_mut() = Some(app));
    // Explorer creates the NotifyIconSettings entry shortly after the first NIM_ADD.
    unsafe { SetTimer(Some(main), TIMER_TRAY_PROMOTE, 3000, None) };

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    APP.with(|a| *a.borrow_mut() = None);
    tracing::info!("exiting");
    Ok(())
}
