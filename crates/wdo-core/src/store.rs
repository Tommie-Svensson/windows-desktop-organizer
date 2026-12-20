//! Persistence: `%APPDATA%\WindowsDesktopOrganizer\` (path supplied by the caller).
//!
//! ```text
//! document.json              current document (atomic replace)
//! layouts/<name>.json        named layouts saved by the user
//! backups/<UTC>-<reason>.json automatic backups, pruned per reason
//! ```

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use thiserror::Error;
use time::OffsetDateTime;
use time::macros::format_description;

use crate::model::{DOCUMENT_VERSION, Document};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("I/O error at {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("invalid JSON in {path}: {source}")]
    Json { path: PathBuf, source: serde_json::Error },
    #[error("document version {found} is newer than supported version {DOCUMENT_VERSION}")]
    TooNew { found: u32 },
    #[error("invalid layout name {0:?}")]
    BadName(String),
}

type Result<T> = std::result::Result<T, StoreError>;

fn io<T>(path: &Path, r: std::io::Result<T>) -> Result<T> {
    r.map_err(|source| StoreError::Io { path: path.to_path_buf(), source })
}

/// Retention policy for automatic backups.
#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub keep_change: usize,
    pub keep_daily: usize,
    pub keep_other: usize,
}

impl Default for Retention {
    fn default() -> Self {
        Self { keep_change: 50, keep_daily: 30, keep_other: 20 }
    }
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        for d in [root.clone(), root.join("layouts"), root.join("backups")] {
            io(&d, fs::create_dir_all(&d))?;
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn document_path(&self) -> PathBuf {
        self.root.join("document.json")
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }
    pub fn layouts_dir(&self) -> PathBuf {
        self.root.join("layouts")
    }

    /// Load the current document; a missing file yields an empty document.
    pub fn load_document(&self) -> Result<Document> {
        let p = self.document_path();
        if !p.exists() {
            return Ok(Document::default());
        }
        read_doc(&p)
    }

    pub fn save_document(&self, doc: &Document) -> Result<()> {
        write_atomic(&self.document_path(), doc)
    }

    /// Write a backup of `doc`. `reason` is a short tag such as `change`, `daily`, `pre-restore`, `pre-ai`.
    pub fn backup(&self, doc: &Document, reason: &str) -> Result<PathBuf> {
        let reason = sanitize(reason).ok_or_else(|| StoreError::BadName(reason.into()))?;
        let fmt = format_description!("[year][month][day]T[hour][minute][second]Z");
        let now = OffsetDateTime::now_utc();
        let stamp = now.format(&fmt).expect("static format");
        let mut path = self.backups_dir().join(format!("{stamp}-{reason}.json"));
        let mut n = 1;
        while path.exists() {
            path = self.backups_dir().join(format!("{stamp}-{reason}-{n}.json"));
            n += 1;
        }
        write_atomic(&path, doc)?;
        Ok(path)
    }

    /// Backups sorted newest first: (path, reason).
    pub fn list_backups(&self) -> Result<Vec<(PathBuf, String)>> {
        let dir = self.backups_dir();
        let mut v = Vec::new();
        for e in io(&dir, fs::read_dir(&dir))? {
            let e = io(&dir, e)?;
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json") {
                let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
                let reason = stem
                    .split_once('-')
                    .map(|(_, r)| r.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-'))
                    .unwrap_or("")
                    .to_string();
                v.push((p, reason));
            }
        }
        v.sort_by(|a, b| b.0.file_name().cmp(&a.0.file_name()));
        Ok(v)
    }

    /// Age of the newest backup with `reason` (from its file name), if any.
    pub fn newest_backup_age(&self, reason: &str, now: OffsetDateTime) -> Option<time::Duration> {
        let (p, _) = self.list_backups().ok()?.into_iter().find(|(_, r)| r == reason)?;
        let stem = p.file_stem()?.to_string_lossy().to_string();
        let stamp = stem.split_once('-')?.0;
        let fmt = format_description!("[year][month][day]T[hour][minute][second]Z");
        let t = time::PrimitiveDateTime::parse(stamp, &fmt).ok()?.assume_utc();
        Some(now - t)
    }

    /// Back up unless a backup with the same `reason` is younger than `min_age` (keeps frequent
    /// automatic "change" backups from pushing older states out of the retention window).
    pub fn backup_throttled(&self, doc: &Document, reason: &str, min_age: time::Duration) -> Result<Option<PathBuf>> {
        let now = OffsetDateTime::now_utc();
        if self.newest_backup_age(reason, now).is_some_and(|a| a < min_age) {
            return Ok(None);
        }
        self.backup(doc, reason).map(Some)
    }

    pub fn prune_backups(&self, r: Retention) -> Result<usize> {
        let mut seen = std::collections::HashMap::<String, usize>::new();
        let mut removed = 0;
        for (p, reason) in self.list_backups()? {
            let keep = match reason.as_str() {
                "change" => r.keep_change,
                "daily" => r.keep_daily,
                _ => r.keep_other,
            };
            let c = seen.entry(reason).or_default();
            *c += 1;
            if *c > keep {
                io(&p, fs::remove_file(&p))?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn load_file(&self, path: &Path) -> Result<Document> {
        read_doc(path)
    }

    pub fn save_named_layout(&self, name: &str, doc: &Document) -> Result<PathBuf> {
        let file = sanitize(name).ok_or_else(|| StoreError::BadName(name.into()))?;
        let p = self.layouts_dir().join(format!("{file}.json"));
        write_atomic(&p, doc)?;
        Ok(p)
    }

    pub fn load_named_layout(&self, name: &str) -> Result<Document> {
        let file = sanitize(name).ok_or_else(|| StoreError::BadName(name.into()))?;
        read_doc(&self.layouts_dir().join(format!("{file}.json")))
    }

    pub fn list_named_layouts(&self) -> Result<Vec<String>> {
        let dir = self.layouts_dir();
        let mut v = Vec::new();
        for e in io(&dir, fs::read_dir(&dir))? {
            let p = io(&dir, e)?.path();
            if p.extension().is_some_and(|x| x == "json") {
                v.push(p.file_stem().unwrap_or_default().to_string_lossy().to_string());
            }
        }
        v.sort();
        Ok(v)
    }
}

/// Keep letters, digits, space, `-`, `_`, `+`, `.`; reject empty / reserved names.
fn sanitize(name: &str) -> Option<String> {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '+' | '.') { c } else { '_' })
        .collect();
    let s = s.trim_matches('.').trim().to_string();
    let upper = s.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "COM1", "LPT1"];
    (!s.is_empty() && s.len() <= 100 && !reserved.contains(&upper.as_str())).then_some(s)
}

fn read_doc(p: &Path) -> Result<Document> {
    let bytes = io(p, fs::read(p))?;
    let doc: Document = serde_json::from_slice(&bytes).map_err(|source| StoreError::Json { path: p.into(), source })?;
    if doc.version > DOCUMENT_VERSION {
        return Err(StoreError::TooNew { found: doc.version });
    }
    Ok(doc)
}

fn write_atomic(p: &Path, doc: &Document) -> Result<()> {
    let dir = p.parent().unwrap_or(Path::new("."));
    let mut tmp = io(dir, tempfile::NamedTempFile::new_in(dir))?;
    let json = serde_json::to_vec_pretty(doc).map_err(|source| StoreError::Json { path: p.into(), source })?;
    io(p, tmp.write_all(&json))?;
    io(p, tmp.as_file().sync_all())?;
    tmp.persist(p).map_err(|e| StoreError::Io { path: p.into(), source: e.error })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Group;

    #[test]
    fn change_backups_are_throttled() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let d = Document::default();
        let ten = time::Duration::minutes(10);
        assert!(s.backup_throttled(&d, "change", ten).unwrap().is_some());
        assert!(s.backup_throttled(&d, "change", ten).unwrap().is_none(), "second one within 10 min is skipped");
        assert!(s.backup_throttled(&d, "ai", ten).unwrap().is_some(), "other reasons are independent");
        let age = s.newest_backup_age("change", OffsetDateTime::now_utc()).unwrap();
        assert!(age < time::Duration::minutes(1));
        assert!(s.backup_throttled(&d, "change", time::Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn save_load_backup_prune() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        assert!(s.load_document().unwrap().groups.is_empty());
        let mut d = Document::default();
        d.groups.push(Group::new_icons("Games"));
        s.save_document(&d).unwrap();
        assert_eq!(s.load_document().unwrap(), d);

        for _ in 0..5 {
            s.backup(&d, "change").unwrap();
        }
        s.backup(&d, "daily").unwrap();
        let removed = s.prune_backups(Retention { keep_change: 2, keep_daily: 1, keep_other: 1 }).unwrap();
        assert_eq!(removed, 3);
        let left = s.list_backups().unwrap();
        assert_eq!(left.iter().filter(|(_, r)| r == "change").count(), 2);

        s.save_named_layout("Work / Home", &d).unwrap();
        assert_eq!(s.list_named_layouts().unwrap(), vec!["Work _ Home".to_string()]);
        assert_eq!(s.load_named_layout("Work / Home").unwrap(), d);
        assert!(s.save_named_layout("  ", &d).is_err());
    }
}
