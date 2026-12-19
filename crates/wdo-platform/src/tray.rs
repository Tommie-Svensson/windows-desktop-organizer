//! Notification-area (system tray) icon with a small popup menu.
//!
//! Uses `Shell_NotifyIconW` directly on the app's hidden main window, so no extra event loop is
//! needed. Re-add the icon after Explorer restarts (`TaskbarCreated`).

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, SM_CXSMICON, SM_CYSMICON,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu,
    WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_USER,
};
use windows_core::{HSTRING, PCWSTR};

/// Callback message the tray sends to the owner window.
pub const WM_APP_TRAY: u32 = WM_APP + 10;
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const TRAY_UID: u32 = 1;

/// A menu entry: `Some((id, label, enabled))`, `None` = separator.
pub type MenuItem<'a> = Option<(u32, &'a str, bool)>;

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
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows_core::{HSTRING, PCWSTR, PWSTR, w};

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open(parent: HKEY, path: &HSTRING, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<Key> {
        let mut h = HKEY::default();
        let r = unsafe { RegOpenKeyExW(parent, PCWSTR(path.as_ptr()), None, access, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    fn query(key: &Key, name: PCWSTR) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        unsafe {
            if RegQueryValueExW(key.0, name, None, Some(&mut ty), None, Some(&mut len)) != ERROR_SUCCESS {
                return None;
            }
            let mut buf = vec![0u8; len as usize];
            if RegQueryValueExW(key.0, name, None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len))
                != ERROR_SUCCESS
            {
                return None;
            }
            buf.truncate(len as usize);
            Some((ty, buf))
        }
    }

    fn utf16_string(bytes: &[u8]) -> String {
        let w: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
        String::from_utf16_lossy(&w)
    }

    pub fn promote_if_unset(exe: &str) -> windows_core::Result<bool> {
        let root_path = HSTRING::from(r"Control Panel\NotifyIconSettings");
        let Some(root) = open(HKEY_CURRENT_USER, &root_path, KEY_READ) else { return Ok(false) };
        let mut i = 0u32;
        loop {
            let mut name = [0u16; 64];
            let mut len = name.len() as u32;
            let r =
                unsafe { RegEnumKeyExW(root.0, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                return Ok(false); // ERROR_NO_MORE_ITEMS: Explorer has not created our entry yet
            }
            i += 1;
            let sub = HSTRING::from_wide(&name[..len as usize]);
            let Some(k) = open(root.0, &sub, KEY_READ | KEY_SET_VALUE) else { continue };
            let Some((_, path)) = query(&k, w!("ExecutablePath")) else { continue };
            if !utf16_string(&path).eq_ignore_ascii_case(exe) {
                continue;
            }
            if query(&k, w!("IsPromoted")).is_some() {
                return Ok(false); // user (or we) already decided
            }
            let one = 1u32.to_le_bytes();
            let r = unsafe { RegSetValueExW(k.0, w!("IsPromoted"), None, REG_DWORD, Some(&one)) };
            return Ok(r == ERROR_SUCCESS);
        }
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

/// Show a popup menu at `at` (or the cursor) and return the chosen command id (0 = dismissed).
pub fn show_menu(owner: HWND, at: Option<POINT>, items: &[MenuItem<'_>]) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for item in items {
            let _ = match item {
                Some((id, label, enabled)) => {
                    let flags = if *enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
                    AppendMenuW(menu, flags, *id as usize, &HSTRING::from(*label))
                }
                None => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
        }
        let pt = at.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        // Required so the menu closes when the user clicks elsewhere (KB135788).
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_RIGHTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            owner,
            None,
        );
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}
