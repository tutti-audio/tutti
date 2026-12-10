//! Audio Component discovery and metadata.
//!
//! Wraps `AudioComponentFindNext` and related APIs to enumerate installed
//! Audio Units and fetch their names, manufacturers, and types. The types are
//! portable; the AudioToolbox calls (`enumerate_components`, `find_component`,
//! ...) come from the platform module, which provides the opaque
//! [`AuComponentRef`] handle too.

pub use crate::platform::discovery::*;
use tutti_plugin_types::{AuComponentType, PluginVersion};

/// Metadata about an Audio Unit discovered on the system.
///
/// Returned by `enumerate_components` and `enumerate_components_of_type`.
/// The `component` field is an opaque handle suitable for passing to
/// `AuLoaded::new`.
#[derive(Debug, Clone)]
pub struct AuComponentInfo {
    /// Human-readable display name (e.g. `"Apple: AUDelay"`).
    pub name: String,
    /// Manufacturer four-char code decoded to a string (e.g. `"appl"`).
    pub manufacturer: String,
    /// Raw manufacturer four-char code.
    pub manufacturer_code: u32,
    /// Subtype code identifying the specific AU within a manufacturer's catalog.
    pub sub_type: u32,
    /// High-level type classification.
    pub component_type: AuComponentType,
    /// `AudioComponentGetVersion` decoded as `0xMMMMmmdd`, or
    /// [`PluginVersion::Absent`] if the component refused the call.
    pub version: PluginVersion,
    /// Raw `componentFlags` from the component's description.
    ///
    /// Carried rather than dropped because one bit decides whether the
    /// component can be loaded at all: `RequiresAsyncInstantiation` means
    /// `AudioComponentInstanceNew` will refuse it. Read it through
    /// `requires_async_instantiation` rather than by masking at a call site.
    /// That accessor is macOS-only; this field is not, so a scanner's types
    /// still compile off macOS.
    pub flags: u32,
    /// Opaque factory handle used to instantiate the AU.
    pub component: AuComponentRef,
}
