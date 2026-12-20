//! Access to the desktop's Explorer view (the real desktop icons) through the supported
//! shell interfaces, following Raymond Chen's "Manipulating the positions of desktop icons":
//! `IShellWindows::FindWindowSW(SWC_DESKTOP)` → `IServiceProvider` → `IShellBrowser`
//! → `QueryActiveShellView` → `IFolderView2`.
//!
//! Cross-process `LVM_SETITEMPOSITION` (posted, no pointers) is only used for live feedback while a
//! group is dragged; the final positions always go through `IFolderView::SelectAndPositionItems`
//! so Explorer saves them.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree, IServiceProvider};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, FOLDERFLAGS, FWF_AUTOARRANGE, FWF_SNAPTOGRID, IFolderView2, IShellBrowser, IShellItem,
    IShellWindows, SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SVGIO_ALLVIEW,
    SVSI_POSITIONITEM, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, PostMessageW};
use windows_core::{Interface, PCWSTR, PWSTR, w};

use wdo_core::Point;

/// One icon on the desktop as Explorer currently shows it.
#[derive(Debug, Clone)]
pub struct DesktopIcon {
    /// Desktop-absolute parsing name (full path or `::{CLSID}`); our stable item id.
    pub parsing_name: String,
    pub display_name: String,
    /// Top-left position in virtual-screen physical pixels.
    pub pos: Point,
    index: i32,
}

/// Handle to the desktop folder view. Re-open after Explorer restarts.
pub struct DesktopView {
    view: IFolderView2,
    defview: HWND,
}

