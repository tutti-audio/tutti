//! A host's own MIDI sink (feature `midi`): [`Session::open_midi_sink`] opens
//! a [`MidiOut`] the app implements and returns a [`MidiSink`].
//!
//! A sink is an output as a `MidiOutput` port is: a
//! [`MidiOutNode`](tutti_midi_runtime::MidiOutNode) of its own, fed by the
//! session's clock, whose events the session sends to the sink each update at
//! the time its frame has on the OS clock (the same drain, the same timing, as a
//! device's). A sink needs no device, so it is always there while a clone of its
//! handle lives. The last clone's drop retires it: what was queued to its node
//! before the drop is sent, and the sink ends and its node leaves the graph at
//! the first [`update`](Session::update) after the graph has rendered past the
//! drop. As for an output ([`MidiOutput`](crate::MidiOutput)), the window is two
//! rendered blocks: an event that does not reach the node within them is not
//! sent, and a session that renders no block keeps the sink and its `MidiOut`
//! until it drops; a sink has no release at an open.

use std::sync::Arc;

use tutti_graph::{EventTapReader, NodeKey};
use tutti_midi_runtime::{DeviceGeneration, MidiOut};
use tutti_units::Losses;

use crate::Session;
use crate::midi::{
    Claim, Departure, Held, HostSink, LossReaders, LossWriters, OutputTiming, Retiring, Stamping,
    Sweepable, UmpOut, drain_events, loss_cells, settle, sweep_dropped,
};
use crate::midi_network::Joined;
use crate::midi_record::Record;

tutti_rt::id! {
    /// A sink's identity in one session: unique among the sinks the session has
    /// opened, and never reused. A [`SessionEnd::MidiSink`](crate::SessionEnd::MidiSink)
    /// names the sink by it.
    pub struct SinkId;
}

// --- The shared record ---

/// What the session writes and the handle reads of one sink.
#[derive(Debug)]
pub(crate) struct SinkShared {
    id: SinkId,
    /// What its node's tap had no room for, and what the sink refused or was
    /// scheduled too far ahead to send.
    losses: LossReaders,
}

// --- The handle ---

/// A host's sink: [`Session::open_midi_sink`].
///
/// `Clone` and `Send`. Clones share the sink, and it closes when the last clone
/// is dropped.
#[derive(Clone, Debug)]
pub struct MidiSink {
    claim: Arc<Claim<SinkShared>>,
}

impl MidiSink {
    /// What this sink did not get, cumulative: [`lost`](Losses::lost) are events
    /// its node's tap had no room for (1 024 between two updates), and
    /// [`refused`](Losses::refused) those the sink refused or that were
    /// scheduled more than [`MAX_OUTPUT_AHEAD`](tutti_midi_runtime::MAX_OUTPUT_AHEAD)
    /// ahead. A JR Timestamp the sink refuses is not counted: the event it
    /// stamps is.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.claim.shared.losses.get()
    }

    /// The sink's identity.
    pub(crate) fn id(&self) -> SinkId {
        self.claim.shared.id
    }
}

impl<K: crate::AppKey, C: crate::Clock> Session<K, C> {
    /// A request to open `sink` as an output: wire what it should receive to
    /// the sink (`&sink` ends a wire). Nothing opens until
    /// [`open`](OpenMidiSink::open) is called, and the sink
    /// ends when every clone of the handle is dropped, once the graph has
    /// rendered past the drop ([`update`](Self::update) ends it).
    pub fn open_midi_sink(&mut self, sink: Arc<dyn MidiOut>) -> OpenMidiSink<'_, K, C> {
        OpenMidiSink {
            session: self,
            sink,
            stamping: Stamping::Off,
        }
    }
}

/// A sink to open, built by [`Session::open_midi_sink`]: it borrows the session
/// until [`open`](Self::open) opens the sink.
#[must_use = "the sink opens when `open` is called"]
pub struct OpenMidiSink<'s, K: crate::AppKey, C: crate::Clock> {
    session: &'s mut Session<K, C>,
    sink: Arc<dyn MidiOut>,
    stamping: Stamping,
}

