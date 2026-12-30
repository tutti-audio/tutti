//! A value that a thread or a task can wait for.

use std::sync::MutexGuard;
use std::sync::mpsc::RecvTimeoutError;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tutti_audio_device::web_time::Instant;

use tutti_rt_lock::{Condvar, Mutex};

use crate::completion::{assert_can_block, assert_can_wait};

/// A value behind a lock, with a thread or a task that waits until it changes.
///
/// One task waits at a time: the one that polled last.
pub(crate) struct Waitable<T> {
    value: Mutex<T>,
    changed: Condvar,
    /// The task that waits. It is stored while `value` is locked, so no change comes in between.
    waker: Mutex<Option<Waker>>,
}

impl<T> Waitable<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            value: Mutex::new(value),
            changed: Condvar::new(),
            waker: Mutex::new(None),
        }
    }

    /// Locks the value, to look at it. A change that somebody can wait for goes through
    /// [`update`](Self::update).
    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        self.value.lock()
    }

    /// Changes the value, and wakes who waits for it if `change` returns `true`.
    pub(crate) fn update(&self, change: impl FnOnce(&mut T) -> bool) {
        // The lock is released here: an executor may run the task in the wake, and that one looks
        // at the value.
        let must_wake = change(&mut self.lock());
        if !must_wake {
            return;
        }
        self.changed.notify_all();
        let waker = self.waker.lock().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Returns what `take_ready` finds in the value. If that is pending, the next change wakes the
    /// task of `cx`.
    ///
    /// # Panics
    ///
    /// If it is not ready, and this thread looks for devices.
    pub(crate) fn poll<R>(
        &self,
        cx: &Context<'_>,
        take_ready: impl FnOnce(&mut T) -> Poll<R>,
    ) -> Poll<R> {
        // What a waker does in a clone or a drop can be code of the app, so no lock is taken then.
        let waker = cx.waker().clone();
        let mut value = self.lock();
        if let Poll::Ready(ready) = take_ready(&mut value) {
            return Poll::Ready(ready);
        }
        assert_can_wait();
        let old_waker = self.waker.lock().replace(waker);
        drop(value);
        drop(old_waker);
        Poll::Pending
    }

    /// Blocks until `take_ready` finds something in the value.
    ///
    /// # Panics
    ///
    /// If it has to wait where a thread cannot.
    pub(crate) fn wait<R>(&self, mut take_ready: impl FnMut(&mut T) -> Poll<R>) -> R {
        let mut value = self.lock();
        loop {
            if let Poll::Ready(ready) = take_ready(&mut value) {
                return ready;
            }
            assert_can_block();
            value = self.changed.wait(value);
        }
    }

    /// Blocks until `take_ready` finds something in the value, for no longer than `timeout`.
    ///
    /// # Panics
    ///
    /// As [`wait`](Self::wait).
    pub(crate) fn wait_timeout<R>(
        &self,
        timeout: Duration,
        take_ready: impl FnMut(&mut T) -> Poll<R>,
    ) -> Option<R> {
        // A time that no clock can show is as good as no limit.
        self.wait_until(Instant::now().checked_add(timeout), take_ready)
    }

    /// Blocks until `take_ready` finds something in the value, until `deadline` at most, or for
    /// as long as it takes without one. It neither blocks nor panics once `deadline` has passed.
    ///
    /// # Panics
    ///
    /// As [`wait`](Self::wait).
    pub(crate) fn wait_until<R>(
        &self,
        deadline: Option<Instant>,
        mut take_ready: impl FnMut(&mut T) -> Poll<R>,
    ) -> Option<R> {
        let mut value = self.lock();
        loop {
            if let Poll::Ready(ready) = take_ready(&mut value) {
                return Some(ready);
            }
            let left = match deadline {
                Some(deadline) => {
                    let left = deadline.checked_duration_since(Instant::now());
                    Some(left.filter(|left| !left.is_zero())?)
                }
                None => None,
            };
            assert_can_block();
            value = match left {
                Some(left) => self.changed.wait_timeout(value, left).0,
                None => self.changed.wait(value),
            };
        }
    }

    /// As [`wait_timeout`](Self::wait_timeout), for one of many things: `take_next` finds `None`
    /// once no more come.
    ///
    /// # Panics
    ///
    /// As [`wait`](Self::wait).
    pub(crate) fn wait_next_timeout<R>(
        &self,
        timeout: Duration,
        take_next: impl FnMut(&mut T) -> Poll<Option<R>>,
    ) -> Result<R, RecvTimeoutError> {
        match self.wait_timeout(timeout, take_next) {
            Some(next) => next.ok_or(RecvTimeoutError::Disconnected),
            None => Err(RecvTimeoutError::Timeout),
        }
    }

    /// Forgets the task that waits.
    pub(crate) fn drop_waker(&self) {
        let waker = self.waker.lock().take();
        // As in `poll`.
        drop(waker);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::task::Wake;

    use super::*;

    /// A task that looks at the value when it is woken, and when it is dropped.
    struct LookingTask {
        value: Arc<Waitable<Option<i32>>>,
        /// For each look, whether the value was free.
        looks: Arc<Mutex<Vec<bool>>>,
    }

    impl LookingTask {
        fn look(&self) {
            let is_free = self.value.value.try_lock().is_some();
            self.looks.lock().push(is_free);
        }
    }

    impl Wake for LookingTask {
        fn wake(self: Arc<Self>) {
            self.look();
        }
    }

    impl Drop for LookingTask {
        fn drop(&mut self) {
            self.look();
        }
    }

    fn take(value: &mut Option<i32>) -> Poll<i32> {
        value.take().map_or(Poll::Pending, Poll::Ready)
    }

    #[test]
    fn code_of_a_task_never_runs_while_the_value_is_locked() {
        let value = Arc::new(Waitable::new(None));
        let looks = Arc::new(Mutex::new(Vec::new()));
        let poll = || {
            let task = LookingTask {
                value: Arc::clone(&value),
                looks: Arc::clone(&looks),
            };
            value.poll(&Context::from_waker(&Waker::from(Arc::new(task))), take)
        };
        assert_eq!(poll(), Poll::Pending);
        // The second task takes the place of the first, which is dropped.
        assert_eq!(poll(), Poll::Pending);
        assert_eq!(*looks.lock(), [true]);
        // The second is woken, and dropped then.
        value.update(|_| false);
        assert_eq!(looks.lock().len(), 1);
        value.update(|value| value.replace(7).is_none());
        assert_eq!(*looks.lock(), [true; 3]);
        assert_eq!(value.wait(take), 7);
        assert_eq!(poll(), Poll::Pending);
        value.drop_waker();
        assert_eq!(*looks.lock(), [true; 4]);
    }
}
