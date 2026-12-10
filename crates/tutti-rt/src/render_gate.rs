//! [`RenderGate`]: whether a plugin's renders are admitted, and how many are
//! in flight, in one word, so the control side that opens or closes the plugin
//! has the render side's answer without a lock.
//!
//! The lifecycle around the renders: an OS-level initialise and uninitialise
//! that renders must not overlap, and a hold that keeps the plugin closed while
//! the control side frees what a render reads.
//!
//! # The states
//!
//! [`GateState`]: `Closed` (initial), `Opening`, `Open`, `Closing`, `Held`.
//! Renders are admitted only in `Open`.
//!
//! ```text
//! Closed --begin_open--> Opening --finish--> Open --close--> Closing --finish--> Closed
//!    |  ^                    |                 ^                |
//!    |  +------- drop -------+                 +----- drop -----+
//!    +--hold_closed--> Held --drop--> Closed
//! ```
//!
//! # The word
//!
//! A `u64`: the state in the low three bits, the number of admitted renders
//! (plus any refused `enter` not yet undone) above them. Every change is one
//! read-modify-write on the word.
//!
//! - **Render side:** [`enter`](RenderGate::enter) is a `fetch_add` of one
//!   count (`Acquire`); the state is read from the value it returned. In
//!   `Open` the render is admitted and its guard's drop is a `Release`
//!   `fetch_sub`. Otherwise `enter` undoes its add with a `Relaxed`
//!   `fetch_sub` and returns `None`, as a refused shared claim
//!   of an [`AudioThreadCell`](crate::AudioThreadCell) does. Wait-free; never locks or
//!   allocates.
//! - **Any thread:** [`in_flight`](RenderGate::in_flight) is an `Acquire` load
//!   of the word: whether the count is nonzero, in any state.
//! - **Control side:** [`begin_open`](RenderGate::begin_open),
//!   [`close`](RenderGate::close) and [`hold_closed`](RenderGate::hold_closed)
//!   are compare-exchanges (`AcqRel`) of the state bits that carry the count
//!   along, retried when a render's add or undo moved it. The holder of
//!   a [`Transition`] (in `Opening`, `Closing` or `Held`) owns the state bits, so its finish and its
//!   revert are one `fetch_add` of the difference of the two states
//!   (`Release`): they need no zero count, and keep a refused `enter`'s add that
//!   is not yet undone.
//!
//! # Why no fence
//!
//! The admission and the count are one word, so no `SeqCst` fence is needed:
//! `close`'s compare-exchange and an `enter`'s add are ordered in that
//! word's modification order: an `enter` before the close is counted in what
//! the close waits for, one after it reads `Closing` and is refused. No
//! render is admitted after `close` has changed the state, and none that was
//! admitted before is missed.
//!
//! # Waiting
//!
//! `close` waits on the control thread until the count reads zero (`Acquire`,
//! so every admitted render's work is ordered before what the caller does
//! next). A render lasts at most one block, so it backs off:
//! a spin, then yields, then sleeps of at most a millisecond, up to a fixed
//! ceiling (see [`RenderGate::close`], "Panics"). The ceiling counts steps and
//! reads no clock.
//!
//! The render's drop stays one `fetch_sub`: waking a parked waiter would need an
//! unparker per gate, and a wait is rare and short, so polling costs the audio
//! side nothing and the control side a bounded latency.
//!
//! A leaked guard keeps the count above zero for good, and a render that
//! never ends does the same: past the ceiling `close` panics, naming the gate,
//! with the gate left `Closing` for the panic's unwind to revert. It never
//! spins without bound.
//!
//! The model in `tests/render_gate_loom.rs` runs this code, `enter`, `close`
//! and `in_flight` included.

use crate::sync::{AtomicU64, Ordering};

use crate::RtScope;
use crate::backoff::Backoff;

const CLOSED: u64 = 0;
const OPENING: u64 = 1;
const OPEN: u64 = 2;
const CLOSING: u64 = 3;
const HELD: u64 = 4;
/// The state bits.
const STATE: u64 = 0b111;
/// One render in the count.
const ONE: u64 = 1 << 3;
/// The backoff steps `close` waits for the admitted renders before it panics
/// (the figure is on [`RenderGate::close`], "Panics"). A `Backoff` takes 64
/// spin steps and 128 yield steps, then sleeps of 32, 64, 128, 256 and 512 us
/// (992 us over 5 steps), then 1 ms per step: 192 + 5 + about 9,999
/// one-millisecond steps reach the ten-second floor, and the ceiling clears it
/// with margin.
#[cfg(not(loom))]
const MAX_SNOOZES: u32 = 10_200;
/// Under `loom` the ceiling is 100,000 steps, each a model-thread yield; a
/// render the model lets finish does so well inside this.
#[cfg(loom)]
const MAX_SNOOZES: u32 = 100_000;

