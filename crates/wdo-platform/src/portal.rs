//! Live folder view ("folder portal") shown inside a group body.
//!
//! * Lists the folder (sorted, hidden files optional), draws a grid of shell icons / thumbnails
//!   with wrapped labels, scrolls with the mouse wheel.
//! * Double-click opens an item (default verb) or browses into a subfolder (a "Back" tile, the
//!   mouse back button and the title breadcrumb lead back), right-click shows the real Explorer context menu
//!   (`IContextMenu`, incl. "Open with" / "Send to" submenus via `IContextMenu3`), dragging an
//!   item out starts a shell drag-and-drop (copy/move/link like Explorer).
//! * A watcher thread (`FindFirstChangeNotificationW`) posts [`WM_APP_PORTAL_CHANGED`] to the main
//!   window when the folder changes; the main window then calls [`crate::panel::refresh_portal`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HGDIOBJ,
    ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFUIObject, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    IContextMenu, IContextMenu3, IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHDoDragDrop, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, PostMessageW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_APP, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use windows_core::{HSTRING, PCSTR, PCWSTR};

use wdo_core::model::PortalSort;

use crate::render::{CompositionSurface, PortalCell, Rgba};

/// Posted by a folder watcher to the main window. `wParam` = portal body HWND.
pub const WM_APP_PORTAL_CHANGED: u32 = WM_APP + 31;
/// Scrollbar position: distance of the thumb's right edge from the body's right edge (clear of
/// the panel's 7 px resize strip), thumb width and extra hit width to its left.
const SB_RIGHT: i32 = 10;
pub const SB_WIDTH: i32 = 6;
const SB_HIT: i32 = 12;
/// Keep the scrollbar clear of the corner resize grip.
const SB_BOTTOM_GAP: i32 = 14;
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
/// Hard cap so a huge folder can't stall the UI thread.
const MAX_ENTRIES: usize = 3000;
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "tif", "tiff", "ico", "svg"];

#[derive(Debug, Clone, PartialEq)]
pub struct PortalConfig {
    pub folder: PathBuf,
    pub sort: PortalSort,
    pub show_hidden: bool,
    /// Grid cell (px), icon size (px), padding and title height — the desktop's metrics.
    pub cell: (i32, i32),
    pub icon_px: i32,
    pub padding: i32,
    pub title_h: i32,
    /// List layout: one row per item (`cell.1` = row height, `icon_px` = small icon).
    pub list: bool,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub label: String,
    pub is_dir: bool,
    pub modified: SystemTime,
    pub size: u64,
    /// The "Back" tile shown while browsing a subfolder (`path` = the parent folder).
    pub up: bool,
}

/// Read and sort `folder` with the view settings of `cfg`.
pub fn list_folder(folder: &Path, cfg: &PortalConfig) -> Result<Vec<Entry>, String> {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    let rd = std::fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut v = Vec::new();
    for de in rd.flatten() {
        let Ok(md) = de.metadata() else { continue };
        let attrs = md.file_attributes();
        let name = de.file_name().to_string_lossy().to_string();
        if !cfg.show_hidden && (attrs & (HIDDEN | SYSTEM) != 0 || name.eq_ignore_ascii_case("desktop.ini")) {
            continue;
        }
        let label = match Path::new(&name).extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url") => {
                name[..name.len() - e.len() - 1].to_string()
            }
            _ => name,
        };
        v.push(Entry {
            path: de.path(),
            label,
            is_dir: md.is_dir(),
            modified: md.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            size: md.len(),
            up: false,
        });
        if v.len() >= MAX_ENTRIES {
            break;
        }
    }
    sort_entries(&mut v, cfg.sort);
    Ok(v)
}

pub fn sort_entries(v: &mut [Entry], sort: PortalSort) {
    let ext = |e: &Entry| e.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    match sort {
        PortalSort::Name => v.sort_by_key(|e| (!e.is_dir, e.label.to_lowercase())),
        PortalSort::Modified => v.sort_by_key(|e| std::cmp::Reverse(e.modified)),
        PortalSort::Type => v.sort_by_key(|e| (!e.is_dir, ext(e), e.label.to_lowercase())),
        PortalSort::Size => v.sort_by_key(|e| (!e.is_dir, std::cmp::Reverse(e.size))),
    }
}

