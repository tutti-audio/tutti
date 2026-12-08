//! Targets on the session's own values: the project's tempo and meter, the
//! click's level and mode. Each lives in a cell the session owns, registered
//! in the value table when the session is built, and is written and read with
//! the session's verbs like a node's param.

use std::any::{Any, TypeId};
use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_buffers::ChannelIndex;
use tutti_graph_node::{Initials, NodeKey, SettingCell};
use tutti_music::{MeterMap, SmpteTimecode};
use tutti_nodes::{ClickLevel, ClickSettings, MetronomeMode};
use tutti_rt::{AtomicCell, AtomicWord, Mutex};
use tutti_tempo::TempoMap;
use tutti_timeline::{
    LoopEdit, LoopRegion, ProjectMeter, ProjectTimecode, Transport, TransportSettings,
};
use tutti_units::{Amplitude, At};

use super::assign::AnyAssign;
use super::error::SetRefusal;
use super::published::published_slot;
use super::saved::capture;
use super::slot_target::{ClickVolumeKind, SlotTarget};
use super::state::Params;
use super::target::{Target, TargetId, sealed};
use tutti_modulation::{RouteKey, SignalKey, TargetKey, TimeKey};

use crate::ChannelEdge;

/// Which of the session's own values a slot target names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotId {
    /// The project's tempo map.
    Tempo,
    /// The project's meter.
    Meter,
    /// The loop region.
    Loop,
    /// The project's timecode.
    Timecode,
    /// The click's level.
    ClickVolume,
    /// When the click sounds.
    ClickMode,
    /// Where the mix lands.
    OutputPolicy,
    /// The gain of a device output's strip.
    OutputGain(ChannelIndex),
    /// Whether a device output's strip is muted.
    OutputMute(ChannelIndex),
    /// Whether a device output's strip is soloed.
    OutputSolo(ChannelIndex),
    /// The gain the dim scales the heard outputs by.
    DimGain,
    /// Whether the dim is engaged.
    DimEngaged,
    /// Who the session is on the MIDI wire.
    #[cfg(feature = "midi")]
    MidiPolicy,
    /// The MIDI outputs' own latency and offset.
    #[cfg(feature = "midi")]
    OutputLatency,
    /// The session's MPE mode.
    #[cfg(feature = "midi")]
    MpeMode,
    /// The MPE 1.1 zones of one Group of a MIDI output port's device.
    #[cfg(feature = "midi-hardware")]
    Mpe11((NodeKey, tutti_ump::MidiGroup)),
    /// The events a MIDI clip node plays.
    #[cfg(feature = "midi")]
    ClipEvents(NodeKey),
    /// The chord and scale changes a harmony node sends.
    #[cfg(feature = "midi")]
    Harmony(NodeKey),
    /// Where a sampler voice sits on the transport.
    #[cfg(feature = "sampler")]
    Window(NodeKey),
    /// A sampler voice's loop.
    #[cfg(feature = "sampler")]
    Looping(NodeKey),
    /// Which way a sampler voice plays.
    #[cfg(feature = "sampler")]
    Direction(NodeKey),
    /// A sampler voice's varispeed.
    #[cfg(feature = "sampler")]
    Speed(NodeKey),
    /// The voices of a sampler pool.
    #[cfg(feature = "sampler")]
    VoiceTable(NodeKey),
    /// How a modulation route maps its source's value onto its span.
    RoutePolarity(ShapeKey),
    /// The law that shapes a modulation route's value.
    RouteCurve(ShapeKey),
    /// A param's automation curve, by the key the compile holds it under.
    Automation(TargetKey),
    /// A node's mode.
    Mode(NodeKey),
    /// A node's mix.
    Mix(NodeKey),
    /// The gain of an edge.
    Gain(ChannelEdge),
    /// The range declared on a modulation target, by the key the compile holds
    /// it under.
    Range(TargetKey),
    /// The automation mode the host tells a plugin.
    #[cfg(feature = "plugin")]
    PluginAutomationMode(NodeKey),
    /// The track info the host tells a plugin.
    #[cfg(feature = "plugin")]
    PluginTrackInfo(NodeKey),
    /// The app's MIDI map of a plugin.
    #[cfg(feature = "plugin")]
    PluginMidiMap(NodeKey),
    /// The depth of the route from a source into a target.
    RouteDepth(DepthKey),
}

