//! One value that arrives later.

use std::cell::Cell;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

thread_local! {
    static IS_FINDING_DEVICES: Cell<bool> = const { Cell::new(false) };
}

/// Runs `find`, the function of the app that finds the devices. It must not wait for a session.
pub(crate) fn while_finding_devices<R>(find: impl FnOnce() -> R) -> R {
    struct ResetOnDrop(bool);
    impl Drop for ResetOnDrop {
        fn drop(&mut self) {
            IS_FINDING_DEVICES.set(self.0);
        }
    }
    let _reset_on_drop = ResetOnDrop(IS_FINDING_DEVICES.replace(true));
    find()
}

/// Panics if this thread looks for devices now. The session goes on only when that is done, so what
/// this is about to wait for would never come.
pub(crate) fn assert_can_wait() {
    assert!(
        !IS_FINDING_DEVICES.get(),
        "the function that finds the devices cannot wait for the session"
    );
}

/// Panics where a thread cannot be blocked until the session has done something.
pub(crate) fn assert_can_block() {
    assert_can_wait();
    assert_not_in_page("use the future or the stream");
}

/// Panics in a web page, which has one thread, and says what to do `instead`.
pub(crate) fn assert_not_in_page(instead: &str) {
    if cfg!(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics")
    )) {
        panic!("a web page cannot wait: {instead} instead");
    }
}

pub(crate) struct Completion<T> {
    state: Mutex<CompletionState<T>>,
    completed: Condvar,
}

enum CompletionState<T> {
    Waiting(Option<Waker>),
    Completed(T),
    Taken,
}

impl<T> Completion<T> {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(CompletionState::Waiting(None)),
            completed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CompletionState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the value. The first one stands: a later one is dropped.
    pub(crate) fn complete(&self, value: T) {
        let mut state = self.lock();
        let CompletionState::Waiting(waker) = &mut *state else {
            return;
        };
        let waker = waker.take();
        *state = CompletionState::Completed(value);
        // An executor may run the task inside `wake`, so the lock is released first.
        drop(state);
        self.completed.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        !matches!(*self.lock(), CompletionState::Waiting(_))
    }

    /// # Panics
    ///
    /// If the value has been taken, as any future may that is polled after its end.
    pub(crate) fn poll(&self, cx: &Context<'_>) -> Poll<T> {
        let mut state = self.lock();
        if let CompletionState::Waiting(waker) = &mut *state {
            assert_can_wait();
            *waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(take_value(&mut state))
    }

    /// Blocks until the value is there.
    ///
    /// # Panics
    ///
    /// If the value has been taken, or could never come.
    pub(crate) fn wait(&self) -> T {
        let state = self.lock();
        if matches!(*state, CompletionState::Waiting(_)) {
            assert_can_block();
        }
        let mut state = self
            .completed
            .wait_while(state, |state| matches!(state, CompletionState::Waiting(_)))
            .unwrap_or_else(PoisonError::into_inner);
        take_value(&mut state)
    }
}

fn take_value<T>(state: &mut CompletionState<T>) -> T {
    match std::mem::replace(state, CompletionState::Taken) {
        CompletionState::Completed(value) => value,
        CompletionState::Waiting(_) | CompletionState::Taken => {
            panic!("the future was polled after it finished")
        }
    }
}
