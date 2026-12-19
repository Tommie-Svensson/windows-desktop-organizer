//! Windows integration for WindowsDesktopOrganizer.
//!
//! Every function here must be called on a thread that has initialised COM as STA
//! (see [`com::ComApartment`]) unless documented otherwise.

#![cfg(windows)]

pub mod com;
pub mod desktop;
pub mod dpi;
pub mod host;
pub mod monitors;
pub mod panel;
pub mod render;
pub mod tray;

pub type Result<T> = windows_core::Result<T>;