impl<K: crate::AppKey, C: crate::Clock> std::fmt::Debug for OpenMidiSink<'_, K, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenMidiSink")
            .field("stamping", &self.stamping)
            .finish_non_exhaustive()
    }
}

impl<K: crate::AppKey, C: crate::Clock> OpenMidiSink<'_, K, C> {
    /// Whether the sink is sent JR Timestamps. It gates timestamps, not
    /// delivery: with it off (the default) the events still go out, unstamped.
    pub const fn stamping(mut self, stamping: Stamping) -> Self {
        self.stamping = stamping;
        self
    }

    /// Opens the sink: its output node joins the graph (the next
    /// [`update`](Session::update) commits it).
    pub fn open(self) -> MidiSink {
        self.session.midi().open_sink(self.sink, self.stamping).0
    }
}

// --- The session's table of sinks ---

/// One sink as the session keeps it.
struct SinkPort {
    id: SinkId,
    claim: Held<SinkShared>,
    node: NodeKey,
    tap: EventTapReader,
    departure: Departure,
    out: UmpOut<HostSink>,
    /// What the sink has been sent, which a network peer that joins is caught up
    /// from.
    record: Record,
    losses: LossWriters,
}

/// The sinks of the session, and those going.
#[derive(Default)]
pub(crate) struct Sinks {
    ports: Vec<SinkPort>,
    retiring: Vec<Retiring<SinkPort>>,
}

impl<K: crate::AppKey, F: crate::patch::PatchFloat> crate::Midi<'_, K, F> {
    /// Opens the sink `sink`: its output node joins the graph, fed by the
    /// session's clock. The handle and the node.
    pub(crate) fn open_sink(
        &mut self,
        sink: Arc<dyn MidiOut>,
        stamping: Stamping,
    ) -> (MidiSink, NodeKey) {
        self.close_dropped();
        let rate = self.graph.prepared().sample_rate();
        let (node, tap, departure) = self.add_output_node();
        let out = UmpOut::new(HostSink::new(sink, stamping), rate);
        let (losses, readers) = loss_cells();
        let id = SinkId::mint(&self.state.minted);
        let shared = Arc::new(SinkShared {
            id,
            losses: readers,
        });
        let (claim, held) = Held::new(Arc::clone(&shared), node);
        self.state.sinks.ports.push(SinkPort {
            id,
            claim: held,
            node,
            tap,
            departure,
            out,
            record: Record::default(),
            losses,
        });
        (MidiSink { claim }, node)
    }
}

impl Sinks {
    /// The output node of the open sink `id`: `None` once its handles were all
    /// dropped.
    pub(crate) fn node_of(&self, id: SinkId) -> Option<NodeKey> {
        self.ports
            .iter()
            .find(|port| port.id == id && port.claim.is_held())
            .map(|port| port.node)
    }

    /// Sends the peer that `joined` what the sink it listens to has been sent
    /// ([`Record::catch_up`]), and counts in the sink's `refused` the events the
    /// link did not take.
    pub(crate) fn catch_up(&mut self, joined: &Joined) {
        let Some(port) = self.port_mut(joined.sink()) else {
            return;
        };
        let setup = port.record.catch_up();
        if !joined.send(&setup) {
            port.losses.refused(setup.len() as u64);
        }
    }

    /// Counts in the sink at `node` `n` events a network sent for it that the
    /// link did not take.
    pub(crate) fn refuse(&mut self, node: NodeKey, n: u64) {
        if let Some(port) = self.port_mut(node) {
            port.losses.refused(n);
        }
    }

    /// The port of the sink at `node`, retiring or not.
    fn port_mut(&mut self, node: NodeKey) -> Option<&mut SinkPort> {
        let retiring = self.retiring.iter_mut().map(|going| &mut going.going);
        self.ports
            .iter_mut()
            .chain(retiring)
            .find(|port| port.node == node)
    }

