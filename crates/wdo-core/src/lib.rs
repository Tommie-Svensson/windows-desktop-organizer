//! Platform-independent core of WindowsDesktopOrganizer.
//!
//! * [`geometry`] – integer rectangles/points in physical pixels.
//! * [`monitor`]  – stable monitor identities and topology fingerprints.
//! * [`model`]    – the persisted document: groups (content) + per-topology placements.
//! * [`engine`]   – resolves a document against the live topology and lays icons out inside groups.
//! * [`store`]    – atomic persistence, named layouts and rotating backups.

pub mod engine;
pub mod geometry;
pub mod model;
pub mod monitor;
pub mod ops;
pub mod store;
pub mod sync;

pub use geometry::{Point, Rect, Size};
pub use model::{Document, Group, GroupId, GroupKind, GroupPlacement, ItemRef, TopologyLayout};
pub use monitor::{MonitorDescriptor, MonitorKey, Topology, TopologyId};