impl SlotId {
    /// Whether a project saves the value: the one answer, which
    /// [`SavedValues`](crate::SavedValues) captures by. A policy, the output
    /// strips and dim, a MIDI device's latency and a plugin's automation mode
    /// and track info are the session's setup of a place, not of the project,
    /// so a project moved to another machine or another plugin does not carry
    /// them.
    pub(crate) const fn saved(self) -> bool {
        match self {
            Self::OutputPolicy
            | Self::OutputGain(_)
            | Self::OutputMute(_)
            | Self::OutputSolo(_)
            | Self::DimGain
            | Self::DimEngaged => false,
            #[cfg(feature = "midi")]
            Self::MidiPolicy => false,
            #[cfg(feature = "midi")]
            Self::OutputLatency => false,
            #[cfg(feature = "midi-hardware")]
            Self::Mpe11(_) => false,
            #[cfg(feature = "plugin")]
            Self::PluginAutomationMode(_) | Self::PluginTrackInfo(_) => false,
            #[cfg(feature = "plugin")]
            Self::PluginMidiMap(_) => true,
            Self::Tempo
            | Self::Meter
            | Self::Loop
            | Self::Timecode
            | Self::ClickVolume
            | Self::ClickMode
            | Self::RoutePolarity(_)
            | Self::RouteCurve(_)
            | Self::Automation(_)
            | Self::Mode(_)
            | Self::Mix(_)
            | Self::Gain(_)
            | Self::Range(_)
            | Self::RouteDepth(_) => true,
            #[cfg(feature = "midi")]
            Self::MpeMode | Self::ClipEvents(_) | Self::Harmony(_) => true,
            #[cfg(feature = "sampler")]
            Self::Window(_)
            | Self::Looping(_)
            | Self::Direction(_)
            | Self::Speed(_)
            | Self::VoiceTable(_) => true,
        }
    }

    /// The node the value is of: its params' automation, its mode and mix, its
    /// settings and what its kind holds. `None` for a value of the session, of an
    /// edge or of a declaration (a source, a route, a range). Every variant is
    /// listed, so a new one chooses.
    pub(crate) const fn node(self) -> Option<NodeKey> {
        match self {
            Self::Mode(node) | Self::Mix(node) => Some(node),
            #[cfg(feature = "midi")]
            Self::ClipEvents(node) | Self::Harmony(node) => Some(node),
            #[cfg(feature = "sampler")]
            Self::Window(node)
            | Self::Looping(node)
            | Self::Direction(node)
            | Self::Speed(node)
            | Self::VoiceTable(node) => Some(node),
            #[cfg(feature = "midi-hardware")]
            Self::Mpe11((node, _)) => Some(node),
            #[cfg(feature = "plugin")]
            Self::PluginAutomationMode(node)
            | Self::PluginTrackInfo(node)
            | Self::PluginMidiMap(node) => Some(node),
            Self::Automation(TargetKey::Param { node, .. } | TargetKey::Mix(node)) => {
                Some(NodeKey(node))
            }
            Self::Automation(TargetKey::Edge(_))
            | Self::Tempo
            | Self::Meter
            | Self::Loop
            | Self::Timecode
            | Self::ClickVolume
            | Self::ClickMode
            | Self::OutputPolicy
            | Self::OutputGain(_)
            | Self::OutputMute(_)
            | Self::OutputSolo(_)
            | Self::DimGain
            | Self::DimEngaged
            | Self::RoutePolarity(_)
            | Self::RouteCurve(_)
            | Self::Gain(_)
            | Self::Range(_)
            | Self::RouteDepth(_) => None,
            #[cfg(feature = "midi")]
            Self::MidiPolicy => None,
            #[cfg(feature = "midi")]
            Self::OutputLatency | Self::MpeMode => None,
        }
    }

