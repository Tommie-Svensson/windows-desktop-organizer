//! The resident desktop organizer: draws group panels, positions icons, reacts to drags,
//! Explorer restarts and display changes.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GA_ROOT, GetAncestor, GetCursorPos,
    GetMessageW, KillTimer, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG, MessageBoxW,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SPI_SETWORKAREA, SetTimer, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
    WindowFromPoint,
};
use windows::core::{HSTRING, PCWSTR, w};

use wdo_core::engine::{self, Metrics};
use wdo_core::model::{IconPlacement, PortalLayout};
use wdo_core::store::{Retention, Store};
use wdo_core::sync::{self as isync, IconObs, PanelArea};
use wdo_core::{Document, GroupId, GroupKind, Point, Rect, Size, Topology};
use wdo_platform::com::ComApartment;
use wdo_platform::desktop::DesktopView;
use wdo_platform::host::{DesktopWindows, class_name, find_desktop_windows};
use wdo_platform::monitors;
use wdo_platform::panel::{
    self as wpanel, GripKind, NoteStyle, Panel, PanelStyle, WM_APP_GROUP_MENU, WM_APP_NOTE_EDIT, WM_APP_RESIZE_BEGIN,
    WM_APP_TITLE_DROPPED, WM_APP_TITLE_MOVED, WM_APP_TITLE_RENAME, WM_APP_TITLE_SELECT, set_main_window,
};
use wdo_platform::portal::{self, PortalConfig, WM_APP_PORTAL_CHANGED};
use wdo_platform::render::{GraphicsDevice, Rgba};
use wdo_platform::theme::Appearance;
use wdo_platform::tray::{self, MenuItem, TrayIcon, WM_APP_TRAY};
use wdo_platform::{autostart, mousehook};

mod groups;

use crate::mcp::{self, McpServer, UiOp, UiRequest, WM_APP_MCP};
use crate::settings::Settings;
use crate::setups;
use crate::update::{self, UpdateState, WM_APP_UPDATE};
use wdo_core::ops::{self, DesktopItem};

const MAIN_CLASS: PCWSTR = w!("WDO.Main");
const TIMER_DISPLAY: usize = 1;
const TIMER_EXPLORER: usize = 2;
const TIMER_TRAY_PROMOTE: usize = 3;
const TIMER_SYNC: usize = 4;
const TIMER_POLL: usize = 5;
const TIMER_UPDATE: usize = 6;
const TIMER_TITLE_DROPPED: usize = 7;
const TIMER_UPDATE_RESULT: usize = 8;
const TIMER_DEFERRED: usize = 9;
const TIMER_MCP: usize = 10;
const TIMER_RESIZE: usize = 11;
/// Follow-up passes after a monitor change (Explorer keeps moving icons for a few seconds).
const TIMER_SETTLE: usize = 13;
/// Debounce for display / work-area / DPI changes and resume from sleep (ms).
const DISPLAY_DEBOUNCE_MS: u32 = 2500;
const RESUME_DEBOUNCE_MS: u32 = 4000;
/// Retry delay when a message arrives while the app is busy (COM calls into Explorer pump messages).
const RETRY_MS: u32 = 150;
const CMD_ABOUT: u32 = 1001;
const CMD_QUIT: u32 = 1002;
const CMD_AUTOSTART: u32 = 1003;
const CMD_UPDATE_CHECK: u32 = 1004;
const CMD_UPDATE_APPLY: u32 = 1005;
const CMD_REARRANGE: u32 = 1006;
const CMD_OPEN_DATA: u32 = 1007;
const CMD_MCP_TOGGLE: u32 = 1008;
const CMD_MCP_COPY: u32 = 1009;
const CMD_UNDO: u32 = 1010;
const CMD_NEW_GROUP: u32 = 1011;
const CMD_NEW_PORTAL: u32 = 1012;
const CMD_NEW_NOTE: u32 = 1013;
const CMD_NEW_SETUP: u32 = 1014;
/// Delete / rename setup N = base + N.
const CMD_DELETE_SETUP: u32 = 4000;
const CMD_RENAME_SETUP: u32 = 4100;
/// Edit group N (index into `doc.groups`) = CMD_EDIT_GROUP + N.
const CMD_EDIT_GROUP: u32 = 1300;
const CMD_THEME_BASE: u32 = 3000;
const CMD_SPACING_BASE: u32 = 3100;
const CMD_SNAP: u32 = 3200;
/// Choices for the gap between groups (px).
const SPACINGS: [i32; 7] = [4, 8, 12, 16, 24, 32, 48];
/// Save to setup slot N = CMD_SAVE_SETUP + N (N = 1..=5).
const CMD_SAVE_SETUP: u32 = 1100;
/// Restore setup slot N = CMD_RESTORE_SETUP + N.
const CMD_RESTORE_SETUP: u32 = 1200;
/// Delay after a mouse release on the desktop before reading icon positions (Explorer finishes the drop).
const SYNC_DELAY_MS: u32 = 400;
const POLL_MS: u32 = 2000;
const UPDATE_FIRST_MS: u32 = 30_000;
const UPDATE_EVERY_MS: u32 = 24 * 60 * 60 * 1000;
/// External request (CLI `sync`) to re-read icon positions.
const WM_APP_SYNC_REQUEST: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 40;
const VERSION: &str = env!("CARGO_PKG_VERSION");

static UPDATED_TO: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Called by the Velopack hook when the app restarts after applying an update.
pub fn set_updated_to(version: String) {
    let _ = UPDATED_TO.set(version);
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("WindowsDesktopOrganizer")
}

/// Gap between groups (from settings; read by `metrics()`).
static SPACING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(engine::DEFAULT_SPACING);
/// Explorer's desktop icon size (read from the desktop view).
static ICON_PX: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(48);

