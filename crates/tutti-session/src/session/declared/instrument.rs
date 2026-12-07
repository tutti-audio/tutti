//! The parts a played key owns beside its node, which have no app key: the
//! event queue its keys fill, wired to the node's event input, and the strip
//! after its main pair. A key is played when its declaration says so
//! ([`InstrumentDecl`](crate::InstrumentDecl), or
//! [`PluginDecl::instrument`](crate::PluginDecl::instrument)). The session keeps
//! the parts by the key and lends the keys once ([`Session::take_keys`]).

use crate::Target;
use thiserror::Error;
use tutti_buffers::ChannelTopology;
use tutti_graph::InletCounts;
use tutti_graph_node::{HostValues, NodeKey, Shape};
use tutti_midi_runtime::{LIVE_INLET_CAPACITY, MidiKeys};
use tutti_nodes::{BusStripConfig, BusStripNode};
use tutti_ump::MidiGroup;
use tutti_units::{Amplitude, SampleRate};

use super::Kept;
use super::wire::Resolved;
use crate::Graph;
use crate::graph::Feeder;
use crate::patch::PatchFloat;
use crate::patch::{Built, Declaration, Fading, Place};
use crate::{AnyAssign, AppKey, Clock, Key, OutputPort, ReplaceRefused, Session};

/// Who plays an instrument: its keys wait in the session until taken, and a
/// writer that was dropped is replaced by a new queue on the next take.
enum Lease {
    Held(MidiKeys),
    Taken,
}

/// What the last patch made beside the node of an instrument key.
pub(super) struct Parts {
    queue: NodeKey,
    strip: NodeKey,
    /// The pair of the node's outputs the strip reads.
    main: [u16; 2],
    keys: Lease,
    /// The queue's writer, as the session watches it from here.
    writer: InletCounts,
}

impl Parts {
    pub(super) fn strip(&self) -> NodeKey {
        self.strip
    }

    /// The queue and the strip, the nodes a removal takes out.
    pub(super) fn nodes(&self) -> [NodeKey; 2] {
        [self.queue, self.strip]
    }

    /// The write that sets the strip's volume to `gain`.
    pub(super) fn set_gain(&self, gain: Amplitude) -> AnyAssign {
        Key::<BusStripNode>::new(self.strip)
            .volume()
            .to(gain)
            .erase()
    }
}

/// The parts a declaration makes new: the strip, built once in the plan. The
/// queue is opened where the node is placed.
pub(super) struct NewParts {
    strip: NodeKey,
    built: Built,
}

impl NewParts {
    /// A stereo strip at `gain`, under a key no node holds.
    pub(super) fn new<F: PatchFloat>(gain: Amplitude, rate: SampleRate) -> Self {
        let config = BusStripConfig::new(ChannelTopology::STEREO).volume(gain);
        Self {
            strip: NodeKey::fresh(),
            built: <Graph<F> as Place<BusStripConfig>>::build(&config, &HostValues::new(), rate),
        }
    }

    pub(super) fn strip(&self) -> NodeKey {
        self.strip
    }

    /// The strip's shape, which the wires named after the instrument are
    /// checked against.
    pub(super) fn shape(&self) -> Shape {
        self.built.shape
    }

    /// The wires from `node`'s main pair into the strip.
    pub(super) fn audio(&self, node: NodeKey, main: [u16; 2]) -> [Resolved; 2] {
        audio(node, self.strip, main)
    }
}

/// The wires from `node`'s main pair into `strip`, left and right.
fn audio(node: NodeKey, strip: NodeKey, main: [u16; 2]) -> [Resolved; 2] {
    let strip = Key::<BusStripNode>::new(strip);
    [0, 1].map(|side| {
        Resolved::Channel(
            OutputPort::new(node, usize::from(main[side])),
            strip.input(side),
            None,
        )
    })
}

