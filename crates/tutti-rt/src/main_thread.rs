//! [`MainThread`]: which thread currently plays a plugin's main thread, readable
//! from any thread.

use std::hash::{Hash, Hasher};
use tutti_platform::MainThreadMarker;

use crate::sync::{AtomicU64, Ordering, ThreadId, current};

/// The thread a [`MainThreadMarker`] was last held on, as one atomic word.
///
/// A marker proves the holder is on the main thread but cannot be shared, so a
/// callback that arrives on any thread asks this cell instead whether it is on
/// the main thread. [`is_current`](Self::is_current) is one load of a hash and
/// one hash of the caller's id: it never locks, waits or allocates, so the audio
/// thread may ask. The cell is a single word, so a reader sees a whole value
/// and needs no fence: nothing else is published through it.
///
/// An embedder's main thread need not be the OS's, and a plugin may move to
/// another marker-holding thread, so [`rehome`](Self::rehome) moves the cell.
///
/// ```
/// use tutti_rt::MainThread;
///
/// // SAFETY: a doctest stands the calling thread in for the main thread.
/// # let marker = unsafe { tutti_platform::MainThreadMarker::new_unchecked() };
/// let main = MainThread::new(marker);
/// assert!(main.is_current());
/// std::thread::scope(|s| {
///     s.spawn(|| assert!(!main.is_current()));
/// });
/// ```
#[derive(Debug)]
pub struct MainThread {
    home: AtomicU64,
}

impl MainThread {
    /// A cell homed on the calling thread, which the marker proves is the main
    /// thread.
    #[must_use]
    pub fn new(_main: MainThreadMarker) -> Self {
        Self {
            home: AtomicU64::new(current_hash()),
        }
    }

    /// Whether the calling thread is the one the cell is homed on.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.home.load(Ordering::Acquire) == current_hash()
    }

    /// Homes the cell on the calling thread, which the marker proves is the
    /// main thread now.
    pub fn rehome(&self, _main: MainThreadMarker) {
        self.home.store(current_hash(), Ordering::Release);
    }
}

/// A hash of the calling thread's id, never 0.
fn current_hash() -> u64 {
    let id: ThreadId = current().id();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish().max(1)
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn marker() -> MainThreadMarker {
        // SAFETY: the test thread stands in for the main thread.
        unsafe { MainThreadMarker::new_unchecked() }
    }

    /// The cell answers true only on the thread it is homed on, and `rehome`
    /// moves the answer to the calling thread.
    #[test]
    fn is_current_follows_the_thread_it_was_homed_on() {
        let cell = MainThread::new(marker());
        assert!(cell.is_current());
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(!cell.is_current());
                cell.rehome(marker());
                assert!(cell.is_current());
            });
        });
        assert!(!cell.is_current());
    }
}
