//! Layout engine: resolve the document against the live monitor topology and compute icon slots.

use std::collections::BTreeMap;

use time::OffsetDateTime;

use crate::geometry::{Point, Rect, Size};
use crate::model::{Document, GroupId, GroupPlacement, TopologyLayout};
use crate::monitor::{MonitorKey, Topology, TopologyId};

/// How the placements for the current topology were obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveSource {
    /// A layout saved for exactly this set of monitors.
    Exact,
    /// Same monitors (EDID ids) on different connectors; keys were remapped.
    Remapped,
    /// Never-seen topology: every group placed by the fallback chain (see [`resolve`]).
    Derived,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGroup {
    pub id: GroupId,
    pub monitor: MonitorKey,
    /// Rectangle in virtual-screen physical pixels.
    pub rect: Rect,
    pub collapsed: bool,
    /// True when there was no room for the group and it was parked on the primary monitor.
    pub parked: bool,
    /// Not in this topology's own layout: placed by the fallback chain (see [`resolve`]).
    pub relocated: bool,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub topology: TopologyId,
    pub source: ResolveSource,
    pub groups: Vec<ResolvedGroup>,
}

/// Visual metrics used to place groups and icons (physical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    /// Explorer's desktop icon cell size (IFolderView::GetSpacing).
    pub icon_cell: Size,
    pub title_height: i32,
    pub padding: i32,
    /// Width of a collapsed (parked) group.
    pub parked_width: i32,
    /// Gap kept between panels (and to the screen edges when snapping).
    pub spacing: i32,
    /// Explorer's desktop icon size (px). An icon's position is the top-left of the icon image
    /// and its label is centred below it, so icons are offset by `(icon_cell.w - icon_px) / 2`
    /// to sit centred in their cell (equal padding left and right).
    pub icon_px: i32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            icon_cell: Size::new(91, 91),
            title_height: 30,
            padding: 6,
            parked_width: 260,
            spacing: DEFAULT_SPACING,
            icon_px: 91,
        }
    }
}

fn to_virtual(p: &GroupPlacement, mon_bounds: Rect) -> Rect {
    p.rect.scale_between(p.monitor_size, mon_bounds.size()).offset(mon_bounds.x, mon_bounds.y).clamp_into(&mon_bounds)
}

/// Resolve every group of `doc` to an on-screen rectangle for `topo`.
///
/// Groups in the topology's own layout (exact, or the same monitors on other ports) are used
/// as saved. Every other group, e.g. one that lived on a monitor that is gone now or was
/// created while another monitor setup was active, is placed by a fallback chain:
/// its most recent placement on a monitor that is connected now, else the nearest free spot
/// on the primary monitor (then the others) at its usual size, else it is parked (collapsed
/// at the right edge of the primary monitor). Fallback placements never overlap other groups.
pub fn resolve(doc: &Document, topo: &Topology, m: &Metrics) -> Resolved {
    let id = topo.id();
    let mut source = ResolveSource::Derived;
    let mut chosen: BTreeMap<GroupId, (MonitorKey, GroupPlacement)> = BTreeMap::new();

    if let Some(layout) = doc.topologies.get(&id) {
        source = ResolveSource::Exact;
        for (gid, p) in &layout.placements {
            if topo.monitor(&p.monitor).is_some() {
                chosen.insert(*gid, (p.monitor.clone(), p.clone()));
            }
        }
    } else if let Some(layout) = find_remappable(doc, topo) {
        source = ResolveSource::Remapped;
        for (gid, p) in &layout.placements {
            if let Some(k) = remap_key(&p.monitor, topo) {
                chosen.insert(*gid, (k, p.clone()));
            }
        }
    }

    let mut out = Vec::with_capacity(doc.groups.len());
    let mut taken: Vec<Rect> = Vec::new();
    for g in &doc.groups {
        if let Some((key, p)) = chosen.get(&g.id) {
            let mon = topo.monitor(key).expect("chosen only from connected monitors");
            let rect = to_virtual(p, mon.bounds);
            taken.push(if p.collapsed { Rect::new(rect.x, rect.y, rect.w, m.title_height) } else { rect });
            out.push(ResolvedGroup {
                id: g.id,
                monitor: key.clone(),
                rect,
                collapsed: p.collapsed,
                parked: false,
                relocated: false,
            });
        }
    }

    // Most recently used layouts first.
    let mut layouts: Vec<&TopologyLayout> = doc.topologies.iter().filter(|(k, _)| **k != id).map(|(_, l)| l).collect();
    layouts.sort_by_key(|l| std::cmp::Reverse(l.last_used));
    let primary = topo.primary();
    let mut monitors: Vec<&crate::monitor::MonitorDescriptor> = topo.monitors.iter().collect();
    monitors.sort_by_key(|mon| !mon.primary);
    let mut park_y = primary.map(|p| p.work_area.y + m.padding).unwrap_or(0);
    let gap = m.spacing;
    for g in doc.groups.iter().filter(|g| !chosen.contains_key(&g.id)) {
        let history: Vec<&GroupPlacement> = layouts.iter().filter_map(|l| l.placements.get(&g.id)).collect();
        // 1. Its latest spot on a monitor that is connected now (keys or same EDID elsewhere).
        let on_connected = history.iter().find_map(|p| {
            let key = remap_key(&p.monitor, topo)?;
            let mon = topo.monitor(&key)?;
            let r = to_virtual(p, mon.bounds).clamp_into(&mon.work_area);
            let r =
                if spaced_ok(r, mon.work_area, &taken, gap) { r } else { nearest_free(r, mon.work_area, &taken, gap)? };
            Some((key, r, p.collapsed))
        });
        // 2. A free spot at its usual size, near the same relative position, primary first.
        let anywhere = || {
            let p = history.iter().find(|p| !p.collapsed).or(history.first())?;
            monitors.iter().find_map(|mon| {
                let wa = mon.work_area;
                let size = Size::new(p.rect.w.min(wa.w), p.rect.h.min(wa.h));
                let x = wa.x + p.rect.x * wa.w / p.monitor_size.w.max(1);
                let y = wa.y + p.rect.y * wa.h / p.monitor_size.h.max(1);
                let r = Rect::new(x, y, size.w, size.h).clamp_into(&wa);
                let r = if spaced_ok(r, wa, &taken, gap) { r } else { nearest_free(r, wa, &taken, gap)? };
                Some((mon.key.clone(), r, false))
            })
        };
        match on_connected.or_else(anywhere) {
            Some((key, rect, collapsed)) => {
                taken.push(if collapsed { Rect::new(rect.x, rect.y, rect.w, m.title_height) } else { rect });
                out.push(ResolvedGroup { id: g.id, monitor: key, rect, collapsed, parked: false, relocated: true });
            }
            None => {
                let Some(pm) = primary else { continue };
                // Park collapsed at the right edge of the primary work area, stacked downwards.
                let wa = pm.work_area;
                let rect = Rect::new(wa.right() - m.parked_width - m.padding, park_y, m.parked_width, m.title_height)
                    .clamp_into(&wa);
                park_y += m.title_height + m.padding;
                out.push(ResolvedGroup {
                    id: g.id,
                    monitor: pm.key.clone(),
                    rect,
                    collapsed: true,
                    parked: true,
                    relocated: true,
                });
            }
        }
    }
    // Keep the document's group order.
    let order: BTreeMap<GroupId, usize> = doc.groups.iter().enumerate().map(|(i, g)| (g.id, i)).collect();
    out.sort_by_key(|g| order.get(&g.id).copied().unwrap_or(usize::MAX));
    Resolved { topology: id, source, groups: out }
}

