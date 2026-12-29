//! Optional MCP (Model Context Protocol) server so AI assistants (Hermes, Cursor, Claude, …) can
//! read and change the desktop layout.
//!
//! * Streamable HTTP on `http://127.0.0.1:<port>/mcp` (loopback only; rmcp validates Host headers
//!   against DNS rebinding). Turned on/off from the tray; off by default.
//! * Tools never touch Win32 state themselves: each call is sent to the UI thread through a
//!   channel + `WM_APP_MCP` and answered there (see `app.rs`).
//! * Every change creates a `pre-ai` backup first and can be undone (tool or tray menu).

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use wdo_core::ops::Op;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main window when MCP requests are waiting in the channel.
pub const WM_APP_MCP: u32 = WM_APP + 50;
pub const DEFAULT_PORT: u16 = 47821;

/// Work the UI thread does for a tool call.
#[derive(Debug)]
pub enum UiOp {
    GetLayout,
    Apply { ops: Vec<Op>, dry_run: bool },
    ListSetups,
    SaveSetup { slot: Option<usize>, label: Option<String> },
    RestoreSetup { slot: usize },
    DeleteSetup { slot: usize },
    Undo,
}

pub struct UiRequest {
    pub op: UiOp,
    pub reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

#[derive(Clone)]
pub struct Bridge {
    tx: mpsc::Sender<UiRequest>,
    hwnd: isize,
}

impl Bridge {
    pub fn new(hwnd: HWND) -> (Bridge, mpsc::Receiver<UiRequest>) {
        let (tx, rx) = mpsc::channel();
        (Bridge { tx, hwnd: hwnd.0 as isize }, rx)
    }

    async fn call(&self, op: UiOp) -> Result<CallToolResult, ErrorData> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(UiRequest { op, reply })
            .map_err(|_| ErrorData::internal_error("organizer is shutting down", None))?;
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_APP_MCP, WPARAM(0), LPARAM(0));
        }
        match tokio::time::timeout(Duration::from_secs(60), rx).await {
            Ok(Ok(Ok(v))) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&v).unwrap_or_default(),
            )])),
            Ok(Ok(Err(msg))) => Ok(CallToolResult::error(vec![ContentBlock::text(msg)])),
            Ok(Err(_)) => Err(ErrorData::internal_error("request dropped", None)),
            Err(_) => Err(ErrorData::internal_error("timed out waiting for the desktop", None)),
        }
    }
}

