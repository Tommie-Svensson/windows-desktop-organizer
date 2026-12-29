//! Reconcile observed desktop icon positions with group membership.
//!
//! Called after the user releases the mouse on the desktop, and when desktop items are added or
//! removed. Explorer moves the real icons; we only read where they ended up and decide:
//! * a loose icon dropped inside a group panel → joins that group (at the drop position);
//! * a member dragged within its own panel → re-ordered;
//! * a member dragged into another panel → moves group;
//! * a member dragged outside every panel → becomes a loose desktop icon;
//! * a brand-new desktop item → joins the panel it appeared in, else the default group;
//! * a loose icon dropped onto a folder portal → bounced back to where it was.
//!
//! Only icons that ended up near the mouse-release point (`drop`) count as moved by the user.
//! Members that are off their slot for other reasons (an installer re-created a shortcut and
//! Explorer put it at the first free grid cell, a resolution change, …) keep their membership
//! and are simply re-flowed back into their group.
//!
//! Groups whose panel is not visible (collapsed/parked/absent) are never modified.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::engine::{Metrics, drop_index, icon_slots};
use crate::geometry::{Point, Rect};
use crate::model::{Document, GroupId, ItemRef};

/// A visible group panel.
#[derive(Debug, Clone)]
pub struct PanelArea {
    pub id: GroupId,
    pub rect: Rect,
    /// False for folder portals and other non-icon content.
    pub accepts_icons: bool,
    /// Collapsed panels only show a title; their members are left alone.
    pub collapsed: bool,
}

/// One desktop icon as observed now.
#[derive(Debug, Clone)]
pub struct IconObs {
    /// Desktop-absolute parsing name.
    pub name: String,
    pub pos: Point,
}

#[derive(Debug, Default)]
pub struct SyncOutcome {
    /// Groups whose membership/order changed or that have off-slot members (need re-flow).
    pub changed: BTreeSet<GroupId>,
    /// Icons to move back (name, position).
    pub bounce: Vec<(String, Point)>,
    /// Loose icons that Explorer (not the user) put under a panel and that have no earlier spot
    /// to go back to, e.g. after a monitor was disconnected. The caller moves them to free cells.
    pub displaced: Vec<String>,
    /// Human-readable log of decisions.
    pub events: Vec<String>,
}

impl SyncOutcome {
    pub fn membership_changed(&self) -> bool {
        !self.events.is_empty()
    }
}

const TOLERANCE: i32 = 3;
/// Max distance between the mouse-release point and an icon for it to count as dragged
/// (generous, so multi-selection drags are covered).
pub const DROP_RADIUS: i32 = 700;

fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= DROP_RADIUS && (a.y - b.y).abs() <= DROP_RADIUS
}

fn hit_point(p: Point, m: &Metrics) -> Point {
    Point::new(p.x + m.icon_cell.w * 2 / 5, p.y + m.icon_cell.h * 3 / 10)
}

fn panel_at(panels: &[PanelArea], p: Point) -> Option<&PanelArea> {
    panels.iter().find(|a| a.rect.contains(p))
}

fn present_members(doc: &Document, gid: GroupId, present: &HashSet<String>, skip: Option<&str>) -> Vec<String> {
    doc.group(gid)
        .map(|g| {
            g.items
                .iter()
                .map(|i| i.0.to_lowercase())
                .filter(|n| present.contains(n) && skip.is_none_or(|s| s != n))
                .collect()
        })
        .unwrap_or_default()
}

/// Insert `item` into `gid` so that it becomes the `idx`-th *present* member.
fn insert_at_present_index(doc: &mut Document, gid: GroupId, item: ItemRef, idx: usize, present: &HashSet<String>) {
    doc.unassign_item(&item);
    let Some(g) = doc.group(gid) else { return };
    let present_positions: Vec<usize> =
        g.items.iter().enumerate().filter(|(_, i)| present.contains(&i.0.to_lowercase())).map(|(n, _)| n).collect();
    let doc_index = present_positions.get(idx).copied().unwrap_or(g.items.len());
    doc.assign_item(item, gid, Some(doc_index));
}

