//! Group management from the desktop (title right-click / double-click, folder-view background)
//! and from the tray: create, rename, recolour, opacity, default group, folder-view options, delete.

use anyhow::Result;
use wdo_core::model::{Group, GroupKind, PortalLayout, PortalSort};
use wdo_core::ops;
use wdo_core::{GroupId, ItemRef, Point, Rect, Size};
use wdo_platform::dialogs;
use wdo_platform::portal;
use wdo_platform::tray::{self, MenuItem};
use windows::Win32::Foundation::{HWND, POINT};

use super::{App, metrics, panel_style};

const GM_RENAME: u32 = 2001;
const GM_DEFAULT: u32 = 2002;
const GM_DELETE: u32 = 2003;
const GM_NEW: u32 = 2004;
const GM_NEW_PORTAL: u32 = 2005;
const GM_COLOR_CUSTOM: u32 = 2006;
const GM_PORTAL_OPEN: u32 = 2007;
const GM_PORTAL_CHANGE: u32 = 2008;
const GM_HIDDEN: u32 = 2009;
const GM_COLOR_BASE: u32 = 2100;
const GM_OPACITY_BASE: u32 = 2200;
const GM_SORT_BASE: u32 = 2300;
const GM_ICON_SIZE_BASE: u32 = 2400;
const GM_FIT: u32 = 2010;
const GM_NOTE_EDIT: u32 = 2011;
const GM_NEW_NOTE: u32 = 2012;
const GM_LAYOUT_ICONS: u32 = 2013;
const GM_LAYOUT_LIST: u32 = 2014;
const GM_NOTE_FONT_BASE: u32 = 2500;
const NOTE_FONTS: [(u32, &str); 4] = [(13, "Small"), (16, "Medium"), (20, "Large"), (28, "Extra large")];
const ICON_SIZES: [(u32, &str); 5] =
    [(32, "Small"), (48, "Medium"), (96, "Large"), (160, "Extra large"), (256, "Huge")];

/// Preset group colours (name, `#RRGGBB`).
pub const PALETTE: &[(&str, &str)] = &[
    ("Red", "#E5484D"),
    ("Orange", "#F76B15"),
    ("Amber", "#E2A336"),
    ("Green", "#30A46C"),
    ("Teal", "#12A594"),
    ("Cyan", "#05A2C2"),
    ("Blue", "#0090FF"),
    ("Indigo", "#3E63DD"),
    ("Purple", "#8E4EC6"),
    ("Pink", "#D6409F"),
    ("Brown", "#AD7F58"),
    ("Slate", "#6F6E77"),
];
const OPACITIES: [f32; 7] = [1.0, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4];
const SORTS: [(PortalSort, &str); 4] = [
    (PortalSort::Name, "Name"),
    (PortalSort::Modified, "Date modified (newest first)"),
    (PortalSort::Type, "Type"),
    (PortalSort::Size, "Size (largest first)"),
];

fn hex_rgb(hex: &str) -> u32 {
    u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0x80_8080)
}

impl App {
    pub(super) fn gid_for_title(&self, title: HWND) -> Option<GroupId> {
        self.panels.get(&(title.0 as isize)).map(|(g, _, _)| *g)
    }

    fn panel_for(&self, gid: GroupId) -> Option<&wdo_platform::panel::Panel> {
        self.panels.values().find(|(g, _, _)| *g == gid).map(|(_, p, _)| p)
    }

    /// Redraw one group's panel after its title/colour/folder settings changed.
    fn restyle(&self, gid: GroupId) -> Result<()> {
        if let (Some(g), Some(p)) = (self.doc.group(gid), self.panel_for(gid)) {
            p.restyle(&panel_style(g))?;
        }
        Ok(())
    }

