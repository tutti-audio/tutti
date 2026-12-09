//! The plugin node, over any [`Loaded`](tutti_plugin_types::Loaded) hosting: an
//! [`InProcess`](tutti_plugin_types::InProcess) format ([`load_client`](crate::load_client)), or a
//! plugin hosted by another process ([`client_over`](crate::client_over): built over an
//! already-activated plugin, with no main thread).
//!
//! The plugin's `Lifecycle` runs on the control side; its
//! realtime `Processor` is lent to the audio thread through a
//! `tutti_rt::handoff`, which takes no lock. A block with no Processor in hand
//! (one recalled for a rate change counts in
//! [`BlockLosses::unlent`](crate::BlockLosses::unlent), one recalled for the plugin's
//! own restart in [`BlockLosses::restart_silent`](crate::BlockLosses::restart_silent))
//! renders silence; one the
//! Processor failed renders silence too
//! ([`BlockLosses::failed`](crate::BlockLosses::failed)). The handle's control surface is the plugin's
//! [`Control`](tutti_plugin_types::Control).
//!
//! Nothing here names a format: [`load_client`](crate::load_client) takes any `InProcess` format the
//! caller names.

mod causes;
mod client;
mod control_backend;
mod fork;
mod graph;
#[cfg(test)]
mod helpers_tests;
mod host_edits;
mod instance;
#[cfg(test)]
mod midi_map_tests;
#[cfg(test)]
mod mute_tests;
mod rebind;
mod width_error;
mod wire;

pub(crate) use client::Declared;
pub use client::{InProcessClient, LiveView, ModeAnnouncer, PluginNode, declared_shape};
pub(crate) use control_backend::{ControlBackend, Reporting};
pub(crate) use instance::Instance;
pub use rebind::{Pending, RebindError, Rebinder, Settlement};
pub use width_error::WidthError;
pub(crate) use wire::{Wired, Wiring, load_wired};
