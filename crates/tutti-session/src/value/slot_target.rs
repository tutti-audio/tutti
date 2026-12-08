//! [`SlotTarget`]: the one target of a session value or of a node's value that
//! is not a param, and the [`SlotKind`]s of the session's own values (its
//! tempo, meter, loop, click, policies and MPE).

use std::marker::PhantomData;
use std::sync::Arc;

use tutti_buffers::ChannelIndex;
use tutti_graph_node::NodeKey;
use tutti_music::{MeterMap, SmpteTimecode};
use tutti_tempo::TempoMap;
use tutti_timeline::LoopRegion;
use tutti_units::Amplitude;

use super::error::SetRefusal;
use super::slot::{SlotCell, SlotId};
use super::state::Params;
use super::target::{Modulatable, Target, TargetId, sealed};

/// The crate-private half of [`SlotKind`]: what a kind says of its value.
/// Nothing outside the crate can name it, so nothing outside the crate makes a
/// kind.
pub(crate) mod kind {
    use super::{Params, SetRefusal, SlotId};

    /// The type of a kind's value, the key it is at (`()` for a value of the
    /// session) and the slot that names it.
    pub trait Sealed: 'static {
        /// What the target holds.
        type Value: Clone + PartialEq + Send + Sync + 'static;

        /// What names the value among those of its kind: a node, an edge, a
        /// route.
        type Key: Copy + std::fmt::Debug + Eq + std::hash::Hash + Send + Sync + 'static;

        /// The slot the value at `key` is registered under.
        fn id(key: Self::Key) -> SlotId;

        /// Why the value at `key` is no slot, when the key is there but the
        /// session has no cell for it (an output past what the engine can
        /// render); `None` is a value that is gone.
        fn unresolved(_: Self::Key, _: &Params) -> Option<SetRefusal> {
            None
        }
    }
}

/// What a [`SlotTarget`] is of: the value of the session or of a node, which
/// a target at a key names. Sealed: only tutti-session makes a kind.
pub trait SlotKind: kind::Sealed {}

impl<K: kind::Sealed> SlotKind for K {}

/// A target on one of the session's own values or on a value of a node that is
/// not a param: what the [`SlotKind`] `K` names, at the key it is of (a node, an
/// edge, a route; `()` for a value of the session). Reads, checks and stores
/// through the value's slot, so one impl serves every kind.
///
/// An app names a kind's target by the method that returns it
/// (`session.transport_handle().tempo()`, [`Key::mode`](crate::Key::mode)); the
/// kinds are the public names of what the target holds.
pub struct SlotTarget<K: SlotKind> {
    key: K::Key,
    kind: PhantomData<fn() -> K>,
}

impl<K: SlotKind> SlotTarget<K> {
    pub(crate) const fn new(key: K::Key) -> Self {
        Self {
            key,
            kind: PhantomData,
        }
    }

    /// What names the value among those of its kind.
    pub(crate) const fn key(self) -> K::Key {
        self.key
    }
}

impl<K: SlotKind<Key = NodeKey>> SlotTarget<K> {
    /// The target of `node`, whose key a plugin or an erased handle holds. The
    /// target is `NoSuchTarget` once the node is not in the graph or is not a
    /// node that has the kind.
    #[must_use]
    pub fn of(node: impl Into<NodeKey>) -> Self {
        Self::new(node.into())
    }

    /// The node the target is on.
    #[must_use]
    pub const fn node(self) -> NodeKey {
        self.key
    }
}

impl<K: SlotKind> Clone for SlotTarget<K> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K: SlotKind> Copy for SlotTarget<K> {}
impl<K: SlotKind> PartialEq for SlotTarget<K> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl<K: SlotKind> Eq for SlotTarget<K> {}
impl<K: SlotKind> std::hash::Hash for SlotTarget<K> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}
impl<K: SlotKind> std::fmt::Debug for SlotTarget<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SlotTarget<{}>({:?})",
            std::any::type_name::<K>(),
            self.key
        )
    }
}