/// Shell icon or thumbnail as premultiplied BGRA.
fn shell_image(path: &Path, px: i32) -> Option<(u32, u32, Vec<u8>)> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut flags: SIIGBF = SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK;
    // Small sizes: real thumbnails only for pictures (icons read better). Large sizes: previews
    // for everything that has one (videos, documents, folders), else the icon.
    if px < 96 && !IMAGE_EXTS.contains(&ext.as_str()) {
        flags |= SIIGBF_ICONONLY;
    }
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let hbmp = f.GetImage(SIZE { cx: px, cy: px }, flags).ok()?;
        let mut bm = BITMAP::default();
        let ok = GetObjectW(HGDIOBJ(hbmp.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut out = None;
        if ok != 0 && w > 0 && h > 0 {
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let dc = GetDC(None);
            let lines = GetDIBits(dc, hbmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            if lines > 0 {
                fix_alpha(&mut buf);
                out = Some((w as u32, h as u32, buf));
            }
        }
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        out
    }
}

/// Shell bitmaps come either without alpha (all 0), straight or premultiplied; D2D needs premultiplied.
fn fix_alpha(bgra: &mut [u8]) {
    let (px, _) = bgra.as_chunks_mut::<4>();
    if px.iter().all(|p| p[3] == 0) {
        px.iter_mut().for_each(|p| p[3] = 255);
        return;
    }
    let straight = px.iter().any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in px.iter_mut() {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

/// Posted to the main window when background thumbnails are ready; then call
/// [`crate::panel::deliver_thumbnails`].
pub const WM_APP_THUMBS_READY: u32 = WM_APP + 32;

/// Thumbnails are extracted on worker threads (video/document previews can take a while), newest
/// request first, so the desktop never stalls.
mod thumbs {
    use super::*;
    use std::sync::{Condvar, Mutex, OnceLock};

    pub struct Job {
        pub body: isize,
        pub path: PathBuf,
        pub modified: SystemTime,
        pub px: i32,
    }
    pub struct Done {
        pub body: isize,
        pub path: PathBuf,
        pub modified: SystemTime,
        pub px: i32,
        pub image: Option<(u32, u32, Vec<u8>)>,
    }
    struct Queue {
        jobs: Mutex<Vec<Job>>,
        cv: Condvar,
        done: Mutex<Vec<Done>>,
        notify: isize,
    }
    static Q: OnceLock<Queue> = OnceLock::new();
    const WORKERS: usize = 2;
    const MAX_QUEUED: usize = 400;

    fn queue(notify: HWND) -> &'static Queue {
        Q.get_or_init(|| {
            for n in 0..WORKERS {
                let _ = std::thread::Builder::new().name(format!("thumbs-{n}")).spawn(worker);
            }
            Queue {
                jobs: Mutex::new(Vec::new()),
                cv: Condvar::new(),
                done: Mutex::new(Vec::new()),
                notify: notify.0 as isize,
            }
        })
    }

    fn worker() {
        let _com = crate::com::ComApartment::sta();
        loop {
            let Some(q) = Q.get() else {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            };
            let job = {
                let mut jobs = q.jobs.lock().unwrap_or_else(|e| e.into_inner());
                while jobs.is_empty() {
                    jobs = q.cv.wait(jobs).unwrap_or_else(|e| e.into_inner());
                }
                jobs.pop().expect("non-empty") // newest first
            };
            let image = shell_image(&job.path, job.px);
            q.done.lock().unwrap_or_else(|e| e.into_inner()).push(Done {
                body: job.body,
                path: job.path,
                modified: job.modified,
                px: job.px,
                image,
            });
            unsafe {
                let _ = PostMessageW(Some(HWND(q.notify as *mut _)), WM_APP_THUMBS_READY, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn request(notify: HWND, job: Job) {
        let q = queue(notify);
        let mut jobs = q.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.iter().any(|j| j.body == job.body && j.path == job.path && j.px == job.px) {
            return;
        }
        if jobs.len() >= MAX_QUEUED {
            jobs.remove(0); // oldest (probably scrolled away)
        }
        jobs.push(job);
        q.cv.notify_one();
    }

    pub fn take_done() -> Vec<Done> {
        Q.get().map(|q| std::mem::take(&mut *q.done.lock().unwrap_or_else(|e| e.into_inner()))).unwrap_or_default()
    }
}

pub use thumbs::{Done as ThumbDone, take_done as take_thumbnails};

/// Background thread that posts `WM_APP_PORTAL_CHANGED` when the folder changes (debounced).
pub struct FolderWatcher {
    stop: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FolderWatcher {
    pub fn start(folder: &Path, notify: HWND, body: HWND) -> Option<FolderWatcher> {
        let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()).ok()? };
        let change = unsafe {
            FindFirstChangeNotificationW(
                &HSTRING::from(folder.as_os_str()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
            .ok()?
        };
        let (stop_i, change_i, notify_i, body_i) =
            (stop.0 as isize, change.0 as isize, notify.0 as isize, body.0 as isize);
        let thread = std::thread::Builder::new()
            .name("folder-watch".into())
            .spawn(move || {
                let (stop, change) = (HANDLE(stop_i as *mut _), HANDLE(change_i as *mut _));
                loop {
                    let r = unsafe { WaitForMultipleObjects(&[stop, change], false, INFINITE) };
                    if r.0 != 1 {
                        break; // stop event or error
                    }
                    // Debounce: keep swallowing changes until the folder is quiet for 300 ms.
                    loop {
                        if unsafe { FindNextChangeNotification(change) }.is_err() {
                            break;
                        }
                        let r = unsafe { WaitForMultipleObjects(&[stop, change], false, 300) };
                        if r.0 == 0 {
                            unsafe {
                                let _ = FindCloseChangeNotification(change);
                            }
                            return;
                        }
                        if r.0 != 1 {
                            break; // timeout: quiet
                        }
                    }
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(notify_i as *mut _)),
                            WM_APP_PORTAL_CHANGED,
                            WPARAM(body_i as usize),
                            LPARAM(0),
                        );
                    }
                }
                unsafe {
                    let _ = FindCloseChangeNotification(change);
                }
            })
            .ok()?;
        Some(FolderWatcher { stop: stop_i, thread: Some(thread) })
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        let stop = HANDLE(self.stop as *mut _);
        unsafe {
            let _ = SetEvent(stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(stop);
        }
    }
}

/// State of one folder view.
pub struct PortalView {
    pub cfg: PortalConfig,
    /// Folder shown right now: `cfg.folder` or a subfolder of it the user browsed into.
    current: PathBuf,
    entries: Vec<Entry>,
    error: Option<String>,
    icons: HashMap<PathBuf, (SystemTime, Option<ID2D1Bitmap1>)>,
    /// Thumbnails requested from the workers and not delivered yet.
    pending: std::collections::HashSet<PathBuf>,
    /// Body window (tags thumbnail requests) and the window to notify.
    body: isize,
    notify: isize,
    pub scroll: i32,
    pub hover: Option<usize>,
    pub selected: Option<usize>,
    /// Button pressed on an item at this client point (drag detection).
    pub press: Option<(POINT, usize)>,
    pub tracking_leave: bool,
    /// Scrollbar thumb being dragged: cursor offset from the thumb top.
    pub sb_drag: Option<f32>,
    pub sb_hover: bool,
    watcher: Option<FolderWatcher>,
}

impl PortalView {
    pub fn new(cfg: PortalConfig) -> Self {
        let mut v = PortalView {
            current: cfg.folder.clone(),
            cfg,
            entries: Vec::new(),
            error: None,
            icons: HashMap::new(),
            pending: std::collections::HashSet::new(),
            sb_drag: None,
            sb_hover: false,
            body: 0,
            notify: 0,
            scroll: 0,
            hover: None,
            selected: None,
            press: None,
            tracking_leave: false,
            watcher: None,
        };
        v.reload();
        v
    }

    pub fn start_watching(&mut self, notify: HWND, body: HWND) {
        self.body = body.0 as isize;
        self.notify = notify.0 as isize;
        self.watcher = None; // stop the old watcher first
        self.watcher = FolderWatcher::start(&self.current, notify, body);
        if self.watcher.is_none() {
            tracing::warn!(folder = %self.cfg.folder.display(), "cannot watch folder for changes");
        }
    }

    /// Re-read the folder, keeping the selection (by path) and dropping stale icons.
    pub fn reload(&mut self) {
        let sel = self.selected.and_then(|i| self.entries.get(i)).map(|e| e.path.clone());
        match list_folder(&self.current, &self.cfg) {
            Ok(mut v) => {
                if let Some(parent) = self.parent() {
                    let modified =
                        std::fs::metadata(&parent).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                    v.insert(
                        0,
                        Entry { path: parent, label: "Back".into(), is_dir: true, modified, size: 0, up: true },
                    );
                }
                self.entries = v;
                self.error = None;
            }
            Err(e) => {
                self.entries.clear();
                self.error = Some(e);
            }
        }
        self.selected = sel.and_then(|p| self.entries.iter().position(|e| e.path == p));
        self.hover = None;
        let live: std::collections::HashSet<&PathBuf> = self.entries.iter().map(|e| &e.path).collect();
        self.icons.retain(|p, _| live.contains(p));
        self.pending.clear();
    }

    pub fn entry(&self, i: usize) -> Option<&Entry> {
        self.entries.get(i)
    }

    /// Folder shown right now.
    pub fn current(&self) -> &Path {
        &self.current
    }

    /// Parent of the current folder while browsing below the configured folder.
    fn parent(&self) -> Option<PathBuf> {
        (self.current != self.cfg.folder).then(|| self.current.parent().map(Path::to_path_buf)).flatten()
    }

    /// Subfolders browsed into, relative to the configured folder (for the title breadcrumb).
    pub fn breadcrumb(&self) -> Vec<String> {
        self.current
            .strip_prefix(&self.cfg.folder)
            .map(|rel| rel.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect())
            .unwrap_or_default()
    }

    /// Show `folder` (the configured folder or one below it). Returns false if not allowed.
    pub fn navigate(&mut self, folder: PathBuf) -> bool {
        if !folder.starts_with(&self.cfg.folder) || folder == self.current {
            return false;
        }
        self.current = folder;
        self.scroll = 0;
        self.selected = None;
        self.press = None;
        self.reload();
        if self.notify != 0 {
            let (n, b) = (HWND(self.notify as *mut _), HWND(self.body as *mut _));
            self.start_watching(n, b);
        }
        true
    }

    /// Go one level up (mouse back button). Returns false at the configured folder.
    pub fn back(&mut self) -> bool {
        self.parent().is_some_and(|p| self.navigate(p))
    }

    /// Folder a drop at client point `pt` goes into: a hovered subfolder or the current folder.
    pub fn drop_folder_at(&self, pt: POINT, w: i32, h: i32) -> (PathBuf, Option<usize>) {
        match self.hit(pt, w, h).and_then(|i| self.entries.get(i).map(|e| (i, e))) {
            Some((i, e)) if e.is_dir => (e.path.clone(), Some(i)),
            _ => (self.current.clone(), None),
        }
    }

    /// Reset to the configured folder (after the folder setting changed).
    pub fn reset_to_root(&mut self) {
        self.current = self.cfg.folder.clone();
    }

    /// Cell size for body width `w` (list rows span the width, clear of the scrollbar).
    fn cell(&self, w: i32) -> (i32, i32) {
        if self.cfg.list { ((w - 2 * self.cfg.padding - 10).max(40), self.cfg.cell.1) } else { self.cfg.cell }
    }

    fn grid(&self, w: i32) -> (i32, i32) {
        if self.cfg.list {
            return (1, self.cfg.padding);
        }
        let (cw, _) = self.cfg.cell;
        let cols = ((w - 2 * self.cfg.padding) / cw).max(1);
        let x0 = (w - cols * cw) / 2;
        (cols, x0)
    }

    fn content_height(&self, w: i32) -> i32 {
        let (cols, _) = self.grid(w);
        let rows = (self.entries.len() as i32 + cols - 1) / cols;
        rows * self.cfg.cell.1 + self.cfg.padding
    }

    fn view_height(&self, h: i32) -> i32 {
        (h - self.cfg.title_h - self.cfg.padding / 2).max(1)
    }

    pub fn clamp_scroll(&mut self, w: i32, h: i32) {
        let max = (self.content_height(w) - self.view_height(h)).max(0);
        self.scroll = self.scroll.clamp(0, max);
    }

    /// Scroll by wheel `delta` (120 per notch). Returns true if the position changed.
    pub fn wheel(&mut self, delta: i32, w: i32, h: i32) -> bool {
        let before = self.scroll;
        self.scroll -= delta * self.cfg.cell.1 / 120;
        self.clamp_scroll(w, h);
        before != self.scroll
    }

    fn cell_origin(&self, i: usize, w: i32) -> (i32, i32) {
        let (cols, x0) = self.grid(w);
        let (cw, ch) = self.cell(w);
        let (c, r) = (i as i32 % cols, i as i32 / cols);
        (x0 + c * cw, self.cfg.title_h + self.cfg.padding / 2 + r * ch - self.scroll)
    }

    /// Item under a client point.
    pub fn hit(&self, pt: POINT, w: i32, h: i32) -> Option<usize> {
        if pt.y < self.cfg.title_h || pt.y >= h {
            return None;
        }
        let (cols, x0) = self.grid(w);
        let (cw, ch) = self.cell(w);
        if pt.x < x0 || pt.x >= x0 + cols * cw {
            return None;
        }
        let c = (pt.x - x0) / cw;
        let y = pt.y - (self.cfg.title_h + self.cfg.padding / 2) + self.scroll;
        if y < 0 {
            return None;
        }
        let i = (y / ch * cols + c) as usize;
        (i < self.entries.len()).then_some(i)
    }

    /// Take a finished thumbnail. Returns true if it belongs to this view (redraw needed).
    pub fn accept_thumbnail(&mut self, d: ThumbDone, surf: &CompositionSurface) -> bool {
        self.pending.remove(&d.path);
        if d.px != self.cfg.icon_px || !self.entries.iter().any(|e| e.path == d.path) {
            return false;
        }
        let bmp = d.image.and_then(|(w, h, px)| surf.create_bitmap(w, h, &px).ok());
        self.icons.insert(d.path, (d.modified, bmp));
        true
    }

    /// Forget all icons (after the icon size changed).
    pub fn clear_icons(&mut self) {
        self.icons.clear();
        self.pending.clear();
    }

    /// Draw into the body surface (requests thumbnails of visible cells from the workers).
    pub fn draw(&mut self, surf: &CompositionSurface, fill: Rgba, radius: f32) -> crate::Result<()> {
        let (w, h) = surf.size();
        let (w, h) = (w as i32, h as i32);
        self.clamp_scroll(w, h);
        let (cw, ch) = self.cell(w);
        let visible: Vec<usize> = (0..self.entries.len())
            .filter(|&i| {
                let (_, y) = self.cell_origin(i, w);
                y + ch > self.cfg.title_h && y < h
            })
            .collect();
        for &i in &visible {
            let e = &self.entries[i];
            let stale = self.icons.get(&e.path).is_none_or(|(m, _)| *m != e.modified);
            if stale && !self.pending.contains(&e.path) {
                if self.notify == 0 {
                    // No worker target (not watching): load synchronously.
                    let bmp = shell_image(&e.path, self.cfg.icon_px)
                        .and_then(|(bw, bh, px)| surf.create_bitmap(bw, bh, &px).ok());
                    self.icons.insert(e.path.clone(), (e.modified, bmp));
                } else {
                    self.pending.insert(e.path.clone());
                    thumbs::request(
                        HWND(self.notify as *mut _),
                        thumbs::Job {
                            body: self.body,
                            path: e.path.clone(),
                            modified: e.modified,
                            px: self.cfg.icon_px,
                        },
                    );
                }
            }
        }
        // List rows show "date · size" when there is room for it.
        let details: Vec<Option<String>> =
            visible.iter().map(|&i| (self.cfg.list && cw >= 300).then(|| detail_text(&self.entries[i]))).collect();
        let cells: Vec<PortalCell<'_>> = visible
            .iter()
            .zip(&details)
            .map(|(&i, detail)| {
                let (x, y) = self.cell_origin(i, w);
                let e = &self.entries[i];
                PortalCell {
                    x: x as f32,
                    y: y as f32,
                    w: cw as f32,
                    h: ch as f32,
                    icon: self.icons.get(&e.path).and_then(|(_, b)| b.as_ref()),
                    icon_px: self.cfg.icon_px as f32,
                    label: &e.label,
                    hover: self.hover == Some(i),
                    selected: self.selected == Some(i),
                    list: self.cfg.list,
                    detail: detail.as_deref(),
                }
            })
            .collect();
        let message = match (&self.error, self.entries.is_empty()) {
            (Some(e), _) => Some(format!("Folder not available\n{e}")),
            (None, true) => Some("This folder is empty".to_string()),
            // Only the "Back" tile: show the hint below it.
            (None, false) if self.entries.iter().all(|e| e.up) => {
                let gap = if self.cfg.list { "\n\n\n" } else { "\n\n\n\n\n\n" };
                Some(format!("{gap}This folder is empty"))
            }
            _ => None,
        };
        let scrollbar = self.thumb(w, h).map(|(top, th)| (top, th, self.sb_drag.is_some() || self.sb_hover));
        surf.draw_portal(fill, radius, self.cfg.title_h as f32, &cells, message.as_deref(), scrollbar)
    }

    /// Scrollbar track (top, length) in client px.
    fn track(&self, h: i32) -> (f32, f32) {
        let top = self.cfg.title_h as f32 + 4.0;
        (top, (h - self.cfg.title_h - 8 - SB_BOTTOM_GAP) as f32)
    }

    /// Scrollbar thumb (top, height) when the content is taller than the view.
    pub fn thumb(&self, w: i32, h: i32) -> Option<(f32, f32)> {
        let content = self.content_height(w);
        let view = self.view_height(h);
        (content > view).then(|| {
            let (t0, track) = self.track(h);
            let th = (track * view as f32 / content as f32).max(28.0);
            (t0 + (track - th) * self.scroll as f32 / (content - view) as f32, th)
        })
    }

    /// Is the client point on the scrollbar strip?
    pub fn on_scrollbar(&self, pt: POINT, w: i32, h: i32) -> bool {
        self.thumb(w, h).is_some()
            && pt.x >= w - SB_RIGHT - SB_HIT
            && pt.x < w - SB_RIGHT + 4
            && pt.y > self.cfg.title_h
    }

    /// Press on the scrollbar: grab the thumb (returns true) or page towards the click.
    pub fn scrollbar_press(&mut self, pt: POINT, w: i32, h: i32) -> bool {
        let Some((top, th)) = self.thumb(w, h) else { return false };
        let y = pt.y as f32;
        if y >= top && y < top + th {
            self.sb_drag = Some(y - top);
            return true;
        }
        let page = self.view_height(h) - self.cfg.cell.1 / 2;
        self.scroll += if y < top { -page } else { page };
        self.clamp_scroll(w, h);
        false
    }

    /// Thumb dragged so that the cursor is at client y. Returns true if the position changed.
    pub fn scrollbar_drag(&mut self, y: i32, w: i32, h: i32) -> bool {
        let (Some(grab), Some((_, th))) = (self.sb_drag, self.thumb(w, h)) else { return false };
        let (t0, track) = self.track(h);
        let span = (track - th).max(1.0);
        let frac = ((y as f32 - grab - t0) / span).clamp(0.0, 1.0);
        let max = (self.content_height(w) - self.view_height(h)).max(0);
        let before = self.scroll;
        self.scroll = (frac * max as f32).round() as i32;
        before != self.scroll
    }
}

/// "2026-12-19 14:03 · 1.2 MB" (local time) for list rows.
fn detail_text(e: &Entry) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let date = e
        .modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| {
            // FILETIME: 100 ns ticks since 1601-01-01.
            let ticks = d.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
            let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
            let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
            unsafe {
                FileTimeToSystemTime(&ft, &mut utc).ok()?;
                SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
            }
            Some(format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
            ))
        })
        .unwrap_or_default();
    if e.up {
        return String::new();
    }
    let size = if e.is_dir { "Folder".to_string() } else { human_size(e.size) };
    format!("{date}  ·  {size}")
}

fn human_size(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// Open an item with its default verb.
pub fn open_item(path: &Path) {
    let dir = path.parent().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
    unsafe {
        ShellExecuteW(None, PCWSTR::null(), &HSTRING::from(path.as_os_str()), PCWSTR::null(), &dir, SW_SHOWNORMAL);
    }
}

/// Open a folder in Explorer.
pub fn open_folder(path: &Path) {
    unsafe {
        ShellExecuteW(
            None,
            windows_core::w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

thread_local! {
    /// Context menu being shown (owner-drawn submenus need message forwarding).
    static CURRENT_CM: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// Forward menu messages to an active shell context menu. Call first in the owner's wndproc.
pub fn forward_menu_msg(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    CURRENT_CM.with(|c| {
        let cm = c.borrow().clone()?;
        let mut r = LRESULT(0);
        unsafe { cm.HandleMenuMsg2(msg, wp, lp, Some(&mut r)) }.ok()?;
        Some(r)
    })
}

/// Show Explorer's context menu for `path` at screen point `at`, owned by `owner`.
pub fn shell_context_menu(owner: HWND, path: &Path, at: POINT) -> crate::Result<()> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
        let menu = CreatePopupMenu()?;
        const FIRST: u32 = 1;
        cm.QueryContextMenu(menu, 0, FIRST, 0x7FFF, CMF_NORMAL).ok()?;
        CURRENT_CM.with(|c| *c.borrow_mut() = windows_core::Interface::cast::<IContextMenu3>(&cm).ok());
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, owner, None).0 as u32;
        CURRENT_CM.with(|c| *c.borrow_mut() = None);
        if cmd >= FIRST {
            let verb = (cmd - FIRST) as usize;
            let dir = path.parent().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                hwnd: owner,
                lpVerb: PCSTR(verb as *const u8),
                lpVerbW: PCWSTR(verb as *const u16),
                lpDirectoryW: PCWSTR(dir.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: at,
                ..Default::default()
            };
            let r = cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO);
            if let Err(e) = r {
                tracing::warn!(error = %e, "context menu command failed");
            }
        }
        let _ = DestroyMenu(menu);
    }
    Ok(())
}

/// Start a shell drag-and-drop of `path` (modal until dropped).
pub fn drag_out(source: HWND, path: &Path) -> crate::Result<()> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject)?;
        let _ = SHDoDragDrop(Some(source), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorting_and_alpha() {
        let t = |s: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        let e = |n: &str, d: bool, m: u64, sz: u64| Entry {
            path: PathBuf::from(n),
            label: n.into(),
            is_dir: d,
            modified: t(m),
            size: sz,
            up: false,
        };
        let mut v = vec![e("b.txt", false, 5, 10), e("A", true, 1, 0), e("c.png", false, 9, 99)];
        sort_entries(&mut v, PortalSort::Name);
        assert_eq!(v.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["A", "b.txt", "c.png"]);
        sort_entries(&mut v, PortalSort::Modified);
        assert_eq!(v[0].label, "c.png");
        sort_entries(&mut v, PortalSort::Size);
        assert_eq!(v[1].label, "c.png");
        let mut px = vec![200, 100, 50, 128, 0, 0, 0, 0];
        fix_alpha(&mut px);
        assert_eq!(&px[..4], &[100, 50, 25, 128]);
        let mut opaque = vec![1, 2, 3, 0];
        fix_alpha(&mut opaque);
        assert_eq!(opaque[3], 255);
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(25 * 1024 * 1024), "25 MB");
    }

    #[test]
    fn browsing_subfolders_and_back() {
        let root = std::env::temp_dir().join(format!("wdo-portal-test-{}", std::process::id()));
        let sub = root.join("photos").join("2026");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("a.txt"), b"x").unwrap();
        std::fs::write(sub.join("pic.png"), b"x").unwrap();
        let cfg = PortalConfig {
            folder: root.clone(),
            sort: PortalSort::Name,
            show_hidden: false,
            cell: (91, 98),
            icon_px: 48,
            padding: 12,
            title_h: 30,
            list: false,
        };
        let mut v = PortalView::new(cfg);
        assert!(v.entries.iter().all(|e| !e.up), "no Back tile at the top folder");
        assert!(v.navigate(sub.clone()));
        assert_eq!(v.breadcrumb(), vec!["photos".to_string(), "2026".to_string()]);
        assert!(v.entries[0].up && v.entries[0].path == root.join("photos"));
        assert!(v.entries.iter().any(|e| e.label == "pic.png"));
        assert!(!v.navigate(std::env::temp_dir()), "can't leave the configured folder");
        assert!(v.back());
        assert!(v.back());
        assert!(!v.back());
        assert_eq!(v.current(), root.as_path());
        let _ = std::fs::remove_dir_all(&root);
    }
}
