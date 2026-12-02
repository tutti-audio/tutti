//! The modulation of a patch: the sources, routes, ranges and automation an
//! app declares beside its nodes, by its own keys.
//!
//! - [`ModulatorDecl`] names one source: an app key and what it is. A time
//!   source ([`lfo`](ModulatorDecl::lfo), [`macro_`](ModulatorDecl::macro_)) is
//!   a function of time; a signal source ([`follower`](ModulatorDecl::follower),
//!   [`note_envelope`](ModulatorDecl::note_envelope)) is a node of the graph,
//!   fed by a declared node. The source's kind is its type, so a signal source
//!   cannot scale a depth.
//! - [`Modulation`] is a route from a source into an end, made by
//!   [`modulate`](ModulatorDecl::modulate).
//! - An end is what a route drives: a [`ParamEnd`] (`node.ends().cutoff()`),
//!   a [`MixEnd`] (`node.mix()`) or a [`GainEnd`] (`wire.gain()`).
//!   [`ModEnd`] is what they share, sealed.
//! - [`RangeDecl`] is the range an end's depth is a fraction of, and
//!   [`AutomateDecl`] the curve a lane follows in place of the end's knob.

use std::any::Any;
use std::any::TypeId;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tutti_graph::PassError;
use tutti_modulation::{
    Law, Lfo, Macro, NoteEnvelope, Polarity, ProgramCompileError, SignalKind, TimeSource,
};
use tutti_nodes::automation::Trajectory;
use tutti_units::ParamRange;
use tutti_units::{Ballistics, Bipolar, UnitAddr};
#[cfg(feature = "plugin")]
use tutti_units::{Normalized, ParamId};

use super::{ChannelEnds, IntoPatch, NodeDecl, Owner, PatchTarget};
use crate::value::{
    Automation, AutomationCell, AutomationField, Bounds, Edited, PublishedSlot, RangeSlot, SlotId,
    ValueTable,
};
use crate::wire_ends::Out;
use crate::{EventWire, Mention, OutputEnd, Scalar};

/// What a route, a range or an automation names: an end of a declared node,
/// as a problem or a refusal reports it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum End<K> {
    /// A param of the node declared under the key, at an address.
    Param(K, UnitAddr),
    /// The mix of the node declared under the key.
    Mix(K),
    /// The gain of the channel wire declared with these ends.
    Gain(ChannelEnds<K>),
    /// A parameter of the plugin declared under the key, by its id.
    #[cfg(feature = "plugin")]
    Plugin(K, ParamId),
}

/// One reason a patch's modulation is not doing what was declared, as
/// [`Session::modulation_problems`](crate::Session::modulation_problems) lists it: the keys the patch declared it
/// under.
#[derive(Clone, Debug, PartialEq, Error)]
#[non_exhaustive]
pub enum ModProblem<K> {
    /// The declarations do not compile.
    #[error("modulation does not compile: {cause}")]
    Uncompilable {
        /// Why.
        cause: ProgramCompileError,
        /// The end the cause names, or the one of the route it names.
        at: Option<End<K>>,
    },
    /// A route from a source whose input is downstream of the route's own end:
    /// its edge would close a cycle. The patch refuses the cycles its own
    /// declarations make ([`PatchError::ModulationCycle`](crate::PatchError)); this
    /// one closes later, through an edge made by hand (`Graph::connect`) after
    /// the patch.
    #[error("the route from {source:?} into {end:?} closes a cycle")]
    Cycle {
        /// The route's source.
        source: K,
        /// The route's end.
        end: End<K>,
    },
    /// A param end whose node does not have the param now. The patch refuses a
    /// node of another config type
    /// ([`PatchError::NoSuchParam`](crate::PatchError)); this arises later, for a
    /// param the config declares only when it gives a value (an `Option` param
    /// left out), or a node swapped by hand.
    #[error("{end:?} is not a param its node declares")]
    NoSuchParam {
        /// The end.
        end: End<K>,
    },
    /// A mix end on a node with no pass: the dry side of the mix would be a
    /// guess.
    #[error("no mix without a pass at {end:?}: {error}")]
    Unplaced {
        /// The end.
        end: End<K>,
        /// What the node would need to declare.
        error: PassError,
    },
    /// A note envelope fed from an event output its node does not have.
    #[error("{source:?} has a feed it cannot take")]
    WrongFeed {
        /// The source.
        source: K,
    },
    /// An end the last apply could not resolve: no node, or a node not
    /// committed yet.
    #[error("{end:?} is unresolved after {waited:?}")]
    Unresolved {
        /// The end.
        end: End<K>,
        /// How long it has been unresolved, as of the last apply.
        waited: Duration,
    },
    /// A follower the last apply could not feed.
    #[error("{source:?} cannot be fed: its node is not there")]
    Unfed {
        /// The source.
        source: K,
    },
}

