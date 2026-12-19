//! Dark / light appearance for Win32 popup menus (tray, group menus, Explorer context menus)
//! and our own dialogs.
//!
//! Windows has no documented API for dark Win32 menus; Explorer, Notepad and Notepad++ use the
//! uxtheme exports `SetPreferredAppMode` (#135) and `FlushMenuThemes` (#136), available since
//! Windows 10 1903. They are looked up by ordinal and silently skipped if missing.

use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::{BOOL, PCSTR, w};

use crate::reg::{Key, READ};

/// Menu / dialog appearance setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Appearance {
    #[default]
    Dark,
    /// Follow "Choose your app mode" in Windows settings.
    System,
    Light,
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

// PreferredAppMode values.
const APP_MODE_ALLOW_DARK: i32 = 1;
const APP_MODE_FORCE_DARK: i32 = 2;
const APP_MODE_FORCE_LIGHT: i32 = 3;

type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemes = unsafe extern "system" fn();
type AllowDarkModeForWindow = unsafe extern "system" fn(HWND, BOOL) -> BOOL;
type RefreshImmersiveColorPolicyState = unsafe extern "system" fn();

fn ordinal(n: usize) -> PCSTR {
    PCSTR(n as *const u8)
}

/// Apply an appearance to the process (menus created afterwards use it). `owner` = window that
/// owns our popup menus.
pub fn apply(a: Appearance, owner: Option<HWND>) {
    CURRENT.store(a as u8, Ordering::SeqCst);
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        let mode = match a {
            Appearance::Dark => APP_MODE_FORCE_DARK,
            Appearance::System => APP_MODE_ALLOW_DARK,
            Appearance::Light => APP_MODE_FORCE_LIGHT,
        };
        if let Some(f) = GetProcAddress(ux, ordinal(135)) {
            let f: SetPreferredAppMode = std::mem::transmute(f);
            f(mode);
        }
        if let (Some(h), Some(f)) = (owner, GetProcAddress(ux, ordinal(133))) {
            let f: AllowDarkModeForWindow = std::mem::transmute(f);
            let _ = f(h, BOOL::from(a != Appearance::Light));
        }
        if let Some(f) = GetProcAddress(ux, ordinal(104)) {
            let f: RefreshImmersiveColorPolicyState = std::mem::transmute(f);
            f();
        }
        if let Some(f) = GetProcAddress(ux, ordinal(136)) {
            let f: FlushMenuThemes = std::mem::transmute(f);
            f();
        }
    }
}

/// Opt a window (e.g. a button) into dark mode drawing.
pub fn allow_dark(hwnd: HWND) {
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(ux, ordinal(133)) {
            let f: AllowDarkModeForWindow = std::mem::transmute(f);
            let _ = f(hwnd, BOOL::from(true));
        }
    }
}

pub fn current() -> Appearance {
    match CURRENT.load(Ordering::SeqCst) {
        1 => Appearance::System,
        2 => Appearance::Light,
        _ => Appearance::Dark,
    }
}

/// Windows "app mode" is dark.
pub fn system_is_dark() -> bool {
    Key::open_hkcu(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", READ)
        .and_then(|k| k.get_dword("AppsUseLightTheme"))
        .is_some_and(|v| v == 0)
}

/// Effective darkness for our own dialogs.
pub fn is_dark() -> bool {
    match current() {
        Appearance::Dark => true,
        Appearance::Light => false,
        Appearance::System => system_is_dark(),
    }
}
