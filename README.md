# Windows Desktop Organizer

Organise Windows 11 desktop icons into groups, with a **separate layout remembered for every monitor combination**. Unplug the laptop, connect the TV or start a Moonlight session, and the right layout comes back when that set of monitors returns.

> Status: **0.6 — early but usable** for the author's own desktop. See [docs/roadmap.md](docs/roadmap.md).

## What works now
- Colourful group panels drawn *behind* the real desktop icons (Windows 11 24H2+ desktop host).
- Drag icons into a group, between groups, out of a group, or re-order inside a group — Explorer does the drag, the organizer re-flows the groups. New desktop files land in the default group.
- Drag a group by its title bar to move it; resize it from the right edge, bottom edge or corner grip. Groups never overlap and stay above the taskbar. Positions are saved per monitor setup with automatic backups.
- Dark Windows 11 style menus and dialogs (tray → Appearance: Dark / Follow Windows / Light).
- Right-click empty space inside a group for its menu (right-click an icon for the normal Windows menu; hold Shift for the desktop menu).
- Groups snap while moving (screen edges, aligned with or exactly one gap beside other groups, otherwise a grid) and resize in whole icon rows/columns; a configurable gap between groups is always kept (tray → Appearance → Space between groups). "Fit size to icons" in the group menu.
- Manage groups on the desktop: right-click a title for Rename, Colour (palette or custom), Opacity, "New desktop files go here", New group, New folder view, Delete; double-click a title to rename. The tray has New group (from the selected desktop icons), New folder view and Edit group.
- Live folder views (e.g. Downloads): icons and thumbnails or a **list** (name, date, size), updates instantly when files change, scrolling (wheel or scrollbar), double-click to open, **double-click a folder to browse into it** (Back tile, mouse back button, breadcrumb in the title; Ctrl+double-click opens Explorer), right-click for the normal Explorer menu, drag files out, **drop files in** (onto the view or a subfolder tile; move/copy like Explorer); sort by name/date/type/size, hidden files optional, icon size Small → Huge.
- **Sticky notes**: tray or group menu → New note; double-click to write, click elsewhere to finish; text size in the note's menu.
- **Move several groups at once**: Ctrl+click their titles (they get a ✓), then drag one of them; click the desktop to clear the selection. Icons follow groups live while they are moved or resized.
- Saved setups, as many as you like (tray → Save current setup → As new setup… / Replace; Restore setup; Manage setups → Rename / Delete): all groups, layouts and loose icon positions; undo from the tray.
- Optional AI access via an MCP server (tray → AI access) — see [docs/mcp.md](docs/mcp.md).
- Tray icon: saved setups, undo, AI access, re-arrange icons, open data folder, start with Windows, check for updates / install update, about, quit.
- Per-user install with automatic updates from GitHub Releases.

## Planned features (first release)
- Groups that hold the real desktop icons. Drag icons in from the desktop.
- One layout per monitor topology. Monitors are identified by their EDID/connector device path, not by the `\\.\DISPLAYn` numbers Windows reshuffles.
- Hot-plug: when monitors come and go (unplugged, Sunshine/Moonlight virtual display, sleep/wake, taskbar or scale changes) the app waits for Windows to settle, then shows that setup's own layout. A setup seen for the first time gets a layout of its own built from the others: groups whose monitor is gone move to free space on the remaining screens (they are only collapsed when there is no room), and reconnecting all monitors brings the original layout back untouched. Loose icons are remembered per setup too, and icons Explorer pushes under a group are moved out instead of being added to it.
- Sticky notes scroll (mouse wheel or scrollbar) when the text is longer than the note.
- Named layouts, automatic rotating backups and undo.
- Folder portal: a group that shows a live view of any folder.
- Tray icon, start with Windows, per-user installer with auto-update from GitHub Releases.

Later: an optional MCP server and in-app AI assistant for layout changes (OpenAI, Anthropic, Gemini, OpenRouter, Ollama, LM Studio, any OpenAI-compatible endpoint), and gadgets (system monitor, recycle bin, drive space…).

## Install / update
Download `WindowsDesktopOrganizer-win-Setup.exe` from the latest release and run it. Installation is per-user in `%LocalAppData%\WindowsDesktopOrganizer` and needs no admin rights. Running a newer installer, or using the in-app updater, replaces the program. Your groups, layouts and backups live in `%APPDATA%\WindowsDesktopOrganizer` and are kept across updates and reinstalls. Builds are unsigned, so SmartScreen shows "unknown publisher".

## Command line
```
WindowsDesktopOrganizer                  # run the organizer (normally started by Windows / the Start menu)
WindowsDesktopOrganizer quit             # ask the running organizer to exit
WindowsDesktopOrganizer sync [--at x,y]  # make the running organizer re-read icon positions
WindowsDesktopOrganizer diag monitors    # stable monitor keys + topology fingerprint
WindowsDesktopOrganizer diag simulate --without PHL   # dry run: where groups would go without a monitor
WindowsDesktopOrganizer diag icons       # desktop icons and their positions
```
Logs: `%APPDATA%\WindowsDesktopOrganizer\logs\`.

## Building
Requires Rust stable (MSVC toolchain) on Windows 10/11.
```
cargo test --workspace
cargo build --release -p wdo-app
```
Crates: `wdo-core` (model, layout engine, storage; no Win32), `wdo-platform` (Windows shell/monitor integration), `wdo-app` (the executable). Architecture notes: [docs/architecture.md](docs/architecture.md).

## Releasing
Bump `version` in the root `Cargo.toml`, commit, then `git tag vX.Y.Z && git push --tags`. The `release` workflow builds the exe, packs it with [Velopack](https://velopack.io) and publishes a GitHub Release.

## License
Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
