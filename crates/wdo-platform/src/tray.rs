//! Notification-area (system tray) icon with a small popup menu.
//!
//! Uses `Shell_NotifyIconW` directly on the app's hidden main window, so no extra event loop is
//! needed. Re-add the icon after Explorer restarts (`TaskbarCreated`).

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW, SM_CXSMICON,
    SM_CYSMICON, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON,
    TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_USER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MENUITEMINFOW, MIIM_BITMAP, SetMenuItemInfoW, TPM_LEFTALIGN, TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS,
};
use windows_core::{HSTRING, PCWSTR};

/// Callback message the tray sends to the owner window.
pub const WM_APP_TRAY: u32 = WM_APP + 10;
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const TRAY_UID: u32 = 1;

/// A popup menu entry.
pub enum MenuItem<'a> {
    Item {
        id: u32,
        label: &'a str,
        enabled: bool,
        checked: bool,
    },
    Submenu {
        label: &'a str,
        items: Vec<MenuItem<'a>>,
    },
    /// Item with a colour swatch (`rgb` = 0xRRGGBB).
    Swatch {
        id: u32,
        label: &'a str,
        rgb: u32,
        checked: bool,
    },
    Separator,
}

impl<'a> MenuItem<'a> {
    pub fn item(id: u32, label: &'a str) -> Self {
        MenuItem::Item { id, label, enabled: true, checked: false }
    }
    pub fn disabled(label: &'a str) -> Self {
        MenuItem::Item { id: 0, label, enabled: false, checked: false }
    }
    pub fn check(id: u32, label: &'a str, checked: bool) -> Self {
        MenuItem::Item { id, label, enabled: true, checked }
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    tooltip: String,
}

fn copy_wide(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    for (i, c) in s.encode_utf16().take(n).enumerate() {
        dst[i] = c;
    }
}

impl TrayIcon {
    /// Add the tray icon using icon resource id 1 of the executable.
    pub fn add(hwnd: HWND, tooltip: &str) -> crate::Result<Self> {
        let icon = unsafe {
            let hinst = GetModuleHandleW(None)?;
            let h = LoadImageW(
                Some(hinst.into()),
                PCWSTR(std::ptr::without_provenance(1)), // MAKEINTRESOURCE(1)
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )?;
            HICON(h.0)
        };
        let t = Self { hwnd, icon, tooltip: tooltip.to_string() };
        t.register()?;
        Ok(t)
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        copy_wide(&mut nid.szTip, &self.tooltip);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        nid
    }

    fn register(&self) -> crate::Result<()> {
        let nid = self.data();
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                return Err(windows_core::Error::from_thread());
            }
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
        Ok(())
    }

    /// Re-add after Explorer restarted (the old icon is gone with the old taskbar).
    pub fn readd(&self) {
        if let Err(e) = self.register() {
            tracing::warn!(error = %e, "re-adding tray icon failed");
        }
    }

