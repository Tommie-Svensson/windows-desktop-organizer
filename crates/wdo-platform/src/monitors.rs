//! Monitor enumeration with *stable* identities.
//!
//! `QueryDisplayConfig` + `DisplayConfigGetDeviceInfo` give, per active path, the target's
//! `monitorDevicePath` (stable: EDID id + connector) and the source's GDI name (`\\.\DISPLAYn`,
//! unstable). `EnumDisplayMonitors`/`GetMonitorInfoW` give bounds, work area and primary flag keyed
//! by the same GDI name, so we join on it at one instant and only persist the stable key.

use std::collections::HashMap;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_core::BOOL;

use wdo_core::{MonitorDescriptor, MonitorKey, Rect, Topology};

/// Raw facts about one active display path (for diagnostics).
#[derive(Debug, Clone)]
pub struct DisplayPath {
    pub gdi_name: String,
    pub device_path: String,
    pub friendly_name: String,
    pub edid_manufacture_id: Option<u16>,
    pub edid_product_code: Option<u16>,
    pub connector_instance: u32,
    pub output_technology: i32,
}

fn wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Active display paths via the CCD API.
pub fn display_paths() -> crate::Result<Vec<DisplayPath>> {
    let (paths, _modes) = query_config()?;
    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            },
            ..Default::default()
        };
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: headers are correctly typed/sized and point at live stack structs.
        let (rt, rs) =
            unsafe { (DisplayConfigGetDeviceInfo(&mut target.header), DisplayConfigGetDeviceInfo(&mut source.header)) };
        if rt != 0 || rs != 0 {
            tracing::warn!(rt, rs, "DisplayConfigGetDeviceInfo failed for a path");
            continue;
        }
        // SAFETY: reading plain-old-data union/bitfield members written by the OS.
        let flags = unsafe { target.flags.Anonymous.value };
        let edid_valid = flags & 0x1 != 0; // edidIdsValid
        out.push(DisplayPath {
            gdi_name: wide(&source.viewGdiDeviceName),
            device_path: wide(&target.monitorDevicePath),
            friendly_name: wide(&target.monitorFriendlyDeviceName),
            edid_manufacture_id: edid_valid.then_some(target.edidManufactureId),
            edid_product_code: edid_valid.then_some(target.edidProductCodeId),
            connector_instance: target.connectorInstance,
            output_technology: target.outputTechnology.0,
        });
    }
    Ok(out)
}

fn query_config() -> crate::Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    loop {
        let (mut np, mut nm) = (0u32, 0u32);
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).ok()? };
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        // SAFETY: buffers sized from GetDisplayConfigBufferSizes; counts updated by the call.
        let r = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
        };
        if r == ERROR_INSUFFICIENT_BUFFER {
            continue; // topology changed between the two calls
        }
        r.ok()?;
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        return Ok((paths, modes));
    }
}

#[derive(Debug, Clone)]
struct GdiMonitor {
    gdi_name: String,
    bounds: Rect,
    work: Rect,
    primary: bool,
    dpi: u32,
}

fn rect(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

fn gdi_monitors() -> Vec<GdiMonitor> {
    unsafe extern "system" fn cb(hm: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below, valid for the duration of EnumDisplayMonitors.
        let v = unsafe { &mut *(lp.0 as *mut Vec<HMONITOR>) };
        v.push(hm);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut handles as *mut _ as isize));
    }
    handles
        .into_iter()
        .filter_map(|hm| {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: cbSize set to the EX struct size, as the API requires.
            let ok = unsafe { GetMonitorInfoW(hm, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool();
            if !ok {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = unsafe { GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            Some(GdiMonitor {
                gdi_name: wide(&mi.szDevice),
                bounds: rect(mi.monitorInfo.rcMonitor),
                work: rect(mi.monitorInfo.rcWork),
                primary: mi.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                dpi: dx,
            })
        })
        .collect()
}

/// The current topology with stable monitor keys.
pub fn current_topology() -> crate::Result<Topology> {
    let paths = display_paths()?;
    let mut by_gdi: HashMap<String, &DisplayPath> = HashMap::new();
    for p in &paths {
        // cloned outputs share a source; keep the first target
        by_gdi.entry(p.gdi_name.to_ascii_uppercase()).or_insert(p);
    }
    let monitors = gdi_monitors()
        .into_iter()
        .map(|g| {
            let path = by_gdi.get(&g.gdi_name.to_ascii_uppercase());
            let key = match path {
                Some(p) if !p.device_path.is_empty() => MonitorKey::from_device_path(&p.device_path),
                // Fallback (should be rare): unstable, flagged so it is recognisable in data files.
                _ => MonitorKey(format!("UNSTABLE#{}", g.gdi_name.trim_start_matches(r"\\.\"))),
            };
            MonitorDescriptor {
                key,
                friendly_name: path.map(|p| p.friendly_name.clone()).unwrap_or_default(),
                gdi_name: g.gdi_name,
                bounds: g.bounds,
                work_area: g.work,
                dpi: g.dpi,
                primary: g.primary,
            }
        })
        .collect();
    Ok(Topology::new(monitors))
}

/// Decode a big-endian EDID manufacturer id (`0x4C2D` → "SAM").
pub fn edid_vendor(id: u16) -> String {
    let id = id.swap_bytes();
    let c = |s: u16| (((id >> s) & 0x1f) as u8 + b'A' - 1) as char;
    [c(10), c(5), c(0)].iter().collect()
}