pub(crate) mod sealed {
    use std::any::TypeId;

    use tutti_units::{LineRange, Mix, ParamRange, UnitAddr};
    #[cfg(feature = "plugin")]
    use tutti_units::{Normalized, ParamId};

    use super::{ChannelEnds, End};

    /// An end as the patch places it: the node it is on, and what it is of
    /// that node. A param carries the config type it was named through; a
    /// mix carries nothing, and its range is the mix's own.
    #[derive(Clone, Debug)]
    pub enum Placed<K> {
        /// A param of the node declared under `key`, named through a node
        /// declared with the config type `owner`.
        Param {
            key: K,
            addr: UnitAddr,
            owner: TypeId,
        },
        /// The mix of the node declared under the key.
        Mix(K),
        /// The gain of the channel wire declared with these ends.
        Gain(ChannelEnds<K>),
        /// A parameter of the plugin declared under `key`.
        #[cfg(feature = "plugin")]
        Plugin { key: K, id: ParamId },
    }

    impl<K: Clone> Placed<K> {
        /// The end as a problem or a refusal reports it.
        pub fn end(&self) -> End<K> {
            match self {
                Self::Param { key, addr, .. } => End::Param(key.clone(), *addr),
                Self::Mix(key) => End::Mix(key.clone()),
                Self::Gain(ends) => End::Gain(ends.clone()),
                #[cfg(feature = "plugin")]
                Self::Plugin { key, id } => End::Plugin(key.clone(), *id),
            }
        }
    }

    impl<K> Placed<K> {
        /// The key of the node the end is on: for a wire's gain, the node
        /// the wire leaves.
        pub fn key(&self) -> &K {
            match self {
                Self::Param { key, .. } | Self::Mix(key) => key,
                Self::Gain(ends) => ends
                    .source
                    .app()
                    .expect("a gain's wire leaves a node the app declared"),
                #[cfg(feature = "plugin")]
                Self::Plugin { key, .. } => key,
            }
        }

        /// The range the end has when none is declared: a mix's `0..=1` and a
        /// plugin parameter's normalized `0..=1`; a param's and a gain's has
        /// none the session knows.
        pub fn whole(&self) -> Option<ParamRange> {
            match self {
                Self::Param { .. } | Self::Gain(_) => None,
                Self::Mix(_) => LineRange::new(Mix::new(0.0), Mix::new(1.0)).map(Into::into),
                #[cfg(feature = "plugin")]
                Self::Plugin { .. } => {
                    LineRange::new(Normalized::of(0.0), Normalized::of(1.0)).map(Into::into)
                }
            }
        }
    }

    /// What a [`ModEnd`](super::ModEnd) is placed as.
    pub trait Sealed<K> {
        fn placed(&self) -> Placed<K>;
    }
}

pub(crate) use sealed::Placed;

/// The end `end` names, as a problem or a refusal reports it.
pub(crate) fn end_of<K: Clone, E: ModEnd<K>>(end: &E) -> End<K> {
    sealed::Sealed::placed(end).end()
}

/// An end a route can drive, in the unit of its value ([`Unit`](Self::Unit)):
/// [`ParamEnd`], [`MixEnd`], [`GainEnd`] and, with the `plugin` feature,
/// [`PluginParamEnd`]. Sealed.
pub trait ModEnd<K>: sealed::Sealed<K> {
    /// The unit of the end's value: what its range is a range of.
    type Unit: Scalar;
}