    /// Context menu for a group (title right-click, folder-view background, tray "Edit group").
    pub(super) fn group_menu(&mut self, gid: GroupId, at: POINT) -> Result<()> {
        let Some(g) = self.doc.group(gid).cloned() else { return Ok(()) };
        let header = g.title.clone();
        let mut colors: Vec<MenuItem<'_>> = PALETTE
            .iter()
            .enumerate()
            .map(|(i, (name, hex))| MenuItem::Swatch {
                id: GM_COLOR_BASE + i as u32,
                label: name,
                rgb: hex_rgb(hex),
                checked: g.style.color.eq_ignore_ascii_case(hex),
            })
            .collect();
        colors.push(MenuItem::Separator);
        let custom_checked = !PALETTE.iter().any(|(_, h)| g.style.color.eq_ignore_ascii_case(h));
        colors.push(MenuItem::Swatch {
            id: GM_COLOR_CUSTOM,
            label: "Custom colour…",
            rgb: hex_rgb(&g.style.color),
            checked: custom_checked,
        });
        let op_labels: Vec<String> = OPACITIES.iter().map(|o| format!("{}%", (o * 100.0).round())).collect();
        let opacity: Vec<MenuItem<'_>> = OPACITIES
            .iter()
            .enumerate()
            .map(|(i, o)| {
                MenuItem::check(GM_OPACITY_BASE + i as u32, &op_labels[i], (g.style.opacity - o).abs() < 0.05)
            })
            .collect();
        let mut items = vec![
            MenuItem::disabled(&header),
            MenuItem::Separator,
            MenuItem::item(GM_RENAME, "Rename…"),
            MenuItem::Submenu { label: "Colour", items: colors },
            MenuItem::Submenu { label: "Opacity", items: opacity },
        ];
        match &g.kind {
            GroupKind::Icons => {
                items.push(MenuItem::item(GM_FIT, "Fit size to icons"));
                items.push(MenuItem::check(GM_DEFAULT, "New desktop files go here", g.default_for_new_items));
            }
            GroupKind::Note { font_size, .. } => {
                items.push(MenuItem::Separator);
                items.push(MenuItem::item(GM_NOTE_EDIT, "Edit text"));
                items.push(MenuItem::Submenu {
                    label: "Text size",
                    items: NOTE_FONTS
                        .iter()
                        .enumerate()
                        .map(|(i, (px, l))| MenuItem::check(GM_NOTE_FONT_BASE + i as u32, l, px == font_size))
                        .collect(),
                });
            }
            GroupKind::FolderPortal { sort, show_hidden, icon_size, layout, .. } => {
                items.push(MenuItem::Separator);
                items.push(MenuItem::item(GM_PORTAL_OPEN, "Open folder in Explorer"));
                items.push(MenuItem::item(GM_PORTAL_CHANGE, "Change folder…"));
                items.push(MenuItem::Submenu {
                    label: "View",
                    items: vec![
                        MenuItem::check(GM_LAYOUT_ICONS, "Icons", *layout == PortalLayout::Icons),
                        MenuItem::check(GM_LAYOUT_LIST, "List (name, date, size)", *layout == PortalLayout::List),
                    ],
                });
                items.push(MenuItem::Submenu {
                    label: "Sort by",
                    items: SORTS
                        .iter()
                        .enumerate()
                        .map(|(i, (s, l))| MenuItem::check(GM_SORT_BASE + i as u32, l, s == sort))
                        .collect(),
                });
                items.push(MenuItem::Submenu {
                    label: "Icon size",
                    items: ICON_SIZES
                        .iter()
                        .enumerate()
                        .map(|(i, (px, l))| MenuItem::check(GM_ICON_SIZE_BASE + i as u32, l, px == icon_size))
                        .collect(),
                });
                items.push(MenuItem::check(GM_HIDDEN, "Show hidden files", *show_hidden));
            }
        }
        items.push(MenuItem::Separator);
        items.push(MenuItem::item(GM_NEW, "New group"));
        items.push(MenuItem::item(GM_NEW_PORTAL, "New folder view…"));
        items.push(MenuItem::item(GM_NEW_NOTE, "New note"));
        items.push(MenuItem::Separator);
        items.push(MenuItem::item(GM_DELETE, "Delete group…"));

        let cmd = tray::show_context_menu(self.main, Some(at), &items);
        match cmd {
            0 => Ok(()),
            GM_RENAME => self.rename_group(gid),
            GM_DEFAULT => {
                let on = !g.default_for_new_items;
                for x in &mut self.doc.groups {
                    x.default_for_new_items = on && x.id == gid;
                }
                self.save("change")
            }
            GM_DELETE => self.delete_group(gid),
            GM_NEW => self.new_group(at),
            GM_NEW_PORTAL => self.new_folder_view(at),
            GM_COLOR_CUSTOM => match dialogs::choose_color(self.main, hex_rgb(&g.style.color)) {
                Some(rgb) => self.set_style(gid, Some(format!("#{rgb:06X}")), None),
                None => Ok(()),
            },
            GM_PORTAL_OPEN => {
                if let GroupKind::FolderPortal { path, .. } = &g.kind {
                    portal::open_folder(std::path::Path::new(path));
                }
                Ok(())
            }
            GM_PORTAL_CHANGE => self.change_portal_folder(gid),
            GM_HIDDEN => self.update_portal(gid, |_, _, hidden| *hidden = !*hidden),
            GM_FIT => self.fit_to_icons(gid),
            GM_NOTE_EDIT => self.edit_note(gid),
            GM_NEW_NOTE => self.new_note(at),
            GM_LAYOUT_ICONS | GM_LAYOUT_LIST => {
                let l = if cmd == GM_LAYOUT_LIST { PortalLayout::List } else { PortalLayout::Icons };
                if let Some(g) = self.doc.group_mut(gid)
                    && let GroupKind::FolderPortal { layout, .. } = &mut g.kind
                {
                    *layout = l;
                }
                self.save("change")?;
                self.restyle(gid)
            }
            c if (GM_NOTE_FONT_BASE..GM_NOTE_FONT_BASE + NOTE_FONTS.len() as u32).contains(&c) => {
                let px = NOTE_FONTS[(c - GM_NOTE_FONT_BASE) as usize].0;
                if let Some(g) = self.doc.group_mut(gid)
                    && let GroupKind::Note { font_size, .. } = &mut g.kind
                {
                    *font_size = px;
                }
                self.save("change")?;
                self.restyle(gid)
            }
            c if (GM_ICON_SIZE_BASE..GM_ICON_SIZE_BASE + ICON_SIZES.len() as u32).contains(&c) => {
                let px = ICON_SIZES[(c - GM_ICON_SIZE_BASE) as usize].0;
                if let Some(g) = self.doc.group_mut(gid)
                    && let GroupKind::FolderPortal { icon_size, .. } = &mut g.kind
                {
                    *icon_size = px;
                }
                self.save("change")?;
                self.restyle(gid)
            }
            c if (GM_COLOR_BASE..GM_COLOR_BASE + PALETTE.len() as u32).contains(&c) => {
                self.set_style(gid, Some(PALETTE[(c - GM_COLOR_BASE) as usize].1.to_string()), None)
            }
            c if (GM_OPACITY_BASE..GM_OPACITY_BASE + OPACITIES.len() as u32).contains(&c) => {
                self.set_style(gid, None, Some(OPACITIES[(c - GM_OPACITY_BASE) as usize]))
            }
            c if (GM_SORT_BASE..GM_SORT_BASE + SORTS.len() as u32).contains(&c) => {
                let s = SORTS[(c - GM_SORT_BASE) as usize].0;
                self.update_portal(gid, |_, sort, _| *sort = s)
            }
            _ => Ok(()),
        }
    }