    /// Each sink's tap on one scale of frames, the rate it was opened at: where
    /// the graph has been re-prepared at another, drains the old reader and
    /// reopens that one tap. Whether any reopened; the graph is then edited and
    /// the next commit compiles the new tap.
    pub(crate) fn reopen<F: tutti_buffers::Float>(
        &mut self,
        graph: &mut crate::graph::Graph<F>,
        timing: Option<&OutputTiming>,
    ) -> bool {
        let mut edited = false;
        let going = self.retiring.iter_mut().map(|going| &mut going.going);
        for port in self.ports.iter_mut().chain(going) {
            if port.tap.rate() != graph.prepared().sample_rate() {
                port.drain(timing);
                if let Some(tap) = graph.taps().reopen_event(port.tap.id()) {
                    port.tap = tap;
                    port.out.set_rate(graph.prepared().sample_rate());
                    edited = true;
                }
            }
        }
        edited
    }

    /// Each held sink's tap, read dry and sent to its sink, and the sinks
    /// whose handles were all dropped closed. Whether the graph was edited.
    pub(crate) fn drain<F: tutti_buffers::Float>(
        &mut self,
        graph: &mut crate::graph::Graph<F>,
        timing: Option<&OutputTiming>,
    ) -> bool {
        for port in self.ports.iter_mut().filter(|port| port.claim.is_held()) {
            port.drain(timing);
        }
        self.close_dropped(graph, timing)
    }

    /// The sinks whose handles were all dropped, retired: each is sent what its
    /// node rendered, and ends once the graph has rendered past the drop and its
    /// tap was drained, with its node taken out. Whether the graph was edited.
    pub(crate) fn close_dropped<F: tutti_buffers::Float>(
        &mut self,
        graph: &mut crate::graph::Graph<F>,
        timing: Option<&OutputTiming>,
    ) -> bool {
        sweep_dropped(&mut self.ports, &mut self.retiring, |_| {});
        settle(
            &mut self.retiring,
            graph,
            |port| port.drain(timing),
            |_| false,
        )
    }
}

impl Sweepable for SinkPort {
    fn is_held(&self) -> bool {
        self.claim.is_held()
    }

    fn node(&self) -> NodeKey {
        self.node
    }

    fn depart(&mut self) -> DeviceGeneration {
        self.departure.depart()
    }
}

impl SinkPort {
    /// Reads the tap dry to the sink, and counts what did not go.
    fn drain(&mut self, timing: Option<&OutputTiming>) {
        drain_events(
            &mut self.tap,
            Some(&mut self.out),
            &mut self.record,
            &mut self.losses,
            timing,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tutti_graph::{EventCapacity, EventTapOptions};
    use tutti_midi_runtime::{MidiOut, Outgoing, Taken};

    use crate::wire_ends::sealed;
    use crate::{EventWire, InputEnd, Session, SessionEnd, TapEndError};

    struct Nowhere;

    impl MidiOut for Nowhere {
        fn queue_timed(&self, events: &[Outgoing]) -> Taken {
            Taken::within(events, events.len())
        }
    }

    /// **A tap on a sink's end names the sink while it is open, and fails with the end
    /// once it has closed.**
    #[test]
    fn a_tap_on_a_closed_sink_fails_with_its_end() {
        let mut s = Session::builder().build().expect("builds");
        let sink = s.open_midi_sink(Arc::new(Nowhere)).open();
        let _ = s.update();
        let end = |sink: &super::MidiSink| -> InputEnd<&'static str, EventWire> {
            sealed::end::Sealed::end(sink)
        };
        let options = || EventTapOptions::new(EventCapacity::of(8));
        assert!(s.open_event_tap(end(&sink), options()).is_ok());

        let closed = end(&sink);
        drop(sink);
        let _ = s.update();
        let mut block = vec![0.0f32; 1024];
        for _ in 0..3 {
            s.render(
                &mut tutti_buffers::InterleavedMut::new(
                    &mut block,
                    tutti_buffers::ChannelLayout::STEREO,
                )
                .unwrap(),
            );
        }
        let _ = s.update();
        assert!(matches!(
            s.open_event_tap(closed, options()),
            Err(TapEndError::NoSuchEnd(SessionEnd::MidiSink(_)))
        ));
    }
}
