//! Self-update from GitHub Releases via Velopack.
//!
//! Network work runs on a background thread; results are stored in [`UpdateState`] and the main
//! window is notified with [`WM_APP_UPDATE`]. Only an installed (Velopack) build can update.

use std::sync::{Arc, Mutex};

use velopack::sources::GithubSource;
use velopack::{UpdateCheck, UpdateInfo, UpdateManager};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const REPO_URL: &str = "https://github.com/Tommie-Svensson/windows-desktop-organizer";
/// Posted to the main window when a check or download finished. wParam = 1 if user-initiated.
pub const WM_APP_UPDATE: u32 = WM_APP + 30;

#[derive(Debug, Clone, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// Update downloaded and ready to apply.
    Ready(Box<UpdateInfo>),
    Failed(String),
    /// Running from a dev build / portable copy.
    NotInstalled,
}

impl UpdateState {
    pub fn ready_version(&self) -> Option<&str> {
        match self {
            UpdateState::Ready(i) => Some(&i.TargetFullRelease.Version),
            _ => None,
        }
    }
}

pub type Shared = Arc<Mutex<UpdateState>>;

fn manager() -> Result<UpdateManager, velopack::Error> {
    UpdateManager::new(GithubSource::new(REPO_URL, None, false), None, None)
}

/// Check and, if newer, download in the background. `user` = triggered from the tray menu.
pub fn check_async(state: &Shared, notify: HWND, user: bool) {
    {
        let mut s = state.lock().unwrap();
        if matches!(*s, UpdateState::Checking | UpdateState::Ready(_)) {
            return;
        }
        *s = UpdateState::Checking;
    }
    let state = state.clone();
    let hwnd = notify.0 as isize;
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let result = (|| -> Result<UpdateState, velopack::Error> {
                let um = match manager() {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::info!(error = %e, "updates unavailable (not an installed build)");
                        return Ok(UpdateState::NotInstalled);
                    }
                };
                match um.check_for_updates()? {
                    UpdateCheck::UpdateAvailable(info) => {
                        tracing::info!(version = %info.TargetFullRelease.Version, "downloading update");
                        um.download_updates(&info, None)?;
                        Ok(UpdateState::Ready(info))
                    }
                    UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => Ok(UpdateState::UpToDate),
                }
            })();
            let new = result.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "update check failed");
                UpdateState::Failed(e.to_string())
            });
            *state.lock().unwrap() = new;
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_UPDATE, WPARAM(user as usize), LPARAM(0));
            }
        })
        .expect("spawning update thread");
}

/// Hand the downloaded update to Velopack's updater, which waits for this process to exit,
/// swaps the `current` folder and restarts the app. The caller must exit promptly afterwards.
pub fn apply_and_restart(info: &UpdateInfo) -> anyhow::Result<()> {
    let um = manager()?;
    um.wait_exit_then_apply_updates(info, true, true, Vec::<String>::new())?;
    Ok(())
}