    /// Shrink/grow an icon group to exactly fit its icons (keeping its column count when possible).
    fn fit_to_icons(&mut self, gid: GroupId) -> Result<()> {
        let Some(g) = self.doc.group(gid).cloned() else { return Ok(()) };
        let Some((key, rect, collapsed)) =
            self.panels.iter().find(|(_, (x, _, _))| *x == gid).map(|(k, (_, p, c))| (*k, p.rect(), *c))
        else {
            return Ok(());
        };
        let grid = super::size_grid(&g);
        let n = g.items.len().max(1) as i32;
        let cols_now = ((rect.w - grid.base.w) / grid.cell.w).max(1);
        let cols = cols_now.min(n);
        let rows = (n + cols - 1) / cols;
        let size = grid.size(cols, rows);
        let target = Rect::new(rect.x, rect.y, size.w, size.h);
        let bounds = self.bounds_for(target);
        let others = self.other_rects(key);
        let gap = self.settings.panel_spacing;
        let target = if wdo_core::engine::spaced_ok(target, bounds, &others, gap) {
            target
        } else {
            match wdo_core::engine::nearest_free(target, bounds, &others, gap) {
                Some(r) => r,
                None => {
                    self.no_space();
                    return Ok(());
                }
            }
        };
        if let Some((_, p, _)) = self.panels.get(&key) {
            p.set_rect(target)?;
            p.set_committed(target);
        }
        tracing::info!(group = %g.title, cols, rows, "group fitted to icons");
        wdo_core::engine::capture_group(&mut self.doc, &self.topo, gid, target, collapsed);
        self.save("change")?;
        self.arrange_icons(&[gid])?;
        self.sync_icons()
    }

