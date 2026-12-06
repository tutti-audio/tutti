//! The MPE transform as a graph node.
//!
//! [`MpeTransformNode`] runs one [`MpeTranslator`] over one event stream: MIDI 1.0
//! in is translated by a [`Midi2Translator`], classic-MPE channel-spread comes out as
//! native per-note messages, and a Manager Channel's zone-wide messages and bend
//! come out on each member channel of its zone, as the MPE translator's docs say. It is
//! the input edge's transform for a stream that does not come off a wire (a
//! clip's), so a graph holds the MPE zones in two kinds of place alone, this
//! node and [`MidiInputNode`](crate::MidiInputNode), and no instrument holds
//! any.
//!
//! One event input and one event output, every Group. Events that are not MIDI
//! are not forwarded. The zones are the [`MpeMode`] of the cell the node is
//! built over ([`MpeTransformConfig`]'s `build`: the host's [`HostValues`] cell,
//! which the session owns and every reader of it shares); the node adopts a new
//! one at the next block. A host that provides none leaves the node in
//! [`MpeMode::default`] (translation off). A mode
//! starts each Group at its zones' default bend ranges and a change of it stops
//! and resets the channels that enter or leave MPE control, which is what a
//! receiver's zone change sends ([`MpeTranslator::zone_defaults`]); the transform
//! sends it for a Group the moment the mode changes when the Group has carried
//! events, and ahead of the Group's first event when it has not, so a stream
//! uses one Group and the other fifteen cost nothing. The output can hold more events than the input
//! (a zone-wide message is one per channel of the zone): a block's translation
//! goes in whole or is dropped whole, and the drops are counted
//! ([`MpeTransformControls::losses`]).
//!
//! Its fork is a transform built over a host of its own, whose cell holds the
//! mode the host's cell holds when the fork is made and which it keeps: a later
//! write to the host's cell does not reach it, as an export renders the session
//! as it stood at the fork. It has no state of the notes: an
//! offline render starts its clip from the top.

use std::num::NonZeroU32;
use tutti_buffers::Float;
use tutti_graph_node::{
    Cost, Cx, Event, EventKind, ForkCause, ForkSource, Forked, HostValues, InEvents, Initials,
    IntoNode, Io, Node, NodeConfig, NodeParts, Offset, OutEvents, Prepare, RenderMode, Shape,
    Status, UmpAt, note_off_room,
};
use tutti_midi_protocol::{Midi2Translator, MpeMode};
use tutti_rt::{Counter, CounterWriter, Publisher, Reader, counter};
use tutti_ump::{MidiGroup, MidiGroupSet};
use tutti_units::Losses;

use super::input_node::{MIDI_INPUT_EVENT_CAPACITY, MIDI_INPUT_PORT_CAPACITY, Staging};
use super::mpe_translator::MpeTranslator;
use super::order::BLANK;
use crate::schedule::CLIP_EVENT_DENSITY;

/// The MPE transform of one event stream as a graph node. See the module docs.
///
/// ```
/// use tutti_buffers::MaxBlock;
/// use tutti_units::{SampleRate, Samples};
/// use tutti_graph_node::{HostValues, NodeConfig, NodeKey, Prepare};
/// use tutti_graph::Editor;
/// use tutti_midi_protocol::MpeMode;
/// use tutti_midi_runtime::MpeTransformConfig;
/// use tutti_rt::Publisher;
///
/// let (mut editor, _exec) = Editor::new(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(512))));
/// let mode = Publisher::new(MpeMode::Disabled);
/// let host = HostValues::new().provide(&mode);
/// let node = NodeConfig::<f32>::build(&MpeTransformConfig::new(), &host);
/// let controls = editor.insert(NodeKey(1), "mpe", node).controls;
/// assert_eq!(controls.losses().refused, 0);
/// ```
pub struct MpeTransformNode {
    translator: Midi2Translator,
    mpe: MpeTranslator,
    /// The mode in force.
    mode: MpeMode,
    /// The host's mode, read once per block; `None` over a host that
    /// provides none, whose mode stays [`MpeMode::default`].
    request: Option<Reader<MpeMode>>,
    /// What the block sends, which may outnumber what it read.
    out: Box<[UmpAt]>,
    /// The events a block translates and the port holds.
    capacity: NonZeroU32,
    /// The Groups that have carried an event.
    active: MidiGroupSet,
    /// The Groups that were sent the mode in force.
    told: MidiGroupSet,
    /// Translated events a block had no room for.
    dropped: CounterWriter<Losses>,
    /// The reading end of `dropped`, given to the controls.
    dropped_reader: Counter<Losses>,
}

