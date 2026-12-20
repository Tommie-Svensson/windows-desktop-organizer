//! Structured layout edits (used by the MCP server / AI assistants).
//!
//! An AI never moves files or windows directly: it sends a batch of [`Op`]s. The batch is applied
//! to a *copy* of the document for the current monitor setup, validated (groups inside the work
//! area, no overlaps, items exist), and only then committed by the app — after a backup, so it
//! can be undone.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::engine::{self, Metrics};
use crate::geometry::{Rect, Size};
use crate::model::{Document, Group, GroupId, GroupKind, ItemRef, PortalLayout, PortalSort};
use crate::monitor::{MonitorDescriptor, Topology};

/// Rectangle relative to a monitor's top-left corner, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// One layout edit. Groups are referenced by id or (case-insensitive) title; desktop items by
/// display name (e.g. "Google Chrome") or full path; monitors by "primary", model/friendly name,
/// EDID id (e.g. "SAM0F9C") or key.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Create a new icon group. Without `rect` a free spot is found automatically.
    CreateGroup {
        title: String,
        /// Accent colour `#RRGGBB`.
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        rect: Option<MonRect>,
        /// Desktop items to move into the new group.
        #[serde(default)]
        items: Vec<String>,
    },
    /// Create a folder portal group (live view of a folder).
    CreateFolderPortal {
        title: String,
        path: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        rect: Option<MonRect>,
        /// Icon/thumbnail size in px: 32, 48, 96, 160 or 256 (default 48; use 160+ for image folders).
        #[serde(default)]
        icon_size: Option<u32>,
        /// "icons" (grid, default) or "list" (name, date, size per row).
        #[serde(default)]
        layout: Option<PortalLayout>,
    },
    /// Create a sticky note (a panel showing free text). Without `rect` a free spot is found.
    CreateNote {
        title: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        monitor: Option<String>,
        #[serde(default)]
        rect: Option<MonRect>,
        /// Text size in px (default 16).
        #[serde(default)]
        font_size: Option<u32>,
    },
    /// Change the text and/or text size of a note.
    SetNote {
        group: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        font_size: Option<u32>,
    },
    /// Change a folder portal: folder, sort order (name/modified/type/size), hidden files, icon size, layout.
    SetFolderView {
        group: String,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        sort: Option<PortalSort>,
        #[serde(default)]
        show_hidden: Option<bool>,
        #[serde(default)]
        icon_size: Option<u32>,
        /// "icons" or "list".
        #[serde(default)]
        layout: Option<PortalLayout>,
    },
    RenameGroup {
        group: String,
        title: String,
    },
    /// Delete a group; its icons become loose desktop icons (files are never deleted).
    DeleteGroup {
        group: String,
    },
    SetGroupStyle {
        group: String,
        #[serde(default)]
        color: Option<String>,
        /// Background opacity 0.0–1.0.
        #[serde(default)]
        opacity: Option<f32>,
    },
    /// Move/resize a group (rect relative to `monitor`, default: the group's current monitor).
    SetGroupRect {
        group: String,
        rect: MonRect,
        #[serde(default)]
        monitor: Option<String>,
    },
    /// Move desktop items into a group (removing them from any other group).
    MoveItems {
        items: Vec<String>,
        group: String,
        /// Insert position within the group (0 = first); default: append.
        #[serde(default)]
        position: Option<usize>,
    },
    /// Take items out of their groups (they become loose desktop icons).
    RemoveItems {
        items: Vec<String>,
    },
    /// Order the items of a group (unlisted items keep their relative order after the listed ones).
    OrderGroup {
        group: String,
        items: Vec<String>,
    },
    /// The group that receives new desktop files.
    SetDefaultGroup {
        group: String,
    },
    /// Arrange groups in a tidy non-overlapping grid on a monitor.
    AutoLayout {
        #[serde(default)]
        monitor: Option<String>,
        /// Groups to arrange (default: all groups currently on that monitor).
        #[serde(default)]
        groups: Vec<String>,
        /// Number of rows (default 3).
        #[serde(default)]
        rows: Option<u32>,
    },
}

/// A desktop item as currently shown by Explorer.
#[derive(Debug, Clone)]
pub struct DesktopItem {
    pub display_name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Default)]
pub struct ApplyReport {
    pub applied: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("op {index} ({op}): {msg}")]
    Invalid { index: usize, op: String, msg: String },
    #[error("resulting layout is invalid: {0}")]
    Layout(String),
}

