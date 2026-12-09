//! The published kinds the session addresses: the one table of them, and the
//! slot, the registration and the declared assignment each makes of a node's
//! published value.

use tutti_graph_node::{ErasedPublished, NodeKey, PublishedInitial};
#[cfg(any(feature = "midi", feature = "sampler"))]
use tutti_graph_node::{Published, PublishedKind};

use super::assign::AnyAssign;
use super::slot::{Erased, SlotId};
#[cfg(any(feature = "midi", feature = "sampler"))]
use super::slot::{Held, PublishedSlot, erase_staged};
#[cfg(any(feature = "midi", feature = "sampler"))]
use super::slot_target::SlotTarget;
#[cfg(any(feature = "midi", feature = "sampler"))]
use super::slot_target::{SlotKind, kind};
#[cfg(any(feature = "midi", feature = "sampler"))]
use super::target::Target;
#[cfg(any(feature = "midi", feature = "sampler"))]
use std::sync::Arc;

/// A node's published cell as a slot's control side: what the node handed its
/// [`NodeParts`](tutti_graph_node::NodeParts) as a [`Published`].
#[cfg(any(feature = "midi", feature = "sampler"))]
pub(super) struct NodeCell<V>(pub(super) Arc<dyn Published<Value = V>>);

#[cfg(any(feature = "midi", feature = "sampler"))]
impl<V: Clone + PartialEq + Send + Sync + 'static> Held for NodeCell<V> {
    type Value = V;

    fn current(&self) -> V {
        self.0.current()
    }

    fn replace(&self, value: &V) -> bool {
        self.0.replace(value);
        true
    }
}

/// A published kind with a slot of the node it is of, holding the kind's own
/// value type.
#[cfg(any(feature = "midi", feature = "sampler"))]
trait Addressed:
    PublishedKind + SlotKind<Key = NodeKey, Value = <Self as PublishedKind>::Value>
{
}

#[cfg(any(feature = "midi", feature = "sampler"))]
impl<K> Addressed for K where
    K: PublishedKind + SlotKind<Key = NodeKey, Value = <K as PublishedKind>::Value>
{
}

/// What the session does with a node's published value of one kind, each
/// answering `None` for a node that publishes another kind.
struct Kind {
    /// The slot the node's published cell is registered as.
    registered: fn(NodeKey, &ErasedPublished) -> Option<(SlotId, Erased)>,
    /// The slot the declared value is of.
    declared_slot: fn(NodeKey, &PublishedInitial) -> Option<SlotId>,
    /// The assignment of the declared value.
    declared: fn(NodeKey, &PublishedInitial) -> Option<AnyAssign>,
}

#[cfg(any(feature = "midi", feature = "sampler"))]
impl Kind {
    const fn of<K: Addressed>() -> Self {
        Self {
            registered: |node, entry| {
                let cell = entry.cell::<K>()?;
                Some((
                    K::id(node),
                    erase_staged::<<K as PublishedKind>::Value, _>(PublishedSlot::new(NodeCell(
                        cell,
                    ))),
                ))
            },
            declared_slot: |node, initial| {
                initial.value::<K>()?;
                Some(K::id(node))
            },
            declared: |node, initial| {
                let value = initial.value::<K>()?;
                Some(SlotTarget::<K>::new(node).to(value).erase())
            },
        }
    }
}

/// Every published kind the session addresses: the one list of them. A node
/// that publishes another kind has nothing that can address its value, and the
/// session leaves it out. A new kind is a row here, a [`SlotKind`] impl and
/// its [`SlotId`].
#[cfg(any(feature = "midi", feature = "sampler"))]
const KINDS: &[Kind] = &[
    #[cfg(feature = "midi")]
    Kind::of::<tutti_midi_runtime::ClipEventsKind>(),
    #[cfg(feature = "midi")]
    Kind::of::<tutti_midi_runtime::HarmonyChangesKind>(),
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::WindowKind>(),
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::LoopingKind>(),
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::DirectionKind>(),
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::SpeedKind>(),
    // A pool's voices, at each float a session runs in: one slot, the value
    // type of the kind the node published.
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::VoiceTableKind<f32>>(),
    #[cfg(feature = "sampler")]
    Kind::of::<tutti_sampler::VoiceTableKind<f64>>(),
];