impl Resolved {
    /// Groups that were not in this topology's own layout (placed by the fallback chain).
    pub fn relocated(&self) -> usize {
        self.groups.iter().filter(|g| g.relocated).count()
    }

    /// Should the result be stored as this topology's own layout? True for a new topology
    /// or when groups had to be placed; storing it means later edits only touch this setup.
    pub fn needs_adopt(&self) -> bool {
        self.source != ResolveSource::Exact || self.relocated() > 0
    }
}

fn find_remappable<'a>(doc: &'a Document, topo: &Topology) -> Option<&'a TopologyLayout> {
    let sig = topo.edid_signature();
    doc.topologies
        .values()
        .filter(|l| {
            let t = Topology::new(l.monitors.clone());
            t.edid_signature() == sig
        })
        .max_by_key(|l| l.last_used)
}

fn remap_key(old: &MonitorKey, topo: &Topology) -> Option<MonitorKey> {
    if topo.monitor(old).is_some() {
        return Some(old.clone());
    }
    let edid = old.edid_id()?;
    let mut candidates = topo.monitors.iter().filter(|m| m.key.edid_id() == Some(edid));
    let first = candidates.next()?;
    // Ambiguous if two identical monitors moved; only remap when unique.
    candidates.next().is_none().then(|| first.key.clone())
}

/// Record a group's on-screen rectangle (virtual px) for the current topology.
/// The group is attached to the monitor that contains most of it.
pub fn capture_group(doc: &mut Document, topo: &Topology, gid: GroupId, rect: Rect, collapsed: bool) -> bool {
    let Some(mon) = best_monitor(topo, rect) else { return false };
    let placement = GroupPlacement {
        monitor: mon.key.clone(),
        rect: rect.offset(-mon.bounds.x, -mon.bounds.y),
        monitor_size: mon.bounds.size(),
        collapsed,
    };
    let layout = layout_entry(doc, topo);
    layout.placements.insert(gid, placement);
    true
}

/// Make sure a layout entry exists for this topology, refresh its monitor snapshot and timestamp.
pub fn layout_entry<'a>(doc: &'a mut Document, topo: &Topology) -> &'a mut TopologyLayout {
    let entry = doc.topologies.entry(topo.id()).or_insert_with(|| TopologyLayout {
        monitors: topo.monitors.clone(),
        placements: BTreeMap::new(),
        loose_icons: BTreeMap::new(),
        last_used: OffsetDateTime::now_utc(),
        label: None,
    });
    entry.monitors = topo.monitors.clone();
    entry.last_used = OffsetDateTime::now_utc();
    entry
}

/// Persist the resolved (possibly derived/remapped) placements as this topology's own layout,
/// so that later edits only touch this topology.
pub fn adopt(doc: &mut Document, topo: &Topology, resolved: &Resolved) {
    let mut placements = BTreeMap::new();
    for g in &resolved.groups {
        if let Some(mon) = topo.monitor(&g.monitor) {
            placements.insert(
                g.id,
                GroupPlacement {
                    monitor: g.monitor.clone(),
                    rect: g.rect.offset(-mon.bounds.x, -mon.bounds.y),
                    monitor_size: mon.bounds.size(),
                    collapsed: g.collapsed,
                },
            );
        }
    }
    let entry = layout_entry(doc, topo);
    entry.placements = placements;
}