pub fn parse_color(c: &str) -> Option<String> {
    let h = c.trim().trim_start_matches('#');
    (h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit())).then(|| format!("#{}", h.to_ascii_uppercase()))
}

pub fn find_group(doc: &Document, r: &str) -> Option<GroupId> {
    let r = r.trim();
    doc.groups
        .iter()
        .find(|g| g.id.to_string().eq_ignore_ascii_case(r))
        .or_else(|| doc.groups.iter().find(|g| g.title.eq_ignore_ascii_case(r)))
        .map(|g| g.id)
}

pub fn find_monitor<'a>(topo: &'a Topology, r: Option<&str>) -> Option<&'a MonitorDescriptor> {
    let Some(r) = r.map(str::trim).filter(|s| !s.is_empty()) else { return topo.primary() };
    if r.eq_ignore_ascii_case("primary") {
        return topo.primary();
    }
    let l = r.to_lowercase();
    let u = r.to_ascii_uppercase();
    topo.monitors.iter().find(|m| m.key.0.eq_ignore_ascii_case(r)).or_else(|| {
        topo.monitors.iter().find(|m| {
            m.key.edid_id().is_some_and(|e| e.starts_with(&u))
                || (!m.friendly_name.is_empty() && m.friendly_name.to_lowercase().contains(&l))
                || m.gdi_name.eq_ignore_ascii_case(r)
        })
    })
}

/// Resolve an item reference to a desktop item path. Also accepts items that are only known in
/// the document (not currently on the desktop) by exact path.
pub fn find_item(doc: &Document, items: &[DesktopItem], r: &str) -> Option<String> {
    let r = r.trim();
    items
        .iter()
        .find(|i| i.path.eq_ignore_ascii_case(r))
        .or_else(|| items.iter().find(|i| i.display_name.eq_ignore_ascii_case(r)))
        .or_else(|| items.iter().find(|i| ItemRef::new(i.path.clone()).short_name().eq_ignore_ascii_case(r)))
        .map(|i| i.path.clone())
        .or_else(|| doc.groups.iter().flat_map(|g| &g.items).find(|i| i.0.eq_ignore_ascii_case(r)).map(|i| i.0.clone()))
}

/// Default size for a new group holding `n` icons (4 columns, at least one row).
pub fn default_group_size(n: usize, m: &Metrics) -> Size {
    let cols = 4;
    let rows = n.div_ceil(cols).max(1) as i32;
    Size::new(2 * m.padding + cols as i32 * m.icon_cell.w, m.title_height + 2 * m.padding + rows * m.icon_cell.h)
}

/// Supported folder-view icon sizes.
pub const ICON_SIZES: [u32; 5] = [32, 48, 96, 160, 256];

/// Nearest supported icon size.
pub fn snap_icon_size(v: u32) -> u32 {
    *ICON_SIZES.iter().min_by_key(|s| s.abs_diff(v)).expect("non-empty")
}

/// Note text sizes (px).
pub const NOTE_FONTS: [u32; 4] = [13, 16, 20, 28];
/// Default size of a new note.
pub const NOTE_SIZE: Size = Size { w: 300, h: 220 };

/// Nearest supported note text size.
pub fn snap_note_font(v: u32) -> u32 {
    *NOTE_FONTS.iter().min_by_key(|s| s.abs_diff(v)).expect("non-empty")
}

/// First free spot of `size` inside `bounds` keeping `gap` to `others` (scan in 8 px steps).
pub fn find_free_rect(bounds: Rect, size: Size, others: &[Rect], gap: i32) -> Option<Rect> {
    let step = 8;
    let mut y = bounds.y + gap;
    while y + size.h <= bounds.bottom() {
        let mut x = bounds.x + gap;
        while x + size.w <= bounds.right() {
            let r = Rect::new(x, y, size.w, size.h);
            if engine::spaced_ok(r, bounds, others, gap) {
                return Some(r);
            }
            x += step;
        }
        y += step;
    }
    None
}

