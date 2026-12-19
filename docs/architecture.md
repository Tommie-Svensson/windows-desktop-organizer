# Architecture

## Principles
1. **Stable monitor identity.** A monitor is identified by its `monitorDevicePath` from `QueryDisplayConfig`/`DisplayConfigGetDeviceInfo`, normalised to `DISPLAY#SAM0F9C#5&21B5740E&0&UID4355` (EDID id + connector). GDI names like `\\.\DISPLAY1` are never persisted as keys.
2. **One layout per topology.** A *topology* is the set of connected monitor keys; its id is the sorted key list. Group *content* (title, members, style) is global, and group *placement* is stored per topology. Switching topologies never rewrites another topology's placements.
3. **Resolve order for the live topology** (`wdo_core::engine::resolve`):
   1. *Exact*: a layout for exactly these monitors.
   2. *Remapped*: the same EDID ids on different connectors; keys are remapped when unambiguous.
   3. *Derived*: for each group, take the most recently used placement on a monitor that is connected now. Groups whose monitor is missing are **parked** collapsed on the primary monitor. The derived result is only adopted as the new topology's layout when the user edits it.
4. **Settle before acting.** Display-change storms (sleep/wake, Sunshine/Moonlight virtual display connecting, docking) are debounced. Nothing is saved while the topology is transient.
5. **Real icons** (decision A). Desktop icons stay in the Desktop folders and are positioned by Explorer through `IFolderView2::SelectAndPositionItems`. Group panels are drawn *below* the icon layer. Folder portals are drawn by us.
6. **Safety.** Atomic writes, rotating backups (`change`, `daily`, `pre-restore`, `pre-ai`), named layouts, and a preview before any bulk or AI-driven change.

## Crates
| Crate | Responsibility |
|---|---|
| `wdo-core` | Geometry, monitor keys and topology ids, document model, layout engine, icon grid, storage/backups. Pure Rust and unit-tested. |
| `wdo-platform` | Win32/COM: COM apartments, DPI, monitor enumeration, desktop folder view (read/position icons). Later: desktop host window, Direct2D/DirectComposition rendering, drag and drop, shell context menus, change notifications. |
| `wdo-app` | The `WindowsDesktopOrganizer.exe` binary: Velopack hooks, CLI diagnostics, later tray, message loop, settings UI (egui), MCP server. |

## Data on disk (`%APPDATA%\WindowsDesktopOrganizer`)
```
document.json          groups + per-topology placements (schema version 1)
config.toml            app settings (planned)
layouts/<name>.json    named layouts
backups/*.json         automatic backups (rotated)
logs/                  rolling logs (planned)
```

## Known platform risks (spikes)
- **Desktop host on Windows 11 24H2+/26H2.** Progman has `WS_EX_NOREDIRECTIONBITMAP`, so child content must be presented through DirectComposition. Candidates: a layered child of Progman between DefView and WorkerW, or a bottom-most top-level window.
- **Icon positioning.** Reading works on build 26300. While the Fences hook DLL is loaded in Explorer, `SelectAndPositionItems` writes don't stick (to be re-tested after an Explorer restart without Fences).