impl std::fmt::Debug for MpeTransformNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpeTransformNode")
            .field("mode", &self.mode)
            .field("dropped", &self.dropped_reader)
            .finish_non_exhaustive()
    }
}

/// Sends `group` the mode's stops and default ranges at `at`; the Group is
/// `told` if they all fit, and is otherwise sent them again ahead of its next
/// event.
fn tell(
    mpe: &MpeTranslator,
    told: &mut MidiGroupSet,
    group: MidiGroup,
    at: Offset,
    staging: &mut Staging<'_>,
) {
    if staging.whole(false, |send| mpe.zone_defaults(group, at, send)) {
        told.insert(group);
    }
}

impl MpeTransformNode {
    const fn declared(capacity: NonZeroU32) -> Shape {
        Shape::EMPTY
            .events(1, 1)
            .event_capacity(capacity)
            // Event-only: a translation per event, nothing per frame.
            .cost(Cost::Light)
    }
    const IN: InEvents = Self::declared(MIDI_INPUT_PORT_CAPACITY)
        .event_input(0)
        .expect("declared");
    const OUT: OutEvents = Self::declared(MIDI_INPUT_PORT_CAPACITY)
        .event_output(0)
        .expect("declared");
}

/// What a [`MpeTransformNode`] is made from: nothing but the host. The zones are
/// the host's [`MpeMode`] ([`HostValues`]): [`NodeConfig::build`] registers a
/// reader of it, so build the node on the control side. The node starts in the
/// mode the host's cell holds and follows it: a publish is adopted at the next
/// block.
///
/// A new mode stops and resets the channels that enter or leave MPE control
/// (M1-100 section 2.2.3: All Sound Off and Reset All Controllers, sent ahead
/// of the new zones' default bend ranges); the others keep their notes.
/// Publishing the mode in force changes nothing. A host that provides no mode
/// leaves the node in [`MpeMode::default`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MpeTransformConfig;

impl MpeTransformConfig {
    /// The one transform config.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl<F: Float> NodeConfig<F> for MpeTransformConfig {
    type Node = HostedMpeTransform;

    fn build(&self, host: &HostValues) -> HostedMpeTransform {
        let mut request = host.reader::<MpeMode>();
        let initial = request
            .as_mut()
            .map_or_else(MpeMode::default, |reader| *reader.lend());
        let (dropped, dropped_reader) = counter();
        let node = MpeTransformNode {
            translator: Midi2Translator::default(),
            mpe: MpeTranslator::new(initial),
            mode: initial,
            request,
            out: vec![BLANK; note_off_room(MIDI_INPUT_EVENT_CAPACITY)].into_boxed_slice(),
            capacity: MIDI_INPUT_PORT_CAPACITY,
            active: MidiGroupSet::EMPTY,
            told: MidiGroupSet::EMPTY,
            dropped,
            dropped_reader,
        };
        HostedMpeTransform {
            node,
            host: host.clone(),
        }
    }

    /// Always: the config holds nothing, and the mode is the host's.
    fn same_structure(&self, _other: &Self) -> bool {
        true
    }

    /// None: the config has no param, setting or published value.
    fn initials(&self) -> Initials {
        Initials::new()
    }
}

/// What [`MpeTransformConfig`] builds: the node and the host it was built over,
/// which stays on the control side. [`IntoNode::into_parts`] boxes the node
/// alone for the audio thread and gives the fork source the host, so the audio
/// thread holds no handle on the host's cells.
pub struct HostedMpeTransform {
    node: MpeTransformNode,
    host: HostValues,
}

impl std::fmt::Debug for HostedMpeTransform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostedMpeTransform")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

/// The host's handle on a [`MpeTransformNode`]: what it lost. Cheap to clone.
#[derive(Clone, Debug)]
pub struct MpeTransformControls {
    dropped: Counter<Losses>,
}