/// Free spot of `size` inside `bounds`, keeping `margin` to `others`, as close as possible to
/// `target` (its top-left). Scans in 8 px steps.
pub fn find_free_rect_near(
    bounds: Rect,
    size: Size,
    others: &[Rect],
    target: crate::geometry::Point,
    margin: i32,
) -> Option<Rect> {
    let step = 8;
    let mut best: Option<(i64, Rect)> = None;
    let mut y = bounds.y + margin;
    while y + size.h <= bounds.bottom() - margin / 2 {
        let mut x = bounds.x + margin;
        while x + size.w <= bounds.right() - margin / 2 {
            let r = Rect::new(x, y, size.w, size.h);
            if engine::spaced_ok(r, bounds, others, margin) {
                let d = ((x - target.x) as i64).pow(2) + ((y - target.y) as i64).pow(2);
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, r));
                }
            }
            x += step;
        }
        y += step;
    }
    best.map(|(_, r)| r)
}

/// Current on-screen rects (virtual px) of all placed groups for `topo`.
fn current_rects(doc: &Document, topo: &Topology, m: &Metrics) -> Vec<(GroupId, Rect)> {
    engine::resolve(doc, topo, m).groups.into_iter().filter(|g| !g.parked).map(|g| (g.id, g.rect)).collect()
}

fn to_virtual(mon: &MonitorDescriptor, r: MonRect) -> Rect {
    Rect::new(mon.bounds.x + r.x, mon.bounds.y + r.y, r.w, r.h)
}

/// An explicit monitor-relative rect must lie inside the monitor's work area.
fn check_fits(mon: &MonitorDescriptor, r: MonRect) -> Result<Rect, String> {
    let v = to_virtual(mon, r);
    let wa = mon.work_area;
    if v.x < wa.x || v.y < wa.y || v.right() > wa.right() || v.bottom() > wa.bottom() {
        return Err(format!(
            "rect {},{} {}x{} does not fit the usable area of {} (x {}..{}, y {}..{}, monitor-relative)",
            r.x,
            r.y,
            r.w,
            r.h,
            mon.friendly_name,
            wa.x - mon.bounds.x,
            wa.right() - mon.bounds.x,
            wa.y - mon.bounds.y,
            wa.bottom() - mon.bounds.y
        ));
    }
    Ok(v)
}

