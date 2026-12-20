//! The persisted document.
//!
//! *Group content* (title, kind, style, member icons) is global; *where* a group sits is stored
//! per monitor topology in [`TopologyLayout`]. Switching between monitor setups therefore never
//! loses or rewrites another setup's arrangement.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::geometry::{Point, Rect, Size};
use crate::monitor::{MonitorDescriptor, MonitorKey, TopologyId};

pub const DOCUMENT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(pub Uuid);

impl GroupId {
    pub fn new() -> Self {
        GroupId(Uuid::new_v4())
    }
}

impl Default for GroupId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for GroupId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Reference to a desktop item by its desktop-absolute parsing name:
/// a full path (`C:\Users\Public\Desktop\Google Chrome.lnk`) or a shell namespace id
/// (`::{645FF040-5081-101B-9F08-00AA002F954E}` = Recycle Bin). Compared case-insensitively.
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ItemRef(pub String);

impl ItemRef {
    pub fn new(s: impl Into<String>) -> Self {
        ItemRef(s.into())
    }
    pub fn matches(&self, parsing_name: &str) -> bool {
        self.0.eq_ignore_ascii_case(parsing_name)
    }
    /// Display-ish name: file stem or the raw namespace id.
    pub fn short_name(&self) -> &str {
        if self.0.starts_with("::") {
            return &self.0;
        }
        let base = self.0.rsplit(['\\', '/']).next().unwrap_or(&self.0);
        base.rsplit_once('.').map(|(stem, _)| stem).filter(|s| !s.is_empty()).unwrap_or(base)
    }
}

impl PartialEq for ItemRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PortalSort {
    #[default]
    Name,
    Modified,
    Type,
    Size,
}

/// How a folder view shows its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PortalLayout {
    /// Grid of icons / thumbnails with labels below.
    #[default]
    Icons,
    /// One row per item: small icon, name, date modified and size.
    List,
}

/// What a group shows. New content types (gadgets) are added as variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GroupKind {
    /// Real desktop icons positioned inside the group area.
    Icons,
    /// Live view of a folder, rendered by us.
    FolderPortal {
        path: String,
        #[serde(default)]
        sort: PortalSort,
        #[serde(default)]
        show_hidden: bool,
        /// Icon / thumbnail size in px (32, 48, 96, 160, 256).
        #[serde(default = "default_icon_size")]
        icon_size: u32,
        #[serde(default)]
        layout: PortalLayout,
    },
    /// A sticky note: free text drawn in the panel.
    Note {
        #[serde(default)]
        text: String,
        /// Text size in px.
        #[serde(default = "default_note_font")]
        font_size: u32,
    },
}

pub fn default_note_font() -> u32 {
    16
}

