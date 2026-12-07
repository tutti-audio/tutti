//! What the builders of [`Target`] make: [`Assign`], [`Modify`], [`Effective`](crate::Effective)
//! and [`Info`], and [`AnyAssign`], an assignment with its target erased.

use std::fmt;
use std::sync::Arc;

use super::batch::{Batch, Failure, Stageable};
use super::state::Params;
use super::target::{Target, TargetId, sealed};

/// `target.to(value)`: an absolute assignment, for [`Session::set`](crate::Session::set).
#[must_use = "an assignment is written by `Session::set`"]
pub struct Assign<T: Target> {
    pub(crate) target: T,
    pub(crate) value: T::Value,
}

impl<T: Target> Clone for Assign<T> {
    fn clone(&self) -> Self {
        Self {
            target: self.target,
            value: self.value.clone(),
        }
    }
}

impl<T: Target> fmt::Debug for Assign<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assign").finish_non_exhaustive()
    }
}

/// `target.modify(f)`: a new value built from the old, for
/// [`Session::set`](crate::Session::set). `f` runs once, under the value lock,
/// on the caller's thread, so it needs neither `Send` nor `'static`; it sees
/// the value the call has built so far for its target.
#[must_use = "an edit is written by `Session::set`"]
pub struct Modify<T: Target, F> {
    pub(crate) target: T,
    pub(crate) edit: F,
}

impl<T: Target, F> fmt::Debug for Modify<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Modify").finish_non_exhaustive()
    }
}

/// `target.info()`: what a control shows of a target, for
/// [`Session::get`](crate::Session::get).
#[must_use = "a read is answered by `Session::get`"]
pub struct Info<T: Target> {
    pub(crate) target: T,
}

impl<T: Target> fmt::Debug for Info<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Info").finish_non_exhaustive()
    }
}

/// An absolute assignment with its target erased: presets, MIDI learn,
/// scripting and generic UIs build a `Vec` of them at run time. A
/// [`Modify`] holds a closure and is not erasable.
#[derive(Clone)]
#[must_use = "an assignment is written by `Session::set`"]
pub struct AnyAssign(pub(crate) Arc<dyn Erased>);

/// An [`Assign`] behind a pointer.
pub(crate) trait Erased: Send + Sync {
    fn stage(&self, batch: &mut Batch<'_>) -> Result<(), Failure>;

    /// The target's identity.
    fn id(&self) -> TargetId;

    /// Whether the target is there now.
    fn live(&self, params: &Params) -> bool;
}

impl<T: sealed::Store> Erased for Assign<T> {
    fn stage(&self, batch: &mut Batch<'_>) -> Result<(), Failure> {
        self.clone().stage(batch)
    }

    fn id(&self) -> TargetId {
        sealed::Sealed::id(self.target)
    }

    fn live(&self, params: &Params) -> bool {
        self.target.resolve(params).is_some()
    }
}

impl fmt::Debug for AnyAssign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyAssign").finish_non_exhaustive()
    }
}

impl AnyAssign {
    /// The target's identity.
    pub(crate) fn id(&self) -> TargetId {
        self.0.id()
    }

    /// Whether the target is there now.
    pub(crate) fn live(&self, params: &Params) -> bool {
        self.0.live(params)
    }
}

impl<T: sealed::Store> Assign<T> {
    /// The assignment with its target erased.
    pub fn erase(self) -> AnyAssign {
        AnyAssign(Arc::new(self))
    }
}