/// The param of a declared node, in the unit `U` the node declares it in.
/// Made by [`Ends`]' methods (`node.ends().cutoff()`).
pub struct ParamEnd<K, U> {
    key: K,
    addr: UnitAddr,
    owner: TypeId,
    unit: PhantomData<fn() -> U>,
}

impl<K, U> ParamEnd<K, U> {
    pub(crate) fn new(key: K, addr: UnitAddr, owner: TypeId) -> Self {
        Self {
            key,
            addr,
            owner,
            unit: PhantomData,
        }
    }
}

impl<K: Clone, U> Clone for ParamEnd<K, U> {
    fn clone(&self) -> Self {
        Self::new(self.key.clone(), self.addr, self.owner)
    }
}

impl<K: fmt::Debug, U> fmt::Debug for ParamEnd<K, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParamEnd")
            .field("key", &self.key)
            .field("addr", &self.addr)
            .finish()
    }
}

impl<K: Clone, U: Scalar> sealed::Sealed<K> for ParamEnd<K, U> {
    fn placed(&self) -> Placed<K> {
        Placed::Param {
            key: self.key.clone(),
            addr: self.addr,
            owner: self.owner,
        }
    }
}

impl<K: Clone, U: Scalar> ModEnd<K> for ParamEnd<K, U> {
    type Unit = U;
}

/// The mix of a declared node: its blend with its aligned input, in
/// [`Mix`](tutti_units::Mix), whose range is `0..=1`. Made by
/// [`NodeDecl::mix`] and [`Mention::mix`].
#[derive(Clone, Debug)]
pub struct MixEnd<K>(K);

impl<K: Clone> sealed::Sealed<K> for MixEnd<K> {
    fn placed(&self) -> Placed<K> {
        Placed::Mix(self.0.clone())
    }
}

impl<K: Clone> ModEnd<K> for MixEnd<K> {
    type Unit = tutti_units::Mix;
}

/// The gain of a declared channel wire, in [`Gain`](tutti_units::Gain): the
/// weight its edge sums at. Made by [`Connected::gain`](crate::Connected::gain). The wire is named by
/// its ends, so a route into it follows the wire for as long as the patch
/// declares it. A gain has no range of its own: a route into it needs a
/// [`RangeDecl`].
#[derive(Clone, Debug)]
pub struct GainEnd<K>(pub(crate) ChannelEnds<K>);

impl<K: Clone> sealed::Sealed<K> for GainEnd<K> {
    fn placed(&self) -> Placed<K> {
        Placed::Gain(self.0.clone())
    }
}

impl<K: Clone> ModEnd<K> for GainEnd<K> {
    type Unit = tutti_units::Gain;
}

impl<K> GainEnd<K> {
    pub(crate) fn of(ends: ChannelEnds<K>) -> Self {
        Self(ends)
    }
}

/// A parameter of a declared plugin, in [`Normalized`]. Made by
/// [`PluginDecl::param`](crate::PluginDecl::param).
#[cfg(feature = "plugin")]
#[derive(Clone, Debug)]
pub struct PluginParamEnd<K> {
    key: K,
    id: ParamId,
}

#[cfg(feature = "plugin")]
impl<K> PluginParamEnd<K> {
    pub(crate) fn new(key: K, id: ParamId) -> Self {
        Self { key, id }
    }
}

#[cfg(feature = "plugin")]
impl<K: Clone> sealed::Sealed<K> for PluginParamEnd<K> {
    fn placed(&self) -> Placed<K> {
        Placed::Plugin {
            key: self.key.clone(),
            id: self.id,
        }
    }
}

#[cfg(feature = "plugin")]
impl<K: Clone> ModEnd<K> for PluginParamEnd<K> {
    type Unit = Normalized;
}

/// The ends of a declared node whose config is of the type `C`: its params, by the methods
/// the node's declaration gives (`cutoff()`, `threshold_at(2)`, ...). Made by
/// [`NodeDecl::ends`] and [`Mention::ends`].
#[derive(Clone, Debug)]
pub struct Ends<K, C: ?Sized> {
    pub(crate) key: K,
    config: PhantomData<fn() -> C>,
}