pub fn default_icon_size() -> u32 {
    48
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupStyle {
    /// `#RRGGBB` accent colour.
    pub color: String,
    /// Background opacity 0.0–1.0.
    pub opacity: f32,
}

impl Default for GroupStyle {
    fn default() -> Self {
        Self { color: "#2B2B2B".into(), opacity: 0.55 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: GroupId,
    pub title: String,
    pub kind: GroupKind,
    #[serde(default)]
    pub style: GroupStyle,
    /// Member icons in display order (only meaningful for [`GroupKind::Icons`]).
    #[serde(default)]
    pub items: Vec<ItemRef>,
    /// New desktop items are placed in this group.
    #[serde(default)]
    pub default_for_new_items: bool,
}

impl Group {
    pub fn new_icons(title: impl Into<String>) -> Self {
        Self {
            id: GroupId::new(),
            title: title.into(),
            kind: GroupKind::Icons,
            style: GroupStyle::default(),
            items: Vec::new(),
            default_for_new_items: false,
        }
    }
}

/// Where one group sits within one topology.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPlacement {
    pub monitor: MonitorKey,
    /// Rectangle relative to the monitor's top-left, in physical pixels at `monitor_size`.
    pub rect: Rect,
    /// Monitor resolution when the rectangle was recorded (for proportional scaling).
    pub monitor_size: Size,
    #[serde(default)]
    pub collapsed: bool,
}

/// A loose (ungrouped) desktop icon position within a topology.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconPlacement {
    pub monitor: MonitorKey,
    pub pos: Point,
    pub monitor_size: Size,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologyLayout {
    /// Snapshot of the monitors when this layout was last saved (for display/diagnostics).
    pub monitors: Vec<MonitorDescriptor>,
    #[serde(default)]
    pub placements: BTreeMap<GroupId, GroupPlacement>,
    #[serde(default)]
    pub loose_icons: BTreeMap<String, IconPlacement>,
    #[serde(with = "time::serde::rfc3339")]
    pub last_used: OffsetDateTime,
    /// Optional user label ("Home desk", "Laptop + TV").
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub version: u32,
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub topologies: BTreeMap<TopologyId, TopologyLayout>,
}

impl Default for Document {
    fn default() -> Self {
        Self { version: DOCUMENT_VERSION, groups: Vec::new(), topologies: BTreeMap::new() }
    }
}

impl Document {
    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }
    pub fn group_mut(&mut self, id: GroupId) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }
    /// The group that currently owns a desktop item, if any.
    pub fn group_of_item(&self, parsing_name: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.items.iter().any(|i| i.matches(parsing_name)))
    }
    /// Move an item into `target` (removing it from any other group). `index = None` appends.
    pub fn assign_item(&mut self, item: ItemRef, target: GroupId, index: Option<usize>) -> bool {
        if self.group(target).is_none() {
            return false;
        }
        for g in &mut self.groups {
            g.items.retain(|i| i != &item);
        }
        let g = self.group_mut(target).expect("checked above");
        let idx = index.unwrap_or(g.items.len()).min(g.items.len());
        g.items.insert(idx, item);
        true
    }
    /// Remove an item from whatever group holds it (it becomes a loose desktop icon).
    pub fn unassign_item(&mut self, item: &ItemRef) {
        for g in &mut self.groups {
            g.items.retain(|i| i != item);
        }
    }
    /// Delete a group and its placements in every topology. Its items become loose icons.
    pub fn remove_group(&mut self, id: GroupId) -> Option<Group> {
        let pos = self.groups.iter().position(|g| g.id == id)?;
        for t in self.topologies.values_mut() {
            t.placements.remove(&id);
        }
        Some(self.groups.remove(pos))
    }
    pub fn default_group(&self) -> Option<&Group> {
        self.groups.iter().find(|g| g.default_for_new_items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_moves_between_groups() {
        let mut d = Document::default();
        let a = Group::new_icons("A");
        let b = Group::new_icons("B");
        let (ia, ib) = (a.id, b.id);
        d.groups.extend([a, b]);
        let chrome = ItemRef::new(r"C:\Users\Public\Desktop\Google Chrome.lnk");
        assert!(d.assign_item(chrome.clone(), ia, None));
        assert!(d.assign_item(ItemRef::new(r"c:\users\public\desktop\google chrome.LNK"), ib, Some(0)));
        assert!(d.group(ia).unwrap().items.is_empty());
        assert_eq!(d.group(ib).unwrap().items.len(), 1);
        assert_eq!(d.group_of_item(&chrome.0).unwrap().id, ib);
        assert_eq!(chrome.short_name(), "Google Chrome");
    }

    #[test]
    fn json_roundtrip() {
        let mut d = Document::default();
        let mut g = Group::new_icons("Downloads");
        g.kind = GroupKind::FolderPortal {
            path: r"C:\Users\x\Downloads".into(),
            sort: PortalSort::Modified,
            show_hidden: false,
            icon_size: 96,
            layout: PortalLayout::List,
        };
        d.groups.push(g);
        let mut n = Group::new_icons("Todo");
        n.kind = GroupKind::Note { text: "milk\neggs".into(), font_size: 18 };
        d.groups.push(n);
        let s = serde_json::to_string_pretty(&d).unwrap();
        assert!(s.contains("\"type\": \"folder_portal\""));
        let back: Document = serde_json::from_str(&s).unwrap();
        assert_eq!(back, d);
    }
}