impl<K: SlotKind> sealed::Sealed for SlotTarget<K> {
    fn id(self) -> TargetId {
        TargetId::Slot(K::id(self.key))
    }
}
impl<K: SlotKind> Target for SlotTarget<K> {
    type Value = K::Value;
}
impl<K: SlotKind> crate::Watchable for SlotTarget<K> {}
impl<K: SlotKind> sealed::Store for SlotTarget<K> {
    type Cell = SlotCell<K::Value>;

    fn resolve(self, params: &Params) -> Option<(Self::Cell, K::Value)> {
        let cell = params.slot::<K::Value>(K::id(self.key))?;
        let base = cell.load();
        Some((cell, base))
    }

    fn unresolved(self, params: &Params) -> Option<SetRefusal> {
        K::unresolved(self.key, params)
    }

    fn check(cell: &Self::Cell, value: &K::Value) -> Result<(), SetRefusal> {
        cell.check(value)
    }

    fn store(cell: &Self::Cell, value: &K::Value) {
        cell.store(value);
    }
}

/// The project's tempo: the map the engine takes at the first block after
/// the next [`Session::update`](crate::Session::update), as
/// `session.transport_handle().tempo()` names it.
///
/// A constant tempo is a one-step map, `tempo.to(TempoMap::constant(bpm)?)`;
/// a map by value works as it stands. The value is the **base**, the map
/// the app writes: a write is read back at once, and the update publishes
/// it with the meter and the other staged values. A live tempo the session
/// follows ([`Midi::follow_tempo`](crate::Midi::follow_tempo)) lies over
/// the base: [`effective`](Modulatable::effective) reads the map the engine uses,
/// the base up to the first live step and the live steps after it, and the
/// base while nothing is followed.
#[derive(Clone, Copy, Debug)]
pub enum TempoKind {}

impl kind::Sealed for TempoKind {
    type Value = Arc<TempoMap>;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::Tempo
    }
}

/// The project's meter, which the metronome and every hosted plugin read
/// once per block, as `session.transport_handle().meter()` names it. The
/// value is the **base**, as the tempo's is: a write is read back at once
/// and published by the next [`Session::update`](crate::Session::update),
/// and [`effective`](Modulatable::effective) reads the meter in force, with the
/// time signatures a followed source set.
#[derive(Clone, Copy, Debug)]
pub enum MeterKind {}

impl kind::Sealed for MeterKind {
    type Value = Arc<MeterMap>;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::Meter
    }
}

impl Modulatable for SlotTarget<TempoKind> {}
impl Modulatable for SlotTarget<MeterKind> {}

impl sealed::Lane for SlotTarget<TempoKind> {
    fn delivered(self, params: &Params) -> Option<Arc<TempoMap>> {
        params
            .slot::<Arc<TempoMap>>(SlotId::Tempo)
            .map(|cell| cell.effective())
    }
}

impl sealed::Lane for SlotTarget<MeterKind> {
    fn delivered(self, params: &Params) -> Option<Arc<MeterMap>> {
        params
            .slot::<Arc<MeterMap>>(SlotId::Meter)
            .map(|cell| cell.effective())
    }
}

/// The loop region: its bounds, kept while looping is disarmed, and
/// whether looping is armed ([`LoopRegion`]), as
/// `session.transport_handle().looping()` names it.
///
/// A write is staged and published by the next
/// [`Session::update`](crate::Session::update) as one edit for the next
/// block, so the engine takes the bounds and the arming together; a
/// read answers the pending region, else the one sent and not yet
/// applied, else the one the engine last published. Disarm
/// with `looping.modify(|r| LoopRegion::new(r.bounds(), false))`. A
/// change at a frame or beat is a [`LoopEdit`](tutti_timeline::LoopEdit) scheduled on the
/// transport.
#[derive(Clone, Copy, Debug)]
pub enum LoopKind {}

impl kind::Sealed for LoopKind {
    type Value = LoopRegion;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::Loop
    }
}

