//! Small app settings persisted next to the document (`settings.json`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Set once the installed build has made its first-run autostart decision, so a user who
    /// later turns autostart off is not overridden.
    pub autostart_initialized: bool,
    /// Check GitHub Releases for updates on start and daily.
    pub check_updates: bool,
    /// Run the MCP server (AI assistants) while the organizer runs.
    pub mcp_enabled: bool,
    /// Loopback port of the MCP server.
    pub mcp_port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autostart_initialized: false,
            check_updates: true,
            mcp_enabled: false,
            mcp_port: crate::mcp::DEFAULT_PORT,
        }
    }
}

impl Settings {
    fn path(dir: &Path) -> PathBuf {
        dir.join("settings.json")
    }

    pub fn load(dir: &Path) -> Self {
        std::fs::read(Self::path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let tmp = dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, Self::path(dir))
    }
}