/// The monitor that contains most of `r` (or the primary).
pub fn best_monitor(topo: &Topology, r: Rect) -> Option<&crate::monitor::MonitorDescriptor> {
    let area = |a: &Rect| -> i64 {
        let x = (r.right().min(a.right()) - r.x.max(a.x)).max(0) as i64;
        let y = (r.bottom().min(a.bottom()) - r.y.max(a.y)).max(0) as i64;
        x * y
    };
    topo.monitors.iter().max_by_key(|m| area(&m.bounds)).filter(|m| area(&m.bounds) > 0).or_else(|| topo.primary())
}

/// Free desktop spots for `count` loose icons that ended up under a panel: grid cells (column by
/// column, like Explorer's own order) in `work_areas` (first = preferred) that touch no panel
/// in `blocked` and no icon at `occupied`. Returns icon positions (fewer if the desktop is full).
pub fn free_icon_spots(
    work_areas: &[Rect],
    blocked: &[Rect],
    occupied: &[Point],
    count: usize,
    m: &Metrics,
) -> Vec<Point> {
    let (cw, ch) = (m.icon_cell.w, m.icon_cell.h);
    let dx = (cw - m.icon_px).max(0) / 2;
    let mut taken: Vec<Rect> = occupied.iter().map(|p| Rect::new(p.x - dx, p.y, cw, ch)).collect();
    let mut out = Vec::new();
    for wa in work_areas {
        let mut x = wa.x + 2;
        while x + cw <= wa.right() && out.len() < count {
            let mut y = wa.y + 2;
            while y + ch <= wa.bottom() && out.len() < count {
                let cell = Rect::new(x, y, cw, ch);
                if !blocked.iter().any(|b| b.intersects(&cell)) && !taken.iter().any(|t| t.intersects(&cell)) {
                    out.push(Point::new(x + dx, y));
                    taken.push(cell);
                }
                y += ch;
            }
            x += cw;
        }
    }
    out
}

/// Top-left positions (virtual px) for `count` icons inside a group rectangle, row-major.
/// Icons that do not fit are placed on further rows (the group grows visually / overflows).
pub fn icon_slots(group: Rect, count: usize, m: &Metrics) -> Vec<Point> {
    let inner_x = group.x + m.padding;
    let inner_y = group.y + m.title_height + m.padding;
    let inner_w = (group.w - 2 * m.padding).max(m.icon_cell.w);
    let cols = (inner_w / m.icon_cell.w).max(1) as usize;
    let dx = (m.icon_cell.w - m.icon_px).max(0) / 2;
    (0..count)
        .map(|i| {
            let (r, c) = (i / cols, i % cols);
            Point::new(inner_x + dx + c as i32 * m.icon_cell.w, inner_y + r as i32 * m.icon_cell.h)
        })
        .collect()
}

/// Index at which an icon dropped at `p` should be inserted into a group of `count` icons.
pub fn drop_index(group: Rect, count: usize, p: Point, m: &Metrics) -> usize {
    let inner_w = (group.w - 2 * m.padding).max(m.icon_cell.w);
    let cols = (inner_w / m.icon_cell.w).max(1);
    let c = ((p.x - group.x - m.padding) / m.icon_cell.w).clamp(0, cols - 1);
    let r = ((p.y - group.y - m.title_height - m.padding) / m.icon_cell.h).max(0);
    ((r * cols + c) as usize).min(count)
}

/// Default gap kept between panels (px); the app overrides it from settings.
pub const DEFAULT_SPACING: i32 = 16;

/// Smallest panel that still shows one icon.
pub fn min_panel_size(m: &Metrics) -> crate::geometry::Size {
    crate::geometry::Size::new(2 * m.padding + m.icon_cell.w, m.title_height + 2 * m.padding + m.icon_cell.h)
}

/// `o` grown by `gap` on every side: a rect intersecting it is closer than `gap` to `o`.
pub fn grown(o: &Rect, gap: i32) -> Rect {
    Rect::new(o.x - gap, o.y - gap, o.w + 2 * gap, o.h + 2 * gap)
}

/// Size grid for resizing: sizes snap to `base + n * cell` (whole icon rows/columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeGrid {
    pub base: crate::geometry::Size,
    pub cell: crate::geometry::Size,
}

impl SizeGrid {
    /// Icon groups: padding on both sides, title + padding top and bottom.
    pub fn icons(m: &Metrics) -> Self {
        Self { base: crate::geometry::Size::new(2 * m.padding, m.title_height + 2 * m.padding), cell: m.icon_cell }
    }
    /// Size for `cols` x `rows` cells.
    pub fn size(&self, cols: i32, rows: i32) -> crate::geometry::Size {
        crate::geometry::Size::new(self.base.w + cols.max(1) * self.cell.w, self.base.h + rows.max(1) * self.cell.h)
    }
    /// Nearest grid value to `v`, not above `max` and not below one cell.
    fn snap(v: i32, base: i32, cell: i32, max: i32) -> i32 {
        if cell <= 0 {
            return v.min(max);
        }
        let n = ((v - base) as f32 / cell as f32).round().max(1.0) as i32;
        let mut s = base + n * cell;
        while s > max && n > 1 && s - cell >= base + cell {
            s -= cell;
        }
        if s > max { v.min(max) } else { s }
    }
}

/// Everything a resize needs to stay valid.
#[derive(Debug, Clone)]
pub struct ResizeLimits<'a> {
    pub min: crate::geometry::Size,
    /// Monitor work area.
    pub bounds: Rect,
    pub others: &'a [Rect],
    /// Minimum gap to other panels.
    pub gap: i32,
    /// Snap the size to whole cells.
    pub grid: Option<SizeGrid>,
    /// Never get smaller than needed to show this many cells of this grid (icon groups).
    pub contain: Option<(SizeGrid, usize)>,
}