    /// The node whose *instance* holds the value, or `None` for a value that
    /// outlives a replace of the node: an automation, a mode and a mix are
    /// declarations on the node's key, so a replacement keeps them.
    pub(crate) const fn instance_node(self) -> Option<NodeKey> {
        match self {
            Self::Automation(_) | Self::Mode(_) | Self::Mix(_) => None,
            _ => self.node(),
        }
    }
}

/// A session value behind a target: how it is read, checked and stored.
/// Control side only: every call runs under the value lock.
pub trait Slot<V>: Send + Sync + 'static {
    /// The value now.
    fn load(&self) -> V;

    /// The value the audio thread uses: the stored one, unless a live source
    /// moves it from the base ([`BaseSlot`](super::base::BaseSlot)).
    fn effective(&self) -> V {
        self.load()
    }

    /// Whether `value` may be stored. A slot whose type admits only valid
    /// values (a range, a mode word) answers `Ok`.
    fn check(&self, value: &V) -> Result<(), SetRefusal>;

    /// Stores `value`. Infallible once `check` passed.
    fn store(&self, value: &V);
}

/// The cell a slot target lands through.
pub(crate) type SlotCell<V> = Arc<dyn Slot<V>>;

/// What a slot is registered as: the type-erased [`SlotCell`] of its value,
/// and, for a staging slot, the handle the update publishes it through.
pub(crate) struct Erased {
    cell: Box<dyn Any + Send + Sync>,
    stage: Option<Arc<dyn Stage>>,
    /// The assignment of the value now, made from the cell's value type.
    capture: fn(SlotId, &(dyn Any + Send + Sync)) -> AnyAssign,
    /// [`Erased::seed_from`], made from the cell's value type.
    carry: fn(&(dyn Any + Send + Sync), &(dyn Any + Send + Sync)),
}

/// The slots of a node whose declaration a replace changed: each takes the
/// incoming node's declared value, where every other slot of the node keeps
/// what the outgoing node was set to ([`Erased::seed_from`]). The default
/// changes none.
#[derive(Debug, Default)]
pub(crate) struct Redeclared(BTreeSet<SlotId>);

impl FromIterator<SlotId> for Redeclared {
    fn from_iter<I: IntoIterator<Item = SlotId>>(ids: I) -> Self {
        Self(ids.into_iter().collect())
    }
}

impl Redeclared {
    /// The slots of the node at `node` whose declaration `new` changes from
    /// `old`'s: a published value that one lists and the other
    /// does not, or lists at another value. A slot neither lists is as the
    /// node made it and is not redeclared.
    pub(crate) fn between(node: NodeKey, old: &Initials, new: &Initials) -> Self {
        let published = old
            .published_values()
            .iter()
            .chain(new.published_values())
            .filter(|given| {
                !old.published_values().contains(given) || !new.published_values().contains(given)
            })
            .filter_map(|initial| published_slot(node, initial));
        published.collect()
    }

    /// Whether the replace changed `id`'s declaration.
    pub(super) fn holds(&self, id: SlotId) -> bool {
        self.0.contains(&id)
    }
}

impl Erased {
    /// Carries `old`'s value into this slot, when both hold the same value
    /// type and this slot accepts it: the node a replace puts in keeps what
    /// the outgoing node was set to. The caller leaves out a slot whose
    /// declaration changed ([`Redeclared`]). Control side, under the value
    /// lock; a published value is staged, as a write is.
    pub(super) fn seed_from(&self, old: &Self) {
        (self.carry)(&*self.cell, &*old.cell);
    }

    /// The assignment of the value `id` holds now.
    pub(super) fn capture(&self, id: SlotId) -> AnyAssign {
        (self.capture)(id, &*self.cell)
    }
}

impl std::fmt::Debug for Erased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Erased")
            .field("staging", &self.stage.is_some())
            .finish_non_exhaustive()
    }
}

/// An atomic slot: its writes land at once.
pub(crate) fn erase<V: Clone + PartialEq + Send + Sync + 'static>(slot: SlotCell<V>) -> Erased {
    Erased {
        cell: Box::new(slot),
        stage: None,
        capture: capture::<V>,
        carry: carry::<V>,
    }
}

