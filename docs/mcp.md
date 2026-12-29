# AI access (MCP server)

Windows Desktop Organizer can run a small [Model Context Protocol](https://modelcontextprotocol.io) server so an
AI assistant can look at your desktop layout and reorganise it.

## Turn it on / off

Tray icon → **AI access (MCP server)**. When on, a notification shows the address and copies it to the
clipboard:

```
http://127.0.0.1:47821/mcp
```

The setting is remembered (it starts with the organizer when enabled). It listens on the loopback interface
only — other computers cannot reach it. Change the port with `"mcp_port"` in
`%APPDATA%\WindowsDesktopOrganizer\settings.json` (restart the organizer).

## Tools

| Tool | What it does |
|---|---|
| `get_layout` | Monitors (size, usable area), groups (monitor-relative rect, colour, icons), loose icons, saved setups |
| `apply_changes` | Atomic batch of edits (`dry_run` to preview): `create_group`, `create_folder_portal`, `create_note` (title, text, colour, rect, font size), `set_note` (text, font size), `rename_group`, `delete_group`, `set_group_style`, `set_group_rect`, `set_folder_view` (folder, sort, hidden files, icon size 32–256, layout `icons`/`list`), `move_items`, `remove_items`, `order_group`, `set_default_group`, `auto_layout` |
| `undo_last_change` | Revert the last AI change / setup restore |
| `list_setups`, `save_setup`, `restore_setup`, `delete_setup` | Saved setups, numbered 1–99 (same as the tray menu). `save_setup` without `slot` saves a new one (lowest free number); with `slot` it overwrites and keeps the name unless a new `label` is given |

Safety: every batch is validated first (groups must fit the monitor's usable area, never overlap and keep the configured gap between groups; unknown
icons/groups are rejected), a `pre-ai` backup is written before anything changes, and files are never moved or
deleted — deleting a group only makes its icons loose. **Undo** is also in the tray menu (kept until the
organizer restarts; backups in `%APPDATA%\WindowsDesktopOrganizer\backups` stay).

## Connecting assistants

Streamable-HTTP clients use the URL directly:

* **Hermes** (`config.yaml`)
  ```yaml
  mcp_servers:
    desktop-organizer:
      url: http://127.0.0.1:47821/mcp
  ```
* **Claude Code**: `claude mcp add --transport http desktop-organizer http://127.0.0.1:47821/mcp`
* **Cursor** (`~/.cursor/mcp.json`) and **LM Studio** (`mcp.json`)
  ```json
  { "mcpServers": { "desktop-organizer": { "url": "http://127.0.0.1:47821/mcp" } } }
  ```
* **Gemini CLI** (`~/.gemini/settings.json`): `{ "mcpServers": { "desktop-organizer": { "httpUrl": "http://127.0.0.1:47821/mcp" } } }`
* **Codex CLI** (`~/.codex/config.toml`): `[mcp_servers.desktop-organizer]` + `url = "http://127.0.0.1:47821/mcp"`
* **Claude Desktop** (stdio only): `{"command": "npx", "args": ["-y", "mcp-remote", "http://127.0.0.1:47821/mcp"]}`

Example prompts: *"Look at my desktop layout and suggest a cleaner grouping"*, *"Put all browsers in a new
group called Web on the Philips monitor"*, *"Arrange the groups on my main screen in 3 rows, then save it as
setup 2 'Work'"*.