    pub(super) fn rename_group(&mut self, gid: GroupId) -> Result<()> {
        let Some(old) = self.doc.group(gid).map(|g| g.title.clone()) else { return Ok(()) };
        let Some(new) = dialogs::prompt_text("Rename group", "Group name:", &old) else { return Ok(()) };
        if new == old {
            return Ok(());
        }
        if let Some(g) = self.doc.group_mut(gid) {
            g.title = new.clone();
        }
        tracing::info!(from = %old, to = %new, "group renamed");
        self.save("change")?;
        self.restyle(gid)
    }

    fn set_style(&mut self, gid: GroupId, color: Option<String>, opacity: Option<f32>) -> Result<()> {
        if let Some(g) = self.doc.group_mut(gid) {
            if let Some(c) = color {
                g.style.color = c;
            }
            if let Some(o) = opacity {
                g.style.opacity = o;
            }
        }
        self.save("change")?;
        self.restyle(gid)
    }

    fn update_portal(&mut self, gid: GroupId, f: impl FnOnce(&mut String, &mut PortalSort, &mut bool)) -> Result<()> {
        if let Some(g) = self.doc.group_mut(gid)
            && let GroupKind::FolderPortal { path, sort, show_hidden, .. } = &mut g.kind
        {
            f(path, sort, show_hidden);
        }
        self.save("change")?;
        self.restyle(gid)
    }

    fn change_portal_folder(&mut self, gid: GroupId) -> Result<()> {
        let Some(GroupKind::FolderPortal { path: cur, .. }) = self.doc.group(gid).map(|g| g.kind.clone()) else {
            return Ok(());
        };
        let Some(new) = dialogs::pick_folder(self.main, "Choose the folder to show", Some(std::path::Path::new(&cur)))
        else {
            return Ok(());
        };
        let old_name = folder_title(std::path::Path::new(&cur));
        let new_path = new.to_string_lossy().to_string();
        if let Some(g) = self.doc.group_mut(gid)
            && g.title == old_name
        {
            g.title = folder_title(&new);
        }
        self.update_portal(gid, |p, _, _| *p = new_path)
    }

    fn delete_group(&mut self, gid: GroupId) -> Result<()> {
        let Some(g) = self.doc.group(gid).cloned() else { return Ok(()) };
        let what = match g.kind {
            GroupKind::Icons if !g.items.is_empty() => {
                format!("Its {} icons stay on the desktop where they are. No files are deleted.", g.items.len())
            }
            GroupKind::Icons => "The group is empty.".to_string(),
            GroupKind::FolderPortal { .. } => {
                "Only the view is removed; the folder and its files are kept.".to_string()
            }
            GroupKind::Note { .. } => "The note and its text are removed.".to_string(),
        };
        if !self.confirm(
            "Delete group",
            &format!("Delete the group \"{}\"?\n\n{what}\nYou can undo this from the tray menu.", g.title),
        ) {
            return Ok(());
        }
        let before = self.snapshot_with_loose_icons()?;
        self.push_undo(format!("delete of \"{}\"", g.title), before);
        self.doc.remove_group(gid);
        if g.default_for_new_items
            && let Some(first) = self.doc.groups.iter_mut().find(|x| x.kind == GroupKind::Icons)
        {
            first.default_for_new_items = true;
        }
        tracing::info!(group = %g.title, "group deleted");
        self.save("change")?;
        self.rebuild()
    }

    /// Free spot of `size` near `target` on the monitor containing it.
    fn place_new(&self, size: Size, target: Point) -> Option<Rect> {
        let mon = engine_monitor(self, target)?;
        let others: Vec<Rect> = self.panels.values().map(|(_, p, _)| p.rect()).collect();
        ops::find_free_rect_near(mon, size, &others, target, metrics().spacing)
    }

    fn next_color(&self) -> String {
        PALETTE
            .iter()
            .map(|(_, h)| *h)
            .find(|h| !self.doc.groups.iter().any(|g| g.style.color.eq_ignore_ascii_case(h)))
            .unwrap_or(PALETTE[0].1)
            .to_string()
    }

    fn no_space(&self) {
        if let Some(t) = &self.tray {
            t.notify(
                "No free space for a new group",
                "Make some room on this monitor (shrink or move a group), then try again.",
            );
        }
    }

