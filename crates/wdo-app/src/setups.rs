//! Saved setups: up to five complete snapshots (all groups, every monitor-setup layout and the
//! positions of loose desktop icons), saved and recalled from the tray menu or via MCP.
//!
//! Files: `%APPDATA%\WindowsDesktopOrganizer\layouts\setup-N.json` (+ `setup-N.meta.json`).

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use wdo_core::Document;
use wdo_core::store::Store;

pub const SLOTS: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SlotMeta {
    /// Local time, e.g. "2026-12-19 15:04".
    pub saved_at: String,
    pub groups: usize,
    pub icons: usize,
    #[serde(default)]
    pub label: Option<String>,
}

impl SlotMeta {
    pub fn summary(&self) -> String {
        let name = self.label.as_deref().map(|l| format!("{l} · ")).unwrap_or_default();
        format!("{name}{} · {} groups, {} icons", self.saved_at, self.groups, self.icons)
    }
}

fn check(slot: usize) -> Result<()> {
    if !(1..=SLOTS).contains(&slot) {
        bail!("setup slot must be 1..={SLOTS}");
    }
    Ok(())
}

fn meta_path(store: &Store, slot: usize) -> PathBuf {
    store.layouts_dir().join(format!("setup-{slot}.meta.json"))
}

/// Slot metadata for slots 1..=5 (`None` = empty).
pub fn list(store: &Store) -> Vec<Option<SlotMeta>> {
    (1..=SLOTS)
        .map(|n| {
            if !store.layouts_dir().join(format!("setup-{n}.json")).exists() {
                return None;
            }
            Some(
                std::fs::read(meta_path(store, n))
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

pub fn local_now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

pub fn save(store: &Store, slot: usize, doc: &Document, label: Option<String>) -> Result<SlotMeta> {
    check(slot)?;
    store.save_named_layout(&format!("setup-{slot}"), doc)?;
    let icons = doc.groups.iter().map(|g| g.items.len()).sum::<usize>()
        + doc.topologies.values().map(|t| t.loose_icons.len()).max().unwrap_or(0);
    let meta = SlotMeta { saved_at: local_now(), groups: doc.groups.len(), icons, label };
    std::fs::write(meta_path(store, slot), serde_json::to_vec_pretty(&meta)?)?;
    Ok(meta)
}

pub fn load(store: &Store, slot: usize) -> Result<Document> {
    check(slot)?;
    store.load_named_layout(&format!("setup-{slot}")).with_context(|| format!("setup {slot} is empty or unreadable"))
}
