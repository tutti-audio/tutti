//! The one shape of a C callback that carries a state pointer.

use std::os::raw::c_void;

use tutti_rt::PanicTally;

/// A state a C callback's `refcon` points at: it names the guard the callback's
/// body runs in.
pub(crate) trait Guarded {
    /// The guard that contains a panic in a callback on this state.
    fn panics(&self) -> &PanicTally;
}

/// Runs `f` on the `S` behind `refcon`, under the state's [`PanicTally`].
///
/// A null `refcon` answers `null_answer`; a panic in `f` answers `panic_answer`.
///
/// # Safety
/// `refcon` is null or points at a live `S` that nothing else mutates for the
/// call. Registrations uphold it by withdrawing the callback before the state
/// is freed.
pub(crate) unsafe fn with_state<S: Guarded, R>(
    refcon: *mut c_void,
    null_answer: R,
    panic_answer: R,
    f: impl FnOnce(&S) -> R,
) -> R {
    if refcon.is_null() {
        return null_answer;
    }
    // SAFETY: non-null, and live and unaliased for the call by the contract.
    let state = unsafe { &*refcon.cast::<S>() };
    state.panics().run(panic_answer, || f(state))
}

/// As [`with_state`], for a state the callback mutates.
///
/// # Safety
/// As [`with_state`], and no other reference to the `S` exists for the call.
pub(crate) unsafe fn with_state_mut<S: Guarded, R>(
    refcon: *mut c_void,
    null_answer: R,
    panic_answer: R,
    f: impl FnOnce(&mut S) -> R,
) -> R {
    if refcon.is_null() {
        return null_answer;
    }
    // SAFETY: non-null, and live and exclusive for the call by the contract.
    let state = unsafe { &mut *refcon.cast::<S>() };
    // Cloned out of the state, so the body can borrow all of it mutably: one
    // shared count taken and released, no allocation.
    let panics = state.panics().clone();
    panics.run(panic_answer, || f(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state of one number and its guard.
    struct Probe(u32, PanicTally);

    impl Guarded for Probe {
        fn panics(&self) -> &PanicTally {
            &self.1
        }
    }

    /// A panic in the body is contained, answers the panic value, and counts
    /// once on the state's own guard.
    #[test]
    fn a_panic_in_the_body_is_contained_and_counted() {
        let panicked = tutti_rt::tally::<tutti_units::Calls>();
        let mut state = Probe(1, PanicTally::new(panicked.writer()));
        let refcon = (&mut state as *mut Probe).cast::<c_void>();
        // SAFETY: `refcon` is a live `Probe` on this stack.
        let answer = unsafe { with_state::<Probe, i32>(refcon, -1, 7, |_| panic!("callback bug")) };
        assert_eq!(answer, 7);
        assert_eq!(panicked.get().get(), 1);
        // SAFETY: as above, exclusive for the call.
        let answer =
            unsafe { with_state_mut::<Probe, i32>(refcon, -1, 7, |_| panic!("callback bug")) };
        assert_eq!(answer, 7);
        assert_eq!(panicked.get().get(), 2);
    }

    /// The state reaches the body, and a null pointer never does.
    #[test]
    fn the_state_is_recovered_and_null_is_refused() {
        let mut state = Probe(41, tutti_fixtures::panic_tally());
        let refcon = (&mut state as *mut Probe).cast::<c_void>();
        // SAFETY: `refcon` is a live `Probe` on this stack.
        let seen = unsafe { with_state::<Probe, i32>(refcon, -1, 7, |s| s.0 as i32) };
        assert_eq!(seen, 41);
        // SAFETY: exclusive for the call.
        unsafe {
            with_state_mut::<Probe, i32>(refcon, -1, 7, |s| {
                s.0 += 1;
                0
            })
        };
        assert_eq!(state.0, 42);
        // SAFETY: null is allowed.
        let null =
            unsafe { with_state::<Probe, i32>(std::ptr::null_mut(), -1, 7, |_| unreachable!()) };
        assert_eq!(null, -1);
    }
}