/// Metrics matching the previous Fences look (91 px icon pitch).
pub fn metrics() -> Metrics {
    Metrics {
        icon_cell: Size::new(91, 98),
        title_height: 30,
        padding: 12,
        parked_width: 300,
        spacing: SPACING.load(std::sync::atomic::Ordering::Relaxed),
        icon_px: ICON_PX.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// Folder-view cell size for an icon size (room for two label lines).
pub fn portal_cell(icon_px: i32, m: &Metrics) -> (i32, i32) {
    ((icon_px + 28).max(m.icon_cell.w), icon_px + 50)
}

/// Folder-view list layout: row height and icon size.
pub const LIST_ROW: i32 = 32;
pub const LIST_ICON: i32 = 24;

/// Size grid of a group (resize snapping / "fit to icons").
fn size_grid(g: &wdo_core::model::Group) -> engine::SizeGrid {
    let m = metrics();
    let base = Size::new(2 * m.padding, m.title_height + m.padding);
    match &g.kind {
        GroupKind::Icons => engine::SizeGrid::icons(&m),
        GroupKind::FolderPortal { layout: PortalLayout::List, .. } => {
            engine::SizeGrid { base, cell: Size::new(8, LIST_ROW) }
        }
        GroupKind::FolderPortal { icon_size, .. } => {
            let (cw, ch) = portal_cell(*icon_size as i32, &m);
            engine::SizeGrid { base, cell: Size::new(cw, ch) }
        }
        GroupKind::Note { .. } => engine::SizeGrid { base, cell: Size::new(8, 8) },
    }
}

struct App {
    store: Store,
    doc: Document,
    topo: Topology,
    host: Option<DesktopWindows>,
    /// title HWND -> (group, panel, collapsed)
    panels: HashMap<isize, (GroupId, Panel, bool)>,
    gfx: Rc<GraphicsDevice>,
    tray: Option<TrayIcon>,
    main: HWND,
    settings: Settings,
    updates: update::Shared,
    /// Cached desktop folder view (re-opened after errors / Explorer restarts).
    view: Option<DesktopView>,
    /// Item names (lower-case) and positions at the last sync; `None` before the first sync.
    known: Option<HashSet<String>>,
    last_pos: HashMap<String, Point>,
    last_count: i32,
    /// A display change is being debounced: don't interpret icon moves meanwhile.
    display_pending: bool,
    /// Follow-up passes left after a monitor change; loose icon positions aren't recorded
    /// until they are done (Explorer may still be shuffling icons).
    settle: u8,
    /// Active resize drag.
    resize: Option<ResizeDrag>,
    mcp: Option<McpServer>,
    mcp_rx: Option<std::sync::mpsc::Receiver<UiRequest>>,
    /// Documents to return to for "undo" (latest last), from AI changes and setup restores.
    undo: Vec<(String, Document)>,
    /// Icons following groups that are being moved / resized: panel key -> (members, last rect).
    live: HashMap<isize, (Vec<wdo_platform::desktop::DesktopIcon>, Rect)>,
    /// Desktop icons as of the last sync (indices + positions; for live feedback while dragging).
    icon_cache: Vec<wdo_platform::desktop::DesktopIcon>,
    /// Groups selected with Ctrl+click on their titles (panel keys); they move together.
    selection: HashSet<isize>,
}

#[derive(Debug, Clone, Copy)]
struct ResizeDrag {
    key: isize,
    kind: GripKind,
    start_cursor: POINT,
    start_rect: Rect,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    // Inputs that may arrive while `APP` is borrowed (re-entrancy); consumed by the next handler run.
    static PENDING_DROP: Cell<Option<Point>> = const { Cell::new(None) };
    static PENDING_TITLES: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static PENDING_UPDATE_USER: Cell<bool> = const { Cell::new(false) };
    static TRAY_READD: Cell<bool> = const { Cell::new(false) };
    /// Registered "TaskbarCreated" message id (must be readable while `APP` is borrowed).
    static MSG_TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Messages that arrived while busy and must not be lost (msg, wParam); replayed by TIMER_DEFERRED.
    static DEFERRED: RefCell<Vec<(u32, usize, isize)>> = const { RefCell::new(Vec::new()) };
}

/// Put `text` on the clipboard (best effort).
fn set_clipboard(text: &str) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(h);
                let _ = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// Is the primary (logical left) mouse button held down right now?
fn primary_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    let vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
    (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0
}

fn cursor_pos() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// Visual style of a group's panel (and folder-view settings for portals).
fn panel_style(g: &wdo_core::model::Group) -> PanelStyle {
    let m = metrics();
    let fill = Rgba::from_hex(&g.style.color, g.style.opacity).unwrap_or(Rgba(0.2, 0.2, 0.2, g.style.opacity));
    let portal = match &g.kind {
        GroupKind::FolderPortal { path, sort, show_hidden, icon_size, layout } => {
            let list = *layout == PortalLayout::List;
            Some(PortalConfig {
                folder: PathBuf::from(path),
                sort: *sort,
                show_hidden: *show_hidden,
                cell: if list { (0, LIST_ROW) } else { portal_cell(*icon_size as i32, &m) },
                icon_px: if list { LIST_ICON } else { *icon_size as i32 },
                padding: m.padding,
                title_h: m.title_height,
                list,
            })
        }
        _ => None,
    };
    let note = match &g.kind {
        GroupKind::Note { text, font_size } => Some(NoteStyle { text: text.clone(), font_px: *font_size as f32 }),
        _ => None,
    };
    PanelStyle {
        fill,
        title_fill: lighten(fill, 0.18),
        title: g.title.clone(),
        radius: 8.0,
        title_height: m.title_height,
        portal,
        note,
    }
}

fn lighten(c: Rgba, t: f32) -> Rgba {
    Rgba(c.0 + (1.0 - c.0) * t, c.1 + (1.0 - c.1) * t, c.2 + (1.0 - c.2) * t, c.3)
}

impl App {
    fn rebuild(&mut self) -> Result<()> {
        self.panels.clear(); // Drop destroys the windows
        self.selection.clear();
        self.live.clear();
        let old = std::mem::take(&mut self.topo);
        self.topo = monitors::current_topology().context("reading monitor topology")?;
        let first = old.monitors.is_empty();
        let changed = !first && old.id() != self.topo.id();
        if !first && old != self.topo {
            log_monitor_change(&old, &self.topo);
        }
        let resolved = engine::resolve(&self.doc, &self.topo, &metrics());
        tracing::info!(
            topology = %self.topo.id().short_hash(),
            source = ?resolved.source,
            groups = resolved.groups.len(),
            relocated = resolved.relocated(),
            parked = resolved.groups.iter().filter(|g| g.parked).count(),
            "rebuild"
        );
        if resolved.needs_adopt() {
            // This monitor setup gets its own complete layout: later edits only touch it, and
            // the layouts of other setups (e.g. all monitors connected) stay as they were.
            engine::adopt(&mut self.doc, &self.topo, &resolved);
            self.store.save_document(&self.doc).context("saving the layout for this monitor setup")?;
            tracing::info!(topology = %self.topo.id().short_hash(), "stored the layout for this monitor setup");
        }
        let host = find_desktop_windows(true).context("desktop host (Progman/DefView) not found")?;
        if !host.layered_shell_view {
            tracing::warn!("pre-24H2 desktop layout detected; panels may not render behind icons");
        }
        self.host = Some(host);
        let m = metrics();
        for rg in &resolved.groups {
            let Some(g) = self.doc.group(rg.id) else { continue };
            let mut rect = rg.rect;
            if rg.collapsed {
                rect.h = m.title_height;
            }
            let style = panel_style(g);
            match Panel::create(&self.gfx, &host, rect, &style) {
                Ok(p) => {
                    self.panels.insert(p.title.0 as isize, (g.id, p, rg.collapsed));
                }
                Err(e) => tracing::error!(group = %g.title, error = %e, "creating panel failed"),
            }
        }
        self.view = None;
        self.display_pending = false;
        self.apply_snap();
        // A mouse release from before the change is no user drag onto the new layout.
        PENDING_DROP.with(Cell::take);
        if changed {
            // Old positions belong to the old monitors.
            self.last_pos.clear();
            self.settle = 2;
        }
        let ids: Vec<GroupId> = self.panels.values().map(|(id, _, _)| *id).collect();
        if let Err(e) = self.arrange_icons(&ids) {
            tracing::error!(error = %e, "arranging icons failed");
        }
        if changed && let Err(e) = self.apply_loose_icons() {
            tracing::warn!(error = %e, "restoring loose icon positions failed");
        }
        // Establish the baseline for change detection (nothing counts as "new" yet).
        self.known = None;
        if let Err(e) = self.sync_icons() {
            tracing::warn!(error = %e, "initial icon sync failed");
        }
        if changed {
            unsafe { SetTimer(Some(self.main), TIMER_SETTLE, 3000, None) };
        }
        Ok(())
    }

    /// Debounced display / work-area / DPI change or resume: rebuild when the monitors changed,
    /// otherwise just put icons back in place (no flicker).
    fn refresh_displays(&mut self) -> Result<()> {
        let now = monitors::current_topology().context("reading monitor topology")?;
        if now == self.topo && !self.panels.is_empty() {
            tracing::info!("monitor setup unchanged; re-checking icons");
            self.display_pending = false;
            let ids: Vec<GroupId> = self.panels.values().map(|(id, _, _)| *id).collect();
            self.arrange_icons(&ids)?;
            return self.sync_icons();
        }
        self.rebuild()
    }

    /// Follow-up pass after a monitor change: Explorer may still have moved icons around.
    fn settle_pass(&mut self) -> Result<()> {
        if self.display_pending {
            return Ok(()); // another change is being debounced; its rebuild starts over
        }
        self.settle = self.settle.saturating_sub(1);
        let ids: Vec<GroupId> = self.panels.values().map(|(id, _, _)| *id).collect();
        self.arrange_icons(&ids)?;
        self.apply_loose_icons()?;
        self.sync_icons()?;
        tracing::info!(passes_left = self.settle, "re-checked icon positions after the monitor change");
        if self.settle > 0 {
            unsafe { SetTimer(Some(self.main), TIMER_SETTLE, 5000, None) };
        }
        Ok(())
    }

    /// Loose (ungrouped) icon positions, monitor-relative, for the current topology.
    fn loose_map(&self, icons: &[wdo_platform::desktop::DesktopIcon]) -> BTreeMap<String, IconPlacement> {
        icons
            .iter()
            .filter(|i| self.doc.group_of_item(&i.parsing_name).is_none())
            .filter_map(|i| {
                let m = engine::best_monitor(&self.topo, Rect::new(i.pos.x, i.pos.y, 1, 1))?;
                Some((
                    i.parsing_name.clone(),
                    IconPlacement {
                        monitor: m.key.clone(),
                        pos: Point::new(i.pos.x - m.bounds.x, i.pos.y - m.bounds.y),
                        monitor_size: m.bounds.size(),
                    },
                ))
            })
            .collect()
    }

    /// Remember where loose icons are for this monitor setup (restored when it comes back).
    fn record_loose_icons(&mut self, icons: &[wdo_platform::desktop::DesktopIcon]) {
        if self.settle > 0 {
            return;
        }
        let map = self.loose_map(icons);
        let Some(layout) = self.doc.topologies.get_mut(&self.topo.id()) else { return };
        if layout.loose_icons != map {
            layout.loose_icons = map;
            if let Err(e) = self.store.save_document(&self.doc) {
                tracing::warn!(error = %e, "saving loose icon positions failed");
            }
        }
    }

    /// Snapping of dragged groups (settings + current monitors) for the panel windows.
    fn apply_snap(&self) {
        let ctx = self.settings.snap_panels.then(|| wpanel::SnapContext {
            cfg: engine::SnapConfig::new(self.settings.panel_spacing),
            work_areas: self.topo.monitors.iter().map(|m| m.work_area).collect(),
        });
        wpanel::set_snap(ctx);
    }

    /// Right-click zones (empty space inside icon groups) for the mouse hook.
    fn update_zones(&self, icons: &[wdo_platform::desktop::DesktopIcon], spacing: Option<Point>) {
        let Some(host) = &self.host else { return };
        let m = metrics();
        // Explorer's clickable item area is its icon spacing, not our (wider) cell.
        let (iw, ih) = spacing
            .map(|s| (s.x.clamp(40, m.icon_cell.w), s.y.clamp(40, m.icon_cell.h)))
            .unwrap_or((m.icon_cell.w, m.icon_cell.h));
        let zones = self
            .panels
            .values()
            .filter(|(gid, _, collapsed)| {
                !collapsed && self.doc.group(*gid).is_some_and(|g| g.kind == GroupKind::Icons)
            })
            .map(|(_, p, _)| {
                let r = p.rect();
                let body = (r.x, r.y + m.title_height, r.right(), r.bottom());
                let icons = icons
                    .iter()
                    .filter(|i| {
                        i.pos.x >= body.0 - m.icon_cell.w
                            && i.pos.x < body.2
                            && i.pos.y >= body.1 - m.icon_cell.h
                            && i.pos.y < body.3
                    })
                    .map(|i| {
                        let cx = i.pos.x + m.icon_px / 2;
                        (cx - iw / 2, i.pos.y, cx + iw / 2, i.pos.y + ih)
                    })
                    .collect();
                mousehook::Zone { title: p.title.0 as isize, body, icons }
            })
            .collect();
        tracing::debug!(iw, ih, "right-click zones updated");
        mousehook::set_zones(host.progman.0 as isize, zones);
    }

    fn view(&mut self) -> Result<&DesktopView> {
        if self.view.is_none() {
            let v = DesktopView::open().context("opening desktop view")?;
            if let Ok(px) = v.icon_size()
                && (16..=256).contains(&px)
            {
                ICON_PX.store(px, std::sync::atomic::Ordering::Relaxed);
            }
            self.view = Some(v);
        }
        Ok(self.view.as_ref().expect("just set"))
    }

    fn panel_areas(&self) -> Vec<PanelArea> {
        self.panels
            .values()
            .map(|(gid, p, collapsed)| PanelArea {
                id: *gid,
                rect: p.rect(),
                accepts_icons: self.doc.group(*gid).is_some_and(|g| g.kind == GroupKind::Icons),
                collapsed: *collapsed,
            })
            .collect()
    }

    /// Read icon positions and reconcile group membership (drag in/out/reorder, new items).
    fn sync_icons(&mut self) -> Result<()> {
        if self.display_pending {
            return Ok(());
        }
        let r = self.sync_icons_inner();
        if r.is_err() {
            self.view = None; // stale proxy after an Explorer restart, etc.
        }
        r
    }

    fn sync_icons_inner(&mut self) -> Result<()> {
        // Monitors can change before WM_DISPLAYCHANGE reaches us while Explorer is already
        // moving icons; never read those moves as user edits.
        if let Ok(now) = monitors::current_topology()
            && now != self.topo
            && !self.topo.monitors.is_empty()
        {
            tracing::info!("monitor setup changed; waiting for it to settle before syncing");
            self.display_pending = true;
            unsafe { SetTimer(Some(self.main), TIMER_DISPLAY, DISPLAY_DEBOUNCE_MS, None) };
            return Ok(());
        }
        let drop = PENDING_DROP.with(Cell::take);
        let icons = self.view()?.icons()?;
        let obs: Vec<IconObs> = icons.iter().map(|i| IconObs { name: i.parsing_name.clone(), pos: i.pos }).collect();
        let areas = self.panel_areas();
        let outcome = isync::sync(&mut self.doc, &areas, &obs, self.known.as_ref(), &self.last_pos, drop, &metrics());
        for e in &outcome.events {
            tracing::info!("{e}");
        }
        if !outcome.bounce.is_empty() {
            let moves: Vec<_> = outcome
                .bounce
                .iter()
                .filter_map(|(n, p)| icons.iter().find(|i| i.parsing_name.eq_ignore_ascii_case(n)).map(|i| (i, *p)))
                .collect();
            self.view()?.set_positions(&moves)?;
        }
        if !outcome.displaced.is_empty() {
            self.move_out_from_under_groups(&icons, &outcome.displaced)?;
        }
        if outcome.membership_changed() {
            self.save("change")?;
        }
        if !outcome.changed.is_empty() {
            let ids: Vec<GroupId> = outcome.changed.iter().copied().collect();
            self.arrange_icons(&ids)?;
        }
        // Baseline for the next sync (positions after our own moves).
        let icons = self.view()?.icons()?;
        let spacing = self.view()?.spacing().ok();
        self.update_zones(&icons, spacing);
        self.record_loose_icons(&icons);
        self.icon_cache = icons.clone();
        self.last_count = icons.len() as i32;
        self.known = Some(icons.iter().map(|i| i.parsing_name.to_lowercase()).collect());
        self.last_pos = icons.iter().map(|i| (i.parsing_name.to_lowercase(), i.pos)).collect();
        Ok(())
    }

    /// Loose icons that Explorer put under a group: move them to free desktop cells.
    fn move_out_from_under_groups(
        &mut self,
        icons: &[wdo_platform::desktop::DesktopIcon],
        names: &[String],
    ) -> Result<()> {
        let blocked: Vec<Rect> = self.panels.values().map(|(_, p, _)| p.rect()).collect();
        let mut mons: Vec<_> = self.topo.monitors.iter().collect();
        mons.sort_by_key(|m| !m.primary);
        let areas: Vec<Rect> = mons.iter().map(|m| m.work_area).collect();
        let is_displaced = |n: &str| names.iter().any(|d| d.eq_ignore_ascii_case(n));
        let occupied: Vec<Point> = icons.iter().filter(|i| !is_displaced(&i.parsing_name)).map(|i| i.pos).collect();
        let spots = engine::free_icon_spots(&areas, &blocked, &occupied, names.len(), &metrics());
        let moves: Vec<_> = names
            .iter()
            .filter_map(|n| icons.iter().find(|i| i.parsing_name.eq_ignore_ascii_case(n)))
            .zip(spots)
            .collect();
        tracing::info!(count = moves.len(), of = names.len(), "moved loose icons out from under groups");
        self.view()?.set_positions(&moves)?;
        Ok(())
    }

    /// Cheap periodic check: desktop item count changed (file added/removed) → sync.
    fn poll(&mut self) -> Result<()> {
        if self.display_pending {
            return Ok(());
        }
        let count = match self.view().and_then(|v| Ok(v.item_count()?)) {
            Ok(c) => c,
            Err(e) => {
                self.view = None;
                return Err(e);
            }
        };
        if count != self.last_count {
            tracing::info!(from = self.last_count, to = count, "desktop items changed");
            self.sync_icons()?;
        }
        Ok(())
    }

    /// Position the member icons of `groups` inside their panels.
    fn arrange_icons(&mut self, groups: &[GroupId]) -> Result<()> {
        let r = self.arrange_icons_inner(groups);
        if r.is_err() {
            self.view = None;
        }
        r
    }

    fn arrange_icons_inner(&mut self, groups: &[GroupId]) -> Result<()> {
        let m = metrics();
        let targets: Vec<(GroupId, wdo_core::Rect)> = self
            .panels
            .values()
            .filter(|(gid, _, collapsed)| groups.contains(gid) && !collapsed)
            .map(|(gid, p, _)| (*gid, p.rect()))
            .collect();
        let doc = self.doc.clone();
        let view = self.view()?;
        if view.auto_arrange()? || view.snap_to_grid()? {
            tracing::info!("turning off desktop auto-arrange / align-to-grid");
            view.set_auto_arrange(false)?;
        }
        let icons = view.icons()?;
        let by_name: HashMap<String, &wdo_platform::desktop::DesktopIcon> =
            icons.iter().map(|i| (i.parsing_name.to_lowercase(), i)).collect();
        let mut moves = Vec::new();
        for (gid, rect) in targets {
            let Some(g) = doc.group(gid) else { continue };
            if g.kind != GroupKind::Icons {
                continue;
            }
            let present: Vec<_> = g.items.iter().filter_map(|it| by_name.get(&it.0.to_lowercase()).copied()).collect();
            let slots = engine::icon_slots(rect, present.len(), &m);
            moves.extend(present.into_iter().zip(slots).filter(|(i, s)| i.pos != *s));
        }
        tracing::info!(count = moves.len(), "positioning icons");
        view.set_positions(&moves)?;
        Ok(())
    }

    /// Panels moving together with the dragged title `key`: the whole multi-selection when the
    /// dragged group is part of it, else just `key`.
    fn moving_keys(&self, key: isize) -> Vec<isize> {
        if self.selection.len() > 1 && self.selection.contains(&key) {
            self.selection.iter().copied().filter(|k| self.panels.contains_key(k)).collect()
        } else {
            vec![key]
        }
    }

    fn on_title_moved(&mut self, title: HWND) {
        let key = title.0 as isize;
        let Some((_, p, _)) = self.panels.get(&key) else { return };
        p.follow_title();
        if wpanel::moving_title() != key {
            return; // moved by us (multi-move, MCP), not by the user
        }
        // Selected groups follow the dragged one by the same offset.
        let (now, start) = (p.rect(), p.committed());
        let (dx, dy) = (now.x - start.x, now.y - start.y);
        let keys = self.moving_keys(key);
        for k in &keys {
            if *k != key
                && let Some((_, o, _)) = self.panels.get(k)
            {
                let c = o.committed();
                let _ = o.set_rect(Rect::new(c.x + dx, c.y + dy, c.w, c.h));
            }
        }
        self.live_icons(&keys);
    }

    /// Move the icons of the panels `keys` along with their current (moving / resizing)
    /// rectangles. Uses the icon list from the last sync and posts the positions to Explorer
    /// without waiting (smooth); the drop re-places them through the shell API.
    fn live_icons(&mut self, keys: &[isize]) {
        let m = metrics();
        let mut moves: Vec<(wdo_platform::desktop::DesktopIcon, Point)> = Vec::new();
        for key in keys {
            let Some((gid, p, collapsed)) = self.panels.get(key) else { continue };
            if *collapsed {
                continue;
            }
            let rect = p.rect();
            if !self.live.contains_key(key) {
                let Some(g) = self.doc.group(*gid).filter(|g| g.kind == GroupKind::Icons) else { continue };
                let members: Vec<_> = g
                    .items
                    .iter()
                    .filter_map(|it| self.icon_cache.iter().find(|i| it.matches(&i.parsing_name)).cloned())
                    .collect();
                self.live.insert(*key, (members, Rect::default()));
            }
            let Some((members, last)) = self.live.get_mut(key) else { continue };
            if *last == rect {
                continue;
            }
            *last = rect;
            let slots = engine::icon_slots(rect, members.len(), &m);
            moves.extend(members.iter().cloned().zip(slots));
        }
        if moves.is_empty() {
            return;
        }
        let refs: Vec<_> = moves.iter().map(|(i, p)| (i, *p)).collect();
        if let Ok(v) = self.view() {
            v.post_positions(&refs);
        }
    }

    fn end_live_icons(&mut self) {
        self.live.clear();
    }

    /// Ctrl+click on a title toggles the group in the multi-selection; a plain press on a group
    /// outside the selection (or a click on the desktop, `key` 0) clears it.
    fn on_title_select(&mut self, key: isize, ctrl: bool) {
        if ctrl && self.panels.contains_key(&key) {
            if !self.selection.remove(&key) {
                self.selection.insert(key);
            }
        } else if !self.selection.contains(&key) {
            self.selection.clear();
        }
        for (k, (_, p, _)) in &self.panels {
            p.set_selected(self.selection.contains(k));
        }
    }

    /// End of a multi-selection drag: place the whole block (keeping spacing), or move it back.
    fn drop_selection(&mut self, key: isize, keys: Vec<isize>) -> Result<()> {
        let Some((_, p, _)) = self.panels.get(&key) else { return Ok(()) };
        let (now, start) = (p.rect(), p.committed());
        let (dx, dy) = (now.x - start.x, now.y - start.y);
        let starts: Vec<Rect> = keys.iter().filter_map(|k| self.panels.get(k)).map(|(_, p, _)| p.committed()).collect();
        let others: Vec<Rect> =
            self.panels.iter().filter(|(k, _)| !keys.contains(k)).map(|(_, (_, p, _))| p.rect()).collect();
        let gap = self.settings.panel_spacing;
        let placed = engine::place_block(&starts, dx, dy, |r| self.bounds_for(r), &others, gap);
        let (fx, fy) = placed.unwrap_or((0, 0));
        let mut gids = Vec::new();
        for k in &keys {
            let Some((gid, p, collapsed)) = self.panels.get(k) else { continue };
            let c = p.committed();
            let r = Rect::new(c.x + fx, c.y + fy, c.w, c.h);
            p.set_rect(r)?;
            p.set_committed(r);
            engine::capture_group(&mut self.doc, &self.topo, *gid, r, *collapsed);
            gids.push(*gid);
        }
        if placed.is_none() {
            tracing::info!("multi-move rejected: no free spot");
            if let Some(t) = &self.tray {
                t.notify("No room there", "The groups were moved back. Drop them on a free area of the desktop.");
            }
        } else {
            tracing::info!(groups = keys.len(), dx = fx, dy = fy, "groups moved together");
            self.save("change")?;
        }
        self.arrange_icons(&gids)?;
        self.sync_icons()
    }

    /// Edit a note's text in place.
    pub(super) fn edit_note(&mut self, gid: GroupId) -> Result<()> {
        let Some(g) = self.doc.group(gid).cloned() else { return Ok(()) };
        let GroupKind::Note { text, font_size } = &g.kind else { return Ok(()) };
        let Some(rect) = self.panels.values().find(|(x, _, _)| *x == gid).map(|(_, p, _)| p.rect()) else {
            return Ok(());
        };
        let th = metrics().title_height;
        let body = Rect::new(rect.x, rect.y + th, rect.w, rect.h - th);
        // Opaque version of the note colour over the dark desktop tint.
        let fill = Rgba::from_hex(&g.style.color, g.style.opacity).unwrap_or(Rgba(0.4, 0.4, 0.4, 1.0));
        let mix = |c: f32| ((c * fill.3 + 0.125 * (1.0 - fill.3)) * 255.0).round().clamp(0.0, 255.0) as u32;
        let rgb = (mix(fill.0) << 16) | (mix(fill.1) << 8) | mix(fill.2);
        let Some(new) = wdo_platform::noteedit::edit_note(body, text, rgb, *font_size as i32) else { return Ok(()) };
        if new == *text {
            return Ok(());
        }
        if let Some(g) = self.doc.group_mut(gid)
            && let GroupKind::Note { text, .. } = &mut g.kind
        {
            *text = new;
        }
        tracing::info!(group = %g.title, "note edited");
        self.save("change")?;
        if let (Some(g), Some((_, p, _))) = (self.doc.group(gid), self.panels.values().find(|(x, _, _)| *x == gid)) {
            p.restyle(&panel_style(g))?;
        }
        Ok(())
    }

    /// Work area of the monitor holding most of `r`.
    fn bounds_for(&self, r: Rect) -> Rect {
        engine::best_monitor(&self.topo, r).map(|m| m.work_area).unwrap_or(r)
    }

    /// Rectangles of all other visible panels.
    fn other_rects(&self, key: isize) -> Vec<Rect> {
        self.panels.iter().filter(|(k, _)| **k != key).map(|(_, (_, p, _))| p.rect()).collect()
    }

    fn on_title_dropped(&mut self, title: HWND) -> Result<()> {
        let key = title.0 as isize;
        self.end_live_icons();
        let keys = self.moving_keys(key);
        if keys.len() > 1 {
            return self.drop_selection(key, keys);
        }
        let Some((gid, p, collapsed)) = self.panels.get(&key) else { return Ok(()) };
        let (gid, mut rect, collapsed) = (*gid, p.rect(), *collapsed);
        // Keep groups on-screen (inside the work area), never overlapping and `spacing` apart:
        // a drop too close to another group moves to the nearest free (tidy) spot.
        let bounds = self.bounds_for(rect);
        rect = rect.clamp_into(&bounds);
        let gap = self.settings.panel_spacing;
        let others = self.other_rects(key);
        if !engine::spaced_ok(rect, bounds, &others, gap) {
            match engine::nearest_free(rect, bounds, &others, gap) {
                Some(free) => {
                    tracing::info!(x = free.x, y = free.y, "drop adjusted to keep the group spacing");
                    rect = free;
                }
                None => {
                    let back = p.committed();
                    p.set_rect(back)?;
                    tracing::info!("move rejected: no free spot");
                    if let Some(t) = &self.tray {
                        t.notify("No room there", "The group was moved back. Drop it on a free area of the desktop.");
                    }
                    return Ok(());
                }
            }
        }
        p.set_rect(rect)?;
        p.set_committed(rect);
        engine::capture_group(&mut self.doc, &self.topo, gid, rect, collapsed);
        self.save("change")?;
        self.arrange_icons(&[gid])?;
        self.sync_icons()
    }

    fn on_resize_begin(&mut self, grip: HWND) {
        let found = self.panels.iter().find_map(|(k, (_, p, _))| p.grip_kind(grip).map(|kind| (*k, kind, p.rect())));
        if let Some((key, kind, start_rect)) = found {
            tracing::debug!(?kind, "resize begin");
            self.resize = Some(ResizeDrag { key, kind, start_cursor: cursor_pos(), start_rect });
            unsafe { SetTimer(Some(self.main), TIMER_RESIZE, 15, None) };
        }
    }

    fn resize_candidate(&self, d: &ResizeDrag) -> Rect {
        let c = cursor_pos();
        let others = self.other_rects(d.key);
        let group = self.panels.get(&d.key).and_then(|(gid, _, _)| self.doc.group(*gid));
        let grid = group.filter(|_| self.settings.snap_panels).map(size_grid);
        // Icon groups never get smaller than their icons need (folder views scroll instead).
        let contain = group.filter(|g| g.kind == GroupKind::Icons).map(|g| (size_grid(g), g.items.len()));
        let limits = engine::ResizeLimits {
            min: engine::min_panel_size(&metrics()),
            bounds: self.bounds_for(d.start_rect),
            others: &others,
            gap: self.settings.panel_spacing,
            grid,
            contain,
        };
        engine::constrain_resize(
            d.start_rect,
            d.kind.moves_right(),
            d.kind.moves_bottom(),
            c.x - d.start_cursor.x,
            c.y - d.start_cursor.y,
            &limits,
        )
    }

    fn on_resizing(&mut self) -> Result<()> {
        let Some(d) = self.resize else { return Ok(()) };
        let r = self.resize_candidate(&d);
        if let Some((_, p, _)) = self.panels.get(&d.key) {
            p.set_rect(r)?;
        }
        self.live_icons(&[d.key]);
        Ok(())
    }

    fn on_resize_end(&mut self) -> Result<()> {
        let Some(d) = self.resize.take() else { return Ok(()) };
        self.end_live_icons();
        let r = self.resize_candidate(&d);
        let Some((gid, p, collapsed)) = self.panels.get(&d.key) else { return Ok(()) };
        let (gid, collapsed) = (*gid, *collapsed);
        p.set_rect(r)?;
        p.set_committed(r);
        if r == d.start_rect {
            return Ok(());
        }
        tracing::info!(group = %gid, w = r.w, h = r.h, "group resized");
        engine::capture_group(&mut self.doc, &self.topo, gid, r, collapsed);
        self.save("change")?;
        self.arrange_icons(&[gid])?;
        self.sync_icons()
    }

    /// Copy of the document with the current positions of loose desktop icons recorded for the
    /// current monitor setup (so a saved setup restores them too).
    fn snapshot_with_loose_icons(&mut self) -> Result<Document> {
        let mut doc = self.doc.clone();
        let icons = self.view()?.icons()?;
        let map = self.loose_map(&icons);
        let topo = self.topo.clone();
        engine::layout_entry(&mut doc, &topo).loose_icons = map;
        Ok(doc)
    }

    /// Move loose icons to the positions stored for the current monitor setup.
    fn apply_loose_icons(&mut self) -> Result<()> {
        let Some(layout) = self.doc.topologies.get(&self.topo.id()) else { return Ok(()) };
        if layout.loose_icons.is_empty() {
            return Ok(());
        }
        let wanted: Vec<(String, Point)> = layout
            .loose_icons
            .iter()
            .filter(|(name, _)| self.doc.group_of_item(name).is_none())
            .filter_map(|(name, pl)| {
                let m = self.topo.monitor(&pl.monitor)?;
                let x = pl.pos.x * m.bounds.w / pl.monitor_size.w.max(1);
                let y = pl.pos.y * m.bounds.h / pl.monitor_size.h.max(1);
                Some((name.to_lowercase(), Point::new(m.bounds.x + x, m.bounds.y + y)))
            })
            .collect();
        let view = self.view()?;
        let icons = view.icons()?;
        let moves: Vec<_> = icons
            .iter()
            .filter_map(|i| {
                let key = i.parsing_name.to_lowercase();
                wanted.iter().find(|(n, _)| *n == key).map(|(_, p)| (i, *p)).filter(|(i, p)| i.pos != *p)
            })
            .collect();
        view.set_positions(&moves)?;
        Ok(())
    }

    fn save_setup(&mut self, slot: usize, label: Option<String>) -> Result<setups::SlotMeta> {
        let doc = self.snapshot_with_loose_icons()?;
        let meta = setups::save(&self.store, slot, &doc, label)?;
        tracing::info!(slot, "setup saved");
        Ok(meta)
    }

    fn restore_setup(&mut self, slot: usize) -> Result<()> {
        let doc = setups::load(&self.store, slot)?;
        let current = self.snapshot_with_loose_icons()?;
        self.store.backup(&current, "pre-restore")?;
        self.push_undo(format!("restore of setup {slot}"), current);
        self.doc = doc;
        self.save("restore")?;
        self.rebuild()?;
        self.apply_loose_icons()?;
        self.known = None;
        self.sync_icons()?;
        tracing::info!(slot, "setup restored");
        Ok(())
    }

    fn push_undo(&mut self, what: String, doc: Document) {
        self.undo.push((what, doc));
        if self.undo.len() > 20 {
            self.undo.remove(0);
        }
    }

    /// Replace the document (and loose icon positions) with `doc` and redraw everything.
    fn replace_document(&mut self, doc: Document, reason: &str) -> Result<()> {
        self.doc = doc;
        self.save(reason)?;
        self.rebuild()?;
        self.apply_loose_icons()?;
        self.known = None;
        self.sync_icons()
    }

    fn undo_last(&mut self) -> Result<String> {
        let Some((what, doc)) = self.undo.pop() else { anyhow::bail!("nothing to undo") };
        self.replace_document(doc, "undo")?;
        tracing::info!(%what, "undone");
        Ok(what)
    }

    fn start_mcp(&mut self) -> Result<()> {
        let (bridge, rx) = mcp::Bridge::new(self.main);
        let server = McpServer::start(self.settings.mcp_port, bridge)?;
        tracing::info!(url = %server.url(), "MCP server on");
        self.mcp = Some(server);
        self.mcp_rx = Some(rx);
        Ok(())
    }

    fn toggle_mcp(&mut self) -> Result<()> {
        if self.mcp.take().is_some() {
            self.mcp_rx = None;
            self.settings.mcp_enabled = false;
            self.settings.save(&data_dir())?;
            tracing::info!("MCP server off");
            if let Some(t) = &self.tray {
                t.notify("AI access (MCP) turned off", "AI assistants can no longer change the desktop.");
            }
            return Ok(());
        }
        self.start_mcp()?;
        self.settings.mcp_enabled = true;
        self.settings.save(&data_dir())?;
        let url = self.mcp.as_ref().map(|m| m.url()).unwrap_or_default();
        set_clipboard(&url);
        if let Some(t) = &self.tray {
            t.notify("AI access (MCP) turned on", &format!("{url}\n(copied to the clipboard)"));
        }
        Ok(())
    }

    fn desktop_items(&mut self) -> Result<Vec<DesktopItem>> {
        Ok(self
            .view()?
            .icons()?
            .into_iter()
            .map(|i| DesktopItem { display_name: i.display_name, path: i.parsing_name })
            .collect())
    }

    fn layout_json(&mut self) -> Result<serde_json::Value> {
        use serde_json::json;
        let items = self.desktop_items()?;
        let name_of = |path: &str| {
            items
                .iter()
                .find(|i| i.path.eq_ignore_ascii_case(path))
                .map(|i| i.display_name.clone())
                .unwrap_or_else(|| wdo_core::ItemRef::new(path.to_string()).short_name().to_string())
        };
        let rel = |r: Rect, m: &wdo_core::monitor::MonitorDescriptor| json!({"x": r.x - m.bounds.x, "y": r.y - m.bounds.y, "w": r.w, "h": r.h});
        let monitors: Vec<_> = self
            .topo
            .monitors
            .iter()
            .map(|m| {
                json!({
                    "name": if m.friendly_name.is_empty() { m.gdi_name.clone() } else { m.friendly_name.clone() },
                    "id": m.key.edid_id().unwrap_or_default(),
                    "primary": m.primary,
                    "size": {"w": m.bounds.w, "h": m.bounds.h},
                    "usable_area": rel(m.work_area, m),
                    "dpi_scale_percent": m.dpi * 100 / 96,
                })
            })
            .collect();
        let resolved = engine::resolve(&self.doc, &self.topo, &metrics());
        let groups: Vec<_> = self
            .doc
            .groups
            .iter()
            .map(|g| {
                let rg = resolved.groups.iter().find(|r| r.id == g.id);
                let mon = rg.and_then(|r| self.topo.monitor(&r.monitor));
                json!({
                    "id": g.id.to_string(),
                    "title": g.title,
                    "type": match &g.kind {
                        GroupKind::Icons => json!("icons"),
                        GroupKind::FolderPortal { path, sort, show_hidden, icon_size, layout } => json!({"folder_portal": path, "sort": sort, "show_hidden": show_hidden, "icon_size": icon_size, "layout": layout}),
                        GroupKind::Note { text, font_size } => json!({"note": text, "font_size": font_size}),
                    },
                    "color": g.style.color,
                    "opacity": g.style.opacity,
                    "monitor": mon.map(|m| if m.friendly_name.is_empty() { m.gdi_name.clone() } else { m.friendly_name.clone() }),
                    "rect": match (rg, mon) { (Some(r), Some(m)) => rel(r.rect, m), _ => json!(null) },
                    "collapsed": rg.is_some_and(|r| r.collapsed),
                    "receives_new_files": g.default_for_new_items,
                    "icons": g.items.iter().map(|i| name_of(&i.0)).collect::<Vec<_>>(),
                })
            })
            .collect();
        let loose: Vec<_> = items
            .iter()
            .filter(|i| self.doc.group_of_item(&i.path).is_none())
            .map(|i| i.display_name.clone())
            .collect();
        let m = metrics();
        let min = engine::min_panel_size(&m);
        let setups: Vec<_> =
            setups::list(&self.store).into_iter().map(|(n, s)| json!({"slot": n, "saved": s.summary()})).collect();
        Ok(json!({
            "coordinates": "group rects are physical pixels relative to the monitor's top-left corner",
            "metrics": {"icon_cell": {"w": m.icon_cell.w, "h": m.icon_cell.h}, "title_height": m.title_height,
                        "padding": m.padding, "min_group": {"w": min.w, "h": min.h},
                        "group_spacing": m.spacing,
                        "note": "icon group size for C columns x R rows = (2*padding + C*icon_cell.w) x (title_height + 2*padding + R*icon_cell.h); keep group_spacing px between groups"},
            "monitors": monitors,
            "groups": groups,
            "loose_icons": loose,
            "saved_setups": setups,
            "undo_available": !self.undo.is_empty(),
        }))
    }

    fn handle_mcp(&mut self, op: UiOp) -> Result<serde_json::Value> {
        use serde_json::json;
        match op {
            UiOp::GetLayout => self.layout_json(),
            UiOp::Apply { ops: changes, dry_run } => {
                let items = self.desktop_items()?;
                let mut doc = self.doc.clone();
                let report = ops::apply(&mut doc, &self.topo, &items, &changes, &metrics())
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                if dry_run {
                    return Ok(
                        json!({"dry_run": true, "valid": true, "would_apply": report.applied, "warnings": report.warnings}),
                    );
                }
                let before = self.snapshot_with_loose_icons()?;
                self.store.backup(&before, "pre-ai")?;
                self.push_undo(format!("AI change ({} edits)", changes.len()), before);
                tracing::info!(edits = changes.len(), "applying AI changes");
                self.replace_document(doc, "ai")?;
                Ok(
                    json!({"applied": report.applied, "warnings": report.warnings, "undo": "call undo_last_change to revert"}),
                )
            }
            UiOp::ListSetups => Ok(json!(
                setups::list(&self.store)
                    .into_iter()
                    .map(|(n, s)| json!({"slot": n, "summary": s.summary(), "saved": s}))
                    .collect::<Vec<_>>()
            )),
            UiOp::SaveSetup { slot, label } => {
                let slot = match slot {
                    Some(s) => s,
                    None => setups::next_free(&self.store).context("all setup numbers are in use")?,
                };
                let m = self.save_setup(slot, label)?;
                Ok(json!({"saved": slot, "summary": m.summary()}))
            }
            UiOp::DeleteSetup { slot } => {
                setups::delete(&self.store, slot)?;
                tracing::info!(slot, "setup deleted");
                Ok(json!({"deleted": slot}))
            }
            UiOp::RestoreSetup { slot } => {
                self.restore_setup(slot)?;
                Ok(json!({"restored": slot}))
            }
            UiOp::Undo => {
                let what = self.undo_last()?;
                Ok(json!({"undone": what}))
            }
        }
    }

    fn process_mcp(&mut self) -> Result<()> {
        loop {
            let Some(req) = self.mcp_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else { return Ok(()) };
            let op_name = format!("{:?}", req.op).split([' ', '{']).next().unwrap_or_default().to_string();
            let res = self.handle_mcp(req.op).map_err(|e| format!("{e:#}"));
            match &res {
                Ok(_) => tracing::info!(op = %op_name, "MCP request done"),
                Err(e) => tracing::warn!(op = %op_name, error = %e, "MCP request failed"),
            }
            let _ = req.reply.send(res);
        }
    }

    /// Where tray-created groups go: the middle of the monitor the cursor is on.
    fn tray_target(&self) -> POINT {
        let c = cursor_pos();
        engine::best_monitor(&self.topo, Rect::new(c.x, c.y, 1, 1))
            .map(|m| POINT { x: m.work_area.x + m.work_area.w / 3, y: m.work_area.y + m.work_area.h / 3 })
            .unwrap_or(c)
    }

    fn confirm(&self, title: &str, text: &str) -> bool {
        wdo_platform::dialogs::confirm(title, text, "Yes", "No")
    }

    fn tray_menu(&mut self, anchor: POINT) {
        let header = format!("Windows Desktop Organizer {VERSION}");
        let ready = self.updates.lock().unwrap().ready_version().map(str::to_string);
        let install_label = ready.as_ref().map(|v| format!("Install update {v} and restart"));
        let installed = autostart::is_installed_build();
        let mut items = vec![MenuItem::disabled(&header), MenuItem::Separator];
        if let Some(l) = &install_label {
            items.push(MenuItem::item(CMD_UPDATE_APPLY, l));
            items.push(MenuItem::Separator);
        }
        let sel_n = self.view().ok().and_then(|v| v.selected().ok()).map(|v| v.len()).unwrap_or(0);
        let new_label =
            if sel_n > 0 { format!("New group from {sel_n} selected icons") } else { "New group".to_string() };
        let group_titles: Vec<String> = self.doc.groups.iter().map(|g| g.title.clone()).collect();
        items.push(MenuItem::item(CMD_NEW_GROUP, &new_label));
        items.push(MenuItem::item(CMD_NEW_PORTAL, "New folder view…"));
        items.push(MenuItem::item(CMD_NEW_NOTE, "New note"));
        items.push(MenuItem::Submenu {
            label: "Edit group",
            items: group_titles.iter().enumerate().map(|(i, t)| MenuItem::item(CMD_EDIT_GROUP + i as u32, t)).collect(),
        });
        items.push(MenuItem::Separator);
        let slots = setups::list(&self.store);
        let labels: Vec<(usize, String)> = slots.iter().map(|(n, m)| (*n, format!("{n} · {}", m.summary()))).collect();
        let setup_items = |base: u32| -> Vec<MenuItem<'_>> {
            if labels.is_empty() {
                vec![MenuItem::disabled("No saved setups yet")]
            } else {
                labels.iter().map(|(n, l)| MenuItem::item(base + *n as u32, l)).collect()
            }
        };
        let mut save_items = vec![MenuItem::item(CMD_NEW_SETUP, "As new setup…")];
        if !labels.is_empty() {
            save_items.push(MenuItem::Separator);
            save_items.push(MenuItem::disabled("Replace:"));
            save_items.extend(setup_items(CMD_SAVE_SETUP));
        }
        items.push(MenuItem::Submenu { label: "Save current setup", items: save_items });
        items.push(MenuItem::Submenu { label: "Restore setup", items: setup_items(CMD_RESTORE_SETUP) });
        if !labels.is_empty() {
            items.push(MenuItem::Submenu {
                label: "Manage setups",
                items: vec![
                    MenuItem::Submenu { label: "Rename", items: setup_items(CMD_RENAME_SETUP) },
                    MenuItem::Submenu { label: "Delete", items: setup_items(CMD_DELETE_SETUP) },
                ],
            });
        }
        let undo_label = self.undo.last().map(|(w, _)| format!("Undo {w}"));
        items.push(match &undo_label {
            Some(l) => MenuItem::item(CMD_UNDO, l),
            None => MenuItem::disabled("Undo"),
        });
        items.push(MenuItem::Separator);
        let mcp_url = self.mcp.as_ref().map(|m| m.url());
        items.push(MenuItem::check(CMD_MCP_TOGGLE, "AI access (MCP server)", mcp_url.is_some()));
        let copy_label = mcp_url.as_ref().map(|u| format!("Copy MCP address ({u})"));
        if let Some(l) = &copy_label {
            items.push(MenuItem::item(CMD_MCP_COPY, l));
        }
        items.push(MenuItem::Separator);
        let app_mode = self.settings.appearance();
        let spacing_labels: Vec<String> = SPACINGS.iter().map(|s| format!("{s} px")).collect();
        items.push(MenuItem::Submenu {
            label: "Appearance",
            items: vec![
                MenuItem::disabled("Menus and dialogs"),
                MenuItem::check(CMD_THEME_BASE, "Dark", app_mode == Appearance::Dark),
                MenuItem::check(CMD_THEME_BASE + 1, "Follow Windows", app_mode == Appearance::System),
                MenuItem::check(CMD_THEME_BASE + 2, "Light", app_mode == Appearance::Light),
                MenuItem::Separator,
                MenuItem::Submenu {
                    label: "Space between groups",
                    items: SPACINGS
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            MenuItem::check(
                                CMD_SPACING_BASE + i as u32,
                                &spacing_labels[i],
                                *s == self.settings.panel_spacing,
                            )
                        })
                        .collect(),
                },
                MenuItem::check(CMD_SNAP, "Snap groups when moving and resizing", self.settings.snap_panels),
            ],
        });
        items.push(MenuItem::item(CMD_REARRANGE, "Re-arrange icons"));
        items.push(MenuItem::item(CMD_OPEN_DATA, "Open data folder"));
        items.push(MenuItem::Separator);
        items.push(MenuItem::check(CMD_AUTOSTART, "Start with Windows", autostart::is_enabled()));
        if installed {
            items.push(MenuItem::item(CMD_UPDATE_CHECK, "Check for updates"));
        }
        items.push(MenuItem::Separator);
        items.push(MenuItem::item(CMD_ABOUT, "About…"));
        items.push(MenuItem::item(CMD_QUIT, "Quit"));
        let cmd = tray::show_menu(self.main, Some(anchor), &items);
        let slot_summary = |n: usize| slots.iter().find(|(s, _)| *s == n).map(|(_, m)| m.summary()).unwrap_or_default();
        let result: Result<()> = match cmd {
            CMD_ABOUT => {
                show_about(self.main);
                Ok(())
            }
            CMD_QUIT => {
                unsafe {
                    let _ = PostMessageW(Some(self.main), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                Ok(())
            }
            CMD_AUTOSTART => self.toggle_autostart(),
            CMD_UPDATE_CHECK => {
                update::check_async(&self.updates, self.main, true);
                Ok(())
            }
            CMD_UPDATE_APPLY => self.apply_update(),
            CMD_REARRANGE => {
                let ids: Vec<GroupId> = self.panels.values().map(|(id, _, _)| *id).collect();
                self.arrange_icons(&ids).and_then(|_| self.sync_icons())
            }
            CMD_MCP_TOGGLE => self.toggle_mcp(),
            c if (CMD_THEME_BASE..CMD_THEME_BASE + 3).contains(&c) => {
                self.settings.appearance = ["dark", "system", "light"][(c - CMD_THEME_BASE) as usize].into();
                wdo_platform::theme::apply(self.settings.appearance(), Some(self.main));
                self.settings.save(&data_dir()).context("saving settings")
            }
            c if (CMD_SPACING_BASE..CMD_SPACING_BASE + SPACINGS.len() as u32).contains(&c) => {
                self.settings.panel_spacing = SPACINGS[(c - CMD_SPACING_BASE) as usize];
                SPACING.store(self.settings.panel_spacing, std::sync::atomic::Ordering::Relaxed);
                self.apply_snap();
                self.settings.save(&data_dir()).context("saving settings")
            }
            CMD_SNAP => {
                self.settings.snap_panels = !self.settings.snap_panels;
                self.apply_snap();
                self.settings.save(&data_dir()).context("saving settings")
            }
            CMD_NEW_GROUP => {
                let c = self.tray_target();
                self.new_group(c)
            }
            CMD_NEW_PORTAL => {
                let c = self.tray_target();
                self.new_folder_view(c)
            }
            CMD_NEW_NOTE => {
                let c = self.tray_target();
                self.new_note(c)
            }
            c if (CMD_EDIT_GROUP..CMD_EDIT_GROUP + 1000).contains(&c) => {
                match self.doc.groups.get((c - CMD_EDIT_GROUP) as usize).map(|g| g.id) {
                    Some(gid) => self.group_menu(gid, cursor_pos()),
                    None => Ok(()),
                }
            }
            CMD_MCP_COPY => {
                if let Some(u) = &mcp_url {
                    set_clipboard(u);
                }
                Ok(())
            }
            CMD_UNDO => self.undo_last().map(|w| {
                if let Some(t) = &self.tray {
                    t.notify("Undone", &w);
                }
            }),
            CMD_OPEN_DATA => {
                let _ = std::process::Command::new("explorer.exe").arg(data_dir()).spawn();
                Ok(())
            }
            CMD_NEW_SETUP => match setups::next_free(&self.store) {
                None => {
                    if let Some(t) = &self.tray {
                        t.notify("No free setup number", "Delete a setup you no longer need first.");
                    }
                    Ok(())
                }
                Some(slot) => match wdo_platform::dialogs::prompt_text(
                    "Save setup",
                    &format!("Name for setup {slot} (optional), e.g. \"Work\" or \"Laptop only\":"),
                    "",
                ) {
                    Some(name) => self.save_setup(slot, Some(name)).map(|m| {
                        if let Some(t) = &self.tray {
                            t.notify(&format!("Saved as setup {slot}"), &m.summary());
                        }
                    }),
                    None => Ok(()),
                },
            },
            c if c > CMD_SAVE_SETUP && c <= CMD_SAVE_SETUP + setups::MAX_SLOTS as u32 => {
                let slot = (c - CMD_SAVE_SETUP) as usize;
                let summary = slot_summary(slot);
                if self
                    .confirm("Replace saved setup", &format!("Replace setup {slot} ({summary}) with the current one?"))
                {
                    self.save_setup(slot, None).map(|m| {
                        if let Some(t) = &self.tray {
                            t.notify(&format!("Setup {slot} replaced"), &m.summary());
                        }
                    })
                } else {
                    Ok(())
                }
            }
            c if c > CMD_RESTORE_SETUP && c <= CMD_RESTORE_SETUP + setups::MAX_SLOTS as u32 => {
                let slot = (c - CMD_RESTORE_SETUP) as usize;
                let summary = slot_summary(slot);
                if self.confirm(
                    "Restore saved setup",
                    &format!(
                        "Restore setup {slot} ({summary})?\n\nAll groups and icon positions are replaced. The current setup is backed up first."
                    ),
                ) {
                    self.restore_setup(slot)
                } else {
                    Ok(())
                }
            }
            c if c > CMD_RENAME_SETUP && c <= CMD_RENAME_SETUP + setups::MAX_SLOTS as u32 => {
                let slot = (c - CMD_RENAME_SETUP) as usize;
                let old = slots.iter().find(|(n, _)| *n == slot).and_then(|(_, m)| m.label.clone()).unwrap_or_default();
                match wdo_platform::dialogs::prompt_text("Rename setup", &format!("Name for setup {slot}:"), &old) {
                    Some(name) => setups::rename(&self.store, slot, Some(name)).map(|_| ()),
                    None => Ok(()),
                }
            }
            c if c > CMD_DELETE_SETUP && c <= CMD_DELETE_SETUP + setups::MAX_SLOTS as u32 => {
                let slot = (c - CMD_DELETE_SETUP) as usize;
                let summary = slot_summary(slot);
                if self.confirm(
                    "Delete saved setup",
                    &format!("Delete setup {slot} ({summary})?\n\nThis can't be undone."),
                ) {
                    setups::delete(&self.store, slot).map(|_| tracing::info!(slot, "setup deleted"))
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::error!(error = %format!("{e:#}"), "tray command failed");
        }
    }

    fn toggle_autostart(&mut self) -> Result<()> {
        if autostart::is_enabled() {
            autostart::disable()?;
            tracing::info!("autostart disabled");
        } else {
            let target = autostart::launch_target().context("locating executable")?;
            autostart::enable(&target)?;
            tracing::info!(target = %target.display(), "autostart enabled");
        }
        self.settings.autostart_initialized = true;
        self.settings.save(&data_dir())?;
        Ok(())
    }

    fn on_update_result(&mut self, user: bool) {
        let state = self.updates.lock().unwrap().clone();
        match &state {
            UpdateState::Ready(i) => {
                tracing::info!(version = %i.TargetFullRelease.Version, "update downloaded and ready")
            }
            UpdateState::UpToDate => tracing::info!("no update available"),
            UpdateState::Failed(e) => tracing::warn!(error = %e, "update check failed"),
            _ => {}
        }
        let Some(tray) = &self.tray else { return };
        match state {
            UpdateState::Ready(info) => tray.notify(
                "Update ready",
                &format!(
                    "Version {} is downloaded. Choose \"Install update\" in the tray menu to restart into it.",
                    info.TargetFullRelease.Version
                ),
            ),
            UpdateState::UpToDate if user => tray.notify("No update", &format!("{VERSION} is the latest version.")),
            UpdateState::Failed(e) if user => tray.notify("Update check failed", &e),
            UpdateState::NotInstalled if user => {
                tray.notify("Updates unavailable", "This copy is not installed with the setup program.")
            }
            _ => {}
        }
    }

    fn apply_update(&mut self) -> Result<()> {
        let info = match &*self.updates.lock().unwrap() {
            UpdateState::Ready(i) => i.clone(),
            _ => return Ok(()),
        };
        tracing::info!(version = %info.TargetFullRelease.Version, "applying update and restarting");
        self.save("pre-update")?;
        update::apply_and_restart(&info)?;
        unsafe {
            let _ = PostMessageW(Some(self.main), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        Ok(())
    }

    fn save(&mut self, reason: &str) -> Result<()> {
        self.store.save_document(&self.doc)?;
        if reason == "change" {
            // Frequent small edits: one automatic backup per 10 minutes is plenty.
            self.store.backup_throttled(&self.doc, reason, time::Duration::minutes(10))?;
        } else {
            self.store.backup(&self.doc, reason)?;
        }
        self.store.prune_backups(Retention::default())?;
        Ok(())
    }
}

/// Run `f` with the app. Returns false if the app is busy (re-entrant call); callers then retry.
fn with_app(f: impl FnOnce(&mut App) -> Result<()>) -> bool {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(app) = guard.as_mut()
                && let Err(e) = f(app)
            {
                tracing::error!(error = %format!("{e:#}"), "handler failed");
            }
            true
        }
        Err(_) => false,
    })
}

/// Run `f`, or re-arm `timer` to try again shortly if the app is busy.
fn with_app_or_retry(hwnd: HWND, timer: usize, f: impl FnOnce(&mut App) -> Result<()>) {
    if !with_app(f) {
        tracing::debug!(timer, "app busy; retrying");
        unsafe { SetTimer(Some(hwnd), timer, RETRY_MS, None) };
    }
}

/// A left-button release somewhere: if it was on the desktop, sync icons shortly.
fn on_mouse_up(hwnd: HWND, pt: POINT) {
    let hit = unsafe { WindowFromPoint(pt) };
    let cls = class_name(hit);
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    let progman = unsafe { FindWindowW(w!("Progman"), PCWSTR::null()).ok() };
    // Releases on our own title strips / resize grips end a group move/resize, not an icon drag.
    let on_desktop = matches!(cls.as_str(), "SysListView32" | "SHELLDLL_DefView") && Some(root) == progman;
    if on_desktop {
        // A click on the desktop ends a group multi-selection (Ctrl keeps it).
        let ctrl = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) } < 0;
        if !ctrl {
            DEFERRED.with(|d| d.borrow_mut().push((WM_APP_TITLE_SELECT, 0, 0)));
            unsafe { SetTimer(Some(hwnd), TIMER_DEFERRED, 1, None) };
        }
        PENDING_DROP.with(|c| c.set(Some(Point::new(pt.x, pt.y))));
        unsafe { SetTimer(Some(hwnd), TIMER_SYNC, SYNC_DELAY_MS, None) };
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tbc = MSG_TASKBAR_CREATED.with(Cell::get);
    if let Some(r) = portal::forward_menu_msg(msg, wp, lp) {
        return r;
    }
    match msg {
        mousehook::WM_APP_MOUSE_WHEEL => {
            wpanel::wheel_at(wpanel::unpack_point(lp), wp.0 as isize as i32);
            return LRESULT(0);
        }
        WM_APP_PORTAL_CHANGED => {
            wpanel::refresh_portal(HWND(wp.0 as *mut _));
            return LRESULT(0);
        }
        portal::WM_APP_THUMBS_READY => {
            wpanel::deliver_thumbnails();
            return LRESULT(0);
        }
        WM_APP_TITLE_MOVED => {
            APP.with(|a| {
                if let Ok(mut g) = a.try_borrow_mut()
                    && let Some(app) = g.as_mut()
                {
                    app.on_title_moved(HWND(wp.0 as *mut _));
                }
            });
            return LRESULT(0);
        }
        WM_APP_RESIZE_BEGIN | WM_APP_GROUP_MENU | WM_APP_TITLE_RENAME | WM_APP_TITLE_SELECT | WM_APP_NOTE_EDIT => {
            DEFERRED.with(|d| d.borrow_mut().push((msg, wp.0, lp.0)));
            unsafe { SetTimer(Some(hwnd), TIMER_DEFERRED, 1, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_RESIZE => {
            if primary_button_down() {
                let _ = with_app(|app| app.on_resizing()); // skipped when busy; next tick catches up
            } else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), wp.0);
                }
                with_app_or_retry(hwnd, TIMER_DEFERRED, |app| app.on_resize_end());
            }
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_DEFERRED => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_DEFERRED, |app| {
                let queue: Vec<(u32, usize, isize)> = DEFERRED.with(|d| std::mem::take(&mut *d.borrow_mut()));
                for (m, w, l) in queue {
                    let h = HWND(w as *mut _);
                    match m {
                        WM_APP_RESIZE_BEGIN => app.on_resize_begin(h),
                        WM_APP_GROUP_MENU => {
                            if let Some(gid) = app.gid_for_title(h) {
                                app.group_menu(gid, wpanel::unpack_point(LPARAM(l)))?;
                            }
                        }
                        WM_APP_TITLE_RENAME => {
                            if let Some(gid) = app.gid_for_title(h) {
                                app.rename_group(gid)?;
                            }
                        }
                        WM_APP_TITLE_SELECT => app.on_title_select(w as isize, l != 0),
                        WM_APP_NOTE_EDIT => {
                            if let Some(gid) = app.gid_for_title(h) {
                                app.edit_note(gid)?;
                            }
                        }
                        _ => {}
                    }
                }
                Ok(())
            });
            return LRESULT(0);
        }
        WM_APP_MCP => {
            unsafe { SetTimer(Some(hwnd), TIMER_MCP, 1, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_MCP => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_MCP, |app| app.process_mcp());
            return LRESULT(0);
        }
        WM_APP_TITLE_DROPPED => {
            PENDING_TITLES.with(|v| v.borrow_mut().push(wp.0 as isize));
            unsafe { SetTimer(Some(hwnd), TIMER_TITLE_DROPPED, 10, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_TITLE_DROPPED => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_TITLE_DROPPED, |app| {
                let titles: Vec<isize> = PENDING_TITLES.with(|v| std::mem::take(&mut *v.borrow_mut()));
                for t in titles {
                    app.on_title_dropped(HWND(t as *mut _))?;
                }
                Ok(())
            });
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            if tray::wants_menu(lp) {
                let anchor = tray::anchor(wp);
                if !with_app(|app| {
                    app.tray_menu(anchor);
                    Ok(())
                }) {
                    tracing::debug!("tray click while busy ignored");
                }
            }
            return LRESULT(0);
        }
        mousehook::WM_APP_MOUSE_UP => {
            on_mouse_up(hwnd, POINT { x: wp.0 as isize as i32, y: lp.0 as i32 });
            return LRESULT(0);
        }
        WM_APP_UPDATE => {
            if wp.0 == 1 {
                PENDING_UPDATE_USER.with(|c| c.set(true));
            }
            unsafe { SetTimer(Some(hwnd), TIMER_UPDATE_RESULT, 10, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_UPDATE_RESULT => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_UPDATE_RESULT, |app| {
                app.on_update_result(PENDING_UPDATE_USER.with(Cell::take));
                Ok(())
            });
            return LRESULT(0);
        }
        WM_APP_SYNC_REQUEST => {
            // wParam = 1: lParam carries a drop point (x low word, y high word), as from a drag.
            if wp.0 == 1 {
                let (x, y) = ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32);
                PENDING_DROP.with(|c| c.set(Some(Point::new(x, y))));
            }
            unsafe { SetTimer(Some(hwnd), TIMER_SYNC, 50, None) };
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_SYNC => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_SYNC, |app| app.sync_icons());
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_POLL => {
            with_app(|app| app.poll()); // repeating timer: skipping one tick when busy is fine
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_UPDATE => {
            unsafe { SetTimer(Some(hwnd), TIMER_UPDATE, UPDATE_EVERY_MS, None) };
            with_app_or_retry(hwnd, TIMER_UPDATE, |app| {
                if app.settings.check_updates {
                    update::check_async(&app.updates, app.main, false);
                }
                Ok(())
            });
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            tracing::info!("display change; debouncing");
            display_changed(hwnd, DISPLAY_DEBOUNCE_MS);
            return LRESULT(0);
        }
        // Taskbar moved / resized (work area), display scale changed.
        WM_SETTINGCHANGE if wp.0 == SPI_SETWORKAREA.0 as usize => {
            tracing::info!("work area changed; debouncing");
            display_changed(hwnd, DISPLAY_DEBOUNCE_MS);
        }
        WM_DPICHANGED => {
            tracing::info!("display scale changed; debouncing");
            display_changed(hwnd, DISPLAY_DEBOUNCE_MS);
            return LRESULT(0);
        }
        WM_POWERBROADCAST if wp.0 == PBT_APMRESUMEAUTOMATIC as usize || wp.0 == PBT_APMRESUMESUSPEND as usize => {
            tracing::info!("resumed from sleep; re-checking monitors shortly");
            display_changed(hwnd, RESUME_DEBOUNCE_MS);
            return LRESULT(1);
        }
        WM_TIMER if wp.0 == TIMER_SETTLE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_SETTLE, |app| app.settle_pass());
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_TRAY_PROMOTE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            with_app_or_retry(hwnd, TIMER_TRAY_PROMOTE, |app| {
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
            let explorer = wp.0 == TIMER_EXPLORER;
            with_app_or_retry(hwnd, wp.0, |app| {
                if TRAY_READD.with(Cell::take)
                    && let Some(t) = &app.tray
                {
                    t.readd();
                }
                // Explorer restarted: the old panels died with Progman, always rebuild.
                if explorer { app.rebuild() } else { app.refresh_displays() }
            });
            return LRESULT(0);
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            mousehook::stop();
            let _ = with_app(|app| {
                app.panels.clear();
                app.tray = None; // removes the notification icon
                Ok(())
            });
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        m if tbc != 0 && m == tbc => {
            tracing::info!("Explorer restarted (TaskbarCreated); rebuilding shortly");
            TRAY_READD.with(|c| c.set(true));
            let _ = with_app(|app| {
                app.view = None;
                app.display_pending = true;
                Ok(())
            });
            unsafe { SetTimer(Some(hwnd), TIMER_EXPLORER, 1500, None) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Start (or restart) the debounce for a display-related change. Syncing stays paused until
/// the debounced refresh ran.
fn display_changed(hwnd: HWND, ms: u32) {
    // If busy, the flag is set by the rebuild path anyway; the debounce timer still runs.
    let _ = with_app(|app| {
        app.display_pending = true;
        Ok(())
    });
    unsafe { SetTimer(Some(hwnd), TIMER_DISPLAY, ms, None) };
}

/// Log which monitors came and went (e.g. the Sunshine virtual display).
fn log_monitor_change(old: &Topology, new: &Topology) {
    let label = |m: &wdo_core::monitor::MonitorDescriptor| {
        let name = if m.friendly_name.is_empty() { m.gdi_name.clone() } else { m.friendly_name.clone() };
        format!("{name} {}x{}", m.bounds.w, m.bounds.h)
    };
    let added: Vec<String> = new.monitors.iter().filter(|m| old.monitor(&m.key).is_none()).map(label).collect();
    let removed: Vec<String> = old.monitors.iter().filter(|m| new.monitor(&m.key).is_none()).map(label).collect();
    let all: Vec<String> = new.monitors.iter().map(label).collect();
    tracing::info!(?added, ?removed, now = ?all, "monitor setup changed");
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

/// Ask a running instance to re-read icon positions.
pub fn request_sync(at: Option<(i32, i32)>) -> Result<()> {
    let h = running_instance().context("organizer is not running")?;
    let (wp, lp) = match at {
        Some((x, y)) => (1usize, ((y as u16 as isize) << 16) | (x as u16 as isize)),
        None => (0, 0),
    };
    unsafe { PostMessageW(Some(h), WM_APP_SYNC_REQUEST, WPARAM(wp), LPARAM(lp))? };
    Ok(())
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
    MSG_TASKBAR_CREATED.with(|c| c.set(msg_taskbar_created));

    let gfx = GraphicsDevice::new().context("creating Direct3D/Direct2D device")?;
    let tray = match TrayIcon::add(main, &format!("Windows Desktop Organizer {VERSION}")) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::error!(error = %e, "adding tray icon failed");
            None
        }
    };
    let mut settings = Settings::load(&data_dir());
    if autostart::is_installed_build() && !settings.autostart_initialized {
        // First run of the installed app: start with Windows by default (user can untick in the tray).
        if let Some(target) = autostart::launch_target() {
            match autostart::enable(&target) {
                Ok(()) => tracing::info!(target = %target.display(), "autostart enabled on first run"),
                Err(e) => tracing::warn!(error = %e, "enabling autostart failed"),
            }
        }
        settings.autostart_initialized = true;
        let _ = settings.save(&data_dir());
    }
    SPACING.store(settings.panel_spacing, std::sync::atomic::Ordering::Relaxed);
    wdo_platform::theme::apply(settings.appearance(), Some(main));
    let mut app = App {
        store,
        doc,
        topo: Topology::default(),
        host: None,
        panels: HashMap::new(),
        gfx,
        tray,
        main,
        settings,
        updates: Default::default(),
        view: None,
        known: None,
        last_pos: HashMap::new(),
        last_count: -1,
        display_pending: false,
        settle: 0,
        resize: None,
        mcp: None,
        mcp_rx: None,
        undo: Vec::new(),
        live: HashMap::new(),
        icon_cache: Vec::new(),
        selection: HashSet::new(),
    };
    app.rebuild()?;
    if app.settings.mcp_enabled
        && let Err(e) = app.start_mcp()
    {
        tracing::error!(error = %format!("{e:#}"), "starting MCP server failed");
    }
    APP.with(|a| *a.borrow_mut() = Some(app));
    // Explorer creates the NotifyIconSettings entry shortly after the first NIM_ADD.
    unsafe {
        SetTimer(Some(main), TIMER_TRAY_PROMOTE, 3000, None);
        SetTimer(Some(main), TIMER_POLL, POLL_MS, None);
        SetTimer(Some(main), TIMER_UPDATE, UPDATE_FIRST_MS, None);
    }
    mousehook::start(main);
    if let Some(v) = UPDATED_TO.get() {
        tracing::info!(version = %v, "restarted after update");
        with_app(|app| {
            if let Some(t) = &app.tray {
                t.notify("Windows Desktop Organizer updated", &format!("Now running version {v}."));
            }
            Ok(())
        });
    }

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