impl<K, C: ?Sized> Ends<K, C> {
    fn new(key: K) -> Self {
        Self {
            key,
            config: PhantomData,
        }
    }
}

impl<K: Clone, C> NodeDecl<K, C> {
    /// The mix of the node, as an end.
    #[must_use]
    pub fn mix(&self) -> MixEnd<K> {
        MixEnd(self.key.clone())
    }

    /// The ends of the node: `lp.ends().cutoff()`.
    #[must_use]
    pub fn ends(&self) -> Ends<K, C> {
        Ends::new(self.key.clone())
    }
}

impl<K: Clone> Mention<K> {
    /// The mix of the node, as an end.
    #[must_use]
    pub fn mix(&self) -> MixEnd<K> {
        MixEnd(self.0.clone())
    }

    /// The ends of the node declared under the key with a config of the type
    /// `C`: `Mention::new("lp").ends::<LowpassConfig>().cutoff()`. A patch
    /// whose declaration under the key has another config type is refused
    /// ([`PatchError::NoSuchParam`](crate::PatchError::NoSuchParam)).
    #[must_use]
    pub fn ends<C: ?Sized>(&self) -> Ends<K, C> {
        Ends::new(self.0.clone())
    }
}

/// A node's output a follower reads: the main output of a declared node, named
/// by its [`NodeDecl`] or a [`Mention`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFeed<K>(pub(crate) K);

impl<K: Clone, C> From<&NodeDecl<K, C>> for AudioFeed<K> {
    fn from(node: &NodeDecl<K, C>) -> Self {
        Self(node.key.clone())
    }
}

impl<K> From<Mention<K>> for AudioFeed<K>
where
    K: Clone,
{
    fn from(node: Mention<K>) -> Self {
        Self(node.0.clone())
    }
}

/// What feeds a signal source, by the key of the node declared in the patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Feed<K> {
    /// Every audio output channel of the node.
    Audio(K),
    /// An event output of the node.
    Events(K, u16),
}

impl<K> Feed<K> {
    pub(crate) fn key(&self) -> &K {
        match self {
            Self::Audio(key) | Self::Events(key, _) => key,
        }
    }
}

/// What a source is, with what feeds it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind<K> {
    Time(TimeSource),
    Signal(SignalKind, Feed<K>),
}

/// A source as the patch holds it, erased over its kind's type.
#[derive(Clone, Debug)]
pub(crate) struct Modulator<K> {
    pub(crate) key: K,
    pub(crate) kind: Kind<K>,
}

/// One source of a patch: the app's key for it and what it is.
///
/// The key names the source for as long as the app declares it, and is in the
/// same key index as the nodes' (a source's key is never a node's). A patch that
/// declares it again changes it by its kind:
///
/// - a time source of the same kind (an LFO's wave, rate or clock, a macro's
///   value) is republished in the programs it reaches, with no commit;
/// - a signal source of the same kind with other params, or another feed, is
///   rebuilt under the same source, and owes a resync: a follower's level
///   restarts from zero;
/// - a source of another kind is removed and added, a new source;
/// - a patch without the key removes the source and the routes from it.
///
/// `S` is [`TimeSource`] or [`SignalKind`].
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
pub struct ModulatorDecl<K, S> {
    inner: Modulator<K>,
    kind: PhantomData<fn() -> S>,
}

impl<K, S> ModulatorDecl<K, S> {
    fn of(key: K, kind: Kind<K>) -> Self {
        Self {
            inner: Modulator { key, kind },
            kind: PhantomData,
        }
    }

    /// The key the source is declared under.
    #[must_use]
    pub fn key(&self) -> &K {
        &self.inner.key
    }
}

impl<K> ModulatorDecl<K, TimeSource> {
    /// An LFO.
    pub fn lfo(key: K, lfo: Lfo) -> Self {
        Self::of(key, Kind::Time(lfo.into()))
    }

