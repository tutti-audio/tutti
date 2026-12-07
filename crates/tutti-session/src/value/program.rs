//! Targets on a patch's modulation declarations: a route's polarity and
//! curve, a range, an automation.
//!
//! Each is a field of a declaration the apply reads, held in a [`Declared`]
//! cell the declaration and the target share. A write is staged like any
//! published value and lands at the update, ahead of the modulation apply,
//! which then republishes the lanes the declaration reaches: no commit, and no
//! phase reset.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tutti_modulation::{Curve, Law, Polarity, TargetKey};
use tutti_nodes::automation::Trajectory;
use tutti_rt::Mutex;

use super::error::SetRefusal;
use super::slot::{Held, ShapeKey, SlotCell, SlotId};
use super::slot_target::kind;
use super::state::Params;
use super::target::{Target, TargetId, sealed};

/// Whether a declaration changed since the apply built its declarations:
/// shared by the patch's declarations and every [`Declared`] cell.
pub(crate) type Edited = Arc<AtomicBool>;

/// One field of a declaration, shared by the declaration (the apply reads it)
/// and its target (the update writes it). A write marks the declarations
/// edited, so the next apply builds them again.
#[derive(Debug)]
pub(crate) struct Declared<T> {
    value: Mutex<T>,
    edited: Edited,
}

impl<T: Clone> Declared<T> {
    pub(crate) fn new(value: T, edited: &Edited) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(value),
            edited: Arc::clone(edited),
        })
    }

    /// The value in force.
    pub(crate) fn get(&self) -> T {
        self.value.lock().clone()
    }

    /// Replaces the value and marks the declarations edited.
    pub(crate) fn set(&self, value: T) {
        *self.value.lock() = value;
        self.edited.store(true, Ordering::Release);
    }

    /// Edits the value in place; `edit` answers whether it changed anything,
    /// which marks the declarations edited.
    fn edit(&self, edit: impl FnOnce(&mut T) -> bool) {
        if edit(&mut self.value.lock()) {
            self.edited.store(true, Ordering::Release);
        }
    }
}

/// A route's polarity or law: the whole [`Declared`] value.
pub(crate) struct Field<T>(pub(crate) Arc<Declared<T>>);

impl<T: Copy + PartialEq + Send + Sync + 'static> Held for Field<T> {
    type Value = T;

    fn current(&self) -> T {
        self.0.get()
    }

    fn replace(&self, value: &T) -> bool {
        self.0.edit(|now| std::mem::replace(now, *value) != *value);
        true
    }
}

/// How a modulation route maps its source's value onto its span
/// ([`Polarity`]), as [`Session::polarity_of`](crate::Session::polarity_of)
/// names it; or the route's scale does, as
/// [`Session::scale_polarity_of`](crate::Session::scale_polarity_of) names it.
///
/// A write is staged and published by the next
/// [`Session::update`](crate::Session::update), which republishes the
/// lanes the route reaches with no commit; a read answers the staged
/// value, else the one in force. A write to a route removed before the
/// update is dropped.
#[derive(Clone, Copy, Debug)]
pub enum PolarityKind {}

impl kind::Sealed for PolarityKind {
    type Value = Polarity;
    type Key = ShapeKey;

    fn id(key: ShapeKey) -> SlotId {
        SlotId::RoutePolarity(key)
    }
}

/// The law that shapes a modulation route's value ([`Law`]), as
/// [`Session::curve_of`](crate::Session::curve_of) names it. Staged and
/// published as [`PolarityKind`]'s target is.
#[derive(Clone, Copy, Debug)]
pub enum CurveKind {}

impl kind::Sealed for CurveKind {
    type Value = Law;
    type Key = ShapeKey;

    fn id(key: ShapeKey) -> SlotId {
        SlotId::RouteCurve(key)
    }
}

/// A param's automation curve, in the unit `U` its param is in.
pub(crate) type Automation<U> = Declared<Arc<Trajectory<U>>>;

/// A param's automation with its unit erased: what the declarations read.
pub(crate) trait AutomationCell: Send + Sync + 'static {
    /// The curve in force.
    fn curve(&self) -> Arc<dyn Curve>;

    /// The cell as the [`Automation`] of its unit.
    fn as_any(&self) -> &dyn Any;

    /// The cell as an owned `dyn Any`.
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

impl<U: crate::Scalar> AutomationCell for Automation<U> {
    fn curve(&self) -> Arc<dyn Curve> {
        self.get()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// A param's automation curve, whole.
pub(crate) struct AutomationField<U: crate::Scalar>(pub(crate) Arc<Automation<U>>);

impl<U: crate::Scalar> Held for AutomationField<U> {
    type Value = Arc<Trajectory<U>>;

    fn current(&self) -> Self::Value {
        self.0.get()
    }

    fn replace(&self, value: &Self::Value) -> bool {
        self.0.edit(|now| {
            let changed = **now != **value;
            *now = Arc::clone(value);
            changed
        });
        true
    }
}

/// A param's automation curve ([`Trajectory`], in the unit `U` the param is
/// in), as [`Session::automation_of`](crate::Session::automation_of) names it: the breakpoints the lane
/// plays in place of the param's knob, and where a take lands.
///
/// A write is staged and published by the next
/// [`Session::update`](crate::Session::update) as one republish of the lane;
/// a read answers the staged curve, else the one in force. The param has the
/// target once a patch declared its lane
/// ([`AutomateDecl`](crate::AutomateDecl)): a call that names an end with none
/// fails with `NoSuchTarget`, as one that names it in another unit does. A take that finishes replaces the curve.
pub struct AutomationTarget<U> {
    key: TargetKey,
    unit: PhantomData<fn() -> U>,
}

impl<U> AutomationTarget<U> {
    pub(crate) const fn new(key: TargetKey) -> Self {
        Self {
            key,
            unit: PhantomData,
        }
    }
}

// Written out, as `ParamTarget`'s are: the identity is the key.
impl<U> Clone for AutomationTarget<U> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<U> Copy for AutomationTarget<U> {}
impl<U> PartialEq for AutomationTarget<U> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl<U> Eq for AutomationTarget<U> {}
impl<U> std::hash::Hash for AutomationTarget<U> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}
impl<U> std::fmt::Debug for AutomationTarget<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AutomationTarget<{}>({:?})",
            std::any::type_name::<U>(),
            self.key
        )
    }
}

impl<U: crate::Scalar> sealed::Sealed for AutomationTarget<U> {
    fn id(self) -> TargetId {
        TargetId::Slot(SlotId::Automation(self.key))
    }
}
impl<U: crate::Scalar> Target for AutomationTarget<U> {
    type Value = Arc<Trajectory<U>>;
}
impl<U: crate::Scalar> sealed::Store for AutomationTarget<U> {
    type Cell = SlotCell<Arc<Trajectory<U>>>;

    fn resolve(self, params: &Params) -> Option<(Self::Cell, Self::Value)> {
        let cell = params.slot::<Arc<Trajectory<U>>>(SlotId::Automation(self.key))?;
        let base = cell.load();
        Some((cell, base))
    }

    fn check(cell: &Self::Cell, value: &Self::Value) -> Result<(), SetRefusal> {
        cell.check(value)
    }

    fn store(cell: &Self::Cell, value: &Self::Value) {
        cell.store(value);
    }
}
impl<U: crate::Scalar> crate::Watchable for AutomationTarget<U> {}
