#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod mcp;
mod settings;
mod setups;
mod update;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use wdo_platform::{com::ComApartment, desktop::DesktopView, dpi, monitors};

/// Log to `%APPDATA%\WindowsDesktopOrganizer\logs\organizer.log.YYYY-MM-DD` (+ stderr).
fn init_file_logging() -> tracing_appender::non_blocking::WorkerGuard {
    use tracing_subscriber::prelude::*;
    let dir = app::data_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let (file, guard) = tracing_appender::non_blocking(tracing_appender::rolling::daily(dir, "organizer.log"));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(file))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();
    guard
}

#[derive(Parser)]
#[command(name = "WindowsDesktopOrganizer", version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ask the running organizer to exit.
    Quit,
    /// Ask the running organizer to re-read icon positions now.
    Sync {
        /// Treat as a mouse release at x,y (as after dragging icons there).
        #[arg(long, value_delimiter = ',')]
        at: Option<Vec<i32>>,
    },
    /// Read-only diagnostics.
    Diag {
        #[command(subcommand)]
        what: Diag,
    },
}

#[derive(Subcommand)]
enum Diag {
    /// Active display paths and the resulting stable topology fingerprint.
    Monitors {
        /// Print the topology as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Desktop icons as Explorer shows them (name, parsing name, position, owning monitor).
    Icons,
    /// Dry run: where would the groups go if these monitors were disconnected? Reads the saved
    /// document, changes nothing. Monitors match by name or key substring (e.g. "PHL", "VDD").
    Simulate {
        /// Monitors to leave out.
        #[arg(long, required = true)]
        without: Vec<String>,
    },
    /// Write test: move one icon by +40,+40 px, read back, then restore it.
    NudgeTest {
        /// Display name of the icon to nudge.
        name: String,
    },
    /// Move one desktop icon (by display name) to x,y — simulates an Explorer drag/drop for tests.
    MoveIcon { name: String, x: i32, y: i32 },
    /// Turn Explorer's desktop "Auto arrange icons" + "Align icons to grid" on or off.
    AutoArrange {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Desktop-host spike: show a translucent panel at desktop level and print diagnostics.
    PanelSpike {
        #[arg(long, value_parser = ["child", "toplevel"], default_value = "child")]
        mode: String,
        /// x,y,w,h in virtual-screen pixels
        #[arg(long, default_value = "40,40,480,320", value_delimiter = ',', num_args = 4)]
        rect: Vec<i32>,
        #[arg(long, default_value_t = 20)]
        secs: u64,
        /// Send 0x052C to Progman first (creates the wallpaper WorkerW, as wallpaper engines do).
        #[arg(long)]
        raise: bool,
    },
}

fn main() -> Result<()> {
    // Must run first: handles Velopack install/update/uninstall hooks and exits early for them.
    velopack::VelopackApp::build()
        .on_restarted(|v| app::set_updated_to(v.to_string()))
        .on_before_uninstall_fast_callback(|_| {
            // Don't leave a Run entry pointing at a deleted program. User data in %APPDATA% is kept.
            let _ = wdo_platform::autostart::disable();
        })
        .run();
    // Release builds use the GUI subsystem (no console window); re-attach to the parent's console
    // so CLI subcommands can still print.
    if std::env::args().len() > 1 {
        unsafe {
            let _ =
                windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
    }
    let cli = Cli::parse();
    if cli.cmd.is_some() {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    }
    dpi::enable_per_monitor_v2();
    match cli.cmd {
        Some(Cmd::Quit) => app::quit(),
        Some(Cmd::Sync { at }) => app::request_sync(at.map(|v| (v[0], v[1]))),
        Some(Cmd::Diag { what: Diag::MoveIcon { name, x, y } }) => {
            let _com = ComApartment::sta()?;
            let view = DesktopView::open()?;
            let icon = view
                .icons()?
                .into_iter()
                .find(|i| i.display_name.eq_ignore_ascii_case(&name))
                .context("icon not found")?;
            println!("{} {:?} -> ({x},{y})", icon.display_name, icon.pos);
            view.set_positions(&[(&icon, wdo_core::Point::new(x, y))])?;
            Ok(())
        }
        Some(Cmd::Diag { what: Diag::Monitors { json } }) => diag_monitors(json),
        Some(Cmd::Diag { what: Diag::Icons }) => diag_icons(),
        Some(Cmd::Diag { what: Diag::Simulate { without } }) => diag_simulate(&without),
        Some(Cmd::Diag { what: Diag::NudgeTest { name } }) => diag_nudge(&name),
        Some(Cmd::Diag { what: Diag::AutoArrange { state } }) => {
            let _com = ComApartment::sta()?;
            let view = DesktopView::open()?;
            view.set_auto_arrange(state == "on")?;
            println!("auto-arrange={} snap-to-grid={}", view.auto_arrange()?, view.snap_to_grid()?);
            Ok(())
        }
        Some(Cmd::Diag { what: Diag::PanelSpike { mode, rect, secs, raise } }) => {
            use wdo_platform::host::{SpikeMode, run_spike};
            let _com = ComApartment::ole()?;
            let mode = if mode == "toplevel" { SpikeMode::TopLevel } else { SpikeMode::Child };
            let r = windows::Win32::Foundation::RECT {
                left: rect[0],
                top: rect[1],
                right: rect[0] + rect[2],
                bottom: rect[1] + rect[3],
            };
            run_spike(mode, r, secs, raise)?;
            Ok(())
        }
        None => {
            let _log_guard = init_file_logging();
            if let Err(e) = app::run() {
                tracing::error!(error = %format!("{e:#}"), "organizer failed");
                return Err(e);
            }
            Ok(())
        }
    }
}

fn diag_monitors(json: bool) -> Result<()> {
    let topo = monitors::current_topology().context("querying display configuration")?;
    if json {
        println!("{}", serde_json::to_string_pretty(&topo)?);
        return Ok(());
    }
    println!("Display paths (CCD):");
    for p in monitors::display_paths()? {
        let edid = match (p.edid_manufacture_id, p.edid_product_code) {
            (Some(m), Some(c)) => format!("{}{:04X}", monitors::edid_vendor(m), c),
            _ => "-".into(),
        };
        println!(
            "  {:<14} edid={:<8} conn={} tech={} name={:?}\n                 path={}",
            p.gdi_name, edid, p.connector_instance, p.output_technology, p.friendly_name, p.device_path
        );
    }
    println!("\nTopology:");
    for m in &topo.monitors {
        println!(
            "  {}{}  {:?} dpi={} gdi={} bounds=({},{} {}x{}) work=({},{} {}x{})",
            if m.primary { "*" } else { " " },
            m.key,
            m.friendly_name,
            m.dpi,
            m.gdi_name,
            m.bounds.x,
            m.bounds.y,
            m.bounds.w,
            m.bounds.h,
            m.work_area.x,
            m.work_area.y,
            m.work_area.w,
            m.work_area.h
        );
    }
    let id = topo.id();
    println!("\nFingerprint: {}  ({})", id.short_hash(), id);
    Ok(())
}

fn diag_simulate(without: &[String]) -> Result<()> {
    use wdo_core::engine;
    let topo = wdo_platform::monitors::current_topology()?;
    let hit = |m: &wdo_core::monitor::MonitorDescriptor| {
        without.iter().any(|w| {
            let w = w.to_lowercase();
            m.friendly_name.to_lowercase().contains(&w) || m.key.0.to_lowercase().contains(&w)
        })
    };
    let kept: Vec<_> = topo.monitors.iter().filter(|m| !hit(m)).cloned().collect();
    anyhow::ensure!(kept.len() < topo.monitors.len(), "no monitor matched {without:?}");
    anyhow::ensure!(!kept.is_empty(), "that would leave no monitor");
    let mut kept = kept;
    if !kept.iter().any(|m| m.primary) {
        kept[0].primary = true;
    }
    let sim = wdo_core::Topology::new(kept);
    let doc = wdo_core::store::Store::open(app::data_dir())?.load_document()?;
    let m = app::metrics();
    let name = |id| doc.group(id).map(|g| g.title.clone()).unwrap_or_default();
    for (label, t) in [("now", &topo), ("simulated", &sim)] {
        let r = engine::resolve(&doc, t, &m);
        let mons: Vec<String> = t.monitors.iter().map(|m| m.friendly_name.clone()).collect();
        println!("== {label}: {mons:?} source={:?} relocated={} ==", r.source, r.relocated());
        let mut overlaps = 0;
        for (i, g) in r.groups.iter().enumerate() {
            let mon = t.monitor(&g.monitor).map(|m| m.friendly_name.as_str()).unwrap_or("?");
            let tag = if g.parked {
                " PARKED"
            } else if g.relocated {
                " relocated"
            } else {
                ""
            };
            println!("  {:<24} {:<12} {:>5},{:<5} {}x{}{tag}", name(g.id), mon, g.rect.x, g.rect.y, g.rect.w, g.rect.h);
            overlaps +=
                r.groups[i + 1..].iter().filter(|o| !g.collapsed && !o.collapsed && o.rect.intersects(&g.rect)).count();
        }
        println!("  overlapping pairs: {overlaps}");
    }
    Ok(())
}

fn diag_icons() -> Result<()> {
    let _com = ComApartment::sta()?;
    let topo = monitors::current_topology()?;
    let view = DesktopView::open().context("opening the desktop folder view")?;
    let spacing = view.spacing()?;
    println!(
        "auto-arrange={} snap-to-grid={} spacing={}x{}",
        view.auto_arrange()?,
        view.snap_to_grid()?,
        spacing.x,
        spacing.y
    );
    let mut icons = view.icons()?;
    icons.sort_by_key(|i| (i.pos.y, i.pos.x));
    for i in &icons {
        let mon = topo
            .monitors
            .iter()
            .find(|m| m.bounds.contains(i.pos))
            .and_then(|m| m.key.edid_id().map(str::to_string))
            .unwrap_or_else(|| "off-screen".into());
        println!("{:>6},{:<5} {:<8} {:<40} {}", i.pos.x, i.pos.y, mon, i.display_name, i.parsing_name);
    }
    println!("{} icons", icons.len());
    Ok(())
}

fn diag_nudge(name: &str) -> Result<()> {
    use std::{thread::sleep, time::Duration};
    let _com = ComApartment::sta()?;
    let view = DesktopView::open()?;
    let find = |v: &DesktopView| -> Result<wdo_platform::desktop::DesktopIcon> {
        v.icons()?.into_iter().find(|i| i.display_name.eq_ignore_ascii_case(name)).context("icon not found")
    };
    let icon = find(&view)?;
    let orig = icon.pos;
    let target = wdo_core::Point::new(orig.x + 40, orig.y + 40);
    println!("original {:?}, moving to {:?}", orig, target);
    view.set_positions(&[(&icon, target)])?;
    sleep(Duration::from_millis(std::env::var("WDO_NUDGE_HOLD_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(800)));
    let moved = find(&view)?.pos;
    println!("read back after move: {:?} ({})", moved, if moved == target { "OK" } else { "MISMATCH" });
    let icon = find(&view)?;
    view.set_positions(&[(&icon, orig)])?;
    sleep(Duration::from_millis(800));
    let back = find(&view)?.pos;
    println!("restored: {:?} ({})", back, if back == orig { "OK" } else { "MISMATCH" });
    Ok(())
}