    /// A macro at its value.
    pub fn macro_(key: K, value: Macro) -> Self {
        Self::of(key, Kind::Time(value.into()))
    }
}

impl<K> ModulatorDecl<K, SignalKind> {
    /// A follower of every audio output of `input`, with the attack and
    /// release of `ballistics`.
    pub fn follower(key: K, ballistics: Ballistics, input: impl Into<AudioFeed<K>>) -> Self {
        let AudioFeed(input) = input.into();
        Self::of(key, Kind::Signal(ballistics.into(), Feed::Audio(input)))
    }

    /// A note envelope on an event output of a declared node (a clip node, a
    /// live input): `node.event_output(0)`.
    pub fn note_envelope(key: K, envelope: NoteEnvelope, midi: OutputEnd<K, EventWire>) -> Self {
        let Out::Event(port) = midi.port else {
            unreachable!("an event end's port is an event output")
        };
        let Owner::App(node) = midi.owner else {
            unreachable!("a note envelope follows a node the app declared")
        };
        Self::of(key, Kind::Signal(envelope.into(), Feed::Events(node, port)))
    }
}

impl<K: Clone, S> ModulatorDecl<K, S> {
    /// A route from the source into `end`, at `depth` of the end's range:
    /// bipolar and linear until [`polarity`](Modulation::polarity) and
    /// [`curve`](Modulation::curve) say otherwise.
    ///
    /// A route is named by its source and its end, so a second route between
    /// the two is a [`PatchError::DuplicateRoute`](crate::PatchError::DuplicateRoute).
    pub fn modulate<E: ModEnd<K>>(&self, end: E, depth: Bipolar) -> Modulation<K, S> {
        Modulation {
            inner: Route {
                source: self.inner.key.clone(),
                at: end.placed(),
                depth,
                polarity: Polarity::Bipolar,
                curve: Law::Linear,
                scale: None,
            },
            kind: PhantomData,
        }
    }
}

impl<K: fmt::Debug, S> fmt::Debug for ModulatorDecl<K, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModulatorDecl")
            .field("key", &self.inner.key)
            .finish_non_exhaustive()
    }
}

/// What scales a route's depth: a time source, through its own depth.
#[derive(Clone, Debug)]
pub(crate) struct Scaling<K> {
    pub(crate) source: K,
    pub(crate) depth: Bipolar,
    pub(crate) polarity: Polarity,
}

/// A route as the patch holds it, erased over its source's kind.
#[derive(Clone, Debug)]
pub(crate) struct Route<K> {
    pub(crate) source: K,
    pub(crate) at: Placed<K>,
    pub(crate) depth: Bipolar,
    pub(crate) polarity: Polarity,
    pub(crate) curve: Law,
    pub(crate) scale: Option<Scaling<K>>,
}

/// One route of a patch: a source into an end, at a depth of the end's range.
///
/// Its identity is its source and its end. Its depth, polarity, curve and
/// scale are values: a patch that declares them again republishes the programs
/// they reach with no commit. A route goes with its source, and with the range
/// or node it names.
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
pub struct Modulation<K, S> {
    inner: Route<K>,
    kind: PhantomData<fn() -> S>,
}

impl<K, S> Modulation<K, S> {
    /// How the source's `-1..1` maps onto the route's span.
    pub fn polarity(mut self, polarity: Polarity) -> Self {
        self.inner.polarity = polarity;
        self
    }

    /// The law the source's value is shaped by.
    pub fn curve(mut self, curve: Law) -> Self {
        self.inner.curve = curve;
        self
    }
}

impl<K: Clone> Modulation<K, TimeSource> {
    /// Scales the route's depth by `by`, a time source, through `depth` of it:
    /// linear and bipolar ([`scaled_by_polarity`](Self::scaled_by_polarity)
    /// names another polarity). A route has one scale; a signal source is
    /// neither the route's nor the scale's.
    pub fn scaled_by(self, by: &ModulatorDecl<K, TimeSource>, depth: Bipolar) -> Self {
        self.scaled_by_polarity(by, depth, Polarity::Bipolar)
    }

