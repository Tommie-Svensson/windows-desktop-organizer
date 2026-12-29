//! Windows integration for WindowsDesktopOrganizer.
//!
//! Every function here must be called on a thread that has initialised COM as STA
//! (see [`com::ComApartment`]) unless documented otherwise.

#![cfg(windows)]

pub mod autostart;
pub mod com;
pub mod desktop;
pub mod dialogs;
pub mod dpi;
pub mod droptarget;
pub mod host;
pub mod monitors;
pub mod mousehook;
pub mod noteedit;
pub mod panel;
pub mod portal;
pub mod reg;
pub mod render;
pub mod scroll;
pub mod theme;
pub mod tray;

pub type Result<T> = windows_core::Result<T>;
