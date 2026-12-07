//! [`Target`], what holds a value, with the builders every target gets, and
//! [`Modulatable`] with [`Effective`], the read of a target something moves.

use std::any::TypeId;
use std::fmt;
use std::marker::PhantomData;

use tutti_graph_node::NodeKey;
use tutti_units::UnitAddr;

use super::assign::{Assign, Info, Modify};
use super::error::SetRefusal;
use super::slot::SlotId;
use super::state::Params;
use super::watcher::StoredChange;

/// The crate-private half of [`Target`]: how a target finds its cell, checks
/// a value and lands it. Nothing outside the crate can name it, so nothing
/// outside the crate implements [`Target`].
pub(crate) mod sealed {
    /// One step of a gesture over a target (`Store::gesture_step`).
    #[derive(Clone, Copy, Debug)]
    pub enum GestureStep<V> {
        /// The gesture opened.
        Begin,
        /// The gesture wrote this value.
        Wrote(V),
        /// The gesture dropped, whether or not it moved.
        End,
    }

    use super::{Params, SetRefusal, StoredChange, Target, TargetId};

    /// Marks a type tutti-session made a [`Target`], and names it.
    pub trait Sealed: Copy {
        /// The target's identity: what two assignments to one target share.
        fn id(self) -> TargetId;
    }

    /// What the verbs do with a target.
    pub trait Store: Target {
        /// What a store writes through, resolved once under the value lock.
        type Cell: Send + Sync + 'static;

        /// The cell and the base value now, or `None` when the target is gone.
        fn resolve(self, params: &Params) -> Option<(Self::Cell, Self::Value)>;

        /// Why `resolve` found no cell, when the target is there but its
        /// declaration no longer makes it one (a plugin parameter whose unit
        /// a rescan removed); `None` is a target that is gone.
        fn unresolved(self, _: &Params) -> Option<SetRefusal> {
            None
        }

        /// Whether `value` may be written through `cell`.
        fn check(cell: &Self::Cell, value: &Self::Value) -> Result<(), SetRefusal>;

        /// Stores `value` through `cell`. Infallible and panic-free.
        fn store(cell: &Self::Cell, value: &Self::Value);

        /// A gesture over the target takes `step`: tells whatever the value is
        /// written to that the target is held, moved or let go. Under the value
        /// lock. A target nothing outside the session is told of (every target
        /// but a plugin's parameter) ignores it.
        fn gesture_step(self, _: &Params, _: GestureStep<&Self::Value>) {}

        /// What a watcher is told of a stored value that is not the base it
        /// was read at. A target whose value type a watcher does not name
        /// (the cell's raw) tells it in the type it does.
        fn landing(
            id: TargetId,
            _: &Self::Cell,
            base: Self::Value,
            value: Self::Value,
        ) -> StoredChange {
            StoredChange::new(id, base, value)
        }
    }

    /// A target something can move from its base: the value in force.
    pub trait Lane: Store {
        /// The value the audio thread uses, or `None` while nothing moves the
        /// target from its base.
        fn delivered(self, params: &Params) -> Option<Self::Value>;
    }
}

/// Something that holds a value. Sealed: only tutti-session implements it.
///
/// A target is a `Copy` reference taken from a key (`filter.cutoff()`); the
/// verbs [`Session::set`](crate::Session::set) and
/// [`Session::get`](crate::Session::get) take items built from targets, which
/// its provided methods build: [`to`](Self::to), [`modify`](Self::modify) and
/// [`info`](Self::info), and [`effective`](Modulatable::effective) on a
/// [`Modulatable`] one. A caller imports `Target` (and `Modulatable`) to use
/// them.
pub trait Target: Copy + Send + Sync + 'static + sealed::Sealed {
    /// What the target holds.
    type Value: Clone + PartialEq + Send + Sync + 'static;

    /// An assignment of `value`: an absolute write, for
    /// [`Session::set`](crate::Session::set).
    fn to(self, value: impl Into<Self::Value>) -> Assign<Self> {
        Assign {
            target: self,
            value: value.into(),
        }
    }

    /// An edit: the value `f` builds from the value the call has for this
    /// target, for [`Session::set`](crate::Session::set). `f` runs under the
    /// value lock, so a graph edit (`add`, `remove`, `replace`) and a `Values`
    /// write on another thread wait until it returns; it must not wait on
    /// another thread.
    fn modify<F>(self, f: F) -> Modify<Self, F>
    where
        F: FnOnce(&Self::Value) -> Self::Value,
    {
        Modify {
            target: self,
            edit: f,
        }
    }

    /// What a control shows of the target, read by
    /// [`Session::get`](crate::Session::get).
    fn info(self) -> Info<Self> {
        Info { target: self }
    }
}