    /// As [`scaled_by`](Self::scaled_by), with the scale's source mapped onto
    /// the scale by `polarity`, as [`polarity`](Modulation::polarity) does the
    /// route's.
    pub fn scaled_by_polarity(
        mut self,
        by: &ModulatorDecl<K, TimeSource>,
        depth: Bipolar,
        polarity: Polarity,
    ) -> Self {
        self.inner.scale = Some(Scaling {
            source: by.inner.key.clone(),
            depth,
            polarity,
        });
        self
    }
}

impl<K: fmt::Debug + Clone, S> fmt::Debug for Modulation<K, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Modulation")
            .field("source", &self.inner.source)
            .field("end", &self.inner.at.end())
            .finish_non_exhaustive()
    }
}

/// Registers the target of a range in the end's unit.
pub(crate) type ProvideRange = fn(&ValueTable, SlotId, Arc<Bounds>);

/// A range as the patch holds it.
#[derive(Clone)]
pub(crate) struct Ranged<K> {
    pub(crate) at: Placed<K>,
    pub(crate) bounds: ParamRange,
    pub(crate) provide: ProvideRange,
}

/// The range of an end, in its own unit: what a route's depth is a fraction of
/// and what the lane clamps the end's value to, both bounds inclusive. A route
/// into a param needs one; a mix's is `0..=1` unless declared.
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
pub struct RangeDecl<K, E> {
    inner: Ranged<K>,
    end: PhantomData<fn() -> E>,
}

impl<K, E: ModEnd<K>> RangeDecl<K, E> {
    /// The range of `end`, of the kind its unit takes: a
    /// [`LineRange`](tutti_units::LineRange) of the unit, or for an azimuth an
    /// [`ArcRange`](tutti_units::ArcRange).
    pub fn new(end: E, range: <E::Unit as Scalar>::Range) -> Self {
        Self {
            inner: Ranged {
                at: end.placed(),
                bounds: range.into(),
                provide: |table, id, bounds| {
                    table.provide(id, RangeSlot::<E::Unit>::cell(bounds));
                },
            },
            end: PhantomData,
        }
    }
}

impl<K: fmt::Debug + Clone, E> fmt::Debug for RangeDecl<K, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeDecl")
            .field("end", &self.inner.at.end())
            .field("bounds", &self.inner.bounds)
            .finish()
    }
}

/// An automation's cell and the curve its patch declared, which the cell
/// holds until a write or a patch that declares another.
pub(crate) struct Curve {
    pub(crate) cell: Arc<dyn AutomationCell>,
    /// The declared `Arc<Trajectory<U>>`, in the unit of the end.
    declared: Arc<dyn Any + Send + Sync>,
    /// The cell's `PublishedSlot`, registered again by every patch so a write
    /// not yet published stands.
    slot: Arc<dyn Any + Send + Sync>,
}

/// Registers the automation of an end in its unit as the target `id` names:
/// the cell of `last`, the last patch's, written with the declared curve only
/// when that differs from the one `last` declared; else a new cell at the
/// declared curve.
pub(crate) type MakeCell =
    Arc<dyn Fn(&Edited, &ValueTable, SlotId, Option<&Curve>) -> Curve + Send + Sync>;

/// An automation as the patch holds it.
#[derive(Clone)]
pub(crate) struct Automated<K> {
    pub(crate) at: Placed<K>,
    pub(crate) make: MakeCell,
}

/// The curve a lane follows where it has a value, in place of the end's knob:
/// a trajectory in the unit of the end's value. A patch that declares another
/// trajectory republishes the lane with no commit; one that leaves it out
/// returns the end to its knob.
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
pub struct AutomateDecl<K, E> {
    inner: Automated<K>,
    end: PhantomData<fn() -> E>,
}

