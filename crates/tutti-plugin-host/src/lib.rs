#![doc = include_str!("../README.md")]
//! The format-generic half of plugin hosting.
//!
//! What a loaded plugin's host side needs whatever process the plugin runs in,
//! and whatever its format: the main-thread control surface
//! ([`PluginHandle`], over a plugin's hosting: an in-process plugin's
//! control side or a served plugin's
//! [`IpcController`](tutti_plugin_ipc::IpcController)), the
//! node's controls and meter, the transport it tells the plugin and the
//! parameter changes it delivers, the host policy written once over a handle
//! ([`Liveness`], [`PluginParamValues`], [`needs_notify`]), and the
//! in-process node ([`PluginNode`], [`load_client`]) over any
//! [`InProcess`](tutti_plugin_types::InProcess) format.
//!
//! It names no format host, no server and not `tutti-plugin`. It names the
//! wire's client (`tutti-plugin-ipc`'s `IpcController`) as the out-of-process
//! arm of [`PluginHandle`], and `tutti-plugin` puts an out-of-process plugin
//! behind these types.

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

mod control_handle;
mod controls;
mod facets;
mod fork_state;
mod in_process_erased;
mod listeners;
mod liveness;
mod loader;
mod midi_map;
mod node;
mod node_losses;
mod param_delivery;
mod param_input;
mod param_values;
mod render_mode;
mod segment_points;
#[cfg(test)]
mod test_fake;
mod time_signature;
mod transport_source;
mod transport_walk;
mod wakeups;
#[cfg(test)]
mod walk_tests;

pub use control_handle::{PluginHandle, PluginStatus};
pub(crate) use controls::Figures;
pub use controls::{ForkedSources, NodeControls, PluginControls, PluginReports};
pub use facets::{Ability, ClapTransportControl, Door, Facet};
pub use fork_state::ForkState;
pub use in_process_erased::{
    AnyInProcessClient, Commit, InProcessNode, InProcessRebinder, InProcessRebuilt,
};
pub use listeners::{
    InvalidateSink, Listener, ParameterChangeSink, PluginSignal, RefreshSink, Subscription,
};
pub use liveness::{Liveness, LivenessVerdict};
pub use loader::{
    ClientOverError, LoadClientError, client_over, load_client, load_client_restoring,
};
pub use midi_map::MidiTranslation;
pub use node::{
    InProcessClient, LiveView, ModeAnnouncer, Pending, PluginNode, RebindError, Rebinder,
    Settlement, WidthError, declared_shape,
};
pub use node_losses::BlockLosses;
pub use param_delivery::{DeliveryCounters, ParamDelivery, ParamDeliveryStats};
pub use param_values::{ParamRead, ParamReporter, ParamSnapshot, PluginParamValues, ReadingParams};
pub use render_mode::needs_notify;
pub(crate) use segment_points::SegmentPoints;
pub use time_signature::PluginTimeSignature;
pub(crate) use transport_source::BlockTransport;
pub(crate) use transport_source::TransportSource;
pub(crate) use transport_walk::TransportWalk;
pub use wakeups::service_now;
