# Roadmap

## M0: Foundations ✅ (in progress)
- [x] Workspace, licences, CI (fmt, clippy, test), Velopack release workflow
- [x] Core model: monitor keys, topology fingerprint, per-topology placements, resolve (exact/remapped/derived/parked), icon grid, storage + backups
- [x] Diagnostics: `diag monitors`, `diag icons`
- [x] Release pipeline proven: v0.0.1 → v0.0.2 installed per-user, upgraded in place, data in %APPDATA% kept, delta package produced

## M1: Spikes (de-risk)
- [x] Icon positioning with `SelectAndPositionItems` on 26H2 (requires auto-arrange off; Fences must be disabled)
- [x] Desktop host: translucent D2D/DirectComposition panel behind icons (layered child of Progman under DefView, after the raise). Survives Show Desktop. Title strip above DefView takes mouse input.
- [x] Explorer restart recovery, DPI change, monitor hot-plug (part of M2 host implementation)
- [x] Display-change watcher with debounce. Log Sunshine VDD connect/disconnect and sleep/wake.

## M2: First usable release
- [x] Resident app draws group panels from document.json and positions member icons (seeded from the old Fences layout)
- [x] Single instance (main window class), `quit` command, rolling daily logs, release builds without console
- [x] Tray icon (About / Quit), auto-promoted to the visible tray on first run, re-added after Explorer restart; app icon + version resource
- [x] One shared D3D/D2D/DirectComposition device for all panels (~190 MB → ~60 MB)
- [x] Start with Windows (tray toggle; enabled on first run of the installed app; removed on uninstall)
- [x] Move (title drag) and resize (edges + corner grip) with no-overlap / work-area constraints
- [x] Group panels in the UI: create (from selection) / rename / recolour / opacity / default group / delete (with undo)
- [ ] Collapse (roll-up) groups
- [x] Drag icons into / out of / between groups and re-order inside a group (mouse-release detection + position reconciliation); new desktop files go to the default group; icons moved by Windows/installers snap back; drops on a portal bounce back
- [~] Apply layout on startup and on topology change (debounced rebuild done; real hot-plug/Sunshine test pending); capture changes per topology
- [ ] Named layouts and backups UI (restore with preview)
- [x] Folder portal group (live folder view, open/drag out/context menu)
- [ ] Settings window (egui)
- [x] In-app update check from GitHub Releases (on start + daily + tray), notification, one-click install & restart
- [x] Seed the first layout from the existing Fences arrangement (one-off, local)

## M3: AI
- [x] Typed command batch schema (create_group, move_items, …) with validation, diff preview, backup and undo
- [x] Optional MCP server (`rmcp`) that starts with the app when enabled
- [ ] In-app assistant: OpenAI-compatible client (OpenAI, Gemini, OpenRouter, Ollama, LM Studio, custom endpoints) + Anthropic

## M4: Gadgets & extras
- Rules-based auto-sort, recycle bin, drive space, system monitor, clock, media controls, …
- Quick-hide, roll-up, tabs; virtual desktop support

## 0.2 additions
- [x] Five saved setups in the tray (save/restore, confirmation, pre-restore backup, undo)
- [x] MCP server toggle (streamable HTTP, loopback) with layout ops, dry-run, validation, backups, undo — docs/mcp.md

## 0.3 additions
- [x] Live folder views: shell icons + thumbnails, watcher, wheel scroll, open, Explorer context menu, drag out, sort, hidden files
- [x] Folder views: drop files in, navigate into subfolders
- [ ] Folder views: keyboard

## 0.4 additions
- [x] Dark / follow-Windows / light menus and dialogs
- [x] Right-click inside icon groups opens the group menu
- [x] Folder views: icon sizes 32–256 px, background thumbnail workers
- [x] Snapping (edges, neighbours, grid), whole-cell resizing, configurable group spacing enforced on move/resize/AI edits, Fit size to icons

## 0.4.1 fixes
- [x] Folder-view scrollbar can be dragged (moved clear of the resize strip) and clicked to page
- [x] Icons move along live while a group is moved or resized
- [x] Icon groups can't be resized smaller than their icons need (bigger is fine)
- [x] Icons centred in their cells (equal left/right padding), using Explorer's icon size

## 0.5 additions
- [x] Folder views: list layout (icon, name, date, size), browse into subfolders (Back tile, mouse back button, breadcrumb), drop files in (shell drop target: move/copy like Explorer, onto subfolder tiles too)
- [x] Sticky notes (new panel type): in-place editor, text size, colour/opacity like groups; MCP `create_note` / `set_note`
- [x] Multi-select groups (Ctrl+click titles) and move them together; block placement keeps spacing
- [x] Smoother icon following: positions posted to the desktop list view during drags, members cached at the last sync
- [x] Automatic "change" backups throttled to one per 10 minutes (older states are no longer pushed out within minutes)
- [ ] Quick-hide (double-click the desktop), backups/restore-with-preview menu, roll-up

## 0.6 additions
- [x] Sticky notes scroll (wheel, draggable scrollbar, click the track to page)
- [x] Any number of saved setups (1–99): save as new with a name, replace, rename, delete; MCP `delete_setup`, `save_setup` without a slot
- [x] Hot-plug: per-group fallback placement for monitor setups that are new or miss groups (free space on remaining screens, park only without room), the result is stored as that setup's own layout (fixes groups being parked after moving one group on a new setup)
- [x] Topology change detected inside icon sync too (before WM_DISPLAYCHANGE arrives), so Explorer's icon shuffling is never read as user edits
- [x] Loose icon positions remembered per monitor setup and restored when it returns; follow-up passes 3 s and 8 s after a change
- [x] Icons Explorer moves under a group without a mouse drag are moved to free cells instead of joining the group
- [x] Work-area (taskbar), display-scale and resume-from-sleep events re-check the layout; unchanged monitors don't rebuild (no flicker)
- [x] `diag simulate --without <monitor>`: dry run of the hot-plug placement on the real document
- [ ] Live hot-plug test with a real disconnect (Sunshine VDD / PHL)