/// The project's timecode, `None` until the app sets one, as
/// `session.transport_handle().timecode()` names it: the SMPTE position of
/// transport position zero and the frame rate time code is counted at. A write
/// is staged and published by the next
/// [`Session::update`](crate::Session::update), and the engine lends it each
/// block; a `SyncOut` states MTC and MMC Locate from it, so it
/// sends none while this is `None` or at a rate MTC has no code for. A read
/// answers the pending value, else the one in force. The value is saved with
/// the project, as the meter is.
#[derive(Clone, Copy, Debug)]
pub enum TimecodeKind {}

impl kind::Sealed for TimecodeKind {
    type Value = Option<SmpteTimecode>;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::Timecode
    }
}

/// The click's level, `0.0..=1.0` in linear [`Amplitude`], as
/// `session.click().volume()` names it. NaN and infinity are refused with
/// [`SetRefusal::NotFinite`], a finite level outside the range with
/// [`SetRefusal::OutOfRange`].
#[derive(Clone, Copy, Debug)]
pub enum ClickVolumeKind {}

impl kind::Sealed for ClickVolumeKind {
    type Value = Amplitude;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::ClickVolume
    }
}

/// Where the mix lands ([`OutputPolicy`](crate::OutputPolicy)), as
/// `session.policy::<OutputPolicy>()` names it. A write is checked
/// against the device and the main output now, staged, and applied by the next
/// [`Session::update`](crate::Session::update), live. It is refused with
/// [`SetRefusal::OutputPolicy`] when it has no place.
#[derive(Clone, Copy, Debug)]
pub enum OutputPolicyKind {}

impl kind::Sealed for OutputPolicyKind {
    type Value = crate::OutputPolicy;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::OutputPolicy
    }
}

/// The gain of one device output's strip, in linear [`Amplitude`], as
/// `session.output(channel).gain()` names it. A write lands at the call and
/// the callback ramps the output to it over the declick length, whole or a
/// block later. NaN and infinity are refused with [`SetRefusal::NotFinite`], a
/// negative gain with [`SetRefusal::OutOfRange`], and an output past the
/// device's width with [`SetRefusal::OutputPast`].
#[derive(Clone, Copy, Debug)]
pub enum OutputGainKind {}

impl kind::Sealed for OutputGainKind {
    type Value = Amplitude;
    type Key = ChannelIndex;

    fn id(output: ChannelIndex) -> SlotId {
        SlotId::OutputGain(output)
    }

    fn unresolved(output: ChannelIndex, params: &Params) -> Option<SetRefusal> {
        params.output_past(output)
    }
}

/// Whether one device output is muted, as `session.output(channel).mute()`
/// names it: a muted output is silent, whatever else is set. Landing and the
/// refusal of an output past the device as for [`OutputGainKind`].
#[derive(Clone, Copy, Debug)]
pub enum OutputMuteKind {}

impl kind::Sealed for OutputMuteKind {
    type Value = bool;
    type Key = ChannelIndex;

    fn id(output: ChannelIndex) -> SlotId {
        SlotId::OutputMute(output)
    }

    fn unresolved(output: ChannelIndex, params: &Params) -> Option<SetRefusal> {
        params.output_past(output)
    }
}

/// Whether one device output is soloed, as `session.output(channel).solo()`
/// names it: while any output of the device is soloed, only the soloed ones
/// are heard, and a mute still silences a soloed one. Landing and the
/// refusal of an output past the device as for [`OutputGainKind`].
#[derive(Clone, Copy, Debug)]
pub enum OutputSoloKind {}

impl kind::Sealed for OutputSoloKind {
    type Value = bool;
    type Key = ChannelIndex;

    fn id(output: ChannelIndex) -> SlotId {
        SlotId::OutputSolo(output)
    }

    fn unresolved(output: ChannelIndex, params: &Params) -> Option<SetRefusal> {
        params.output_past(output)
    }
}

/// The gain the dim scales every heard output by while it is engaged, as
/// `session.dim().gain()` names it. Refusals as for [`OutputGainKind`], except
/// that no output is named.
#[derive(Clone, Copy, Debug)]
pub enum DimGainKind {}

impl kind::Sealed for DimGainKind {
    type Value = Amplitude;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::DimGain
    }
}