/// Where a [`RenderGate`] is in its lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GateState {
    /// Shut; renders are refused. The initial state.
    Closed,
    /// Being opened ([`RenderGate::begin_open`]); renders are refused.
    Opening,
    /// Renders are admitted.
    Open,
    /// Being closed ([`RenderGate::close`]); renders are refused.
    Closing,
    /// Shut and kept so ([`RenderGate::hold_closed`]); renders and opens are refused.
    Held,
}

/// A plugin's render admission and lifecycle. See the module docs
/// (`src/render_gate.rs`).
#[derive(Debug)]
pub struct RenderGate {
    word: AtomicU64,
}

impl Default for RenderGate {
    fn default() -> Self {
        Self::new()
    }
}

/// A render admitted until it drops ([`RenderGate::enter`]).
#[derive(Debug)]
#[must_use = "the render is counted in flight only while the guard is held"]
pub struct GateGuard<'a>(&'a RenderGate);

/// The gate while its state bits belong to the control side: opening
/// ([`RenderGate::begin_open`]), closing ([`RenderGate::close`]) or held
/// closed ([`RenderGate::hold_closed`]).
///
/// Dropped, it reverts the gate: an opening goes back to `Closed`, a closing
/// back to `Open`, a hold to `Closed`. [`finish`](Self::finish) takes the gate
/// to the state the transition was heading for: `Open` after an opening,
/// `Closed` after a closing; a hold has nowhere further to go, so its finish
/// is its drop.
#[derive(Debug)]
#[must_use = "dropping an unfinished Transition puts the gate back"]
pub struct Transition<'a> {
    gate: &'a RenderGate,
    /// The state this guard owns.
    held: u64,
    /// The state the drop moves the gate to.
    to: u64,
    /// The state [`finish`](Self::finish) moves the gate to.
    finished: u64,
}

impl RenderGate {
    /// A closed gate with no render in flight.
    #[must_use]
    pub fn new() -> Self {
        Self {
            word: AtomicU64::new(CLOSED),
        }
    }

    /// Admits a render until the guard drops, or `None` unless the gate is
    /// `Open`. Wait-free; never locks or allocates.
    pub fn enter(&self) -> Option<GateGuard<'_>> {
        let prev = self.word.fetch_add(ONE, Ordering::Acquire);
        if prev & STATE == OPEN {
            return Some(GateGuard(self));
        }
        self.word.fetch_sub(ONE, Ordering::Relaxed);
        None
    }

    /// `Closed` to `Opening`; `None` in any other state (including `Held`).
    /// Finish it once the plugin is initialised.
    pub fn begin_open(&self) -> Option<Transition<'_>> {
        self.acquire(CLOSED, OPENING)
            .then(|| Transition::new(self, OPENING, CLOSED, OPEN))
    }

    /// `Open` to `Closing` at once, so every later [`enter`](Self::enter) is
    /// refused, then waits until the renders already admitted have dropped.
    /// Returns `None` only when the gate is not `Open`; renders never refuse
    /// it. Control side: it waits (module docs, "Waiting"). Uninitialise the
    /// plugin after it returns, then finish. Dropped unfinished, the guard
    /// reopens the gate, so leave the plugin renderable before dropping it.
    ///
    /// # Panics
    /// When a render is still admitted after its wait ceiling (10,200 backoff
    /// steps, at least ten seconds of sleeps): a
    /// leaked [`GateGuard`], a render that never returns, or a call from a
    /// render or from a thread that holds a guard. In a debug build, also when
    /// called inside an [`RtScope`], unless the thread is already unwinding
    /// (a first panic is not turned into an abort).
    pub fn close(&self) -> Option<Transition<'_>> {
        self.close_within(MAX_SNOOZES)
    }

    /// [`close`](Self::close) with a ceiling of `steps` backoff steps.
    fn close_within(&self, steps: u32) -> Option<Transition<'_>> {
        if !self.acquire(OPEN, CLOSING) {
            return None;
        }
        let closing = Transition::new(self, CLOSING, OPEN, CLOSED);
        let outside = !RtScope::is_inside() || std::thread::panicking();
        debug_assert!(outside, "RenderGate::close waits: control thread only");
        let mut backoff = Backoff::new();
        for _ in 0..steps {
            if !self.in_flight() {
                return Some(closing);
            }
            backoff.snooze();
        }
        panic!(
            "RenderGate::close: a render stayed admitted (a leaked GateGuard or a render that never returns)"
        );
    }

    /// `Closed` to `Held`: [`begin_open`](Self::begin_open) refuses until the
    /// guard drops. `None` in any other state.
    pub fn hold_closed(&self) -> Option<Transition<'_>> {
        self.acquire(CLOSED, HELD)
            .then(|| Transition::new(self, HELD, CLOSED, CLOSED))
    }

    /// Whether some render of this gate is in flight: the count above the
    /// state bits is nonzero, in any state. A render admitted before a
    /// [`close`](Self::close) still counts while the gate is `Closing`.
    /// Wait-free (one `Acquire` load).
    ///
    /// The read means "some render of this gate is in flight", never "this
    /// thread is in it". It over-reads twice: a render on another thread
    /// counts, and a refused [`enter`](Self::enter)'s add counts until it is
    /// undone, so a gate that is not `Open` can read `true` for that moment.
    /// It never under-reads: a thread that holds a [`GateGuard`] reads `true`.
    #[must_use]
    pub fn in_flight(&self) -> bool {
        self.word.load(Ordering::Acquire) >> 3 != 0
    }

    /// The state now; it can have changed by the time it is read.
    #[must_use]
    pub fn state(&self) -> GateState {
        match self.word.load(Ordering::Acquire) & STATE {
            CLOSED => GateState::Closed,
            OPENING => GateState::Opening,
            OPEN => GateState::Open,
            CLOSING => GateState::Closing,
            _ => GateState::Held,
        }
    }

    /// Moves the state bits from `from` to `to`, keeping the count; `false`
    /// when the state is not `from`.
    fn acquire(&self, from: u64, to: u64) -> bool {
        let mut cur = self.word.load(Ordering::Relaxed);
        loop {
            if cur & STATE != from {
                return false;
            }
            match self.word.compare_exchange(
                cur,
                cur - from + to,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => cur = now,
            }
        }
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        self.0.word.fetch_sub(ONE, Ordering::Release);
    }
}

