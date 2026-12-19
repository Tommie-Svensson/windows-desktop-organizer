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
    /// Never-seen topology: built per group from the most recent layout that used a monitor
    /// that is connected now; groups whose monitor is absent are collapsed on the primary.
    Derived,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGroup {
    pub id: GroupId,
    pub monitor: MonitorKey,
    /// Rectangle in virtual-screen physical pixels.
    pub rect: Rect,
    pub collapsed: bool,
    /// True when the group's own monitor is missing and it was parked on the primary monitor.
    pub parked: bool,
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
}

impl Default for Metrics {
    fn default() -> Self {
        Self { icon_cell: Size::new(91, 91), title_height: 30, padding: 6, parked_width: 260 }
    }
}

fn to_virtual(p: &GroupPlacement, mon_bounds: Rect) -> Rect {
    p.rect.scale_between(p.monitor_size, mon_bounds.size()).offset(mon_bounds.x, mon_bounds.y).clamp_into(&mon_bounds)
}

/// Resolve every group of `doc` to an on-screen rectangle for `topo`.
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
    } else {
        // Most recently used layouts first.
        let mut layouts: Vec<&TopologyLayout> = doc.topologies.values().collect();
        layouts.sort_by_key(|l| std::cmp::Reverse(l.last_used));
        for g in &doc.groups {
            if let Some((k, p)) = layouts.iter().find_map(|l| {
                l.placements.get(&g.id).and_then(|p| topo.monitor(&p.monitor).map(|_| (p.monitor.clone(), p.clone())))
            }) {
                chosen.insert(g.id, (k, p));
            }
        }
    }

    let mut out = Vec::with_capacity(doc.groups.len());
    let primary = topo.primary();
    let mut park_y = primary.map(|p| p.work_area.y + m.padding).unwrap_or(0);
    for g in &doc.groups {
        if let Some((key, p)) = chosen.get(&g.id) {
            let mon = topo.monitor(key).expect("chosen only from connected monitors");
            out.push(ResolvedGroup {
                id: g.id,
                monitor: key.clone(),
                rect: to_virtual(p, mon.bounds),
                collapsed: p.collapsed,
                parked: false,
            });
        } else if let Some(pm) = primary {
            // Park collapsed at the right edge of the primary work area, stacked downwards.
            let wa = pm.work_area;
            let rect = Rect::new(wa.right() - m.parked_width - m.padding, park_y, m.parked_width, m.title_height)
                .clamp_into(&wa);
            park_y += m.title_height + m.padding;
            out.push(ResolvedGroup { id: g.id, monitor: pm.key.clone(), rect, collapsed: true, parked: true });
        }
    }
    Resolved { topology: id, source, groups: out }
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

/// Top-left positions (virtual px) for `count` icons inside a group rectangle, row-major.
/// Icons that do not fit are placed on further rows (the group grows visually / overflows).
pub fn icon_slots(group: Rect, count: usize, m: &Metrics) -> Vec<Point> {
    let inner_x = group.x + m.padding;
    let inner_y = group.y + m.title_height + m.padding;
    let inner_w = (group.w - 2 * m.padding).max(m.icon_cell.w);
    let cols = (inner_w / m.icon_cell.w).max(1) as usize;
    (0..count)
        .map(|i| {
            let (r, c) = (i / cols, i % cols);
            Point::new(inner_x + c as i32 * m.icon_cell.w, inner_y + r as i32 * m.icon_cell.h)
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

/// Minimum gap kept between panels when resizing.
pub const PANEL_GAP: i32 = 4;

/// Smallest panel that still shows one icon.
pub fn min_panel_size(m: &Metrics) -> crate::geometry::Size {
    crate::geometry::Size::new(2 * m.padding + m.icon_cell.w, m.title_height + 2 * m.padding + m.icon_cell.h)
}

/// New rectangle for a resize that moves the right and/or bottom edge by (dx, dy) from `start`.
/// Respects the minimum size, stays inside `bounds` (monitor work area) and stops at other
/// panels instead of overlapping them.
#[allow(clippy::too_many_arguments)]
pub fn constrain_resize(
    start: Rect,
    right: bool,
    bottom: bool,
    dx: i32,
    dy: i32,
    min: crate::geometry::Size,
    bounds: Rect,
    others: &[Rect],
) -> Rect {
    let mut w = if right { (start.w + dx).max(min.w) } else { start.w };
    let mut h = if bottom { (start.h + dy).max(min.h) } else { start.h };
    w = w.min(bounds.right() - start.x).max(min.w.min(start.w));
    h = h.min(bounds.bottom() - start.y).max(min.h.min(start.h));
    // Stop the right edge at panels beside us (vertical overlap with the candidate).
    if right {
        for o in others {
            let v_overlap = start.y < o.bottom() && o.y < start.y + h;
            if v_overlap && o.x >= start.right() {
                w = w.min(o.x - PANEL_GAP - start.x);
            }
        }
    }
    if bottom {
        for o in others {
            let h_overlap = start.x < o.right() && o.x < start.x + w;
            if h_overlap && o.y >= start.bottom() {
                h = h.min(o.y - PANEL_GAP - start.y);
            }
        }
    }
    let r = Rect::new(start.x, start.y, w.max(1), h.max(1));
    if others.iter().any(|o| o.intersects(&r)) { start } else { r }
}

/// True if `r` lies inside `bounds` and does not overlap any of `others`.
pub fn placement_ok(r: Rect, bounds: Rect, others: &[Rect]) -> bool {
    r.x >= bounds.x
        && r.y >= bounds.y
        && r.right() <= bounds.right()
        && r.bottom() <= bounds.bottom()
        && !others.iter().any(|o| o.intersects(&r))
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
        assert_eq!(ra.rect, Rect::new(320, 469, 1501, 267));
        assert!(rb.parked && rb.collapsed);
        // user tweaks the small topology
        adopt(&mut d, &small, &r);
        capture_group(&mut d, &small, gb, Rect::new(5200, 50, 400, 300), false);

        // Reconnect -> the original full layout is intact
        let r2 = resolve(&d, &topo, &Metrics::default());
        assert_eq!(r2.source, ResolveSource::Exact);
        assert_eq!(r2.groups.iter().find(|g| g.id == gb).unwrap().rect, Rect::new(7100, 100, 400, 300));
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
        // grow right: stops before the neighbour at x=600
        let r = constrain_resize(start, true, false, 1000, 0, min, bounds, &others);
        assert_eq!(r, Rect::new(100, 100, 600 - PANEL_GAP - 100, 300));
        // grow down: stops before the panel below at y=600
        let r = constrain_resize(start, false, true, 0, 900, min, bounds, &others);
        assert_eq!(r.h, 600 - PANEL_GAP - 100);
        // shrink below minimum
        let r = constrain_resize(start, true, true, -1000, -1000, min, bounds, &others);
        assert_eq!((r.w, r.h), (min.w, min.h));
        // out of bounds
        let r = constrain_resize(Rect::new(1800, 800, 150, 150), true, true, 500, 500, min, bounds, &[]);
        assert_eq!((r.right(), r.bottom()), (2000, 1000));
        assert!(placement_ok(Rect::new(100, 100, 400, 300), bounds, &others));
        assert!(!placement_ok(Rect::new(500, 100, 400, 300), bounds, &others));
        assert!(!placement_ok(Rect::new(1900, 100, 400, 300), bounds, &[]));
    }
}