/// New rectangle for a resize that moves the right and/or bottom edge by (dx, dy) from `start`.
/// Respects the minimum size, stays inside `bounds` (monitor work area), stops `gap` px before
/// other panels and (optionally) snaps to whole icon rows/columns.
pub fn constrain_resize(start: Rect, right: bool, bottom: bool, dx: i32, dy: i32, l: &ResizeLimits<'_>) -> Rect {
    // Largest allowed size.
    let mut max_w = l.bounds.right() - start.x;
    let mut max_h = l.bounds.bottom() - start.y;
    let want_w = if right { (start.w + dx).max(l.min.w) } else { start.w };
    let want_h = if bottom { (start.h + dy).max(l.min.h) } else { start.h };
    if right {
        for o in l.others {
            let v_overlap = start.y < o.bottom() + l.gap && o.y - l.gap < start.y + want_h.max(start.h);
            if v_overlap && o.x >= start.right() {
                max_w = max_w.min(o.x - l.gap - start.x);
            }
        }
    }
    if bottom {
        for o in l.others {
            let h_overlap = start.x < o.right() + l.gap && o.x - l.gap < start.x + want_w.max(start.w);
            if h_overlap && o.y >= start.bottom() {
                max_h = max_h.min(o.y - l.gap - start.y);
            }
        }
    }
    let mut w = if right { want_w.min(max_w).max(l.min.w.min(start.w)) } else { start.w };
    let mut h = if bottom { want_h.min(max_h).max(l.min.h.min(start.h)) } else { start.h };
    if let Some(g) = l.grid {
        if right {
            w = SizeGrid::snap(w, g.base.w, g.cell.w, max_w.max(w));
        }
        if bottom {
            h = SizeGrid::snap(h, g.base.h, g.cell.h, max_h.max(h));
        }
    }
    if let Some((g, n)) = l.contain
        && n > 0
    {
        let n = n as i32;
        let cols = |w: i32| ((w - g.base.w) / g.cell.w).max(1);
        let rows = |h: i32| ((h - g.base.h) / g.cell.h).max(1);
        // Two passes: a corner drag may need a few more rows *or* columns.
        for _ in 0..2 {
            if bottom {
                let need = g.base.h + (n + cols(w) - 1) / cols(w) * g.cell.h;
                h = h.max(need.min(max_h.max(start.h)));
            }
            if right {
                let need = g.base.w + (n + rows(h) - 1) / rows(h) * g.cell.w;
                w = w.max(need.min(max_w.max(start.w)));
            }
        }
    }
    let r = Rect::new(start.x, start.y, w.max(1), h.max(1));
    if l.others.iter().any(|o| o.intersects(&r)) { start } else { r }
}

/// True if `r` lies inside `bounds` and does not overlap any of `others`.
pub fn placement_ok(r: Rect, bounds: Rect, others: &[Rect]) -> bool {
    spaced_ok(r, bounds, others, 0)
}

/// True if `r` lies inside `bounds` and keeps at least `gap` px to every rect in `others`.
pub fn spaced_ok(r: Rect, bounds: Rect, others: &[Rect], gap: i32) -> bool {
    r.x >= bounds.x
        && r.y >= bounds.y
        && r.right() <= bounds.right()
        && r.bottom() <= bounds.bottom()
        && !others.iter().any(|o| grown(o, gap).intersects(&r))
}

/// Panel snapping while dragging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapConfig {
    /// Gap kept to neighbours and screen edges.
    pub spacing: i32,
    /// Grid step used when no edge is near (0 = no grid).
    pub grid: i32,
    /// How close (px) an edge must be to snap.
    pub threshold: i32,
}

impl SnapConfig {
    pub fn new(spacing: i32) -> Self {
        Self { spacing, grid: spacing.max(4), threshold: 18 }
    }
}

/// Candidate positions on one axis for a panel `[pos, pos+len)`; `cross` = the panel's extent on
/// the other axis, `others` = (start, end, cross_start, cross_end) of every other panel.
fn axis_candidates(
    len: i32,
    lo: i32,
    hi: i32,
    cross: (i32, i32),
    others: &[(i32, i32, i32, i32)],
    c: &SnapConfig,
) -> Vec<i32> {
    let mut v = vec![lo + c.spacing, hi - c.spacing - len];
    let reach = c.spacing + 3 * c.threshold;
    for &(a0, a1, b0, b1) in others {
        v.push(a0); // align left/top edges
        v.push(a1 - len); // align right/bottom edges
        if b0 < cross.1 + reach && cross.0 < b1 + reach {
            v.push(a1 + c.spacing); // just after the neighbour
            v.push(a0 - c.spacing - len); // just before it
        }
    }
    v
}

fn snap_axis(pos: i32, cands: &[i32], lo: i32, c: &SnapConfig) -> i32 {
    if let Some(&best) = cands.iter().filter(|v| (**v - pos).abs() <= c.threshold).min_by_key(|v| (**v - pos).abs()) {
        return best;
    }
    if c.grid > 1 {
        let n = ((pos - lo - c.spacing) as f32 / c.grid as f32).round() as i32;
        return lo + c.spacing + n * c.grid;
    }
    pos
}

