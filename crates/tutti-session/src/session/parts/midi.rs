//! [`MidiPart`] with the `midi` feature: the engine's MIDI nodes, the clips, live inputs,
//! routes and outputs the session declares, and the hardware layer under them.

#![cfg_attr(
    not(feature = "device"),
    expect(dead_code, reason = "a device restart (feature `device`) is the user")
)]

use std::sync::Arc;

use crate::SessionEvent;
use tutti_platform::Instant;

use tutti_buffers::Float;
use tutti_graph_node::NodeKey;
use tutti_midi_runtime::MidiClipNode;
use tutti_timeline::MotionCommand;
use tutti_units::{Losses, SampleRate, Samples};

use super::TransportPart;
use crate::AppKey;
use crate::Key;
use crate::builder::{Options, Parts};
use crate::graph::Graph;
use crate::midi::{Feeds, KeyNodes, Midi, MidiState};
use crate::midi_follow::{ClockAction, FollowCx, Placed};
use crate::midi_policy::{MidiPolicy, policy_cell};
use crate::patch::{PatchFloat, RouteDecls};
use crate::value::{Cell, SlotCell, SlotId, ValueTable};
use crate::{Playhead, TransportHandle};

#[cfg(feature = "midi-hardware")]
mod hardware;
#[cfg(not(feature = "midi-hardware"))]
#[path = "midi/hardware_none.rs"]
mod hardware;

use hardware::Hardware;

/// The session's MIDI: what it declared, and the OS layer under it.
#[derive(Debug)]
pub(crate) struct MidiPart<K> {
    /// Clips, live inputs, routes and the outputs.
    pub(crate) state: MidiState,
    /// What the session feeds into the app's nodes, by key.
    pub(crate) feeds: Feeds<K>,
    /// The OS MIDI layer and who the session is on the wire.
    pub(crate) hardware: Hardware,
    /// Who the session is on the wire, as set ([`Session::policy`](crate::Session::policy)):
    /// the one record the OS layer and the networks both read.
    policy: Arc<Cell<MidiPolicy>>,
}

impl<K> MidiPart<K> {
    /// The node `end` names, `None` for one that is closed, retired or not
    /// established, and for an end that is not the MIDI's.
    pub(crate) fn end_node(&self, end: &crate::SessionEnd) -> Option<NodeKey> {
        self.state.end_node(end)
    }

    /// The node `end` names, a peer's also while it is away.
    pub(crate) fn held_end_node(&self, end: &crate::SessionEnd) -> Option<NodeKey> {
        self.state.held_end_node(end)
    }
}

impl<K: Ord + Clone> MidiPart<K> {
    /// The MIDI part, its cells registered in `table`.
    pub(crate) fn new<F: Float>(
        parts: &mut Parts<F>,
        options: &Options,
        table: &ValueTable,
    ) -> Self {
        // The engine's MIDI as graph nodes: the sync node sends nothing until a
        // host sets its messages. An input port's input node and an output's node
        // are made when their ports open, and the sync node feeds each output.
        let sync = parts.graph.add(tutti_midi_runtime::SyncOut::from(
            tutti_midi_runtime::SyncOutConfig::new(tutti_ump::MidiGroup::FIRST),
        ));
        let controls = parts
            .graph
            .controls(&sync)
            .cloned()
            .expect("the sync node was added a moment ago");
        let state =
            MidiState::new(sync.erase(), controls, options.midi_ports).with_mpe(options.mpe_mode);
        let (hardware, state) = Hardware::new(parts, state);
        parts.adopt(state.mpe());
        let part = Self {
            state,
            feeds: Feeds::default(),
            policy: policy_cell(hardware.attached()),
            hardware,
        };
        part.provide_values(table);
        part
    }

    /// Registers the MIDI cells in `table`.
    fn provide_values(&self, table: &ValueTable) {
        table.provide(
            SlotId::MidiPolicy,
            Arc::clone(&self.policy) as SlotCell<MidiPolicy>,
        );
        table.provide(
            SlotId::OutputLatency,
            self.state.output_latency_cell() as SlotCell<tutti_midi_runtime::OutputLatency>,
        );
        table.provide_staged(
            SlotId::MpeMode,
            crate::value::PublishedSlot::new(self.state.mpe().clone()),
        );
    }

    /// Each of `gained` that is a clip player node sends its new receiver the
    /// clip's setup.
    pub(crate) fn receivers_gained<F: Float>(&self, graph: &Graph<F>, gained: &[NodeKey]) {
        for &node in gained {
            if let Some(controls) = graph.controls(&Key::<MidiClipNode>::new(node)) {
                controls.receiver_changed();
            }
        }
    }

    /// `Phase::MidiOut`: drains every output's tap. Whether the graph was edited.
    pub(crate) fn out_phase<F: Float>(&mut self, graph: &mut Graph<F>, now: Instant) -> bool {
        self.state.midi_out_phase(graph, now)
    }

