//! [`Hardware`] without the `midi-hardware` feature: no OS MIDI layer is open. `hardware` is
//! this module's twin when the layer is built.

#![cfg_attr(
    not(feature = "device"),
    expect(dead_code, reason = "a device restart (feature `device`) is the user")
)]

use tutti_graph_node::NodeKey;
use tutti_platform::Instant;

use tutti_buffers::Float;
use tutti_units::{SampleRate, Samples};

use crate::MidiPolicy;
use crate::SessionEvent;
use crate::builder::Parts;
use crate::graph::Graph;
use crate::midi::MidiState;

/// No OS MIDI layer.
#[derive(Debug)]
pub(crate) struct Hardware;

impl Hardware {
    pub(crate) fn new<F: Float>(_: &mut Parts<F>, state: MidiState) -> (Self, MidiState) {
        (Self, state)
    }

    /// No OS MIDI layer: the policy's store and offer have no device to serve on.
    pub(crate) fn attached(&self) -> bool {
        false
    }

    /// No device to step.
    pub(crate) fn poll<F: Float>(
        &mut self,
        _: &MidiPolicy,
        _: &mut MidiState,
        _: &mut Graph<F>,
        _: Instant,
        _: &mut Vec<SessionEvent<NodeKey>>,
    ) -> bool {
        false
    }

    /// No inlet to place.
    pub(crate) fn set_block(&self, _: Samples, _: SampleRate) {}
}
