//! One value that arrives later.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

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
            *waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(take(&mut state))
    }

    /// Blocks until the value is there.
    ///
    /// # Panics
    ///
    /// If the value has been taken.
    pub(crate) fn wait(&self) -> T {
        let state = self.lock();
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