    /// Show a balloon / toast-style notification from the tray icon.
    pub fn notify(&self, title: &str, text: &str) {
        let mut nid = self.data();
        nid.uFlags = NIF_INFO;
        copy_wide(&mut nid.szInfoTitle, title);
        copy_wide(&mut nid.szInfo, text);
        nid.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn remove(&self) {
        let nid = self.data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    /// Windows 11 puts new tray icons in the hidden overflow. If the user has never chosen
    /// (no `IsPromoted` value for this exe under `HKCU\Control Panel\NotifyIconSettings`), mark the
    /// icon as shown and re-add it so Explorer picks the setting up. A later user choice in
    /// Settings (IsPromoted = 0) is respected. Returns true if the value was written.
    pub fn promote_if_unset(&self) -> bool {
        let Ok(exe) = std::env::current_exe() else { return false };
        match registry::promote_if_unset(&exe.to_string_lossy()) {
            Ok(true) => {
                self.remove();
                self.readd();
                true
            }
            Ok(false) => false,
            Err(e) => {
                tracing::debug!(error = %e, "tray promotion skipped");
                false
            }
        }
    }
}

mod registry {
    use crate::reg::{Key, READ, READ_WRITE};

    pub fn promote_if_unset(exe: &str) -> windows_core::Result<bool> {
        let Some(root) = Key::open_hkcu(r"Control Panel\NotifyIconSettings", READ) else { return Ok(false) };
        for name in root.subkeys() {
            let Some(k) = root.subkey(&name, READ_WRITE) else { continue };
            if !k.get_string("ExecutablePath").is_some_and(|p| p.eq_ignore_ascii_case(exe)) {
                continue;
            }
            if k.exists("IsPromoted") {
                return Ok(false); // user (or we) already decided
            }
            k.set_dword("IsPromoted", 1)?;
            return Ok(true);
        }
        Ok(false) // Explorer has not created our entry yet
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
        unsafe {
            let _ = DestroyIcon(self.icon);
        }
    }
}

/// True if a `WM_APP_TRAY` callback (NOTIFYICON_VERSION_4 semantics) asks for the menu.
pub fn wants_menu(lparam: LPARAM) -> bool {
    let event = (lparam.0 as u32) & 0xFFFF;
    matches!(event, WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP)
}

/// Anchor point of a `WM_APP_TRAY` callback (NOTIFYICON_VERSION_4 packs it into wParam).
/// Works for mouse, keyboard and UI Automation activation, unlike the cursor position.
pub fn anchor(wparam: WPARAM) -> POINT {
    POINT { x: (wparam.0 & 0xFFFF) as u16 as i16 as i32, y: ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32 }
}

/// 32-bpp swatch bitmap for menus (premultiplied, opaque, thin dark border).
fn swatch_bitmap(rgb: u32) -> Option<HBITMAP> {
    let n = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n,
                biHeight: -n,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (n * n) as usize);
        for y in 0..n {
            for x in 0..n {
                let edge = x == 0 || y == 0 || x == n - 1 || y == n - 1;
                px[(y * n + x) as usize] = if edge { 0xFF40_4040 } else { 0xFF00_0000 | (rgb & 0xFF_FFFF) };
            }
        }
        Some(bmp)
    }
}

fn build_menu(
    items: &[MenuItem<'_>],
    bitmaps: &mut Vec<HBITMAP>,
) -> Option<windows::Win32::UI::WindowsAndMessaging::HMENU> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for item in items {
            let _ = match item {
                MenuItem::Item { id, label, enabled, checked } => {
                    let mut flags = MF_STRING;
                    if !*enabled {
                        flags |= MF_GRAYED;
                    }
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    AppendMenuW(menu, flags, *id as usize, &HSTRING::from(*label))
                }
                MenuItem::Swatch { id, label, rgb, checked } => {
                    let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let r = AppendMenuW(menu, flags, *id as usize, &HSTRING::from(*label));
                    if let Some(b) = swatch_bitmap(*rgb) {
                        let mii = MENUITEMINFOW {
                            cbSize: size_of::<MENUITEMINFOW>() as u32,
                            fMask: MIIM_BITMAP,
                            hbmpItem: b,
                            ..Default::default()
                        };
                        let _ = SetMenuItemInfoW(menu, *id, false, &mii);
                        bitmaps.push(b);
                    }
                    r
                }
                MenuItem::Submenu { label, items } => match build_menu(items, bitmaps) {
                    Some(sub) => AppendMenuW(menu, MF_STRING | MF_POPUP, sub.0 as usize, &HSTRING::from(*label)),
                    None => Ok(()),
                },
                MenuItem::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
        }
        Some(menu)
    }
}

/// Show a popup menu at `at` (or the cursor) and return the chosen command id (0 = dismissed).
/// Anchored above-left of the point (tray style).
pub fn show_menu(owner: HWND, at: Option<POINT>, items: &[MenuItem<'_>]) -> u32 {
    popup(owner, at, items, TPM_RIGHTALIGN | TPM_BOTTOMALIGN)
}

/// Context menu with its top-left corner at `at` (or the cursor).
pub fn show_context_menu(owner: HWND, at: Option<POINT>, items: &[MenuItem<'_>]) -> u32 {
    popup(owner, at, items, TPM_LEFTALIGN | TPM_TOPALIGN)
}

fn popup(owner: HWND, at: Option<POINT>, items: &[MenuItem<'_>], align: TRACK_POPUP_MENU_FLAGS) -> u32 {
    unsafe {
        let mut bitmaps = Vec::new();
        let Some(menu) = build_menu(items, &mut bitmaps) else { return 0 };
        let pt = at.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        // Required so the menu closes when the user clicks elsewhere (KB135788).
        let _ = SetForegroundWindow(owner);
        let cmd =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | align, pt.x, pt.y, None, owner, None);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        for b in bitmaps {
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
        cmd.0 as u32
    }
}