impl<'a> Transition<'a> {
    fn new(gate: &'a RenderGate, held: u64, to: u64, finished: u64) -> Self {
        Self {
            gate,
            held,
            to,
            finished,
        }
    }

    /// The transition completed: the gate goes `Open` after
    /// [`begin_open`](RenderGate::begin_open) (the plugin is initialised) and
    /// `Closed` after [`close`](RenderGate::close) (it is uninitialised). After
    /// [`hold_closed`](RenderGate::hold_closed) it is the same as dropping.
    pub fn finish(mut self) {
        self.to = self.finished;
    }
}

impl Drop for Transition<'_> {
    fn drop(&mut self) {
        // The holder owns the state bits, so the difference lands them on
        // `to` whatever the count is doing.
        let prev = self
            .gate
            .word
            .fetch_add(self.to.wrapping_sub(self.held), Ordering::Release);
        debug_assert_eq!(prev & STATE, self.held, "only the holder moves the state");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **The wait ceiling waits at least ten seconds**: the sleeps of the
    /// backoff steps up to `MAX_SNOOZES` sum to ten seconds or more.
    #[cfg(not(loom))]
    #[test]
    fn the_ceiling_waits_at_least_ten_seconds() {
        let slept: std::time::Duration =
            (0..MAX_SNOOZES).filter_map(crate::backoff::sleep_at).sum();
        assert!(slept >= std::time::Duration::from_secs(10), "{slept:?}");
    }

    fn open() -> RenderGate {
        let gate = RenderGate::new();
        gate.begin_open().expect("closed").finish();
        gate
    }

    /// **A render is admitted only while Open**: Closed, Opening, Closing and Held refuse.
    #[test]
    fn renders_are_admitted_only_when_open() {
        let gate = RenderGate::new();
        assert!(gate.enter().is_none(), "closed");
        let opening = gate.begin_open().expect("closed");
        assert_eq!(gate.state(), GateState::Opening);
        assert!(gate.enter().is_none(), "opening");
        opening.finish();
        assert_eq!(gate.state(), GateState::Open);
        drop(gate.enter().expect("open"));
        let closing = gate.close().expect("open");
        assert_eq!(gate.state(), GateState::Closing);
        assert!(gate.enter().is_none(), "closing");
        closing.finish();
        assert_eq!(gate.state(), GateState::Closed);
        let held = gate.hold_closed().expect("closed");
        assert!(gate.enter().is_none(), "held");
        drop(held);
    }

    /// **A failed initialise reverts**: an unfinished `Opening` leaves the gate Closed.
    #[test]
    fn an_unfinished_opening_reverts_to_closed() {
        let gate = RenderGate::new();
        drop(gate.begin_open().expect("closed"));
        assert_eq!(gate.state(), GateState::Closed);
        assert!(gate.begin_open().is_some());
    }

    /// **A failed uninitialise reverts**: an unfinished `Closing` leaves the gate Open.
    #[test]
    fn an_unfinished_closing_reverts_to_open() {
        let gate = open();
        drop(gate.close().expect("open"));
        assert_eq!(gate.state(), GateState::Open);
        assert!(gate.enter().is_some());
    }

    /// **Finishing a hold is dropping it**: the gate goes back to `Closed`.
    #[test]
    fn finishing_a_held_gate_is_dropping_it() {
        let gate = RenderGate::new();
        gate.hold_closed().expect("closed").finish();
        assert_eq!(gate.state(), GateState::Closed);
        assert!(gate.begin_open().is_some());
    }

    /// **A transition from the wrong state is refused**, and refusals change nothing.
    #[test]
    fn transitions_from_the_wrong_state_are_refused() {
        let gate = RenderGate::new();
        assert!(gate.close().is_none(), "closed");
        let opening = gate.begin_open().expect("closed");
        assert!(gate.begin_open().is_none());
        assert!(gate.hold_closed().is_none());
        assert!(gate.close().is_none());
        opening.finish();
        assert!(gate.begin_open().is_none(), "open");
        assert!(gate.hold_closed().is_none(), "open");
        assert_eq!(gate.state(), GateState::Open);
    }

    /// **A held gate refuses to open** until the hold drops.
    #[test]
    fn a_held_gate_refuses_begin_open() {
        let gate = RenderGate::new();
        let held = gate.hold_closed().expect("closed");
        assert_eq!(gate.state(), GateState::Held);
        assert!(gate.begin_open().is_none());
        assert!(gate.hold_closed().is_none());
        drop(held);
        assert_eq!(gate.state(), GateState::Closed);
        assert!(gate.begin_open().is_some());
    }

    /// **`close` returns only once the admitted renders have dropped**, and
    /// the count never leaks a refused enter.
    #[test]
    fn close_waits_for_the_admitted_render() {
        let gate = open();
        let guard = gate.enter().expect("open");
        let waited = std::thread::scope(|s| {
            let closer = s.spawn(|| gate.close().map(|c| c.finish()));
            while gate.state() != GateState::Closing {
                std::thread::yield_now();
            }
            assert!(gate.enter().is_none());
            assert!(!closer.is_finished(), "a render is still in flight");
            drop(guard);
            closer.join().expect("closer")
        });
        assert!(waited.is_some());
        assert_eq!(gate.state(), GateState::Closed);
        gate.begin_open().expect("count is zero again").finish();
        assert!(
            gate.close().is_some(),
            "no refused enter left a count behind"
        );
    }

    /// **`in_flight` is true exactly while a guard is held**, in `Open` and in `Closing`.
    /// Spec: tutti.transport.au#1
    #[test]
    fn in_flight_reads_a_held_guard_in_any_state() {
        let gate = open();
        assert!(!gate.in_flight(), "idle");
        let guard = gate.enter().expect("open");
        assert!(gate.in_flight(), "held");
        drop(guard);
        assert!(!gate.in_flight(), "dropped");
        let guard = gate.enter().expect("open");
        std::thread::scope(|s| {
            let closer = s.spawn(|| gate.close().map(|c| c.finish()));
            while gate.state() != GateState::Closing {
                std::thread::yield_now();
            }
            assert!(gate.in_flight(), "an admitted render counts while Closing");
            drop(guard);
            closer.join().expect("closer");
        });
        assert!(!gate.in_flight(), "closed and idle");
    }

    /// **A leaked guard is a named panic, not a hang**: `close_within` gives up
    /// after its step ceiling on a render that never drops, and the unwind's
    /// dropped transition reopens the gate.
    #[test]
    fn close_gives_up_on_a_leaked_guard_and_the_unwind_reopens() {
        let gate = open();
        let leaked = gate.enter().expect("open");
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = gate.close_within(8);
        }));
        let message =
            tutti_platform::panic_message(unwound.expect_err("the ceiling is a panic").as_ref());
        assert!(message.contains("a render stayed admitted"), "{message}");
        assert_eq!(gate.state(), GateState::Open);
        drop(leaked);
        assert!(gate.enter().is_some(), "the reopened gate admits renders");
    }

    /// **A close during an unwind inside a scope is no second panic**: the
    /// scope assertion yields to the first panic, and the gate ends Closed.
    #[test]
    fn close_while_unwinding_inside_a_scope_does_not_double_panic() {
        struct CloseOnDrop<'a>(&'a RenderGate);
        impl Drop for CloseOnDrop<'_> {
            fn drop(&mut self) {
                if let Some(closing) = self.0.close() {
                    closing.finish();
                }
            }
        }
        let gate = open();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = RtScope::enter();
            let _close = CloseOnDrop(&gate);
            panic!("first panic");
        }));
        assert!(unwound.is_err());
        assert_eq!(gate.state(), GateState::Closed);
    }
}
