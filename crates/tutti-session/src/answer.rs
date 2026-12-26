//! One value that arrives later.

use std::cell::Cell;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

thread_local! {
    static IS_FINDING_DEVICES: Cell<bool> = const { Cell::new(false) };
}

/// Runs `find`, the function of the app that finds the devices. It must not wait for a session.
pub(crate) fn while_finding_devices<R>(find: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IS_FINDING_DEVICES.set(self.0);
        }
    }
    let _reset = Reset(IS_FINDING_DEVICES.replace(true));
    find()
}

/// Panics if this thread looks for devices now. The session goes on only when that is done, so what
/// this is about to wait for would never come.
pub(crate) fn check_wait() {
    assert!(
        !IS_FINDING_DEVICES.get(),
        "the function that finds the devices cannot wait for the session"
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