/// [`Erased::seed_from`] for the value type `V`.
fn carry<V: Clone + Send + Sync + 'static>(
    new: &(dyn Any + Send + Sync),
    old: &(dyn Any + Send + Sync),
) {
    let (Some(to), Some(from)) = (
        new.downcast_ref::<SlotCell<V>>(),
        old.downcast_ref::<SlotCell<V>>(),
    ) else {
        return;
    };
    let live = from.load();
    if to.check(&live).is_ok() {
        to.store(&live);
    }
}

/// A staging slot, such as a [`PublishedSlot`]: its writes wait for
/// [`Params::publish_pending`].
pub(crate) fn erase_staged<V: Clone + PartialEq + Send + Sync + 'static, S: Slot<V> + Stage>(
    slot: Arc<S>,
) -> Erased {
    Erased {
        cell: Box::new(Arc::clone(&slot) as SlotCell<V>),
        stage: Some(slot),
        capture: capture::<V>,
        carry: carry::<V>,
    }
}

/// A slot whose writes wait in a pending value until the update.
/// Control side only: every call runs under the value lock.
pub(crate) trait Stage: Send + Sync + 'static {
    /// Publishes the pending value, if there is one.
    fn publish_pending(&self);
}

impl Params {
    pub(super) fn slot<V: 'static>(&self, id: SlotId) -> Option<SlotCell<V>> {
        self.slots
            .get(&id)?
            .cell
            .downcast_ref::<SlotCell<V>>()
            .cloned()
    }

    /// Publishes every pending value, in [`SlotId`] order: the tempo before
    /// the meter, the session's own before a node's, a node's by key.
    pub(super) fn publish_pending(&self) {
        for erased in self.slots.values() {
            if let Some(stage) = &erased.stage {
                stage.publish_pending();
            }
        }
    }
}

/// A setting held in one atomic word ([`AtomicWord`]): the click's
/// [`MetronomeMode`], as `session.click().mode()` names it. The audio thread reads it
/// once per block; a write lands at once.
pub struct SettingTarget<T> {
    id: SlotId,
    value: PhantomData<fn() -> T>,
}

impl<T> SettingTarget<T> {
    pub(crate) const fn new(id: SlotId) -> Self {
        Self {
            id,
            value: PhantomData,
        }
    }
}

impl<T> Clone for SettingTarget<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SettingTarget<T> {}
impl<T> PartialEq for SettingTarget<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl<T> Eq for SettingTarget<T> {}
impl<T> std::hash::Hash for SettingTarget<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}
impl<T> std::fmt::Debug for SettingTarget<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SettingTarget<{}>({:?})",
            std::any::type_name::<T>(),
            self.id
        )
    }
}

impl<T: AtomicWord + PartialEq + Send + Sync + 'static> sealed::Sealed for SettingTarget<T> {
    fn id(self) -> TargetId {
        TargetId::Slot(self.id)
    }
}
impl<T: AtomicWord + PartialEq + Send + Sync + 'static> Target for SettingTarget<T> {
    type Value = T;
}
impl<T: AtomicWord + PartialEq + Send + Sync + 'static> sealed::Store for SettingTarget<T> {
    type Cell = SlotCell<SettingWord>;

    /// A slot whose word is another enum's is no target of `T`'s.
    fn resolve(self, params: &Params) -> Option<(Self::Cell, T)> {
        let cell = params.slot::<SettingWord>(self.id)?;
        let word = cell.load();
        if word.of != TypeId::of::<T>() {
            return None;
        }
        Some((cell, T::from_word(word.word)?))
    }

    fn check(cell: &Self::Cell, value: &T) -> Result<(), SetRefusal> {
        cell.check(&SettingWord::of(*value))
    }

    fn store(cell: &Self::Cell, value: &T) {
        cell.store(&SettingWord::of(*value));
    }
}
impl<T: AtomicWord + PartialEq + Send + Sync + 'static> crate::Watchable for SettingTarget<T> {}

// The session's cells.