/// Apply `ops` to `doc` for the live topology. On error `doc` may be partially modified — callers
/// apply to a clone and only commit on success.
pub fn apply(
    doc: &mut Document,
    topo: &Topology,
    items: &[DesktopItem],
    ops: &[Op],
    m: &Metrics,
) -> Result<ApplyReport, OpError> {
    let mut rep = ApplyReport::default();
    // Make sure the live topology has its own layout entry (adopt derived placements).
    let resolved = engine::resolve(doc, topo, m);
    if resolved.source != engine::ResolveSource::Exact {
        engine::adopt(doc, topo, &resolved);
    }
    let before = current_rects(doc, topo, m);
    for (index, op) in ops.iter().enumerate() {
        let name = serde_json::to_value(op).ok().and_then(|v| v["op"].as_str().map(String::from)).unwrap_or_default();
        let bad = |msg: String| OpError::Invalid { index, op: name.clone(), msg };
        let group = |doc: &Document, r: &str| find_group(doc, r).ok_or_else(|| bad(format!("no group named {r:?}")));
        match op {
            Op::CreateGroup { title, color, monitor, rect, items: its } => {
                if find_group(doc, title).is_some() {
                    return Err(bad(format!("a group named {title:?} already exists")));
                }
                let mon =
                    find_monitor(topo, monitor.as_deref()).ok_or_else(|| bad(format!("no monitor {monitor:?}")))?;
                let mut g = Group::new_icons(title.clone());
                if let Some(c) = color {
                    g.style.color = parse_color(c).ok_or_else(|| bad(format!("bad colour {c:?}")))?;
                }
                g.style.opacity = 0.9;
                let gid = g.id;
                doc.groups.push(g);
                let r = match rect {
                    Some(r) => check_fits(mon, *r).map_err(bad)?,
                    None => {
                        let others: Vec<Rect> = current_rects(doc, topo, m).into_iter().map(|(_, r)| r).collect();
                        find_free_rect(mon.work_area, default_group_size(its.len(), m), &others, m.spacing)
                            .ok_or_else(|| bad("no free space on that monitor; give a rect or shrink groups".into()))?
                    }
                };
                engine::capture_group(doc, topo, gid, r, false);
                for it in its {
                    let path = find_item(doc, items, it).ok_or_else(|| bad(format!("no desktop item {it:?}")))?;
                    doc.assign_item(ItemRef::new(path), gid, None);
                }
                rep.applied.push(format!("created group {title:?} with {} items", its.len()));
            }
            Op::CreateFolderPortal { title, path, color, monitor, rect, icon_size, layout } => {
                if find_group(doc, title).is_some() {
                    return Err(bad(format!("a group named {title:?} already exists")));
                }
                let mon =
                    find_monitor(topo, monitor.as_deref()).ok_or_else(|| bad(format!("no monitor {monitor:?}")))?;
                let mut g = Group::new_icons(title.clone());
                g.kind = GroupKind::FolderPortal {
                    path: path.clone(),
                    sort: PortalSort::Modified,
                    show_hidden: false,
                    icon_size: icon_size.map(snap_icon_size).unwrap_or_else(crate::model::default_icon_size),
                    layout: layout.unwrap_or_default(),
                };
                if let Some(c) = color {
                    g.style.color = parse_color(c).ok_or_else(|| bad(format!("bad colour {c:?}")))?;
                }
                g.style.opacity = 0.9;
                let gid = g.id;
                doc.groups.push(g);
                let r = match rect {
                    Some(r) => check_fits(mon, *r).map_err(bad)?,
                    None => {
                        let others: Vec<Rect> = current_rects(doc, topo, m).into_iter().map(|(_, r)| r).collect();
                        find_free_rect(mon.work_area, default_group_size(12, m), &others, m.spacing)
                            .ok_or_else(|| bad("no free space on that monitor".into()))?
                    }
                };
                engine::capture_group(doc, topo, gid, r, false);
                rep.applied.push(format!("created folder portal {title:?} -> {path}"));
            }
            Op::CreateNote { title, text, color, monitor, rect, font_size } => {
                if find_group(doc, title).is_some() {
                    return Err(bad(format!("a group named {title:?} already exists")));
                }
                let mon =
                    find_monitor(topo, monitor.as_deref()).ok_or_else(|| bad(format!("no monitor {monitor:?}")))?;
                let mut g = Group::new_icons(title.clone());
                g.kind = GroupKind::Note {
                    text: text.clone(),
                    font_size: font_size.map(snap_note_font).unwrap_or_else(crate::model::default_note_font),
                };
                g.style.color = "#E2A336".into();
                if let Some(c) = color {
                    g.style.color = parse_color(c).ok_or_else(|| bad(format!("bad colour {c:?}")))?;
                }
                g.style.opacity = 0.9;
                let gid = g.id;
                doc.groups.push(g);
                let r = match rect {
                    Some(r) => check_fits(mon, *r).map_err(bad)?,
                    None => {
                        let others: Vec<Rect> = current_rects(doc, topo, m).into_iter().map(|(_, r)| r).collect();
                        find_free_rect(mon.work_area, NOTE_SIZE, &others, m.spacing)
                            .ok_or_else(|| bad("no free space on that monitor".into()))?
                    }
                };
                engine::capture_group(doc, topo, gid, r, false);
                rep.applied.push(format!("created note {title:?}"));
            }
            Op::SetNote { group: g, text, font_size } => {
                let gid = group(doc, g)?;
                let grp = doc.group_mut(gid).expect("found");
                let GroupKind::Note { text: t, font_size: f } = &mut grp.kind else {
                    return Err(bad(format!("{g:?} is not a note")));
                };
                if let Some(v) = text {
                    *t = v.clone();
                }
                if let Some(v) = font_size {
                    *f = snap_note_font(*v);
                }
                rep.applied.push(format!("updated note {g:?}"));
            }
            Op::SetFolderView { group: g, path, sort, show_hidden, icon_size, layout } => {
                let gid = group(doc, g)?;
                let grp = doc.group_mut(gid).expect("found");
                let GroupKind::FolderPortal { path: p, sort: s, show_hidden: h, icon_size: i, layout: l } =
                    &mut grp.kind
                else {
                    return Err(bad(format!("{g:?} is not a folder view")));
                };
                if let Some(v) = layout {
                    *l = *v;
                }
                if let Some(v) = path {
                    *p = v.clone();
                }
                if let Some(v) = sort {
                    *s = *v;
                }
                if let Some(v) = show_hidden {
                    *h = *v;
                }
                if let Some(v) = icon_size {
                    *i = snap_icon_size(*v);
                }
                rep.applied.push(format!("updated folder view {g:?}"));
            }
            Op::RenameGroup { group: g, title } => {
                let gid = group(doc, g)?;
                if find_group(doc, title).is_some_and(|o| o != gid) {
                    return Err(bad(format!("a group named {title:?} already exists")));
                }
                doc.group_mut(gid).expect("found").title = title.clone();
                rep.applied.push(format!("renamed {g:?} to {title:?}"));
            }
            Op::DeleteGroup { group: g } => {
                let gid = group(doc, g)?;
                let removed = doc.remove_group(gid).expect("found");
                rep.applied.push(format!("deleted group {g:?} ({} icons are now loose)", removed.items.len()));
            }
            Op::SetGroupStyle { group: g, color, opacity } => {
                let gid = group(doc, g)?;
                let color = match color {
                    Some(c) => Some(parse_color(c).ok_or_else(|| bad(format!("bad colour {c:?}")))?),
                    None => None,
                };
                let grp = doc.group_mut(gid).expect("found");
                if let Some(c) = color {
                    grp.style.color = c;
                }
                if let Some(o) = opacity {
                    grp.style.opacity = o.clamp(0.1, 1.0);
                }
                rep.applied.push(format!("restyled {g:?}"));
            }
            Op::SetGroupRect { group: g, rect, monitor } => {
                let gid = group(doc, g)?;
                let mon = match monitor {
                    Some(mr) => find_monitor(topo, Some(mr)).ok_or_else(|| bad(format!("no monitor {mr:?}")))?,
                    None => {
                        let cur = current_rects(doc, topo, m).into_iter().find(|(id, _)| *id == gid).map(|(_, r)| r);
                        cur.and_then(|r| engine::best_monitor(topo, r))
                            .or_else(|| topo.primary())
                            .ok_or_else(|| bad("no monitor".into()))?
                    }
                };
                let min = engine::min_panel_size(m);
                if rect.w < min.w || rect.h < min.h {
                    return Err(bad(format!("too small; minimum is {}x{}", min.w, min.h)));
                }
                let v = check_fits(mon, *rect).map_err(bad)?;
                engine::capture_group(doc, topo, gid, v, false);
                rep.applied.push(format!(
                    "placed {g:?} at {},{} {}x{} on {}",
                    rect.x, rect.y, rect.w, rect.h, mon.friendly_name
                ));
            }
            Op::MoveItems { items: its, group: g, position } => {
                let gid = group(doc, g)?;
                if doc.group(gid).is_some_and(|x| x.kind != GroupKind::Icons) {
                    return Err(bad(format!("{g:?} is a folder view or note; it cannot hold desktop icons")));
                }
                let mut pos = *position;
                for it in its {
                    let path = find_item(doc, items, it).ok_or_else(|| bad(format!("no desktop item {it:?}")))?;
                    doc.assign_item(ItemRef::new(path), gid, pos);
                    pos = pos.map(|p| p + 1);
                }
                rep.applied.push(format!("moved {} items to {g:?}", its.len()));
            }
            Op::RemoveItems { items: its } => {
                for it in its {
                    let path = find_item(doc, items, it).ok_or_else(|| bad(format!("no desktop item {it:?}")))?;
                    doc.unassign_item(&ItemRef::new(path));
                }
                rep.applied.push(format!("removed {} items from their groups", its.len()));
            }
            Op::OrderGroup { group: g, items: its } => {
                let gid = group(doc, g)?;
                let mut wanted = Vec::new();
                for it in its {
                    let path = find_item(doc, items, it).ok_or_else(|| bad(format!("no desktop item {it:?}")))?;
                    wanted.push(ItemRef::new(path));
                }
                let grp = doc.group_mut(gid).expect("found");
                let mut ordered: Vec<ItemRef> = wanted.iter().filter(|w| grp.items.contains(w)).cloned().collect();
                for i in &grp.items {
                    if !ordered.contains(i) {
                        ordered.push(i.clone());
                    }
                }
                let skipped = wanted.len() - wanted.iter().filter(|w| grp.items.contains(w)).count();
                if skipped > 0 {
                    rep.warnings.push(format!("{skipped} listed items are not in {g:?} and were ignored"));
                }
                grp.items = ordered;
                rep.applied.push(format!("reordered {g:?}"));
            }
            Op::SetDefaultGroup { group: g } => {
                let gid = group(doc, g)?;
                for grp in &mut doc.groups {
                    grp.default_for_new_items = grp.id == gid;
                }
                rep.applied.push(format!("{g:?} now receives new desktop files"));
            }
            Op::AutoLayout { monitor, groups, rows } => {
                let mon =
                    find_monitor(topo, monitor.as_deref()).ok_or_else(|| bad(format!("no monitor {monitor:?}")))?;
                let ids: Vec<GroupId> = if groups.is_empty() {
                    current_rects(doc, topo, m)
                        .into_iter()
                        .filter(|(_, r)| engine::best_monitor(topo, *r).is_some_and(|b| b.key == mon.key))
                        .map(|(id, _)| id)
                        .collect()
                } else {
                    groups.iter().map(|g| group(doc, g)).collect::<Result<_, _>>()?
                };
                // keep document order
                let ids: Vec<GroupId> = doc.groups.iter().map(|g| g.id).filter(|id| ids.contains(id)).collect();
                if ids.is_empty() {
                    rep.warnings.push("auto_layout: no groups to arrange".into());
                    continue;
                }
                let rows = rows.unwrap_or(3).clamp(1, 8) as usize;
                let rows = rows.min(ids.len());
                let cols = ids.len().div_ceil(rows);
                let (gap, margin) = (m.spacing.max(4), m.spacing.max(16));
                let wa = mon.work_area;
                let cw = (wa.w - 2 * margin - (cols as i32 - 1) * gap) / cols as i32;
                let rh = (wa.h - 2 * margin - (rows as i32 - 1) * gap) / rows as i32;
                let min = engine::min_panel_size(m);
                if cw < min.w || rh < min.h {
                    return Err(bad("too many groups for that monitor; use more rows or another monitor".into()));
                }
                for (i, gid) in ids.iter().enumerate() {
                    let (c, r) = (i / rows, i % rows);
                    let rect =
                        Rect::new(wa.x + margin + c as i32 * (cw + gap), wa.y + margin + r as i32 * (rh + gap), cw, rh);
                    engine::capture_group(doc, topo, *gid, rect, false);
                }
                rep.applied.push(format!(
                    "arranged {} groups in {cols} columns x {rows} rows on {}",
                    ids.len(),
                    mon.friendly_name
                ));
            }
        }
    }
    validate(doc, topo, m)?;
    check_spacing(&before, doc, topo, m)?;
    Ok(rep)
}