/// Why [`Session::take_keys`] lent no keys.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum LeaseError<K> {
    /// No patch declared the key.
    #[error("{0:?} is not declared")]
    Undeclared(K),
    /// The key is declared as a node, not as an instrument.
    #[error("{0:?} is declared as a node, not an instrument")]
    NotInstrument(K),
    /// The keys were taken and the app still holds them.
    #[error("the keys of {0:?} are taken and not dropped")]
    Taken(K),
    /// The queue of dropped keys could not be replaced.
    #[error("the queue of {0:?} could not be replaced: {1}")]
    Replace(K, ReplaceRefused),
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// Lends the keys of the instrument declared under `key`: the producer of
    /// its event queue, which plays it on Group 1 ([`MidiGroup::FIRST`]).
    /// The session holds them from the patch that declares the instrument
    /// until this call, and the app holds them until it drops them; then a
    /// call lends a new pair.
    ///
    /// The keys' life is the instrument's: once a patch no longer declares the
    /// key, declares it as another kind of node or no longer plays it, a push
    /// through them reports
    /// [`PushError::Disconnected`](tutti_rt::PushError::Disconnected). A swap of the instrument's own node (another structure) keeps
    /// them, and they play the new node.
    ///
    /// Live keys are a performance: a note sent through them plays in the live
    /// graph and reaches the device output, and **it is not in a bounce**. The
    /// keys are an event inlet's producer, and an inlet's fork is silent, so a
    /// bounce of the project renders the instrument with nothing played. Notes
    /// that belong in an export go through
    /// [`Midi::play_clip`](crate::Midi::play_clip), a clip on the timeline, which
    /// a fork plays with its target.
    ///
    /// A stamp is a position on the engine's frame clock, which a rate change
    /// moves to the same wall-clock time: read it with
    /// [`EventInletWriter::clock`](tutti_graph::EventInletWriter::clock) and send
    /// for the [`Moment`](tutti_units::Moment) it returns.
    ///
    /// # Errors
    ///
    /// [`LeaseError::Undeclared`] and [`LeaseError::NotInstrument`] for a key
    /// that no patch declares as an instrument, [`LeaseError::Taken`] while the
    /// app holds the keys it was lent, and [`LeaseError::Replace`] when the
    /// graph would not take the new queue (it is poisoned).
    pub fn take_keys(&mut self, key: &K) -> Result<MidiKeys, LeaseError<K>> {
        let Some(parts) = self.declared.instruments.get_mut(key) else {
            return Err(if self.declared.nodes.contains_key(key) {
                LeaseError::NotInstrument(key.clone())
            } else {
                LeaseError::Undeclared(key.clone())
            });
        };
        if let Lease::Held(keys) = std::mem::replace(&mut parts.keys, Lease::Taken) {
            return Ok(keys);
        }
        if !parts.writer.writer_gone() {
            return Err(LeaseError::Taken(key.clone()));
        }
        // The keys were dropped: a new queue takes the old one's place, wired
        // as it was.
        let writer = self
            .graph
            .reopen_event_inlet(Key::new(parts.queue), LIVE_INLET_CAPACITY)
            .map_err(|refused| LeaseError::Replace(key.clone(), refused))?;
        parts.writer = writer.counts();
        Ok(MidiKeys::new(writer, MidiGroup::FIRST))
    }

    /// Places `new` beside `node`, the instrument declared under `key`, and
    /// wires the queue into its event input and its main pair into the strip.
    /// The wires were checked against the node's shape.
    pub(super) fn add_parts(
        &mut self,
        kept: &mut Kept<K, C::Float>,
        key: K,
        node: NodeKey,
        main: [u16; 2],
        new: NewParts,
    ) {
        let NewParts { strip, built } = new;
        let (queue, writer) = self.graph.open_event_inlet(LIVE_INLET_CAPACITY);
        let writer_view = writer.counts();
        <Graph<C::Float> as Place<BusStripConfig>>::add(&mut self.graph, strip, built);
        // The queue is the node's instrument feed: a live input is refused for
        // the node, and a tap reads the queue.
        self.graph
            .set_feed(node, Feeder::Instrument, vec![queue.event_output(0)])
            .expect("an instrument's event input was checked in the plan");
        let parts = Parts {
            queue: queue.erase(),
            strip,
            main,
            keys: Lease::Held(MidiKeys::new(writer, MidiGroup::FIRST)),
            writer: writer_view,
        };
        self.join_audio(&parts, node);
        kept.instruments.insert(key, parts);
    }

    /// Connects the strip to the node's main pair, with no fade: the strip
    /// is not heard before it is.
    fn join_audio(&mut self, parts: &Parts, node: NodeKey) {
        for wire in audio(node, parts.strip, parts.main) {
            wire.connect(&mut self.graph, true, None)
                .expect("an instrument's main pair was checked in the plan");
        }
    }

    /// Wires the strip to the main pair of `node`, now another structure, when
    /// the pair changed.
    pub(super) fn rejoin(&mut self, parts: &mut Parts, node: NodeKey, main: [u16; 2]) {
        if parts.main == main {
            return;
        }
        for wire in audio(node, parts.strip, parts.main) {
            let _ = wire.disconnect(&mut self.graph, true);
        }
        parts.main = main;
        self.join_audio(parts, node);
    }

    /// Makes the queue and strip of `key`, whose node `node` stays, match
    /// `declaration`: added when it is played now and was not (`new` is what the
    /// plan made, `main` the pair the strip reads), taken out when it is not, and
    /// otherwise joined to `main` when that changed and written the strip's gain
    /// when it differs from `was`, the played value of the declaration it
    /// replaces. One entry for a node and a plugin alike.
    pub(super) fn keep_parts(
        &mut self,
        kept: &mut Kept<K, C::Float>,
        key: &K,
        node: NodeKey,
        main: Option<[u16; 2]>,
        new: Option<NewParts>,
        was: Option<Amplitude>,
        declaration: &Declaration<Graph<C::Float>>,
        writes: &mut Vec<AnyAssign>,
    ) {
        match (kept.instruments.remove(key), declaration.played) {
            (Some(mut parts), Some(gain)) => {
                if let Some(main) = main {
                    self.rejoin(&mut parts, node, main);
                }
                if was != Some(gain) {
                    writes.push(parts.set_gain(gain));
                }
                kept.instruments.insert(key.clone(), parts);
            }
            (Some(parts), None) => self.take_out_parts(&parts, declaration.fading),
            (None, Some(_)) => {
                let main = main.expect("a key played now has the main pair its check read");
                let new = new.expect("a key played now with no parts has the parts its plan made");
                self.add_parts(kept, key.clone(), node, main, new);
            }
            (None, None) => {}
        }
    }

    /// Takes the queue and the strip out of the session over the fade the
    /// instrument's declaration chose; the lease drops with them.
    pub(super) fn take_out_parts(&mut self, parts: &Parts, fading: Fading) {
        for node in parts.nodes() {
            if let Ok(removal) = self.remove(node)
                && fading == Fading::Cut
            {
                let _ = removal.unfaded();
            }
        }
    }
}