/// Snap a dragged panel: to screen edges (at `spacing`), to the edges of other panels (aligned, or
/// exactly `spacing` beside them), otherwise to the grid. Overlaps are resolved on drop.
pub fn snap_move(r: Rect, bounds: Rect, others: &[Rect], c: &SnapConfig) -> Rect {
    let ox: Vec<_> = others.iter().map(|o| (o.x, o.right(), o.y, o.bottom())).collect();
    let oy: Vec<_> = others.iter().map(|o| (o.y, o.bottom(), o.x, o.right())).collect();
    let cx = axis_candidates(r.w, bounds.x, bounds.right(), (r.y, r.bottom()), &ox, c);
    let cy = axis_candidates(r.h, bounds.y, bounds.bottom(), (r.x, r.right()), &oy, c);
    let x = snap_axis(r.x, &cx, bounds.x, c);
    let y = snap_axis(r.y, &cy, bounds.y, c);
    Rect::new(x, y, r.w, r.h).clamp_into(&bounds)
}

/// The valid position (inside `bounds`, `gap` to all `others`) nearest to `r`, preferring tidy
/// spots (aligned with / exactly beside other panels, at the screen margin).
/// Where a block of selected groups that was dragged by `(dx, dy)` ends up.
///
/// `starts` are the groups' rectangles before the drag, `bounds_of` gives the work area for a
/// rectangle, `others` are the groups that did not move. Accepted as-is when every moved group is
/// inside its work area and `gap` away from the others; otherwise the block (its bounding box) is
/// kept on one work area and moved to the nearest free spot. Returns the final offset, or `None`
/// if there is no room (the caller moves everything back).
pub fn place_block(
    starts: &[Rect],
    dx: i32,
    dy: i32,
    bounds_of: impl Fn(Rect) -> Rect,
    others: &[Rect],
    gap: i32,
) -> Option<(i32, i32)> {
    let moved =
        |dx: i32, dy: i32| -> Vec<Rect> { starts.iter().map(|r| Rect::new(r.x + dx, r.y + dy, r.w, r.h)).collect() };
    let fits = |rs: &[Rect]| rs.iter().all(|r| spaced_ok(*r, bounds_of(*r), others, gap));
    if fits(&moved(dx, dy)) {
        return Some((dx, dy));
    }
    let rs = moved(dx, dy);
    let (x0, y0) = (rs.iter().map(|r| r.x).min()?, rs.iter().map(|r| r.y).min()?);
    let (x1, y1) = (rs.iter().map(|r| r.right()).max()?, rs.iter().map(|r| r.bottom()).max()?);
    let block = Rect::new(x0, y0, x1 - x0, y1 - y0);
    let bounds = bounds_of(block);
    let clamped = block.clamp_into(&bounds);
    let target =
        if spaced_ok(clamped, bounds, others, gap) { clamped } else { nearest_free(clamped, bounds, others, gap)? };
    let (fx, fy) = (dx + target.x - block.x, dy + target.y - block.y);
    fits(&moved(fx, fy)).then_some((fx, fy))
}

