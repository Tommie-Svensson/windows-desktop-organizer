//! Stable monitor identities and topology fingerprints.
//!
//! Fences keys its layout by GDI names such as `\\.\DISPLAY1`, which Windows renumbers after
//! sleep/reboot/reconnect. We key every monitor by its *device interface path* instead
//! (`\\?\DISPLAY#SAM0F9C#5&21b5740e&0&UID4355#{guid}` → `DISPLAY#SAM0F9C#5&21B5740E&0&UID4355`),
//! which encodes the EDID manufacturer/product id and the connector, and is stable across reboots.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;

/// Normalised, stable identity of one physical (or virtual) monitor on one connector.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MonitorKey(pub String);

impl MonitorKey {
    /// Build a key from a `monitorDevicePath` (DISPLAYCONFIG_TARGET_DEVICE_NAME) or a PnP instance id.
    pub fn from_device_path(path: &str) -> Self {
        let mut s = path.trim();
        for prefix in [r"\\?\", r"\\.\"] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest;
            }
        }
        // drop the interface class guid suffix "#{...}"
        if let Some(idx) = s.rfind("#{") {
            s = &s[..idx];
        }
        let norm = s.replace('\\', "#").to_ascii_uppercase();
        MonitorKey(norm)
    }

    /// EDID manufacturer + product code, e.g. `SAM0F9C`, if present in the key.
    pub fn edid_id(&self) -> Option<&str> {
        let mut parts = self.0.split('#');
        let first = parts.next()?;
        if first == "DISPLAY" { parts.next() } else { None }
    }
}

impl fmt::Display for MonitorKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A monitor as observed at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorDescriptor {
    pub key: MonitorKey,
    /// Human-friendly name from EDID (e.g. "C49RG9x"), may be empty.
    #[serde(default)]
    pub friendly_name: String,
    /// GDI device name at observation time (`\\.\DISPLAY1`). Informational only — never used as a key.
    #[serde(default)]
    pub gdi_name: String,
    /// Monitor bounds in virtual-screen physical pixels.
    pub bounds: Rect,
    /// Work area (bounds minus taskbar/appbars) in virtual-screen physical pixels.
    pub work_area: Rect,
    /// Effective DPI (96 = 100 %).
    pub dpi: u32,
    #[serde(default)]
    pub primary: bool,
}

/// Fingerprint of a set of connected monitors. Order-independent; arrangement-independent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TopologyId(pub String);

impl TopologyId {
    pub fn from_keys<'a>(keys: impl IntoIterator<Item = &'a MonitorKey>) -> Self {
        let mut v: Vec<&str> = keys.into_iter().map(|k| k.0.as_str()).collect();
        v.sort_unstable();
        v.dedup();
        TopologyId(v.join("|"))
    }

    /// Short, filesystem-safe hash (FNV-1a 64) for file names.
    pub fn short_hash(&self) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.0.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{h:016x}")
    }
}

impl fmt::Display for TopologyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The set of monitors currently connected.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Topology {
    pub monitors: Vec<MonitorDescriptor>,
}

impl Topology {
    pub fn new(mut monitors: Vec<MonitorDescriptor>) -> Self {
        monitors.sort_by(|a, b| a.key.cmp(&b.key));
        Self { monitors }
    }

    pub fn id(&self) -> TopologyId {
        TopologyId::from_keys(self.monitors.iter().map(|m| &m.key))
    }

    pub fn monitor(&self, key: &MonitorKey) -> Option<&MonitorDescriptor> {
        self.monitors.iter().find(|m| &m.key == key)
    }

    pub fn primary(&self) -> Option<&MonitorDescriptor> {
        self.monitors.iter().find(|m| m.primary).or_else(|| self.monitors.first())
    }

    /// Sorted multiset of EDID ids — used to recognise the same monitors plugged into other ports.
    pub fn edid_signature(&self) -> Vec<String> {
        let mut v: Vec<String> =
            self.monitors.iter().map(|m| m.key.edid_id().unwrap_or(&m.key.0).to_string()).collect();
        v.sort();
        v
    }

    /// True if both topologies have the same keys *and* the same resolution/DPI per monitor.
    /// Used to debounce display-change storms: a layout is only saved/applied once the
    /// topology has been stable for a while.
    pub fn same_geometry(&self, other: &Topology) -> bool {
        self.monitors.len() == other.monitors.len()
            && self
                .monitors
                .iter()
                .zip(&other.monitors)
                .all(|(a, b)| a.key == b.key && a.bounds == b.bounds && a.work_area == b.work_area && a.dpi == b.dpi)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn mon(path: &str, x: i32, w: i32, h: i32, primary: bool) -> MonitorDescriptor {
        MonitorDescriptor {
            key: MonitorKey::from_device_path(path),
            friendly_name: String::new(),
            gdi_name: String::new(),
            bounds: Rect::new(x, 0, w, h),
            work_area: Rect::new(x, 0, w, h - 48),
            dpi: 96,
            primary,
        }
    }

    pub const SAM: &str = r"\\?\DISPLAY#SAM0F9C#5&21b5740e&0&UID4355#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
    pub const PHL: &str = r"\\?\DISPLAY#PHLC0D1#5&21b5740e&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
    pub const VDD: &str = r"\\?\DISPLAY#MTT1337#1&28a6823a&0&UID256#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";

    #[test]
    fn key_normalisation() {
        let k = MonitorKey::from_device_path(SAM);
        assert_eq!(k.0, "DISPLAY#SAM0F9C#5&21B5740E&0&UID4355");
        assert_eq!(k.edid_id(), Some("SAM0F9C"));
        // PnP instance id form gives the same key
        let k2 = MonitorKey::from_device_path(r"DISPLAY\SAM0F9C\5&21b5740e&0&UID4355");
        assert_eq!(k, k2);
    }

    #[test]
    fn topology_id_is_order_independent() {
        let a = Topology::new(vec![mon(SAM, 0, 5120, 1440, true), mon(PHL, 5120, 1920, 1080, false)]);
        let b = Topology::new(vec![mon(PHL, -1920, 1920, 1080, false), mon(SAM, 0, 5120, 1440, true)]);
        assert_eq!(a.id(), b.id());
        let c = Topology::new(vec![mon(SAM, 0, 5120, 1440, true)]);
        assert_ne!(a.id(), c.id());
        assert_eq!(a.id().short_hash().len(), 16);
        assert_eq!(a.edid_signature(), vec!["PHLC0D1".to_string(), "SAM0F9C".to_string()]);
    }
}