/// Whether the dim is engaged, as `session.dim().engaged()` names it.
#[derive(Clone, Copy, Debug)]
pub enum DimEngagedKind {}

impl kind::Sealed for DimEngagedKind {
    type Value = bool;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::DimEngaged
    }
}

/// The MIDI outputs' own latency and offset: what a MIDI device takes to
/// sound an event, and a trim on top, as `session.midi().output_latency()`
/// names it. It applies from the next drain, to every output: it is one
/// setting of the session, not an output's.
#[cfg(feature = "midi")]
#[derive(Clone, Copy, Debug)]
pub enum OutputLatencyKind {}

#[cfg(feature = "midi")]
impl kind::Sealed for OutputLatencyKind {
    type Value = tutti_midi_runtime::OutputLatency;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::OutputLatency
    }
}

/// The session's MPE mode ([`MpeMode`](tutti_midi_protocol::MpeMode)), as
/// `session.mpe()` names it: how the hardware inputs are read and how
/// every clip's MIDI is transformed. It begins as the builder's
/// ([`SessionBuilder::mpe_mode`](crate::SessionBuilder::mpe_mode)),
/// `Disabled` by default.
///
/// It is one value for everything that follows it: each input's input node
/// and each clip's MPE transform (the node [`Midi::play_clip`](crate::Midi::play_clip)
/// wires between a clip and its target) adopts it at its next block, and
/// a clip played later starts in it. A new mode stops and resets the
/// channels that enter or leave MPE control, and the others keep their
/// notes; the mode in force changes nothing. The transforms are the one
/// holder of the zones: an instrument, whenever it was added, reads
/// per-note and per-channel messages and no zone. A MIDI source played
/// into an instrument by hand is not classic MPE and is not transformed.
///
/// A device that enables the MIDI-CI MPE Profile (M2-120) is not under this
/// mode: its input follows the Profile's zones and rules, in the Groups it
/// enabled them on, until it disables the Profile or goes. The session
/// does that from the peer's Profile reports (`MidiEvent::CiProfiles`).
#[cfg(feature = "midi")]
#[derive(Clone, Copy, Debug)]
pub enum MpeModeKind {}

#[cfg(feature = "midi")]
impl kind::Sealed for MpeModeKind {
    type Value = tutti_midi_protocol::MpeMode;
    type Key = ();

    fn id((): ()) -> SlotId {
        SlotId::MpeMode
    }
}

/// The MPE 1.1 (M1-100) zones an app chooses for one Group of a MIDI output
/// port's device, as `SlotTarget::<Mpe11Kind>::of(&output, group)` names them:
/// `Some` sends the Configuration Message of each zone and then MPE to it,
/// `None` ends the zones (a Configuration Message with no Member Channels).
/// It is the alternate translation M2-104 D.4.2 allows for a device that
/// has no MPE Profile: an MPE Profile the device enables takes precedence
/// while it is enabled, and the zones here are used again after it ends.
///
/// A write lands in the next [`Session::update`](crate::Session::update).
/// The value is kept across an unplug and a replug of the port: the device
/// that returns is sent the zones in force. A read answers the value last
/// written, `None` before any. The target exists while the node is a MIDI
/// output port of the session ([`MidiOutput`](crate::MidiOutput));
/// a call that names any other node, or a port that has left, fails with
/// `NoSuchTarget`.
#[cfg(feature = "midi-hardware")]
#[derive(Clone, Copy, Debug)]
pub enum Mpe11Kind {}

#[cfg(feature = "midi-hardware")]
impl kind::Sealed for Mpe11Kind {
    type Value = Option<tutti_midi_protocol::Mpe11Zones>;
    type Key = (NodeKey, tutti_ump::MidiGroup);

    fn id(key: Self::Key) -> SlotId {
        SlotId::Mpe11(key)
    }
}

#[cfg(feature = "midi-hardware")]
impl SlotTarget<Mpe11Kind> {
    /// The zones of `group` of the device output port `output`.
    #[must_use]
    pub fn of(output: &crate::MidiOutput, group: tutti_ump::MidiGroup) -> Self {
        Self::new((output.node(), group))
    }
}