pub fn nearest_free(r: Rect, bounds: Rect, others: &[Rect], gap: i32) -> Option<Rect> {
    let c = SnapConfig::new(gap);
    let ox: Vec<_> = others.iter().map(|o| (o.x, o.right(), o.y, o.bottom())).collect();
    let oy: Vec<_> = others.iter().map(|o| (o.y, o.bottom(), o.x, o.right())).collect();
    let far = (bounds.w + bounds.h, bounds.w + bounds.h);
    let mut xs = axis_candidates(r.w, bounds.x, bounds.right(), far, &ox, &c);
    let mut ys = axis_candidates(r.h, bounds.y, bounds.bottom(), far, &oy, &c);
    // `far` disables the "beside" candidates; add them for every panel (any position works here).
    for o in others {
        xs.extend([o.right() + gap, o.x - gap - r.w]);
        ys.extend([o.bottom() + gap, o.y - gap - r.h]);
    }
    xs.push(r.x);
    ys.push(r.y);
    let dist = |c: &Rect| ((c.x - r.x) as i64).pow(2) + ((c.y - r.y) as i64).pow(2);
    let mut best: Option<Rect> = None;
    for &x in &xs {
        for &y in &ys {
            let cand = Rect::new(x, y, r.w, r.h);
            if spaced_ok(cand, bounds, others, gap) && best.is_none_or(|b| dist(&cand) < dist(&b)) {
                best = Some(cand);
            }
        }
    }
    if best.is_some() {
        return best;
    }
    // Fallback: coarse scan.
    let step = 8;
    let mut y = bounds.y;
    while y + r.h <= bounds.bottom() {
        let mut x = bounds.x;
        while x + r.w <= bounds.right() {
            let cand = Rect::new(x, y, r.w, r.h);
            if spaced_ok(cand, bounds, others, gap) && best.is_none_or(|b| dist(&cand) < dist(&b)) {
                best = Some(cand);
            }
            x += step;
        }
        y += step;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Group;
    use crate::monitor::tests::{PHL, SAM, VDD, mon};

    fn full() -> Topology {
        Topology::new(vec![
            mon(SAM, 0, 5120, 1440, true),
            mon(PHL, 5120, 1920, 1080, false),
            mon(VDD, 7040, 1920, 1080, false),
        ])
    }

    #[test]
    fn exact_topology_restores_exact_rects() {
        let topo = full();
        let mut d = Document::default();
        let g = Group::new_icons("Code");
        let gid = g.id;
        d.groups.push(g);
        assert!(capture_group(&mut d, &topo, gid, Rect::new(7100, 100, 400, 300), false));
        let r = resolve(&d, &topo, &Metrics::default());
        assert_eq!(r.source, ResolveSource::Exact);
        assert_eq!(r.groups[0].rect, Rect::new(7100, 100, 400, 300));
        assert_eq!(r.groups[0].monitor.edid_id(), Some("MTT1337"));
    }

    #[test]
    fn missing_monitor_parks_then_full_topology_restores_untouched() {
        let topo = full();
        let mut d = Document::default();
        let (a, b) = (Group::new_icons("On Samsung"), Group::new_icons("On laptop"));
        let (ga, gb) = (a.id, b.id);
        d.groups.extend([a, b]);
        capture_group(&mut d, &topo, ga, Rect::new(320, 469, 1501, 267), false);
        capture_group(&mut d, &topo, gb, Rect::new(7100, 100, 400, 300), false);

        // Laptop (VDD) disconnected -> unknown topology
        let small = Topology::new(vec![mon(SAM, 0, 5120, 1440, true), mon(PHL, 5120, 1920, 1080, false)]);
        let r = resolve(&d, &small, &Metrics::default());
        assert_eq!(r.source, ResolveSource::Derived);
        let ra = r.groups.iter().find(|g| g.id == ga).unwrap();
        let rb = r.groups.iter().find(|g| g.id == gb).unwrap();
        // Still connected monitor: same spot.
        assert_eq!(ra.rect, Rect::new(320, 469, 1501, 267));
        // The laptop's group moves to a free spot (full size, not overlapping) instead of parking.
        assert!(rb.relocated && !rb.parked && !rb.collapsed);
        assert_eq!((rb.rect.w, rb.rect.h), (400, 300));
        assert!(!rb.rect.intersects(&grown(&ra.rect, DEFAULT_SPACING - 1)));
        assert!(small.monitors.iter().any(|m| m.work_area.contains_rect(&rb.rect)));
        assert!(r.needs_adopt());
        // user tweaks the small topology
        adopt(&mut d, &small, &r);
        capture_group(&mut d, &small, gb, Rect::new(5200, 50, 400, 300), false);

        // Reconnect -> the original full layout is intact
        let r2 = resolve(&d, &topo, &Metrics::default());
        assert_eq!(r2.source, ResolveSource::Exact);
        assert_eq!(r2.groups.iter().find(|g| g.id == gb).unwrap().rect, Rect::new(7100, 100, 400, 300));
    }

    #[test]
    fn groups_missing_from_an_exact_layout_are_placed_not_parked() {
        // A layout for the small setup only knows group A (the user moved it there); group B
        // was created on the full setup later. B must come back on screen, not be parked.
        let full = full();
        let small = Topology::new(vec![mon(SAM, 0, 5120, 1440, true)]);
        let mut d = Document::default();
        let (a, b) = (Group::new_icons("A"), Group::new_icons("B"));
        let (ga, gb) = (a.id, b.id);
        d.groups.extend([a, b]);
        capture_group(&mut d, &small, ga, Rect::new(100, 100, 400, 300), false);
        capture_group(&mut d, &full, gb, Rect::new(110, 120, 380, 250), false); // overlaps A's spot
        let r = resolve(&d, &small, &Metrics::default());
        assert_eq!(r.source, ResolveSource::Exact);
        let ra = r.groups.iter().find(|g| g.id == ga).unwrap();
        let rb = r.groups.iter().find(|g| g.id == gb).unwrap();
        assert_eq!(ra.rect, Rect::new(100, 100, 400, 300));
        assert!(rb.relocated && !rb.parked);
        assert!(!rb.rect.intersects(&ra.rect));
        assert!(r.needs_adopt());
        // Order follows the document.
        assert_eq!(r.groups.iter().map(|g| g.id).collect::<Vec<_>>(), vec![ga, gb]);
        // After adopting, the result is stable and exact.
        adopt(&mut d, &small, &r);
        let r2 = resolve(&d, &small, &Metrics::default());
        assert!(!r2.needs_adopt());
        assert_eq!(r2.groups.iter().find(|g| g.id == gb).unwrap().rect, rb.rect);
    }

    #[test]
    fn free_icon_spots_avoid_panels_and_icons() {
        let m = Metrics { icon_cell: Size::new(90, 100), icon_px: 48, ..Metrics::default() };
        let wa = Rect::new(0, 0, 400, 310); // 4 columns x 3 rows
        let panel = Rect::new(0, 0, 180, 310); // covers the first two columns
        let occupied = [Point::new(2 + 2 * 90 + 21, 2)]; // icon in column 3, row 1
        let spots = free_icon_spots(&[wa], &[panel], &occupied, 3, &m);
        assert_eq!(
            spots,
            vec![Point::new(2 + 2 * 90 + 21, 102), Point::new(2 + 2 * 90 + 21, 202), Point::new(2 + 3 * 90 + 21, 2)]
        );
        for s in &spots {
            assert!(!panel.intersects(&Rect::new(s.x - 21, s.y, 90, 100)));
        }
        // Full desktop: fewer spots than asked.
        assert_eq!(free_icon_spots(&[wa], &[wa], &[], 5, &m).len(), 0);
    }

    #[test]
    fn groups_park_only_when_there_is_no_room() {
        let full = full();
        let tiny = Topology::new(vec![mon(VDD, 0, 1920, 1080, true)]);
        let mut d = Document::default();
        for i in 0..6 {
            let g = Group::new_icons(format!("G{i}"));
            capture_group(&mut d, &full, g.id, Rect::new(100 + i * 820, 100, 800, 900), false);
            d.groups.push(g);
        }
        let r = resolve(&d, &tiny, &Metrics::default());
        let placed: Vec<_> = r.groups.iter().filter(|g| !g.parked).collect();
        let parked = r.groups.iter().filter(|g| g.parked).count();
        assert!(!placed.is_empty() && parked > 0, "placed {} parked {parked}", placed.len());
        for (i, a) in placed.iter().enumerate() {
            assert!(tiny.monitors[0].work_area.contains_rect(&a.rect));
            for b in &placed[i + 1..] {
                assert!(!a.rect.intersects(&b.rect));
            }
        }
    }

    #[test]
    fn same_monitor_on_other_port_is_remapped() {
        let topo = full();
        let mut d = Document::default();
        let g = Group::new_icons("X");
        let gid = g.id;
        d.groups.push(g);
        capture_group(&mut d, &topo, gid, Rect::new(5200, 10, 300, 200), false);
        let moved = Topology::new(vec![
            mon(SAM, 0, 5120, 1440, true),
            mon(r"\\?\DISPLAY#PHLC0D1#5&21b5740e&0&UID9999#{x}", 5120, 1920, 1080, false),
            mon(VDD, 7040, 1920, 1080, false),
        ]);
        let r = resolve(&d, &moved, &Metrics::default());
        assert_eq!(r.source, ResolveSource::Remapped);
        assert_eq!(r.groups[0].rect, Rect::new(5200, 10, 300, 200));
    }

    #[test]
    fn resolution_change_scales() {
        let topo = Topology::new(vec![mon(PHL, 0, 1920, 1080, true)]);
        let mut d = Document::default();
        let g = Group::new_icons("X");
        let gid = g.id;
        d.groups.push(g);
        capture_group(&mut d, &topo, gid, Rect::new(960, 540, 192, 108), false);
        let hi = Topology::new(vec![mon(PHL, 0, 3840, 2160, true)]);
        let r = resolve(&d, &hi, &Metrics::default());
        assert_eq!(r.groups[0].rect, Rect::new(1920, 1080, 384, 216));
    }

    #[test]
    fn icon_grid_and_drop_index() {
        let m = Metrics::default();
        let g = Rect::new(100, 100, 2 * m.padding + 3 * m.icon_cell.w, 400);
        let slots = icon_slots(g, 4, &m);
        assert_eq!(slots[0], Point::new(106, 136));
        assert_eq!(slots[3], Point::new(106, 136 + 91));
        assert_eq!(drop_index(g, 4, Point::new(106 + 91 + 10, 140), &m), 1);
        assert_eq!(drop_index(g, 4, Point::new(106 + 182 + 10, 140 + 91), &m), 4);
    }

    #[test]
    fn resize_respects_min_bounds_and_neighbours() {
        let m = Metrics::default();
        let min = min_panel_size(&m);
        let bounds = Rect::new(0, 0, 2000, 1000);
        let start = Rect::new(100, 100, 400, 300);
        let others = [Rect::new(600, 120, 300, 300), Rect::new(100, 600, 300, 200)];
        let l = ResizeLimits { min, bounds, others: &others, gap: 16, grid: None, contain: None };
        // grow right: stops `gap` before the neighbour at x=600
        let r = constrain_resize(start, true, false, 1000, 0, &l);
        assert_eq!(r, Rect::new(100, 100, 600 - 16 - 100, 300));
        // grow down: stops before the panel below at y=600
        let r = constrain_resize(start, false, true, 0, 900, &l);
        assert_eq!(r.h, 600 - 16 - 100);
        // shrink below minimum
        let r = constrain_resize(start, true, true, -1000, -1000, &l);
        assert_eq!((r.w, r.h), (min.w, min.h));
        // out of bounds
        let l2 = ResizeLimits { others: &[], ..l.clone() };
        let r = constrain_resize(Rect::new(1800, 800, 150, 150), true, true, 500, 500, &l2);
        assert_eq!((r.right(), r.bottom()), (2000, 1000));
        assert!(placement_ok(Rect::new(100, 100, 400, 300), bounds, &others));
        assert!(!placement_ok(Rect::new(500, 100, 400, 300), bounds, &others));
        assert!(!placement_ok(Rect::new(1900, 100, 400, 300), bounds, &[]));
        // spacing: 10 px apart is fine without a gap, too close with 16
        assert!(spaced_ok(Rect::new(190, 600, 100, 100), bounds, &[Rect::new(0, 600, 180, 100)], 0));
        assert!(!spaced_ok(Rect::new(190, 600, 100, 100), bounds, &[Rect::new(0, 600, 180, 100)], 16));
    }

    #[test]
    fn resize_snaps_to_whole_icon_cells() {
        let m = Metrics { icon_cell: Size::new(91, 98), title_height: 30, padding: 12, ..Metrics::default() };
        let grid = SizeGrid::icons(&m);
        assert_eq!(grid.size(5, 2), Size::new(24 + 455, 54 + 196));
        let bounds = Rect::new(0, 0, 3000, 1400);
        let start = Rect::new(100, 100, 479, 250);
        let l = ResizeLimits { min: min_panel_size(&m), bounds, others: &[], gap: 16, grid: Some(grid), contain: None };
        // +40 px is less than half a cell: stays at 5 columns; +50 rounds to 6
        assert_eq!(constrain_resize(start, true, false, 40, 0, &l).w, 479);
        assert_eq!(constrain_resize(start, true, false, 50, 0, &l).w, 570);
        assert_eq!(constrain_resize(start, false, true, 0, 60, &l).h, 348);
        // a neighbour 100 px to the right: rounding up would cross it, so round down
        let others = [Rect::new(100 + 479 + 100, 100, 200, 200)];
        let l = ResizeLimits { others: &others, ..l };
        let r = constrain_resize(start, true, false, 80, 0, &l);
        assert!(r.right() + 16 <= others[0].x, "{r:?}");
        assert_eq!(r.w, 479);
    }

    #[test]
    fn block_moves_keep_groups_apart() {
        let wa = Rect::new(0, 0, 2000, 1000);
        let starts = [Rect::new(100, 100, 300, 200), Rect::new(416, 100, 300, 200)];
        let other = [Rect::new(1200, 100, 300, 200)];
        // free move: unchanged
        assert_eq!(place_block(&starts, 50, 300, |_| wa, &other, 16), Some((50, 300)));
        // dragged onto the other group: pushed to a free spot, both groups still 16 px apart from it
        let (dx, dy) = place_block(&starts, 700, 0, |_| wa, &other, 16).unwrap();
        for s in &starts {
            let r = Rect::new(s.x + dx, s.y + dy, s.w, s.h);
            assert!(spaced_ok(r, wa, &other, 16), "{r:?}");
        }
        // off-screen to the left: clamped back inside
        let (dx, _) = place_block(&starts, -500, 0, |_| wa, &other, 16).unwrap();
        assert!(starts[0].x + dx >= 0);
        // no room at all
        let full = [Rect::new(0, 0, 2000, 1000)];
        assert_eq!(place_block(&starts, 10, 10, |_| wa, &full, 16), None);
    }

    #[test]
    fn resize_never_hides_icons() {
        let m = Metrics { icon_cell: Size::new(91, 98), title_height: 30, padding: 12, ..Metrics::default() };
        let grid = SizeGrid::icons(&m);
        let bounds = Rect::new(0, 0, 3000, 1400);
        let start = Rect::new(100, 100, 479, 250); // 5 x 2 = 10 icons
        let l = ResizeLimits {
            min: min_panel_size(&m),
            bounds,
            others: &[],
            gap: 16,
            grid: Some(grid),
            contain: Some((grid, 10)),
        };
        // narrower by two columns -> needs 4 rows; only the right edge moves: width stays 5 cols
        assert_eq!(constrain_resize(start, true, false, -200, 0, &l).w, 479);
        // shorter: can't lose the second row
        assert_eq!(constrain_resize(start, false, true, 0, -120, &l).h, 250);
        // corner: narrower -> grows rows so all 10 still fit (3 cols x 4 rows)
        let r = constrain_resize(start, true, true, -182, 0, &l);
        let (c, rws) = ((r.w - 24) / 91, (r.h - 54) / 98);
        assert!(c * rws >= 10, "{r:?}");
        // bigger is always fine
        assert_eq!(constrain_resize(start, true, true, 182, 196, &l).w, 479 + 182);
        // without icons nothing is enforced beyond the minimum
        let l0 = ResizeLimits { contain: Some((grid, 0)), ..l.clone() };
        assert_eq!(constrain_resize(start, true, false, -400, 0, &l0).w, 115);
    }

    #[test]
    fn icons_are_centred_in_their_cells() {
        let m =
            Metrics { icon_cell: Size::new(91, 98), title_height: 30, padding: 12, icon_px: 48, ..Metrics::default() };
        let s = icon_slots(Rect::new(100, 0, 479, 250), 5, &m);
        // first icon image starts 21 px into the cell; last cell's right gap equals the left gap
        assert_eq!(s[0].x, 100 + 12 + 21);
        let left_gap = s[0].x - 100;
        let right_gap = 100 + 479 - (s[4].x + 48);
        assert!((left_gap - right_gap).abs() <= 1, "{left_gap} vs {right_gap}");
    }

    #[test]
    fn snapping_aligns_and_keeps_spacing() {
        let bounds = Rect::new(0, 0, 5120, 1392);
        let a = Rect::new(116, 20, 479, 250);
        let c = SnapConfig::new(16);
        // dragged close to the right of `a`, slightly lower: snaps beside it, top aligned
        let r = snap_move(Rect::new(a.right() + 25, 27, 300, 250), bounds, &[a], &c);
        assert_eq!((r.x, r.y), (a.right() + 16, 20));
        // dragged below `a`, a bit off: left edges aligned, exactly 16 px below
        let r = snap_move(Rect::new(120, a.bottom() + 9, 300, 250), bounds, &[a], &c);
        assert_eq!((r.x, r.y), (116, a.bottom() + 16));
        // near the screen corner: margin = spacing
        let r = snap_move(Rect::new(5120 - 300 - 10, 5, 300, 200), bounds, &[], &c);
        assert_eq!((r.x, r.y), (5120 - 16 - 300, 16));
        // free area: grid of 16 from the margin
        let r = snap_move(Rect::new(2007, 803, 300, 200), bounds, &[a], &c);
        assert_eq!(((r.x - 16) % 16, (r.y - 16) % 16), (0, 0));
    }

    #[test]
    fn nearest_free_resolves_overlap_tidily() {
        let bounds = Rect::new(0, 0, 2000, 1000);
        let a = Rect::new(100, 100, 400, 300);
        // dropped overlapping `a` slightly to the right: moved to just beside it
        let r = nearest_free(Rect::new(450, 120, 300, 200), bounds, &[a], 16).unwrap();
        assert!(spaced_ok(r, bounds, &[a], 16));
        assert_eq!(r.x, a.right() + 16);
        assert!(nearest_free(Rect::new(0, 0, 2100, 10), bounds, &[], 16).is_none());
    }
}
