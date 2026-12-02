//! [`Queue`]: a bounded queue of any `Send` value that any number of threads
//! push to and pop from, over crossbeam's `ArrayQueue`.
//!
//! The storage is allocated once, by [`Queue::new`]; a push or a pop never
//! allocates, locks or waits. A push into a full queue is refused and the value
//! comes back: the queue counts nothing, so the caller that owns the fact counts
//! the loss in its own [`Counter`](crate::Counter) or [`Tally`](crate::Tally).
//!
//! Use [`ring()`] where one thread pushes and one pops: it is
//! cheaper and its ends are unwritable to duplicate. A `Queue` is for several
//! producers (a plugin's callbacks from its UI and audio threads) or several
//! takers.
//!
//! The protocol is crossbeam's, verified by its own suite; this crate adds
//! no atomics of its own here.

use std::sync::Arc;

use crossbeam_queue::ArrayQueue;

#[cfg(doc)]
use crate::ring::ring;
use crate::ring::{PushError, Returned};

/// A bounded multi-producer multi-consumer queue. A clone is another handle to
/// the same queue.
///
/// ```
/// use tutti_rt::{PushError, Queue};
///
/// let queue = Queue::new(1);
/// let other = queue.clone();
/// queue.push(1).unwrap();
/// let refused = other.push(2).unwrap_err();
/// assert_eq!((refused.error, refused.value), (PushError::Full, 2));
/// assert_eq!(other.pop(), Some(1));
/// ```
pub struct Queue<T> {
    /// Holds at least one slot: crossbeam refuses a capacity of zero.
    slots: Arc<ArrayQueue<T>>,
    /// What [`new`](Self::new) was given; zero makes every push refuse.
    capacity: usize,
}

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self {
        Self {
            slots: Arc::clone(&self.slots),
            capacity: self.capacity,
        }
    }
}

impl<T> std::fmt::Debug for Queue<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Queue")
            .field("len", &self.slots.len())
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl<T: Send> Queue<T> {
    /// A queue holding up to `capacity` values (zero holds none: every push is
    /// refused). Allocates; control side.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: Arc::new(ArrayQueue::new(capacity.max(1))),
            capacity,
        }
    }

    /// Queues `value`.
    ///
    /// # Errors
    ///
    /// A full queue refuses the value with [`PushError::Full`] and hands it
    /// back. The queue has no reading end to lose, so
    /// [`PushError::Disconnected`] is never returned.
    pub fn push(&self, value: T) -> Result<(), Returned<T>> {
        if self.capacity == 0 {
            return Err(Returned {
                error: PushError::Full,
                value,
            });
        }
        self.slots.push(value).map_err(|value| Returned {
            error: PushError::Full,
            value,
        })
    }

    /// Takes the oldest queued value, if any.
    pub fn pop(&self) -> Option<T> {
        self.slots.pop()
    }

    /// How many values are queued now: exact only while no other handle runs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether nothing is queued now.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// How many values the queue holds at most.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes_to_capacity_pop_in_fifo_order() {
        let queue = Queue::new(3);
        for i in 0..3 {
            assert!(queue.push(i).is_ok());
        }
        assert_eq!((queue.len(), queue.capacity()), (3, 3));
        assert_eq!(
            [queue.pop(), queue.pop(), queue.pop(), queue.pop()],
            [Some(0), Some(1), Some(2), None]
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn a_full_queue_returns_the_pushed_value_and_accepts_again_after_a_pop() {
        let queue = Queue::new(1);
        queue.push(String::from("kept")).unwrap();
        let refused = queue.push(String::from("back")).unwrap_err();
        assert_eq!(refused.error, PushError::Full);
        assert_eq!(refused.value, "back");
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop().as_deref(), Some("kept"));
        assert!(queue.push(String::from("again")).is_ok());
    }

    #[test]
    fn a_zero_capacity_queue_refuses_every_push() {
        let queue = Queue::new(0);
        let refused = queue.push(7).unwrap_err();
        assert_eq!((refused.error, refused.value), (PushError::Full, 7));
        assert_eq!((queue.len(), queue.capacity(), queue.pop()), (0, 0, None));
    }

    #[test]
    fn a_clone_shares_the_storage() {
        let queue = Queue::new(2);
        let clone = queue.clone();
        queue.push(1).unwrap();
        assert_eq!((clone.len(), clone.capacity()), (1, 2));
        assert_eq!(clone.pop(), Some(1));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn many_producers_lose_and_duplicate_nothing() {
        const PRODUCERS: usize = 4;
        const EACH: usize = 500;
        let queue = Queue::new(PRODUCERS * EACH);
        std::thread::scope(|scope| {
            for p in 0..PRODUCERS {
                let queue = queue.clone();
                scope.spawn(move || {
                    for k in 0..EACH {
                        queue.push(p * EACH + k).expect("sized for every push");
                    }
                });
            }
        });
        let mut seen = vec![false; PRODUCERS * EACH];
        let mut popped = 0;
        while let Some(item) = queue.pop() {
            assert!(!seen[item], "{item} popped twice");
            seen[item] = true;
            popped += 1;
        }
        assert_eq!(popped, PRODUCERS * EACH);
        assert!(seen.iter().all(|&s| s));
    }
}