    /// New icon group, filled with the icons currently selected on the desktop (if any).
    pub(super) fn new_group(&mut self, at: POINT) -> Result<()> {
        let selected = self.view()?.selected().unwrap_or_default();
        let icons = self.view()?.icons()?;
        let target = icons
            .iter()
            .filter(|i| selected.iter().any(|s| s.eq_ignore_ascii_case(&i.parsing_name)))
            .map(|i| i.pos)
            .min_by_key(|p| (p.y, p.x))
            .unwrap_or(Point::new(at.x, at.y));
        let size = ops::default_group_size(selected.len().max(4), &metrics());
        let Some(rect) = self.place_new(size, target) else {
            self.no_space();
            return Ok(());
        };
        let label = if selected.is_empty() {
            "Name of the new group:".to_string()
        } else {
            format!("Name of the new group ({} selected icons will be moved into it):", selected.len())
        };
        let Some(title) = dialogs::prompt_text("New group", &label, "New group") else { return Ok(()) };
        let before = self.snapshot_with_loose_icons()?;
        self.push_undo(format!("new group \"{title}\""), before);
        let mut g = Group::new_icons(title.clone());
        g.style.color = self.next_color();
        g.style.opacity = 0.9;
        let gid = g.id;
        self.doc.groups.push(g);
        engine_capture(self, gid, rect);
        for s in &selected {
            self.doc.assign_item(ItemRef::new(s.clone()), gid, None);
        }
        tracing::info!(group = %title, icons = selected.len(), "group created");
        self.save("change")?;
        self.rebuild()
    }

    /// New live folder view (folder chosen with the Windows folder picker).
    pub(super) fn new_folder_view(&mut self, at: POINT) -> Result<()> {
        let Some(folder) = dialogs::pick_folder(self.main, "Choose a folder to show on the desktop", None) else {
            return Ok(());
        };
        let m = metrics();
        let size = |cols: i32, rows: i32| {
            Size::new(2 * m.padding + cols * m.icon_cell.w, m.title_height + m.padding + rows * m.icon_cell.h)
        };
        let target = Point::new(at.x, at.y);
        let Some(rect) = self.place_new(size(6, 3), target).or_else(|| self.place_new(size(3, 2), target)) else {
            self.no_space();
            return Ok(());
        };
        let title = folder_title(&folder);
        let before = self.snapshot_with_loose_icons()?;
        self.push_undo(format!("new folder view \"{title}\""), before);
        let mut g = Group::new_icons(title.clone());
        let downloads = folder.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Downloads"));
        g.kind = GroupKind::FolderPortal {
            path: folder.to_string_lossy().to_string(),
            sort: if downloads { PortalSort::Modified } else { PortalSort::Name },
            show_hidden: false,
            icon_size: wdo_core::model::default_icon_size(),
            layout: PortalLayout::Icons,
        };
        g.style.color = self.next_color();
        g.style.opacity = 0.9;
        let gid = g.id;
        self.doc.groups.push(g);
        engine_capture(self, gid, rect);
        tracing::info!(group = %title, folder = %folder.display(), "folder view created");
        self.save("change")?;
        self.rebuild()
    }
}

impl App {
    /// New sticky note near `at`; the editor opens right away.
    pub(super) fn new_note(&mut self, at: POINT) -> Result<()> {
        let Some(rect) = self.place_new(ops::NOTE_SIZE, Point::new(at.x, at.y)) else {
            self.no_space();
            return Ok(());
        };
        let title = (1..)
            .map(|n| if n == 1 { "Note".to_string() } else { format!("Note {n}") })
            .find(|t| !self.doc.groups.iter().any(|g| g.title.eq_ignore_ascii_case(t)))
            .expect("unbounded");
        let before = self.snapshot_with_loose_icons()?;
        self.push_undo(format!("new note \"{title}\""), before);
        let mut g = Group::new_icons(title.clone());
        g.kind = GroupKind::Note { text: String::new(), font_size: wdo_core::model::default_note_font() };
        let amber = PALETTE[2].1;
        g.style.color = if self.doc.groups.iter().any(|x| x.style.color.eq_ignore_ascii_case(amber)) {
            self.next_color()
        } else {
            amber.to_string()
        };
        g.style.opacity = 0.9;
        let gid = g.id;
        self.doc.groups.push(g);
        engine_capture(self, gid, rect);
        tracing::info!(group = %title, "note created");
        self.save("change")?;
        self.rebuild()?;
        self.edit_note(gid)
    }
}

fn folder_title(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string())
}

fn engine_monitor(app: &App, target: Point) -> Option<Rect> {
    wdo_core::engine::best_monitor(&app.topo, Rect::new(target.x, target.y, 1, 1)).map(|m| m.work_area)
}

fn engine_capture(app: &mut App, gid: GroupId, rect: Rect) {
    wdo_core::engine::capture_group(&mut app.doc, &app.topo, gid, rect, false);
}