/// A target a modulation lane, an automation lane, a mapping or a follower
/// can move, so it has an [effective](Effective) value beside its base.
///
/// Only a `Modulatable` target has `effective`:
///
/// ```
/// use tutti_session::{Modulatable, ParamTarget};
/// use tutti_units::Hz;
///
/// fn read(cutoff: ParamTarget<Hz>) {
///     let _ = cutoff.effective();
/// }
/// ```
///
/// ```compile_fail
/// use tutti_session::{Modulatable, Target};
///
/// fn read<T: Target>(target: T) {
///     let _ = target.effective();
/// }
/// ```
pub trait Modulatable: Target {
    /// The value the audio thread uses, which a lane or a mapping may have
    /// moved from the base.
    fn effective(self) -> Effective<Self> {
        Effective { target: self }
    }
}

/// A [`Modulatable`] target whose value is a number in a unit.
///
/// Named `ScalarTarget` because [`Scalar`](crate::Scalar) is the graph's
/// trait for a unit a param can hold.
pub trait ScalarTarget: Modulatable {
    /// The unit of the value.
    type Unit;
}

/// `target.effective()`: the value the audio thread uses, for
/// [`Session::get`](crate::Session::get): the last frame of the lane that
/// drives the target, held to the target's range, or the base while no lane
/// drives it. It is at most one block old, and a lane that delivers a NaN or
/// an infinity reads as no lane. Only a target something can move has one:
/// a [`ParamTarget`](crate::ParamTarget) and a
/// [`SlotTarget`](crate::SlotTarget)`<`[`GainKind`](crate::GainKind)`>` (a lane
/// moves it), and the project's `SlotTarget<`[`TempoKind`](crate::TempoKind)`>`
/// and `SlotTarget<`[`MeterKind`](crate::MeterKind)`>`, whose effective value is
/// the base with a followed source's steps laid over it.
#[must_use = "a read is answered by `Session::get`"]
pub struct Effective<T: Modulatable> {
    pub(crate) target: T,
}

impl<T: Modulatable> fmt::Debug for Effective<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Effective").finish_non_exhaustive()
    }
}

/// A target's identity, whatever its type: what an [`AnyTarget`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetId {
    /// A native param of a node, at an address, as the node type its key
    /// names declares it: a key of another node type than the one the node
    /// is now names no such param.
    Param(NodeKey, UnitAddr, TypeId),
    /// A parameter of a hosted plugin, whatever the value type its target names
    /// (its position, or a unit).
    #[cfg(feature = "plugin")]
    PluginParam(NodeKey, tutti_units::ParamId),
    /// One of the session's own values (its tempo, meter or click), or a value
    /// of a node that is not a param (a clip's events).
    Slot(SlotId),
}

/// A target with its type erased, in the error of the call that named it.
///
/// `K` is the session's key type. Until nodes are named by it, the target
/// holds a [`NodeKey`].
pub struct AnyTarget<K> {
    id: TargetId,
    key: PhantomData<fn() -> K>,
}

impl TargetId {
    /// Whether a project saves the target's value: a native param and the
    /// slots [`SlotId::saved`] names. A plugin's parameter is in the plugin's
    /// state.
    pub(crate) const fn saved(self) -> bool {
        match self {
            Self::Param(..) => true,
            #[cfg(feature = "plugin")]
            Self::PluginParam(..) => false,
            Self::Slot(slot) => slot.saved(),
        }
    }
}

impl<K> AnyTarget<K> {
    pub(crate) fn of(id: TargetId) -> Self {
        Self {
            id,
            key: PhantomData,
        }
    }

    /// The target's identity.
    pub(crate) fn id(&self) -> TargetId {
        self.id
    }

    /// Whether this is `target`.
    #[must_use]
    pub fn is<T: Target>(&self, target: T) -> bool {
        sealed::Sealed::id(target) == self.id
    }

    /// The node the target is on (a param, mode, mix, setting or what its
    /// kind holds), or `None` for a value of the session (its tempo, meter or
    /// click), of an edge or of a modulation declaration.
    #[must_use]
    pub fn node(&self) -> Option<NodeKey> {
        match self.id {
            TargetId::Param(node, ..) => Some(node),
            #[cfg(feature = "plugin")]
            TargetId::PluginParam(node, _) => Some(node),
            TargetId::Slot(slot) => slot.node(),
        }
    }
}

impl<K> Clone for AnyTarget<K> {
    fn clone(&self) -> Self {
        Self::of(self.id)
    }
}
impl<K> PartialEq for AnyTarget<K> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl<K> Eq for AnyTarget<K> {}
impl<K> fmt::Debug for AnyTarget<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AnyTarget").field(&self.id).finish()
    }
}
