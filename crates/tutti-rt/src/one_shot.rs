//! [`OneShot`]: a word a setup publishes once, after the setup it vouches for.

use crate::sync::{AtomicU64, Ordering};

/// A word that is zero until one side publishes it, and that vouches for every
/// store made before it: the last write of a setup, such as the magic of a
/// shared header whose other fields were stored first.
///
/// The setup's own fields are the caller's: atomics (or memory every access to
/// which is atomic), stored and loaded `Relaxed` around the calls below. The
/// ordering, stated once:
///
/// - [`publish`](Self::publish) stores with `Release` and [`get`](Self::get)
///   loads with `Acquire`. A reader that gets the word sees every store made
///   before the publish.
///
/// A reader that finds the word unset knows nothing of the setup. The word is
/// published once: a second publish replaces the first, and a reader that saw
/// the first sees only the first's setup.
///
/// All zero bytes is an unset word. The model in `tests/one_shot_loom.rs` runs
/// this code and fails when either ordering is weakened.
///
/// ```
/// use tutti_rt::OneShot;
///
/// let word = OneShot::new();
/// assert_eq!(word.get(), None);
/// word.publish(7);
/// assert_eq!(word.get(), Some(7));
/// ```
#[derive(Debug)]
#[repr(transparent)]
pub struct OneShot(AtomicU64);

impl OneShot {
    /// An unset word.
    #[must_use]
    pub fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Publishes `word`, with every store made before this call.
    ///
    /// # Panics
    ///
    /// When `word` is 0, which reads as unset.
    #[inline]
    pub fn publish(&self, word: u64) {
        assert!(word != 0, "OneShot::publish: 0 is the unset word");
        self.0.store(word, Ordering::Release);
    }

    /// The published word, loaded `Acquire`, or `None` while it is unset. Once
    /// it is `Some`, the stores made before its publish are visible.
    #[inline]
    #[must_use]
    pub fn get(&self) -> Option<u64> {
        match self.0.load(Ordering::Acquire) {
            0 => None,
            word => Some(word),
        }
    }
}

impl Default for OneShot {
    /// Unset.
    fn default() -> Self {
        Self::new()
    }
}