    /// The first of `Phase::Poll`'s MIDI: who the session is on the wire is in
    /// force, then the devices are stepped. Whether the graph was edited.
    pub(crate) fn poll_devices<F: Float>(
        &mut self,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        graph: &mut Graph<F>,
        now: Instant,
        out: &mut Vec<SessionEvent<NodeKey>>,
    ) -> bool {
        let policy = self.policy.current();
        let networks = self.state.midi_network_phase(
            graph,
            policy.identity.as_ref().map(|identity| identity.device),
            out,
        );
        let devices = self
            .hardware
            .poll(&policy, &mut self.state, graph, now, out);
        // The input nodes may have changed in either: the routes are compiled once.
        if networks || devices {
            self.state.compile_feeds_for(&self.feeds, node_of, graph);
        }
        networks || devices
    }

    /// A patch was applied: `routes` are the session's route sets, and every
    /// clip and live input follows the node its key names now, the routes
    /// compiling onto them with a session end read through `end_of`.
    pub(crate) fn follow_declared<F: Float>(
        &mut self,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        end_of: impl Fn(&crate::SessionEnd) -> Option<NodeKey>,
        routes: RouteDecls<K>,
        graph: &mut Graph<F>,
    ) {
        self.feeds.declare_routes(routes.into_sets());
        self.state
            .follow_declared(&mut self.feeds, node_of, end_of, graph);
    }

    /// `node` left the graph: the clip or live input of the session's own it
    /// was a node of is forgotten, and the clip's other node is returned for the
    /// caller to take out of the graph.
    #[must_use = "the clip's other node is still in the graph"]
    pub(crate) fn forget_node(&mut self, node: NodeKey) -> Option<NodeKey> {
        self.feeds.forget_node(node)
    }

    /// The session's MIDI calls over `graph` and the nodes `kept` declared.
    pub(crate) fn open<'a, F: PatchFloat>(
        &'a mut self,
        graph: &'a mut Graph<F>,
        kept: &'a dyn KeyNodes<K>,
        transport: &'a TransportPart,
        executor: tutti_platform::WeakExecutor,
    ) -> Midi<'a, K, F>
    where
        K: AppKey,
    {
        Midi {
            graph,
            state: &mut self.state,
            feeds: &mut self.feeds,
            kept,
            settings: transport.settings(),
            meter: transport.settings().project_meter().clone(),
            bases: transport.bases.clone(),
            executor,
            #[cfg(feature = "midi-hardware")]
            io: self.hardware.locked(),
            #[cfg(feature = "midi-hardware")]
            link: self.hardware.link(),
        }
    }

    /// The tempo, the MIDI clock and Machine Control the session follows, read
    /// after the devices: what a device sent in the block before is in its tap.
    ///
    /// Sends what a followed MIDI clock and Machine Control asked of the
    /// transport, each command at the frame it was placed on (`At::NextBlock`
    /// for Machine Control). A command the transport's list has no room for is
    /// dropped and logged, and counted
    /// ([`MidiEvent::ClockCommandsRefused`](crate::MidiEvent::ClockCommandsRefused)):
    /// the source says its position again with the next message.
    pub(crate) fn poll_follow(
        &mut self,
        transport: &TransportPart,
        playhead: Playhead,
        out: &mut Vec<SessionEvent<NodeKey>>,
    ) {
        let follow = FollowCx {
            settings: transport.settings(),
            meter: transport.settings().project_meter().clone(),
            bases: &transport.bases,
            playhead,
            output_delay: self.state.output_delay(),
        };
        self.state.follow_phase(&follow, out);
        let clock_actions = self.state.clock_phase(&follow, out);
        let machine_actions = self.state.machine_phase(&follow, out);
        let refused: Losses = clock_actions
            .into_iter()
            .chain(machine_actions)
            .map(|placed| Losses::refused(u64::from(!Self::send_action(placed, &transport.handle))))
            .sum();
        if refused != Losses::NONE {
            out.push(crate::MidiEvent::ClockCommandsRefused(refused).into());
        }
    }

    fn send_action(placed: Placed, handle: &TransportHandle) -> bool {
        let event = match placed.action {
            ClockAction::Play => MotionCommand::Play,
            ClockAction::Stop => MotionCommand::stop(),
            ClockAction::Locate(beat) => MotionCommand::locate(beat),
            ClockAction::PlayFrom(beat) => MotionCommand::play_from(beat),
        };
        match handle.schedule(placed.at, event) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("midi: a followed clock's {event:?} was not sent: {error}");
                false
            }
        }
    }

    /// The hardware inlets place an arrival a block after it came, a block of
    /// the device's callback.
    pub(crate) fn set_block(&self, block: Samples, rate: SampleRate) {
        self.hardware.set_block(block, rate);
    }

    /// The outputs' JR Timestamp streams carry on at `rate`, the graph's after
    /// a re-prepare.
    pub(crate) fn follow_rate(&mut self, rate: SampleRate) {
        self.state.follow_rate(rate);
    }
}
