#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod answer;
mod applied;
mod builder;
mod controls;
#[cfg(feature = "cpal")]
mod driver;
#[cfg(feature = "cpal")]
mod events;
mod key;
mod nodes;
mod offline;
#[cfg(feature = "cpal")]
mod output;
mod patch;
mod session;
mod speakers;
mod transport;
mod values;

pub use applied::{Applied, ApplyError, ChangeResult, Patched};
pub use builder::SessionBuilder;
#[cfg(feature = "cpal")]
pub use builder::StartError;
pub use controls::{CurrentControls, NodeControls};
#[cfg(feature = "cpal")]
pub use driver::Driver;
#[cfg(feature = "cpal")]
pub use events::{Events, NextEvent};
pub use key::{Key, NodeId};
pub use nodes::PatchError;
pub use offline::Offline;
#[cfg(feature = "cpal")]
pub use output::{Event, OutputConfig, OutputError, OutputState};
pub use patch::{IntoPatch, NoControls, Patch, Source, Speakers, Target, Uncompared, node, wire};
pub use session::{Session, UnknownNode};
pub use transport::TransportControls;
pub use tutti_buffers;
#[cfg(feature = "cpal")]
pub use tutti_cpal::{cpal, web_time};
pub use tutti_graph;
pub use tutti_nodes_control::TransportSource;
pub use tutti_param;
pub use tutti_timeline;
pub use values::{NodeValues, SavedValue, SetValueError, Values};
