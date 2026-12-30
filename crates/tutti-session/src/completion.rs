//! One value that arrives later.

use std::cell::Cell;
use std::task::{Context, Poll};

use tutti_audio_device::web_time::Instant;

use crate::waitable::Waitable;
use crate::waiting::{TryWaitError, WaitTimeoutError};

/// Whether this runs in a web page, which has one thread.
pub(crate) const IS_WEB_PAGE: bool = cfg!(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics")
));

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
    if IS_WEB_PAGE {
        panic!("a web page cannot wait: {instead} instead");
    }
}

pub(crate) struct Completion<T>(Waitable<CompletionState<T>>);

enum CompletionState<T> {
    Waiting,
    Completed(T),
    Taken,
}

impl<T> Completion<T> {
    pub(crate) const fn new() -> Self {
        Self(Waitable::new(CompletionState::Waiting))
    }

    /// Sets the value. The first one stands: a later one is dropped.
    pub(crate) fn complete(&self, value: T) {
        self.0.update(|state| {
            let is_first = matches!(state, CompletionState::Waiting);
            if is_first {
                *state = CompletionState::Completed(value);
            }
            is_first
        });
    }

    pub(crate) fn is_complete(&self) -> bool {
        !matches!(*self.0.lock(), CompletionState::Waiting)
    }

    /// # Panics
    ///
    /// If the value has been taken, as any future may that is polled after its end.
    pub(crate) fn poll(&self, cx: &Context<'_>) -> Poll<T> {
        self.0.poll(cx, take_value)
    }

    /// Blocks until the value is there.
    ///
    /// # Panics
    ///
    /// If the value has been taken, or could never come.
    pub(crate) fn wait(&self) -> T {
        self.0.wait(take_value)
    }
}

impl<T, E> Completion<Result<T, E>> {
    /// Takes the result if it is there. It never blocks.
    pub(crate) fn try_wait(&self) -> Result<T, TryWaitError<E>> {
        match take_if_there(&mut self.0.lock()) {
            Poll::Pending => Err(TryWaitError::Pending),
            Poll::Ready(None) => Err(TryWaitError::Taken),
            Poll::Ready(Some(result)) => result.map_err(TryWaitError::Failed),
        }
    }

    /// Blocks until the result is there, until `deadline` at most, and takes it.
    ///
    /// # Panics
    ///
    /// If it has to block where a thread cannot.
    pub(crate) fn wait_until(&self, deadline: Option<Instant>) -> Result<T, WaitTimeoutError<E>> {
        match self.0.wait_until(deadline, take_if_there) {
            None => Err(WaitTimeoutError::Timeout),
            Some(None) => Err(WaitTimeoutError::Taken),
            Some(Some(result)) => result.map_err(WaitTimeoutError::Failed),
        }
    }
}

/// Takes the value if it is there, and finds `None` if it was taken before.
fn take_if_there<T>(state: &mut CompletionState<T>) -> Poll<Option<T>> {
    if matches!(state, CompletionState::Waiting) {
        return Poll::Pending;
    }
    match std::mem::replace(state, CompletionState::Taken) {
        CompletionState::Completed(value) => Poll::Ready(Some(value)),
        CompletionState::Waiting | CompletionState::Taken => Poll::Ready(None),
    }
}

/// As [`take_if_there`], for who may not ask for a value twice.
fn take_value<T>(state: &mut CompletionState<T>) -> Poll<T> {
    take_if_there(state).map(|value| value.expect("the result was given before"))
}
