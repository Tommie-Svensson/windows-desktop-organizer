//! "Start with Windows" via the per-user Run key (no admin needed; honoured by Task Manager's
//! Startup apps toggle).

use std::path::{Path, PathBuf};

use crate::reg::{Key, READ};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "WindowsDesktopOrganizer";

/// The command line registered for autostart, if any.
pub fn registered_command() -> Option<String> {
    Key::open_hkcu(RUN_KEY, READ)?.get_string(VALUE)
}

pub fn is_enabled() -> bool {
    registered_command().is_some()
}

/// Register `exe` (quoted) to start at logon.
pub fn enable(exe: &Path) -> windows_core::Result<()> {
    Key::create_hkcu(RUN_KEY)?.set_string(VALUE, &format!("\"{}\"", exe.display()))
}

pub fn disable() -> windows_core::Result<()> {
    match Key::open_hkcu(RUN_KEY, crate::reg::READ_WRITE) {
        Some(k) => k.delete_value(VALUE),
        None => Ok(()),
    }
}

/// The executable that autostart should launch.
///
/// For a Velopack install (`<root>\current\WindowsDesktopOrganizer.exe`) this is the stable stub
/// `<root>\Windows Desktop Organizer.exe`, which survives updates (the `current` folder is replaced).
pub fn launch_target() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("current"))
        && let Some(root) = dir.parent()
    {
        let stub = root.join("Windows Desktop Organizer.exe");
        if stub.exists() {
            return Some(stub);
        }
    }
    Some(exe)
}

/// True when running from a Velopack installation (not a dev build or portable copy).
pub fn is_installed_build() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("..").join("Update.exe").exists()))
        .unwrap_or(false)
}