#[cfg(not(any(feature = "midi", feature = "sampler")))]
const KINDS: &[Kind] = &[];

/// The slot a node's published cell is registered as under `node`, when its
/// kind is one the session knows: a node that publishes another kind is left
/// out.
pub(crate) fn slot_of(node: NodeKey, entry: &ErasedPublished) -> Option<(SlotId, Erased)> {
    KINDS.iter().find_map(|kind| (kind.registered)(node, entry))
}

/// The slot of the published value of `node` of `initial`'s kind: `None` when
/// the session addresses no such kind.
pub(crate) fn published_slot(node: NodeKey, initial: &PublishedInitial) -> Option<SlotId> {
    KINDS
        .iter()
        .find_map(|kind| (kind.declared_slot)(node, initial))
}

/// The assignment of `initial` to the published value of `node` of its kind:
/// `None` when the session addresses no such kind.
pub(crate) fn declared_published(node: NodeKey, initial: &PublishedInitial) -> Option<AnyAssign> {
    KINDS.iter().find_map(|kind| (kind.declared)(node, initial))
}

/// A key's target for each published kind, from the node's
/// [`HasPublished`](tutti_graph_node::HasPublished): only a node that
/// publishes the kind has the method.
impl<N: ?Sized> crate::Key<N> {
    /// The events a MIDI clip node plays: a
    /// [`ClipEvents`](tutti_midi_runtime::ClipEvents), built by collecting
    /// [`TimedMidiEvent`](tutti_midi_runtime::TimedMidiEvent)s, which sorts
    /// them, pairs each note-off with its note-on and builds the chase table
    /// where the clip is built. Only a node that publishes them has this method.
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update); the clip is the node's
    /// from its next block after that, which ends the notes the last one left
    /// sounding. A value equal to the clip in force (the same events and note
    /// pairing) changes nothing, so rebuilding the same clip cuts no note. A
    /// read answers the staged clip, else the one in force. A write to a node
    /// removed before the update is dropped.
    #[cfg(feature = "midi")]
    #[must_use]
    pub const fn events(self) -> SlotTarget<tutti_midi_runtime::ClipEventsKind>
    where
        N: tutti_graph_node::HasPublished<tutti_midi_runtime::ClipEventsKind>,
    {
        SlotTarget::new(self.erase())
    }

    /// The chord and scale changes a harmony node sends:
    /// [`HarmonyChanges`](tutti_midi_runtime::HarmonyChanges), built by
    /// collecting [`TimedHarmony`](tutti_midi_runtime::TimedHarmony)s in any
    /// order. Only a node that publishes them has this method.
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update); the changes are the node's
    /// from its next block after that, which re-states the context in force
    /// on that block's first frame. A value equal to the changes in force
    /// changes nothing. A read answers the staged changes, else the ones in
    /// force.
    #[cfg(feature = "midi")]
    #[must_use]
    pub const fn changes(self) -> SlotTarget<tutti_midi_runtime::HarmonyChangesKind>
    where
        N: tutti_graph_node::HasPublished<tutti_midi_runtime::HarmonyChangesKind>,
    {
        SlotTarget::new(self.erase())
    }

    /// Where a placed sampler voice sits on the transport: a
    /// [`VoiceWindow`](tutti_sampler::VoiceWindow) moves it. A voice is placed
    /// or free-running for its node's life, which its drive says, so only a
    /// placed or streamed voice has a window: the key of a free-running voice
    /// has no such method. Stretch applies only to a placed voice. Only a node
    /// that publishes it has this method.
    ///
    /// ```
    /// # use tutti_sampler::{Placed, VoiceNode};
    /// # use tutti_session::Key;
    /// fn place(clip: Key<VoiceNode<f32, Placed>>) {
    ///     let _ = clip.window();
    /// }
    /// ```
    ///
    /// ```compile_fail,E0599
    /// # use tutti_sampler::{Free, VoiceNode};
    /// # use tutti_session::Key;
    /// fn place(clip: Key<VoiceNode<f32, Free>>) {
    ///     let _ = clip.window();
    /// }
    /// ```
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update); the voice reads the window
    /// from its next block after that. A read answers the staged window, else
    /// the one in force. A write to a node removed before the update is
    /// dropped.
    #[cfg(feature = "sampler")]
    #[must_use]
    pub const fn window(self) -> SlotTarget<tutti_sampler::WindowKind>
    where
        N: tutti_graph_node::HasPublished<tutti_sampler::WindowKind>,
    {
        SlotTarget::new(self.erase())
    }

    /// A sampler voice's loop: `Some` plays the [`Loop`](tutti_sampler::Loop),
    /// `None` plays once. Only a node that publishes it has this method.
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update). The voice's node applies
    /// it to a resident source at its next block after that. For a streamed
    /// voice the streamer reads the same cell on its next cycle and applies
    /// the loop to the ring's layout, which the node reads: the session
    /// forwards nothing. A read answers the staged loop, else the one in
    /// force. A write to a node removed before the update is dropped.
    #[cfg(feature = "sampler")]
    #[must_use]
    pub const fn looping(self) -> SlotTarget<tutti_sampler::LoopingKind>
    where
        N: tutti_graph_node::HasPublished<tutti_sampler::LoopingKind>,
    {
        SlotTarget::new(self.erase())
    }

    /// Which way a sampler voice plays:
    /// [`Direction::Reverse`](tutti_sampler::PlayDirection) reads the source from
    /// its end and ignores the loop. Only a node that publishes it has this
    /// method.
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update), and lands as the loop's
    /// does: a resident voice at its next block, a streamed one through the
    /// streamer's next cycle. A free-running voice (no window) turned mid-play
    /// jumps rather than continuing: its cursor `p` then reads the file
    /// mirrored, frame `len - 1 - p`, and goes on backwards from there. A read
    /// answers the staged direction, else the one in force. A write to a node
    /// removed before the update is dropped.
    #[cfg(feature = "sampler")]
    #[must_use]
    pub const fn direction(self) -> SlotTarget<tutti_sampler::DirectionKind>
    where
        N: tutti_graph_node::HasPublished<tutti_sampler::DirectionKind>,
    {
        SlotTarget::new(self.erase())
    }

    /// A sampler voice's varispeed: the rate the voice reads its source at,
    /// pitch following it ([`PlaybackRate::UNITY`](tutti_units::PlaybackRate)
    /// is normal speed). A rate that is not finite is refused with
    /// [`SetRefusal::NotFinite`](crate::SetRefusal::NotFinite), and one outside
    /// [`MIN`](tutti_units::PlaybackRate::MIN)..=
    /// [`MAX`](tutti_units::PlaybackRate::MAX) with [`SetRefusal::OutOfRange`](crate::SetRefusal::OutOfRange).
    /// Only a node that publishes it has this method.
    ///
    /// A write is staged and published by the next
    /// [`Session::update`](crate::Session::update); the voice's node reads it
    /// at its next block after that, on either tier (a streamed voice's node
    /// hands it on to the stream's playback cells). A read answers the staged
    /// rate, else the one in force. A write to a node removed before the
    /// update is dropped.
    #[cfg(feature = "sampler")]
    #[must_use]
    pub const fn speed(self) -> SlotTarget<tutti_sampler::SpeedKind>
    where
        N: tutti_graph_node::HasPublished<tutti_sampler::SpeedKind>,
    {
        SlotTarget::new(self.erase())
    }
}

#[cfg(feature = "midi")]
impl kind::Sealed for tutti_midi_runtime::ClipEventsKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::ClipEvents(node)
    }
}

#[cfg(feature = "midi")]
impl kind::Sealed for tutti_midi_runtime::HarmonyChangesKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::Harmony(node)
    }
}

#[cfg(feature = "sampler")]
impl kind::Sealed for tutti_sampler::WindowKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::Window(node)
    }
}

#[cfg(feature = "sampler")]
impl kind::Sealed for tutti_sampler::LoopingKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::Looping(node)
    }
}

#[cfg(feature = "sampler")]
impl kind::Sealed for tutti_sampler::DirectionKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::Direction(node)
    }
}

#[cfg(feature = "sampler")]
impl kind::Sealed for tutti_sampler::SpeedKind {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::Speed(node)
    }
}

#[cfg(feature = "sampler")]
impl<F: tutti_sampler::SamplerFloat> kind::Sealed for tutti_sampler::VoiceTableKind<F> {
    type Value = <Self as PublishedKind>::Value;
    type Key = NodeKey;

    fn id(node: NodeKey) -> SlotId {
        SlotId::VoiceTable(node)
    }
}