impl<K, E: ModEnd<K>> AutomateDecl<K, E> {
    /// `end` automated by `curve`.
    pub fn new(end: E, curve: Arc<Trajectory<E::Unit>>) -> Self {
        let make: MakeCell = Arc::new(move |edited, table, id, last| {
            let kept = last.and_then(|last| {
                let cell = Arc::clone(&last.cell)
                    .into_any()
                    .downcast::<Automation<E::Unit>>()
                    .ok()?;
                let declared = Arc::clone(&last.declared)
                    .downcast::<Trajectory<E::Unit>>()
                    .ok()?;
                let slot = Arc::clone(&last.slot)
                    .downcast::<PublishedSlot<AutomationField<E::Unit>>>()
                    .ok()?;
                Some((cell, declared, slot))
            });
            let (cell, slot) = match kept {
                Some((cell, declared, slot)) => {
                    if *declared != *curve {
                        slot.discard_pending();
                        cell.set(Arc::clone(&curve));
                    }
                    (cell, slot)
                }
                None => {
                    let cell = Automation::<E::Unit>::new(Arc::clone(&curve), edited);
                    let slot = PublishedSlot::new(AutomationField(Arc::clone(&cell)));
                    (cell, slot)
                }
            };
            table.provide_staged(id, Arc::clone(&slot));
            Curve {
                cell,
                declared: Arc::clone(&curve) as Arc<dyn Any + Send + Sync>,
                slot,
            }
        });
        Self {
            inner: Automated {
                at: end.placed(),
                make,
            },
            end: PhantomData,
        }
    }
}

impl<K: fmt::Debug + Clone, E> fmt::Debug for AutomateDecl<K, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutomateDecl")
            .field("end", &self.inner.at.end())
            .finish_non_exhaustive()
    }
}

/// The modulation a patch declares.
pub(crate) struct ModDecls<K> {
    pub(crate) modulators: Vec<Modulator<K>>,
    pub(crate) routes: Vec<Route<K>>,
    pub(crate) ranges: Vec<Ranged<K>>,
    pub(crate) automation: Vec<Automated<K>>,
}

impl<K> Default for ModDecls<K> {
    fn default() -> Self {
        Self {
            modulators: Vec::new(),
            routes: Vec::new(),
            ranges: Vec::new(),
            automation: Vec::new(),
        }
    }
}

impl<K> ModDecls<K> {
    /// The ids of the parameters of the plugin declared under `key` that a
    /// route, a range or an automation names.
    #[cfg(feature = "plugin")]
    pub(crate) fn plugin_ids<'a>(&'a self, key: &'a K) -> impl Iterator<Item = ParamId> + 'a
    where
        K: PartialEq,
    {
        let routes = self.routes.iter().map(|r| &r.at);
        let ranges = self.ranges.iter().map(|r| &r.at);
        let automation = self.automation.iter().map(|a| &a.at);
        routes
            .chain(ranges)
            .chain(automation)
            .filter_map(move |at| match at {
                Placed::Plugin { key: on, id } if on == key => Some(*id),
                _ => None,
            })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.modulators.is_empty()
            && self.routes.is_empty()
            && self.ranges.is_empty()
            && self.automation.is_empty()
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.modulators.extend(other.modulators);
        self.routes.extend(other.routes);
        self.ranges.extend(other.ranges);
        self.automation.extend(other.automation);
    }
}

impl<K, G: PatchTarget, S> IntoPatch<K, G> for ModulatorDecl<K, S> {
    fn add_to(self, patch: &mut super::Declarations<K, G>, _: super::Sealed) {
        patch.mods.modulators.push(self.inner);
    }
}

impl<K, G: PatchTarget, S> IntoPatch<K, G> for Modulation<K, S> {
    fn add_to(self, patch: &mut super::Declarations<K, G>, _: super::Sealed) {
        patch.mods.routes.push(self.inner);
    }
}

impl<K, G: PatchTarget, E> IntoPatch<K, G> for RangeDecl<K, E> {
    fn add_to(self, patch: &mut super::Declarations<K, G>, _: super::Sealed) {
        patch.mods.ranges.push(self.inner);
    }
}

impl<K, G: PatchTarget, E> IntoPatch<K, G> for AutomateDecl<K, E> {
    fn add_to(self, patch: &mut super::Declarations<K, G>, _: super::Sealed) {
        patch.mods.automation.push(self.inner);
    }
}