impl MpeTransformControls {
    /// The translated events a block had no room for, which a translation
    /// drops whole rather than cut partway.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.dropped.get()
    }
}

impl<F: Float> Node<F> for MpeTransformNode {
    /// No audio; one event input and one event output of the prepared capacity:
    /// [`CLIP_EVENT_DENSITY`] per frame, which is what a clip's port holds, so
    /// a clip's events pass whole (a fan-out may reach past it, and is counted).
    fn shape(&self) -> Shape {
        Self::declared(self.capacity)
    }

    fn prepare(&mut self, p: &Prepare) {
        let capacity = CLIP_EVENT_DENSITY.capacity(p);
        if capacity != self.capacity {
            self.capacity = capacity;
            self.out = vec![BLANK; note_off_room(capacity.get() as usize)].into_boxed_slice();
        }
    }

    fn process(&mut self, _cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let requested = self.request.as_mut().map_or(self.mode, |r| *r.lend());
        let mut staging = Staging::new(&mut self.out, self.capacity.get() as usize);
        // A new mode's stops and ranges, at frame 0, ahead of the block's
        // events, for the Groups that have carried some.
        if requested != self.mode {
            self.mode = requested;
            self.mpe.set_mode(requested);
            self.told = MidiGroupSet::EMPTY;
            for group in self.active.iter() {
                tell(&self.mpe, &mut self.told, group, Offset::ZERO, &mut staging);
            }
        }
        for event in io.events(Self::IN) {
            let EventKind::Midi(raw) = event.kind else {
                continue;
            };
            // A Group's first event since the mode was set starts it at the
            // mode's ranges.
            if let Some(group) = raw.group() {
                self.active.insert(group);
                if !self.told.contains(group) {
                    tell(&self.mpe, &mut self.told, group, event.offset, &mut staging);
                }
            }
            // `None` is an absorbed select, or a MIDI 2.0 Control Change of
            // CC 0, 6, 32, 38 or 98 to 101, which a MIDI 2.0 receiver ignores
            // (M2-104 section 7.4.6).
            if let Some(ev) = self.translator.translate(raw) {
                let mpe = &mut self.mpe;
                staging.whole(ev.is_note_off(), |send| {
                    mpe.translate(&(event.offset, ev), send);
                });
            }
        }
        let Staging { kept, dropped, .. } = staging;
        if dropped > 0 {
            self.dropped.add(Losses::refused(dropped));
            // The executor's too, so an export watching its count sees it.
            io.count_lost(dropped);
        }
        for ev in &self.out[..kept] {
            // Refused past the capacity: counted by the executor.
            let _ = io.event_out(Self::OUT).push(Event::midi(ev.0, ev.1));
        }
        Status::Modified
    }

    /// Forgets the notes and what each channel was told, and sends each Group
    /// the mode's ranges again ahead of its next event: a reset receiver is
    /// back at its own defaults.
    fn reset(&mut self) {
        self.translator.reset();
        self.mpe.reset();
        self.told = MidiGroupSet::EMPTY;
    }
}

/// A [`MpeTransformNode`]'s fork: a transform built over a host of its own,
/// whose cell holds the mode the live host's cell holds when the fork is made
/// and that no write reaches.
struct ModeFork {
    host: HostValues,
}

impl<F: Float> ForkSource<F> for ModeFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked<F>, ForkCause> {
        let own = self.host.reader::<MpeMode>().map(|mut reader| {
            let snapshot = Publisher::new(*reader.lend());
            HostValues::new().provide(&snapshot)
        });
        let node = NodeConfig::<F>::build(&MpeTransformConfig::new(), &own.unwrap_or_default());
        Ok(Forked::new(Box::new(node.node)))
    }
}

impl<F: Float> IntoNode<F> for HostedMpeTransform {
    type Controls = MpeTransformControls;

    fn into_parts(self) -> NodeParts<MpeTransformControls, F> {
        let Self { node, host } = self;
        let controls = MpeTransformControls {
            dropped: node.dropped_reader.clone(),
        };
        NodeParts::new(
            Box::new(node),
            controls,
            Some(Box::new(ModeFork { host })),
            None,
        )
    }
}