fn take_pwstr(p: PWSTR) -> String {
    // SAFETY: p was allocated by the shell with CoTaskMemAlloc and is NUL-terminated.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

impl DesktopView {
    pub fn open() -> crate::Result<Self> {
        fn step<T>(name: &str, r: crate::Result<T>) -> crate::Result<T> {
            r.inspect_err(|e| tracing::error!(step = name, error = %e, "DesktopView::open failed"))
        }
        unsafe {
            let windows: IShellWindows =
                step("CoCreateInstance(ShellWindows)", CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER))?;
            let loc = VARIANT::from(CSIDL_DESKTOP as i32);
            let empty = VARIANT::default();
            let mut hwnd = 0i32;
            let disp =
                step("FindWindowSW", windows.FindWindowSW(&loc, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH))?;
            let sp: IServiceProvider = step("QI IServiceProvider", disp.cast())?;
            let browser: IShellBrowser =
                step("QueryService(SID_STopLevelBrowser)", sp.QueryService(&SID_STopLevelBrowser))?;
            let shell_view = step("QueryActiveShellView", browser.QueryActiveShellView())?;
            // IShellView derives from IOleWindow; call through its own vtable (a cross-process
            // proxy may refuse a separate QI for IOleWindow).
            let defview = step("IShellView::GetWindow", shell_view.GetWindow())?;
            let view: IFolderView2 = step("QI IFolderView2", shell_view.cast())?;
            Ok(Self { view, defview })
        }
    }

    /// Window handle of `SHELLDLL_DefView` (useful for z-ordering our own windows).
    pub fn defview_hwnd(&self) -> HWND {
        self.defview
    }

    /// Offset that converts list-view coordinates to virtual-screen coordinates.
    fn origin(&self) -> Point {
        let mut pt = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.defview, &mut pt);
        }
        Point::new(pt.x, pt.y)
    }

    pub fn icons(&self) -> crate::Result<Vec<DesktopIcon>> {
        let o = self.origin();
        unsafe {
            let n = self.view.ItemCount(SVGIO_ALLVIEW)?;
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                let item: IShellItem = self.view.GetItem(i)?;
                let parsing_name = take_pwstr(item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?);
                let display_name = take_pwstr(item.GetDisplayName(SIGDN_NORMALDISPLAY)?);
                let pidl = self.view.Item(i)?;
                let pt = self.view.GetItemPosition(pidl);
                CoTaskMemFree(Some(pidl as *const _));
                let pt = pt?;
                out.push(DesktopIcon { parsing_name, display_name, pos: Point::new(pt.x + o.x, pt.y + o.y), index: i });
            }
            Ok(out)
        }
    }

    /// Parsing names of the icons currently selected on the desktop.
    pub fn selected(&self) -> crate::Result<Vec<String>> {
        let mut out = Vec::new();
        unsafe {
            let mut i = -1;
            loop {
                match self.view.GetSelectedItem(i + 1) {
                    Ok(n) if n >= 0 && n > i => {
                        let item: IShellItem = self.view.GetItem(n)?;
                        out.push(take_pwstr(item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?));
                        i = n;
                    }
                    _ => break,
                }
            }
        }
        Ok(out)
    }

    /// Desktop icon image size in px (View > Small/Medium/Large icons: 32/48/96 at 100 %).
    pub fn icon_size(&self) -> crate::Result<i32> {
        let mut mode = windows::Win32::UI::Shell::FOLDERVIEWMODE::default();
        let mut size = 0i32;
        unsafe { self.view.GetViewModeAndIconSize(&mut mode, &mut size)? };
        Ok(size)
    }

    /// Number of items in the desktop view (cheap; used to detect added/removed files).
    pub fn item_count(&self) -> crate::Result<i32> {
        unsafe { self.view.ItemCount(SVGIO_ALLVIEW) }
    }

    /// Explorer's icon cell size (spacing between icon origins).
    pub fn spacing(&self) -> crate::Result<Point> {
        let mut pt = POINT::default();
        unsafe { self.view.GetSpacing(&mut pt)? };
        Ok(Point::new(pt.x, pt.y))
    }

    pub fn folder_flags(&self) -> crate::Result<FOLDERFLAGS> {
        unsafe { Ok(FOLDERFLAGS(self.view.GetCurrentFolderFlags()? as i32)) }
    }

    pub fn auto_arrange(&self) -> crate::Result<bool> {
        Ok(self.folder_flags()?.0 & FWF_AUTOARRANGE.0 != 0)
    }

    pub fn snap_to_grid(&self) -> crate::Result<bool> {
        Ok(self.folder_flags()?.0 & FWF_SNAPTOGRID.0 != 0)
    }

    /// Turn auto-arrange and align-to-grid on/off together (off is required for free positioning).
    pub fn set_auto_arrange(&self, on: bool) -> crate::Result<()> {
        let mask = (FWF_AUTOARRANGE.0 | FWF_SNAPTOGRID.0) as u32;
        unsafe { self.view.SetCurrentFolderFlags(mask, if on { mask } else { 0 }) }
    }

    /// Move icons right away without waiting for Explorer (`LVM_SETITEMPOSITION`, posted): for live
    /// feedback while a group is dragged. The list-view index equals the folder-view index and both
    /// use the same coordinates. Follow up with [`Self::set_positions`] to make positions stick.
    pub fn post_positions(&self, moves: &[(&DesktopIcon, Point)]) {
        const LVM_SETITEMPOSITION: u32 = 0x1000 + 15;
        let Ok(lv) = (unsafe { FindWindowExW(Some(self.defview), None, w!("SysListView32"), PCWSTR::null()) }) else {
            return;
        };
        let o = self.origin();
        for (icon, p) in moves {
            let (x, y) = (p.x - o.x, p.y - o.y);
            let lp = ((y as i16 as u16 as u32) << 16 | (x as i16 as u16 as u32)) as isize;
            unsafe {
                let _ = PostMessageW(Some(lv), LVM_SETITEMPOSITION, WPARAM(icon.index as usize), LPARAM(lp));
            }
        }
    }

    /// Move icons to virtual-screen positions. Items are matched by index from [`Self::icons`].
    pub fn set_positions(&self, moves: &[(&DesktopIcon, Point)]) -> crate::Result<()> {
        if moves.is_empty() {
            return Ok(());
        }
        let o = self.origin();
        unsafe {
            let mut pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(moves.len());
            let mut pts: Vec<POINT> = Vec::with_capacity(moves.len());
            for (icon, p) in moves {
                pidls.push(self.view.Item(icon.index)? as *const _);
                pts.push(POINT { x: p.x - o.x, y: p.y - o.y });
            }
            let r = self.view.SelectAndPositionItems(
                pidls.len() as u32,
                pidls.as_ptr(),
                Some(pts.as_ptr()),
                SVSI_POSITIONITEM.0 as u32,
            );
            for p in pidls {
                CoTaskMemFree(Some(p as *const _));
            }
            r
        }
    }
}