/// Groups this batch moved, resized or created must keep `m.spacing` to all other groups
/// (untouched existing groups are not re-checked against each other).
fn check_spacing(before: &[(GroupId, Rect)], doc: &Document, topo: &Topology, m: &Metrics) -> Result<(), OpError> {
    if m.spacing <= 0 {
        return Ok(());
    }
    let after = current_rects(doc, topo, m);
    let title = |id: GroupId| doc.group(id).map(|g| g.title.clone()).unwrap_or_default();
    for (a, ra) in &after {
        if before.iter().any(|(b, rb)| b == a && rb == ra) {
            continue; // unchanged
        }
        for (b, rb) in after.iter().filter(|(b, _)| b != a) {
            if engine::grown(rb, m.spacing).intersects(ra) {
                return Err(OpError::Layout(format!(
                    "groups {:?} and {:?} are closer than the panel spacing ({} px); leave at least {} px between groups",
                    title(*a),
                    title(*b),
                    m.spacing,
                    m.spacing
                )));
            }
        }
    }
    Ok(())
}

/// All visible groups must lie inside their monitor's work area and must not overlap.
pub fn validate(doc: &Document, topo: &Topology, m: &Metrics) -> Result<(), OpError> {
    let rects = current_rects(doc, topo, m);
    let title = |id: GroupId| doc.group(id).map(|g| g.title.clone()).unwrap_or_default();
    for (i, (a, ra)) in rects.iter().enumerate() {
        let mon = engine::best_monitor(topo, *ra).ok_or_else(|| OpError::Layout("no monitor".into()))?;
        let wa = mon.work_area;
        if ra.x < wa.x || ra.y < wa.y || ra.right() > wa.right() || ra.bottom() > wa.bottom() {
            return Err(OpError::Layout(format!(
                "group {:?} ({},{} {}x{}) is outside the work area of {} ({}x{})",
                title(*a),
                ra.x - mon.bounds.x,
                ra.y - mon.bounds.y,
                ra.w,
                ra.h,
                mon.friendly_name,
                wa.w,
                wa.h
            )));
        }
        for (b, rb) in &rects[i + 1..] {
            if ra.intersects(rb) {
                return Err(OpError::Layout(format!("groups {:?} and {:?} overlap", title(*a), title(*b))));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::tests::{PHL, SAM, mon};

    fn setup() -> (Document, Topology, Vec<DesktopItem>, Metrics) {
        let m = Metrics::default();
        let topo = Topology::new(vec![mon(SAM, 0, 5120, 1440, true), mon(PHL, 5120, 1920, 1080, false)]);
        let mut doc = Document::default();
        let mut g = Group::new_icons("Games");
        g.items.push(ItemRef::new(r"C:\Desktop\Steam.lnk"));
        let gid = g.id;
        doc.groups.push(g);
        engine::capture_group(&mut doc, &topo, gid, Rect::new(100, 100, 500, 300), false);
        let items = ["Steam", "Code", "Chrome"]
            .iter()
            .map(|n| DesktopItem { display_name: n.to_string(), path: format!(r"C:\Desktop\{n}.lnk") })
            .collect();
        (doc, topo, items, m)
    }

    #[test]
    fn create_group_finds_free_space_and_moves_items() {
        let (mut doc, topo, items, m) = setup();
        let ops: Vec<Op> = serde_json::from_value(serde_json::json!([
            {"op": "create_group", "title": "Dev", "color": "#00aa88", "items": ["Code", "chrome"]},
            {"op": "move_items", "items": ["Steam"], "group": "dev", "position": 0}
        ]))
        .unwrap();
        let rep = apply(&mut doc, &topo, &items, &ops, &m).unwrap();
        assert_eq!(rep.applied.len(), 2);
        let dev = doc.group(find_group(&doc, "Dev").unwrap()).unwrap();
        assert_eq!(dev.style.color, "#00AA88");
        assert_eq!(dev.items[0].0, r"C:\Desktop\Steam.lnk");
        assert_eq!(dev.items.len(), 3);
        assert!(doc.group(find_group(&doc, "games").unwrap()).unwrap().items.is_empty());
    }

    #[test]
    fn overlapping_or_offscreen_layouts_are_rejected() {
        let (mut doc, topo, items, m) = setup();
        let ops = vec![Op::CreateGroup {
            title: "X".into(),
            color: None,
            monitor: None,
            rect: Some(MonRect { x: 300, y: 200, w: 400, h: 300 }),
            items: vec![],
        }];
        assert!(matches!(apply(&mut doc.clone(), &topo, &items, &ops, &m), Err(OpError::Layout(_))));
        let ops = vec![Op::SetGroupRect {
            group: "Games".into(),
            rect: MonRect { x: 1800, y: 100, w: 400, h: 300 },
            monitor: Some("PHL".into()),
        }];
        assert!(matches!(apply(&mut doc, &topo, &items, &ops, &m), Err(OpError::Invalid { .. })));
    }

    #[test]
    fn free_rect_near_target() {
        let bounds = Rect::new(0, 0, 1000, 800);
        let others = [Rect::new(0, 0, 600, 400)];
        let r = find_free_rect_near(bounds, Size::new(200, 150), &others, crate::geometry::Point::new(100, 100), 12)
            .unwrap();
        assert!(!r.intersects(&others[0]));
        assert!(r.x >= 612 || r.y >= 412, "{r:?}");
        assert!(r.x < 700 && r.y < 150 || r.y < 450 && r.x < 150, "should be close to the target: {r:?}");
        assert!(find_free_rect_near(bounds, Size::new(2000, 10), &[], crate::geometry::Point::new(0, 0), 12).is_none());
    }

    #[test]
    fn unknown_references_and_auto_layout() {
        let (mut doc, topo, items, m) = setup();
        let bad = vec![Op::MoveItems { items: vec!["Nope".into()], group: "Games".into(), position: None }];
        assert!(matches!(apply(&mut doc.clone(), &topo, &items, &bad, &m), Err(OpError::Invalid { .. })));
        let ops: Vec<Op> = serde_json::from_value(serde_json::json!([
            {"op": "create_group", "title": "A"}, {"op": "create_group", "title": "B"},
            {"op": "create_group", "title": "C", "monitor": "PHL"},
            {"op": "auto_layout", "monitor": "primary", "rows": 2}
        ]))
        .unwrap();
        let rep = apply(&mut doc, &topo, &items, &ops, &m).unwrap();
        assert!(rep.applied.last().unwrap().contains("arranged 3 groups in 2 columns x 2 rows"));
        validate(&doc, &topo, &m).unwrap();
    }
}
