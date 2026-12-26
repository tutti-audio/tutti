//! One value that arrives later.

#[cfg(feature = "cpal")]
use std::cell::Cell;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

#[cfg(feature = "cpal")]
thread_local! {
    static CHOOSES_OUTPUT: Cell<bool> = const { Cell::new(false) };
}

/// Runs `choose`, the function of the app that chooses the output. It must not wait for a session.
#[cfg(feature = "cpal")]
pub(crate) fn while_choosing_output<R>(choose: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            CHOOSES_OUTPUT.set(self.0);
        }
    }
    let _reset = Reset(CHOOSES_OUTPUT.replace(true));
    choose()
}

/// Panics if this thread chooses the output now. The session goes on only when that is done, so what
/// this is about to wait for would never come.
pub(crate) fn check_wait() {
    #[cfg(feature = "cpal")]
    assert!(
        !CHOOSES_OUTPUT.get(),
        "the function that chooses the output cannot wait for the session"
    );
}

pub(crate) struct Answer<T> {
    state: Mutex<State<T>>,
    arrived: Condvar,
}

enum State<T> {
    Waiting(Option<Waker>),
    Arrived(T),
    Taken,
}

impl<T> Answer<T> {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State::Waiting(None)),
            arrived: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the value. The first one stands: a later one is dropped.
    pub(crate) fn set(&self, value: T) {
        let mut state = self.lock();
        let State::Waiting(waker) = &mut *state else {
            return;
        };
        let waker = waker.take();
        *state = State::Arrived(value);
        // An executor may run the task inside `wake`, so the lock is released first.
        drop(state);
        self.arrived.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn is_set(&self) -> bool {
        !matches!(*self.lock(), State::Waiting(_))
    }

    /// # Panics
    ///
    /// If the value has been taken, as any future may that is polled after its end.
    pub(crate) fn poll(&self, cx: &Context<'_>) -> Poll<T> {
        let mut state = self.lock();
        if let State::Waiting(waker) = &mut *state {
            check_wait();
            *waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(take(&mut state))
    }

    /// Blocks until the value is there.
    ///
    /// # Panics
    ///
    /// If the value has been taken, or could never come.
    pub(crate) fn wait(&self) -> T {
        let state = self.lock();
        if matches!(*state, State::Waiting(_)) {
            check_wait();
        }
        let mut state = self
            .arrived
            .wait_while(state, |state| matches!(state, State::Waiting(_)))
            .unwrap_or_else(PoisonError::into_inner);
        take(&mut state)
    }
}

fn take<T>(state: &mut State<T>) -> T {
    match std::mem::replace(state, State::Taken) {
        State::Arrived(value) => value,
        State::Waiting(_) | State::Taken => panic!("the future was polled after it finished"),
    }
}
