# Roadmap

## M0: Foundations ✅ (in progress)
- [x] Workspace, licences, CI (fmt, clippy, test), Velopack release workflow
- [x] Core model: monitor keys, topology fingerprint, per-topology placements, resolve (exact/remapped/derived/parked), icon grid, storage + backups
- [x] Diagnostics: `diag monitors`, `diag icons`
- [x] Release pipeline proven: v0.0.1 → v0.0.2 installed per-user, upgraded in place, data in %APPDATA% kept, delta package produced

## M1: Spikes (de-risk)
- [x] Icon positioning with `SelectAndPositionItems` on 26H2 (requires auto-arrange off; Fences must be disabled)
- [x] Desktop host: translucent D2D/DirectComposition panel behind icons (layered child of Progman under DefView, after the raise). Survives Show Desktop. Title strip above DefView takes mouse input.
- [ ] Explorer restart recovery, DPI change, monitor hot-plug (part of M2 host implementation)
- [ ] Display-change watcher with debounce. Log Sunshine VDD connect/disconnect and sleep/wake.

## M2: First usable release
- [ ] Background app: single instance, tray menu, start with Windows, rolling logs
- [ ] Group panels: create/rename/delete, move/resize, colour/opacity, title bar, collapse
- [ ] Drag icons from the desktop into groups (detect icon drops in group areas, re-flow the group)
- [ ] Apply layout on startup and on topology change; capture changes per topology
- [ ] Named layouts and backups UI (restore with preview)
- [ ] Folder portal group (live folder view, open/drag out/context menu)
- [ ] Settings window (egui)
- [ ] In-app update check (notify + one-click)
- [ ] Seed the first layout from the existing Fences arrangement (one-off, local)

## M3: AI
- [ ] Typed command batch schema (create_group, move_items, …) with validation, diff preview, backup and undo
- [ ] Optional MCP server (`rmcp`) that starts with the app when enabled
- [ ] In-app assistant: OpenAI-compatible client (OpenAI, Gemini, OpenRouter, Ollama, LM Studio, custom endpoints) + Anthropic

## M4: Gadgets & extras
- Rules-based auto-sort, recycle bin, drive space, system monitor, clock, media controls, …
- Quick-hide, roll-up, tabs; virtual desktop support
