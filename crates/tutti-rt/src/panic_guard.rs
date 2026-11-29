//! [`PanicTally`] and [`Fuse`]: the guards a body runs in when C, the OS or a
//! plugin calls it, so a panic in it never unwinds into the caller's frames.
//!
//! A panic that unwinds out of an `extern "C"` function aborts the process,
//! so a foreign callback's body runs inside one of these, and what the body's
//! owner does after a panic chooses which:
//!
//! - [`PanicTally`]: the callback may run again, and each call stands alone (a
//!   plugin calling a host callback). A panic answers the caller's fallback
//!   and counts one.
//! - [`Fuse`]: the owner stops after one panic, because what the body held may
//!   be half-written (an input's inlet, a device's render). The first panic
//!   blows the fuse and no later call runs its body. The fuse records nothing:
//!   the call that blew it answers [`Fused::Blew`], and the owner records the
//!   panic in its own order (its cause before its latch).
//!
//! Both take `&self` and never unwind. What they add to the body never waits,
//! allocates or frees; a panic itself allocates its payload before either sees
//! it. A panic's payload is forgotten, never dropped: dropping it frees a box
//! on the calling thread, and the payload's own drop may panic again. The leak is one box per
//! panic: at most one per [`Fuse`], and one per counted panic of a
//! [`PanicTally`].
//!
//! The panic hook runs on the panicking thread before either sees the panic:
//! the default hook formats the message and writes it to stderr, which locks
//! and may allocate. A library installs no hook; an app that panics on its
//! audio thread chooses its own.

use std::panic::{AssertUnwindSafe, catch_unwind};

use tutti_units::Calls;

use crate::TallyWriter;
use crate::sync::{AtomicBool, Ordering};

/// Runs a foreign callback's body that may be called again after a panic: a
/// panic answers the fallback and counts one call. A callback whose owner
/// stops after one panic runs in a [`Fuse`] instead.
///
/// The payload is forgotten, never dropped, so the guard frees nothing on the
/// calling thread. The panic hook runs before the guard sees the panic, and the
/// default one writes to stderr; an app picks its own.
#[derive(Clone, Debug)]
pub struct PanicTally {
    panics: TallyWriter<Calls>,
}

impl PanicTally {
    /// A guard that counts each contained panic into `panics`.
    #[must_use]
    pub fn new(panics: TallyWriter<Calls>) -> Self {
        Self { panics }
    }

    /// Runs `body` and answers its value. If it panics, the payload is
    /// forgotten, one call is counted and `fallback` is answered.
    pub fn run<R>(&self, fallback: R, body: impl FnOnce() -> R) -> R {
        match catch_unwind(AssertUnwindSafe(body)) {
            Ok(value) => value,
            Err(payload) => {
                core::mem::forget(payload);
                self.panics.add(Calls::new(1));
                fallback
            }
        }
    }
}

/// Runs a foreign callback's body whose owner stops after one panic: the
/// first panic blows the fuse, and no later call runs its body. A callback
/// that may run again after a panic runs in a [`PanicTally`] instead.
///
/// The fuse records nothing: the call that blew it answers [`Fused::Blew`],
/// and the owner records the panic in its own order. The payload is
/// forgotten, never dropped.
#[derive(Debug, Default)]
pub struct Fuse {
    blown: AtomicBool,
}

/// What one [`Fuse::run`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "the call that blew the fuse is the one its owner records"]
pub enum Fused<R> {
    /// The body returned this value.
    Ran(R),
    /// The body panicked on this call, which blew the fuse.
    Blew,
    /// The fuse was already blown: the body did not run.
    Blown,
}

impl Fuse {
    /// A fuse that has not blown.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `body` unless the fuse is blown. A panic in it forgets the
    /// payload, blows the fuse and answers [`Fused::Blew`], exactly once per
    /// fuse; every later call answers [`Fused::Blown`] without running its
    /// body.
    pub fn run<R>(&self, body: impl FnOnce() -> R) -> Fused<R> {
        // `Relaxed`: the flag publishes nothing. A caller that hands the fuse
        // to another thread orders that handoff itself.
        if self.blown.load(Ordering::Relaxed) {
            return Fused::Blown;
        }
        match catch_unwind(AssertUnwindSafe(body)) {
            Ok(value) => Fused::Ran(value),
            Err(payload) => {
                core::mem::forget(payload);
                // One `Blew` per fuse: of two bodies that panicked side by
                // side, the one whose swap finds the fuse whole answers it.
                if self.blown.swap(true, Ordering::Relaxed) {
                    Fused::Blown
                } else {
                    Fused::Blew
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
