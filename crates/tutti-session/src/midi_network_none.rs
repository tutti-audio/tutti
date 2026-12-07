//! The session's networks on a build without them: feature `midi-network` off, or a
//! target with no UDP sockets (the web). None is ever opened, so each step over
//! them does nothing. `midi_network` is this module's twin where they are built.

use crate::SessionEvent;
use tutti_buffers::Float;
use tutti_graph_node::NodeKey;
use tutti_midi_runtime::MidiInputPorts;

use crate::graph::Graph;

/// What a network reports where there is none: nothing, so no value of it exists.
/// [`MidiEvent::Network`](crate::MidiEvent::Network) names it on a web build with
/// the feature on.
#[cfg_attr(
    not(feature = "midi-network"),
    expect(
        dead_code,
        unreachable_pub,
        reason = "named by `MidiEvent::Network`, a feature `midi-network` variant"
    )
)]
#[derive(Debug)]
pub enum NetworkEvent {}

/// The identity of a network's peer, where none opens: no value of it exists.
#[cfg_attr(
    not(feature = "midi-network"),
    expect(
        dead_code,
        unreachable_pub,
        reason = "named by `SessionEnd::Peer`, a feature `midi-network` variant"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EndpointIdentity {}

/// The identity of a network, where none opens: no value of it exists.
#[cfg_attr(
    not(feature = "midi-network"),
    expect(
        unreachable_pub,
        reason = "named by `SessionEnd::Peer`, a feature `midi-network` variant"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, tutti_rt::Id)]
pub struct NetworkId(std::num::NonZeroU64);

/// A peer that joined a network's output: none does.
pub(crate) enum Joined {}

impl Joined {
    /// The output node the peer listens to.
    pub(crate) fn sink(&self) -> NodeKey {
        match *self {}
    }

    /// Sends `packets` to the peer alone.
    pub(crate) fn send(&self, _: &[tutti_ump::Ump]) -> bool {
        match *self {}
    }
}

/// No network is open.
#[derive(Debug, Default)]
pub(crate) struct Networks;

impl Networks {
    /// No network has a peer.
    #[cfg_attr(
        not(feature = "midi-network"),
        expect(
            dead_code,
            reason = "named by `SessionEnd::Peer`, a feature `midi-network` variant"
        )
    )]
    pub(crate) fn peer_node(&self, _: NetworkId, _: &EndpointIdentity) -> Option<NodeKey> {
        None
    }

    /// No network has a peer.
    #[cfg_attr(
        not(feature = "midi-network"),
        expect(
            dead_code,
            reason = "named by `SessionEnd::Peer`, a feature `midi-network` variant"
        )
    )]
    pub(crate) fn held_peer_node(&self, _: NetworkId, _: &EndpointIdentity) -> Option<NodeKey> {
        None
    }

    /// No network has an input node.
    pub(crate) fn input_nodes(&self) -> Vec<NodeKey> {
        Vec::new()
    }

    /// No peer joins.
    pub(crate) fn take_joined(&mut self) -> Vec<Joined> {
        Vec::new()
    }

    /// No reply is refused.
    pub(crate) fn take_refused(&mut self) -> Vec<(NodeKey, u64)> {
        Vec::new()
    }

    /// No network to poll: the graph is not edited.
    pub(crate) fn poll<F: Float>(
        &mut self,
        _: &mut Graph<F>,
        _: &tutti_graph_node::HostValues,
        _: MidiInputPorts,
        _: Option<tutti_ump::DeviceIdentity>,
        _: &mut Vec<SessionEvent<NodeKey>>,
    ) -> bool {
        false
    }
}