/// See module docs. `known` = item names (lower-case) seen at the previous sync; `None` on the
/// first sync after start (nothing is treated as new). `prev` = positions at the previous sync.
/// `drop` = where the left mouse button was released on the desktop (None for syncs caused by
/// file changes or timers).
pub fn sync(
    doc: &mut Document,
    panels: &[PanelArea],
    icons: &[IconObs],
    known: Option<&HashSet<String>>,
    prev: &HashMap<String, Point>,
    drop: Option<Point>,
    m: &Metrics,
) -> SyncOutcome {
    let mut out = SyncOutcome::default();
    let present: HashSet<String> = icons.iter().map(|i| i.name.to_lowercase()).collect();
    let visible: HashMap<GroupId, &PanelArea> =
        panels.iter().filter(|p| p.accepts_icons && !p.collapsed).map(|p| (p.id, p)).collect();

    // Expected slot of every present member of a visible group.
    let mut expected: HashMap<String, Point> = HashMap::new();
    for (gid, area) in &visible {
        let members = present_members(doc, *gid, &present, None);
        for (name, slot) in members.iter().zip(icon_slots(area.rect, members.len(), m)) {
            expected.insert(name.clone(), slot);
        }
    }

    // Decide which icons the user moved (or that are new).
    let mut moved: Vec<&IconObs> = Vec::new();
    for ic in icons {
        let key = ic.name.to_lowercase();
        let owner = doc.group_of_item(&ic.name).map(|g| g.id);
        match owner {
            Some(gid) if visible.contains_key(&gid) => {
                if let Some(exp) = expected.get(&key)
                    && ((exp.x - ic.pos.x).abs() > TOLERANCE || (exp.y - ic.pos.y).abs() > TOLERANCE)
                {
                    if drop.is_some_and(|d| near(d, hit_point(ic.pos, m))) {
                        moved.push(ic);
                    } else {
                        out.changed.insert(gid); // not a user drag: re-flow it back into place
                    }
                }
            }
            Some(_) => {} // group not visible: leave alone
            None => {
                let is_new = known.is_some_and(|k| !k.contains(&key));
                // Only a user drag (mouse released nearby) or a new file joins a group; icons
                // Explorer moved under a panel (monitor unplugged, resolution change, …) don't.
                let dragged = drop.is_some_and(|d| near(d, hit_point(ic.pos, m)));
                match panel_at(panels, hit_point(ic.pos, m)) {
                    Some(a) if a.accepts_icons && !a.collapsed && (dragged || is_new) => moved.push(ic),
                    Some(a) => {
                        // On a portal / note / collapsed title, or moved there by the system:
                        // put it back where it was, else find it a free spot.
                        if let Some(p) = prev.get(&key)
                            && panel_at(panels, hit_point(*p, m)).is_none()
                            && *p != ic.pos
                        {
                            out.bounce.push((ic.name.clone(), *p));
                            out.events.push(format!("bounced {} back", ic.name));
                        } else if is_new && !a.collapsed {
                            moved.push(ic); // new file landed on a portal: treat as new item
                        } else {
                            out.displaced.push(ic.name.clone());
                        }
                    }
                    None if is_new => moved.push(ic),
                    None => {}
                }
            }
        }
    }

    moved.sort_by_key(|i| (i.pos.y, i.pos.x));
    for ic in moved {
        let key = ic.name.to_lowercase();
        let item = ItemRef::new(ic.name.clone());
        let old = doc.group_of_item(&ic.name).map(|g| g.id);
        let target = panel_at(panels, hit_point(ic.pos, m)).filter(|a| a.accepts_icons && !a.collapsed);
        let is_new = old.is_none() && known.is_some_and(|k| !k.contains(&key));
        match (target, old) {
            (Some(a), _) => {
                let others = present_members(doc, a.id, &present, Some(&key));
                let idx = drop_index(a.rect, others.len(), hit_point(ic.pos, m), m);
                insert_at_present_index(doc, a.id, item, idx, &present);
                out.changed.insert(a.id);
                if let Some(o) = old {
                    out.changed.insert(o);
                }
                let title = doc.group(a.id).map(|g| g.title.as_str()).unwrap_or("?");
                out.events.push(match old {
                    Some(o) if o == a.id => format!("reordered {} in {title}", ic.name),
                    Some(_) => format!("moved {} to {title}", ic.name),
                    None => format!("added {} to {title}", ic.name),
                });
            }
            (None, Some(o)) => {
                doc.unassign_item(&item);
                out.changed.insert(o);
                out.events.push(format!("removed {} from its group (now loose)", ic.name));
            }
            (None, None) if is_new => {
                if let Some(def) = doc.default_group().map(|g| g.id) {
                    doc.assign_item(item, def, None);
                    out.changed.insert(def);
                    out.events.push(format!("new item {} added to default group", ic.name));
                }
            }
            (None, None) => {}
        }
    }

    // Members that vanished from the desktop leave gaps: re-flow those groups too.
    for (gid, area) in &visible {
        let members = present_members(doc, *gid, &present, None);
        let slots = icon_slots(area.rect, members.len(), m);
        let pos: HashMap<String, Point> = icons.iter().map(|i| (i.name.to_lowercase(), i.pos)).collect();
        if members.iter().zip(slots).any(|(n, s)| pos.get(n).is_some_and(|p| *p != s)) {
            out.changed.insert(*gid);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Group;

    fn setup() -> (Document, Vec<PanelArea>, GroupId, GroupId, Metrics) {
        let m = Metrics::default();
        let mut d = Document::default();
        let mut a = Group::new_icons("A");
        a.items = vec![ItemRef::new("a1"), ItemRef::new("a2")];
        a.default_for_new_items = true;
        let b = Group::new_icons("B");
        let (ia, ib) = (a.id, b.id);
        d.groups.extend([a, b]);
        let w = 2 * m.padding + 4 * m.icon_cell.w;
        let panels = vec![
            PanelArea { id: ia, rect: Rect::new(0, 0, w, 300), accepts_icons: true, collapsed: false },
            PanelArea { id: ib, rect: Rect::new(1000, 0, w, 300), accepts_icons: true, collapsed: false },
            PanelArea {
                id: GroupId::new(),
                rect: Rect::new(2000, 0, 500, 500),
                accepts_icons: false,
                collapsed: false,
            },
        ];
        (d, panels, ia, ib, m)
    }

    fn slots(r: Rect, n: usize, m: &Metrics) -> Vec<Point> {
        icon_slots(r, n, m)
    }

    #[test]
    fn untouched_layout_is_stable() {
        let (mut d, panels, _, _, m) = setup();
        let s = slots(panels[0].rect, 2, &m);
        let icons = vec![IconObs { name: "a1".into(), pos: s[0] }, IconObs { name: "a2".into(), pos: s[1] }];
        let out = sync(&mut d, &panels, &icons, None, &HashMap::new(), None, &m);
        assert!(out.changed.is_empty() && out.events.is_empty());
    }

    #[test]
    fn drag_between_groups_and_out() {
        let (mut d, panels, ia, ib, m) = setup();
        let s = slots(panels[0].rect, 2, &m);
        // a2 dragged into B
        let icons =
            vec![IconObs { name: "a1".into(), pos: s[0] }, IconObs { name: "a2".into(), pos: Point::new(1020, 50) }];
        let out = sync(&mut d, &panels, &icons, None, &HashMap::new(), Some(Point::new(1050, 80)), &m);
        assert!(out.changed.contains(&ia) && out.changed.contains(&ib));
        assert_eq!(d.group(ib).unwrap().items, vec![ItemRef::new("a2")]);
        // a1 dragged onto empty desktop
        let icons = vec![IconObs { name: "a1".into(), pos: Point::new(600, 700) }];
        sync(&mut d, &panels, &icons, None, &HashMap::new(), Some(Point::new(630, 720)), &m);
        assert!(d.group_of_item("a1").is_none());
    }

    #[test]
    fn reorder_within_group_and_absent_members_are_kept() {
        let (mut d, panels, ia, _, m) = setup();
        d.group_mut(ia).unwrap().items.push(ItemRef::new("gone"));
        let s = slots(panels[0].rect, 2, &m);
        // a2 dropped onto a1's slot (a1 itself does not move)
        let icons = vec![
            IconObs { name: "a1".into(), pos: s[0] },
            IconObs { name: "a2".into(), pos: Point::new(s[0].x + 5, s[0].y + 5) },
        ];
        let out = sync(&mut d, &panels, &icons, None, &HashMap::new(), Some(Point::new(s[0].x + 30, s[0].y + 30)), &m);
        assert_eq!(out.events.len(), 1);
        let names: Vec<_> = d.group(ia).unwrap().items.iter().map(|i| i.0.clone()).collect();
        assert_eq!(names, vec!["a2", "a1", "gone"]);
    }

    #[test]
    fn new_items_go_to_drop_panel_or_default_and_portal_bounces() {
        let (mut d, panels, ia, ib, m) = setup();
        let s = slots(panels[0].rect, 2, &m);
        let known: HashSet<String> = ["a1", "a2", "loose"].iter().map(|s| s.to_string()).collect();
        let prev = HashMap::from([("loose".to_string(), Point::new(700, 700))]);
        let icons = vec![
            IconObs { name: "a1".into(), pos: s[0] },
            IconObs { name: "a2".into(), pos: s[1] },
            IconObs { name: "new-on-desktop".into(), pos: Point::new(800, 800) },
            IconObs { name: "new-in-b".into(), pos: Point::new(1010, 60) },
            IconObs { name: "loose".into(), pos: Point::new(2100, 100) },
        ];
        let out = sync(&mut d, &panels, &icons, Some(&known), &prev, None, &m);
        assert_eq!(d.group_of_item("new-on-desktop").unwrap().id, ia);
        assert_eq!(d.group_of_item("new-in-b").unwrap().id, ib);
        assert_eq!(out.bounce, vec![("loose".to_string(), Point::new(700, 700))]);
        assert!(d.group_of_item("loose").is_none());
    }

    #[test]
    fn loose_icons_moved_by_the_system_are_not_absorbed() {
        // A monitor was unplugged and Explorer dropped a loose icon onto group B (no mouse drag).
        let (mut d, panels, _, ib, m) = setup();
        let s = slots(panels[0].rect, 2, &m);
        let known: HashSet<String> = ["a1", "a2", "x", "y"].iter().map(|s| s.to_string()).collect();
        let prev = HashMap::from([("x".to_string(), Point::new(700, 700))]);
        let icons = vec![
            IconObs { name: "a1".into(), pos: s[0] },
            IconObs { name: "a2".into(), pos: s[1] },
            IconObs { name: "x".into(), pos: Point::new(1010, 60) }, // had an earlier free spot
            IconObs { name: "y".into(), pos: Point::new(1110, 60) }, // no earlier spot known
        ];
        let out = sync(&mut d, &panels, &icons, Some(&known), &prev, None, &m);
        assert!(d.group_of_item("x").is_none() && d.group_of_item("y").is_none());
        assert_eq!(out.bounce, vec![("x".to_string(), Point::new(700, 700))]);
        assert_eq!(out.displaced, vec!["y".to_string()]);
        // The same icon dragged there by the user joins the group.
        let out = sync(&mut d, &panels, &icons, Some(&known), &prev, Some(Point::new(1140, 90)), &m);
        assert_eq!(d.group_of_item("y").unwrap().id, ib);
        assert!(out.changed.contains(&ib));
    }

    #[test]
    fn collapsed_groups_are_left_alone() {
        let (mut d, mut panels, ia, _, m) = setup();
        panels[0].collapsed = true;
        let icons = vec![IconObs { name: "a1".into(), pos: Point::new(600, 700) }];
        let out = sync(&mut d, &panels, &icons, None, &HashMap::new(), Some(Point::new(620, 720)), &m);
        assert!(out.events.is_empty());
        assert_eq!(d.group_of_item("a1").unwrap().id, ia);
    }

    #[test]
    fn system_moved_member_is_reflowed_not_removed() {
        // e.g. an installer re-created a shortcut and Explorer put it at the first free cell
        let (mut d, panels, ia, _, m) = setup();
        let s = slots(panels[0].rect, 2, &m);
        let icons =
            vec![IconObs { name: "a1".into(), pos: s[0] }, IconObs { name: "a2".into(), pos: Point::new(3000, 900) }];
        for drop in [None, Some(Point::new(40, 40))] {
            let out = sync(&mut d, &panels, &icons, None, &HashMap::new(), drop, &m);
            assert!(out.events.is_empty());
            assert!(out.changed.contains(&ia));
            assert_eq!(d.group_of_item("a2").unwrap().id, ia);
        }
    }
}