/// A control side that holds one published value: what a [`PublishedSlot`]
/// reads, checks and replaces it through.
pub(crate) trait Held: Send + Sync + 'static {
    /// The value in force.
    type Value: Clone + PartialEq + Send + Sync + 'static;

    /// The value now.
    fn current(&self) -> Self::Value;

    /// Whether `value` may be published, when it is written and when it is
    /// published.
    fn check(&self, _: &Self::Value) -> Result<(), SetRefusal> {
        Ok(())
    }

    /// Publishes `value`; an equal one may change nothing. Whether it was
    /// taken: a refusal leaves the value pending for the next update.
    fn replace(&self, value: &Self::Value) -> bool;
}

/// A value held through its control side ([`Held`]). A write stages a
/// pending value, a later one replacing it; [`Slot::load`] answers the
/// pending value, else the one in force; the update publishes the pending
/// value ([`Params::publish_pending`]).
pub(crate) struct PublishedSlot<C: Held> {
    cell: C,
    pending: Mutex<Option<C::Value>>,
}

impl<C: Held> PublishedSlot<C> {
    pub(crate) fn new(cell: C) -> Arc<Self> {
        Arc::new(Self {
            cell,
            pending: Mutex::new(None),
        })
    }

    /// Drops the staged value, if there is one: a value written to the cell
    /// directly wins over a write not yet published.
    pub(crate) fn discard_pending(&self) {
        *self.pending.lock() = None;
    }
}

impl<C: Held> Slot<C::Value> for PublishedSlot<C> {
    fn load(&self) -> C::Value {
        let pending = self.pending.lock().clone();
        pending.unwrap_or_else(|| self.cell.current())
    }

    fn check(&self, value: &C::Value) -> Result<(), SetRefusal> {
        self.cell.check(value)
    }

    fn store(&self, value: &C::Value) {
        *self.pending.lock() = Some(value.clone());
    }
}

impl<C: Held> Stage for PublishedSlot<C> {
    fn publish_pending(&self) {
        let mut pending = self.pending.lock();
        let Some(value) = pending.take() else {
            return;
        };
        // A value the check no longer accepts is dropped, as its write would
        // now be refused.
        if self.cell.check(&value).is_ok() && !self.cell.replace(&value) {
            *pending = Some(value);
        }
    }
}

/// The tempo map, in the transport's settings.
pub(crate) struct TempoCell {
    pub settings: TransportSettings,
}

impl Held for TempoCell {
    type Value = Arc<TempoMap>;

    fn current(&self) -> Arc<TempoMap> {
        self.settings.tempo_map()
    }

    fn replace(&self, value: &Arc<TempoMap>) -> bool {
        self.settings.set_tempo_map(Arc::clone(value));
        true
    }
}

/// The meter, published to the metronome and every plugin following it.
impl Held for ProjectMeter {
    type Value = Arc<MeterMap>;

    fn current(&self) -> Arc<MeterMap> {
        Self::current(self)
    }

    fn replace(&self, value: &Arc<MeterMap>) -> bool {
        self.set_meter(Arc::clone(value));
        true
    }
}

/// The project's timecode, in the transport's settings: a write is one store
/// the next block reads.
impl Held for ProjectTimecode {
    type Value = Option<SmpteTimecode>;

    fn current(&self) -> Option<SmpteTimecode> {
        self.load()
    }

    fn replace(&self, value: &Option<SmpteTimecode>) -> bool {
        self.store(*value);
        true
    }
}

/// The loop region, which the engine owns: a write is one edit scheduled for
/// the next block. The value read is the region sent and not yet applied,
/// else the region the engine last published: the sent one is forgotten once
/// the reading equals it or no scheduled command is left in flight, so an
/// edit timed later shows through the reading.
pub(crate) struct LoopCell {
    transport: Transport,
    sent: Mutex<Option<LoopRegion>>,
}

impl LoopCell {
    pub(crate) fn new(transport: Transport) -> Self {
        Self {
            transport,
            sent: Mutex::new(None),
        }
    }
}

impl Held for LoopCell {
    type Value = LoopRegion;

    fn current(&self) -> LoopRegion {
        let motion = self.transport.motion();
        let reading = motion.loop_region();
        let mut sent = self.sent.lock();
        match *sent {
            Some(region) if region != reading && motion.scheduled_outstanding() > 0 => region,
            _ => {
                *sent = None;
                reading
            }
        }
    }

