# Windows Desktop Organizer

Organise Windows 11 desktop icons into groups, with a **separate layout remembered for every monitor combination**. Unplug the laptop, connect the TV or start a Moonlight session, and the right layout comes back when that set of monitors returns.

> Status: **early development (0.1.0-dev)**. Not usable yet. See [docs/roadmap.md](docs/roadmap.md).

## Planned features (first release)
- Groups that hold the real desktop icons. Drag icons in from the desktop.
- One layout per monitor topology. Monitors are identified by their EDID/connector device path, not by the `\\.\DISPLAYn` numbers Windows reshuffles.
- Named layouts, automatic rotating backups and undo.
- Folder portal: a group that shows a live view of any folder.
- Tray icon, start with Windows, per-user installer with auto-update from GitHub Releases.

Later: an optional MCP server and in-app AI assistant for layout changes (OpenAI, Anthropic, Gemini, OpenRouter, Ollama, LM Studio, any OpenAI-compatible endpoint), and gadgets (system monitor, recycle bin, drive space…).

## Install / update
Download `WindowsDesktopOrganizer-win-Setup.exe` from the latest release and run it. Installation is per-user in `%LocalAppData%\WindowsDesktopOrganizer` and needs no admin rights. Running a newer installer, or using the in-app updater, replaces the program. Your groups, layouts and backups live in `%APPDATA%\WindowsDesktopOrganizer` and are kept across updates and reinstalls. Builds are unsigned, so SmartScreen shows "unknown publisher".

## Diagnostics
```
WindowsDesktopOrganizer diag monitors   # stable monitor keys + topology fingerprint
WindowsDesktopOrganizer diag icons      # desktop icons and their positions
```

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
