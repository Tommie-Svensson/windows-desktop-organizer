//! Saved setups: any number of complete snapshots (all groups, every monitor-setup layout and
//! the positions of loose desktop icons), saved and recalled from the tray menu or via MCP.
//!
//! Files: `%APPDATA%\WindowsDesktopOrganizer\layouts\setup-N.json` (+ `setup-N.meta.json`).
//! Numbers are stable: deleting setup 2 leaves 1 and 3 as they are; a new setup takes the
//! lowest free number.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use wdo_core::Document;
use wdo_core::store::Store;

/// Highest setup number (keeps tray menu ids in their range).
pub const MAX_SLOTS: usize = 99;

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
    if !(1..=MAX_SLOTS).contains(&slot) {
        bail!("setup number must be 1..={MAX_SLOTS}");
    }
    Ok(())
}

fn meta_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("setup-{slot}.meta.json"))
}

/// Setup numbers present in `dir`, ascending.
fn numbers(dir: &Path) -> Vec<usize> {
    let mut v: Vec<usize> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            let n = name.strip_prefix("setup-")?.strip_suffix(".json")?;
            n.parse::<usize>().ok().filter(|n| (1..=MAX_SLOTS).contains(n))
        })
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn read_meta(dir: &Path, slot: usize) -> SlotMeta {
    std::fs::read(meta_path(dir, slot)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn list_in(dir: &Path) -> Vec<(usize, SlotMeta)> {
    numbers(dir).into_iter().map(|n| (n, read_meta(dir, n))).collect()
}

fn next_free_in(dir: &Path) -> Option<usize> {
    let used = numbers(dir);
    (1..=MAX_SLOTS).find(|n| !used.contains(n))
}

/// Saved setups, ascending by number.
pub fn list(store: &Store) -> Vec<(usize, SlotMeta)> {
    list_in(&store.layouts_dir())
}

/// Lowest unused setup number (`None` when all are taken).
pub fn next_free(store: &Store) -> Option<usize> {
    next_free_in(&store.layouts_dir())
}

pub fn exists(store: &Store, slot: usize) -> bool {
    store.layouts_dir().join(format!("setup-{slot}.json")).exists()
}

pub fn local_now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

/// Save to `slot` (overwrites). Without a label, an overwrite keeps the old label.
pub fn save(store: &Store, slot: usize, doc: &Document, label: Option<String>) -> Result<SlotMeta> {
    check(slot)?;
    let dir = store.layouts_dir();
    let label = label.filter(|l| !l.trim().is_empty()).or_else(|| read_meta(&dir, slot).label);
    store.save_named_layout(&format!("setup-{slot}"), doc)?;
    let icons = doc.groups.iter().map(|g| g.items.len()).sum::<usize>()
        + doc.topologies.values().map(|t| t.loose_icons.len()).max().unwrap_or(0);
    let meta = SlotMeta { saved_at: local_now(), groups: doc.groups.len(), icons, label };
    std::fs::write(meta_path(&dir, slot), serde_json::to_vec_pretty(&meta)?)?;
    Ok(meta)
}

pub fn load(store: &Store, slot: usize) -> Result<Document> {
    check(slot)?;
    store.load_named_layout(&format!("setup-{slot}")).with_context(|| format!("setup {slot} is empty or unreadable"))
}

/// Change (or clear, with `None`) a setup's name.
pub fn rename(store: &Store, slot: usize, label: Option<String>) -> Result<SlotMeta> {
    check(slot)?;
    let dir = store.layouts_dir();
    if !exists(store, slot) {
        bail!("setup {slot} doesn't exist");
    }
    let mut meta = read_meta(&dir, slot);
    meta.label = label.filter(|l| !l.trim().is_empty());
    std::fs::write(meta_path(&dir, slot), serde_json::to_vec_pretty(&meta)?)?;
    Ok(meta)
}

/// Delete a saved setup (both files).
pub fn delete(store: &Store, slot: usize) -> Result<()> {
    check(slot)?;
    let dir = store.layouts_dir();
    let main = dir.join(format!("setup-{slot}.json"));
    if !main.exists() {
        bail!("setup {slot} doesn't exist");
    }
    std::fs::remove_file(&main)?;
    let _ = std::fs::remove_file(meta_path(&dir, slot));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("wdo-setups-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn numbers_are_found_sorted_and_gaps_are_reused() {
        let d = tmp();
        for n in [7, 1, 3, 12] {
            std::fs::write(d.join(format!("setup-{n}.json")), b"{}").unwrap();
        }
        // Not setups: metadata, other layouts, out-of-range numbers.
        for f in ["setup-3.meta.json", "setup-x.json", "setup-0.json", "setup-100.json", "work.json"] {
            std::fs::write(d.join(f), b"{}").unwrap();
        }
        assert_eq!(numbers(&d), vec![1, 3, 7, 12]);
        assert_eq!(next_free_in(&d), Some(2));
        assert_eq!(list_in(&d).len(), 4);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn empty_dir_starts_at_one() {
        let d = tmp();
        assert!(numbers(&d).is_empty());
        assert_eq!(next_free_in(&d), Some(1));
        assert_eq!(next_free_in(&d.join("missing")), Some(1));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn summary_includes_the_label() {
        let m = SlotMeta { saved_at: "2026-12-20 10:00".into(), groups: 3, icons: 20, label: Some("Work".into()) };
        assert_eq!(m.summary(), "Work · 2026-12-20 10:00 · 3 groups, 20 icons");
    }
}