    fn replace(&self, value: &LoopRegion) -> bool {
        let landed = self
            .transport
            .motion()
            .schedule(At::NextBlock, LoopEdit::region(*value))
            .is_ok();
        if landed {
            *self.sent.lock() = Some(*value);
        }
        landed
    }
}

/// A published cell of a `Copy` value: written through the cell itself, which
/// publishes when the value differs.
#[cfg(feature = "midi")]
impl<T: Copy + PartialEq + Send + Sync + 'static> Held for tutti_rt::Publisher<T> {
    type Value = T;

    fn current(&self) -> T {
        *tutti_rt::Publisher::current(self)
    }

    fn replace(&self, value: &T) -> bool {
        if *tutti_rt::Publisher::current(self) != *value {
            self.publish(*value);
        }
        true
    }
}

/// The click's level.
pub(crate) struct ClickVolumeSlot(pub Arc<ClickSettings>);

impl Slot<Amplitude> for ClickVolumeSlot {
    fn load(&self) -> Amplitude {
        self.0.volume().get()
    }

    fn check(&self, value: &Amplitude) -> Result<(), SetRefusal> {
        match ClickLevel::new(*value) {
            Some(_) => Ok(()),
            None if !value.get().is_finite() => Err(SetRefusal::NotFinite),
            None => Err(SetRefusal::OutOfRange),
        }
    }

    fn store(&self, value: &Amplitude) {
        let level = ClickLevel::new(*value).expect("`check` accepted the level");
        self.0.set_volume(level);
    }
}

/// A setting's word as a slot's value: the word and the enum it encodes, which
/// a [`SettingTarget`] of another enum does not address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingWord {
    word: u64,
    of: TypeId,
}

impl SettingWord {
    fn of<T: AtomicWord + 'static>(value: T) -> Self {
        Self {
            word: value.to_word(),
            of: TypeId::of::<T>(),
        }
    }
}

/// A [`SettingCell`] as the slot of its word: the one slot every setting is.
pub(crate) struct WordSlot {
    pub cell: Arc<dyn SettingCell>,
    /// The enum the cell holds.
    pub of: TypeId,
}

impl WordSlot {
    /// The slot of `cell`, a cell of `T`.
    pub(crate) fn new<T: AtomicWord + 'static>(cell: Arc<dyn SettingCell>) -> Arc<Self> {
        Arc::new(Self {
            cell,
            of: TypeId::of::<T>(),
        })
    }
}

impl Slot<SettingWord> for WordSlot {
    fn load(&self) -> SettingWord {
        SettingWord {
            word: self.cell.load_word(),
            of: self.of,
        }
    }

    fn check(&self, _: &SettingWord) -> Result<(), SetRefusal> {
        Ok(())
    }

    fn store(&self, value: &SettingWord) {
        // The word is one `SettingTarget::store` encoded from the cell's enum.
        let _ = self.cell.store_word(value.word);
    }
}

/// An [`AtomicCell`] inside a shared owner, found by `project`.
pub(crate) struct SettingSlot<O, T> {
    pub owner: Arc<O>,
    pub project: fn(&O) -> &AtomicCell<T>,
}

impl<O: Send + Sync + 'static, T: AtomicWord + Send + Sync + 'static> SettingCell
    for SettingSlot<O, T>
{
    fn load_word(&self) -> u64 {
        (self.project)(&self.owner).load_word()
    }

    fn store_word(&self, word: u64) -> bool {
        (self.project)(&self.owner).store_word(word)
    }
}

/// The click's targets: `session.click()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickTargets(());

impl ClickTargets {
    pub(crate) const fn new() -> Self {
        Self(())
    }

    /// The click's level.
    #[must_use]
    pub const fn volume(self) -> SlotTarget<ClickVolumeKind> {
        SlotTarget::new(())
    }

    /// When the click sounds.
    #[must_use]
    pub const fn mode(self) -> SettingTarget<MetronomeMode> {
        SettingTarget::new(SlotId::ClickMode)
    }
}