#[derive(Clone)]
pub struct OrganizerMcp {
    bridge: Bridge,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApplyArgs {
    /// Ordered list of layout edits. They are applied together: if one is invalid, nothing changes.
    pub changes: Vec<Op>,
    /// Validate and describe the result without changing the desktop.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SaveArgs {
    /// Setup number to overwrite (1–99). Omit to save as a new setup (lowest free number).
    #[serde(default)]
    pub slot: Option<usize>,
    /// Optional name, e.g. "Work" or "Gaming" (kept when overwriting without one).
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SlotArgs {
    /// Setup number (see list_setups).
    pub slot: usize,
}

const INSTRUCTIONS: &str = "Windows Desktop Organizer arranges the real Windows desktop icons into coloured \
groups (panels) on the user's monitors. Start with get_layout to see monitors (with usable areas), groups \
(monitor-relative rectangles, colours, member icons) and loose icons. Change things with apply_changes, \
which takes a list of edits applied atomically; use dry_run first for bigger reorganisations. Rules: groups \
must not overlap, must keep metrics.group_spacing px between each other and must fit the monitor's usable \
area; rectangles are monitor-relative pixels; size icon groups to their icon count with the formula in \
metrics.note; prefer auto_layout over hand-computing many rectangles; refer to icons by display name and \
to groups by title. Folder views (folder_portal) show a folder live; set_folder_view changes folder, sort \
and icon_size (32/48/96/160/256; use 160 or 256 for image folders). \
Files are never moved or deleted: removing a group only makes its icons loose. Every change is backed up \
and can be reverted with undo_last_change. Save a finished arrangement with save_setup so the user can \
recall it from the tray menu.";

#[tool_router]
impl OrganizerMcp {
    pub fn new(bridge: Bridge) -> Self {
        Self { bridge }
    }

    #[tool(description = "Current desktop layout: monitors (name, size, usable area), groups (id, title, \
        type, colour, monitor, monitor-relative rect, member icons), loose desktop icons, the default \
        group for new files, metrics (icon cell size, minimum group size) and saved setups.")]
    async fn get_layout(&self) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::GetLayout).await
    }

    #[tool(description = "Apply layout edits atomically (all or nothing) after validating them. Ops \
        (field `op`): create_group, create_folder_portal, rename_group, delete_group, set_group_style, \
        set_group_rect, move_items, remove_items, order_group, set_default_group, auto_layout. A backup is \
        taken first; returns what changed. Use dry_run=true to preview.")]
    async fn apply_changes(&self, Parameters(a): Parameters<ApplyArgs>) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::Apply { ops: a.changes, dry_run: a.dry_run }).await
    }

    #[tool(description = "Undo the most recent change made through this server (restores the backup taken \
        before it).")]
    async fn undo_last_change(&self) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::Undo).await
    }

    #[tool(
        description = "List the saved setups (number, name, date; full snapshots of all groups and icon positions)."
    )]
    async fn list_setups(&self) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::ListSetups).await
    }

    #[tool(description = "Save the complete current setup (groups, layouts, loose icon positions) as a new \
        setup, or overwrite setup `slot`. The user can recall it from the tray menu.")]
    async fn save_setup(&self, Parameters(a): Parameters<SaveArgs>) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::SaveSetup { slot: a.slot, label: a.label }).await
    }

    #[tool(description = "Restore a saved setup by number (the current setup is backed up first).")]
    async fn restore_setup(&self, Parameters(a): Parameters<SlotArgs>) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::RestoreSetup { slot: a.slot }).await
    }

    #[tool(description = "Delete a saved setup by number. Ask the user first; this can't be undone.")]
    async fn delete_setup(&self, Parameters(a): Parameters<SlotArgs>) -> Result<CallToolResult, ErrorData> {
        self.bridge.call(UiOp::DeleteSetup { slot: a.slot }).await
    }
}

#[tool_handler]
impl ServerHandler for OrganizerMcp {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(rmcp::model::ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("windows-desktop-organizer", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// A running MCP HTTP server. Dropping it stops the server.
pub struct McpServer {
    cancel: CancellationToken,
    pub port: u16,
}

impl McpServer {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    pub fn start(port: u16, bridge: Bridge) -> Result<McpServer> {
        let cancel = CancellationToken::new();
        let (ready_tx, ready_rx) = mpsc::channel::<std::io::Result<()>>();
        let token = cancel.clone();
        std::thread::Builder::new()
            .name("mcp-server".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                rt.block_on(async move {
                    let mut cfg = StreamableHttpServerConfig::default();
                    cfg.cancellation_token = token.child_token();
                    let service = StreamableHttpService::new(
                        move || Ok(OrganizerMcp::new(bridge.clone())),
                        Arc::new(LocalSessionManager::default()),
                        cfg,
                    );
                    let app = axum::Router::new().nest_service("/mcp", service);
                    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                        Ok(l) => {
                            let _ = ready_tx.send(Ok(()));
                            l
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    tracing::info!(port, "MCP server listening");
                    let shutdown = token.clone();
                    if let Err(e) = axum::serve(listener, app)
                        .with_graceful_shutdown(async move { shutdown.cancelled().await })
                        .await
                    {
                        tracing::error!(error = %e, "MCP server stopped with an error");
                    }
                    tracing::info!("MCP server stopped");
                });
                rt.shutdown_timeout(Duration::from_secs(2));
            })
            .context("spawning MCP server thread")?;
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .context("MCP server did not start")?
            .with_context(|| format!("cannot listen on 127.0.0.1:{port} (is the port in use?)"))?;
        Ok(McpServer { cancel, port })
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