/// A control-side value the session reads when it applies it: the policy
/// last written, and whether it was written since it was last taken.
pub(crate) struct Cell<V> {
    value: Mutex<V>,
    staged: std::sync::atomic::AtomicBool,
    /// Whether `value` may be stored: the part of the check that reads the
    /// session's own state.
    check: Box<dyn Fn(&V) -> Result<(), SetRefusal> + Send + Sync>,
}

impl<V> std::fmt::Debug for Cell<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cell").finish_non_exhaustive()
    }
}

impl<V: Clone> Cell<V> {
    /// A cell holding `value`, nothing staged, storing what `check` accepts.
    pub(crate) fn new(
        value: V,
        check: impl Fn(&V) -> Result<(), SetRefusal> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(value),
            staged: std::sync::atomic::AtomicBool::new(false),
            check: Box::new(check),
        })
    }

    /// The value now: the one in force, or the one written and not yet taken.
    pub(crate) fn current(&self) -> V {
        self.value.lock().clone()
    }

    /// The value written since the last call, once.
    pub(crate) fn take_staged(&self) -> Option<V> {
        self.staged
            .swap(false, Ordering::AcqRel)
            .then(|| self.current())
    }
}

impl<V: Clone + Send + Sync + 'static> Slot<V> for Cell<V> {
    fn load(&self) -> V {
        self.current()
    }

    fn check(&self, value: &V) -> Result<(), SetRefusal> {
        (self.check)(value)
    }

    fn store(&self, value: &V) {
        *self.value.lock() = value.clone();
        self.staged.store(true, Ordering::Release);
    }
}

#[cfg(all(test, feature = "midi"))]
mod tests {
    use super::*;
    use crate::value::published::NodeCell;
    use tutti_midi_protocol::MpeMode;
    use tutti_rt::Publisher;

    /// **A value equal to the one in force publishes nothing**: once the
    /// stage publishes, the cell's publish number moves for a different value
    /// and holds for an equal one.
    #[test]
    fn an_equal_value_publishes_nothing_and_a_different_one_publishes() {
        let cell = Publisher::new(MpeMode::Disabled);
        let slot = PublishedSlot::new(cell.clone());
        let lower = tutti_fixtures::midi::lower_zone(3);
        let start = cell.seq();
        slot.store(&MpeMode::Disabled);
        slot.publish_pending();
        assert_eq!(cell.seq(), start);
        slot.store(&lower);
        slot.publish_pending();
        assert_eq!(cell.seq(), start + 1);
        slot.store(&lower);
        slot.publish_pending();
        assert_eq!(cell.seq(), start + 1);

        let controls = tutti_graph_node::IntoNode::<f32>::into_parts(
            tutti_midi_runtime::MidiClipNode::from(tutti_midi_runtime::MidiClipConfig::default()),
        )
        .controls;
        let slot = PublishedSlot::new(NodeCell(Arc::new(controls.clone())));
        let before = controls.current();
        slot.store(&Arc::new(tutti_midi_runtime::ClipEvents::default()));
        slot.publish_pending();
        assert!(
            Arc::ptr_eq(&controls.current(), &before),
            "an equal clip, by value, publishes nothing"
        );
    }
}

/// A source by the key the compile holds it under, of either kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SourceRef {
    /// A time source.
    Time(TimeKey),
    /// A signal source.
    Signal(SignalKey),
}

impl SourceRef {
    /// The time source's key, `None` for a signal source.
    pub(crate) const fn time(self) -> Option<TimeKey> {
        match self {
            Self::Time(key) => Some(key),
            Self::Signal(_) => None,
        }
    }

    /// The signal source's key, `None` for a time source.
    pub(crate) const fn signal(self) -> Option<SignalKey> {
        match self {
            Self::Signal(key) => Some(key),
            Self::Time(_) => None,
        }
    }
}

/// What names a route's depth: the route from a source into a target, by the
/// keys the compile holds them under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DepthKey(pub(crate) SourceRef, pub(crate) TargetKey);

/// What names a polarity or a curve: a route's, or its scale's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShapeKey {
    /// The route's own.
    Route(RouteKey),
    /// The scale of the route: a route has at most one.
    Scale(RouteKey),
}
