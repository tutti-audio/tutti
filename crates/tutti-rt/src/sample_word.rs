//! [`SampleWord`]: a float format's atomic word, and a run of samples copied
//! through those words.

use crate::sync::{AtomicU32, AtomicU64, Ordering};
use tutti_buffers::Float;

mod sealed {
    /// Keeps [`SampleWord`](super::SampleWord) to the two float formats.
    pub trait Sealed {}
}

/// A [`Float`] format with an atomic word of its own width: `f32` is an
/// [`AtomicU32`] holding its bits, `f64` an [`AtomicU64`].
///
/// Memory another process writes while this one reads (a shared slab's samples)
/// is accessed only through these words, each sample whole and at one size on
/// both sides, so a copy that overlaps the peer's is no data race and yields,
/// per sample, a value one side stored. [`load_samples`] and [`store_samples`]
/// are the copies, `Relaxed`: the ordering that says which block the samples
/// belong to is the caller's ([`BlockSeq`](crate::BlockSeq)).
///
/// `Word` has the size and alignment of `Self` (checked where a view is cast to
/// it), so a run of samples in memory is a run of words.
///
/// ```
/// use tutti_rt::{SampleWord, load_samples, store_samples};
/// use std::sync::atomic::AtomicU32;
///
/// let cells = [AtomicU32::new(0), AtomicU32::new(0)];
/// store_samples(&cells, &[0.5f32, -1.0]);
/// let mut back = [0.0f32; 2];
/// load_samples(&cells, &mut back);
/// assert_eq!(back, [0.5, -1.0]);
/// ```
pub trait SampleWord: Float + sealed::Sealed {
    /// The atomic word one sample occupies.
    type Word: core::fmt::Debug + Send + Sync;

    /// The sample the word holds, a `Relaxed` load.
    fn load(word: &Self::Word) -> Self;

    /// Stores the sample in the word, a `Relaxed` store.
    fn store(word: &Self::Word, sample: Self);
}

impl sealed::Sealed for f32 {}
impl sealed::Sealed for f64 {}

impl SampleWord for f32 {
    type Word = AtomicU32;

    #[inline]
    fn load(word: &AtomicU32) -> Self {
        Self::from_bits(word.load(Ordering::Relaxed))
    }

    #[inline]
    fn store(word: &AtomicU32, sample: Self) {
        word.store(sample.to_bits(), Ordering::Relaxed);
    }
}

impl SampleWord for f64 {
    type Word = AtomicU64;

    #[inline]
    fn load(word: &AtomicU64) -> Self {
        Self::from_bits(word.load(Ordering::Relaxed))
    }

    #[inline]
    fn store(word: &AtomicU64, sample: Self) {
        word.store(sample.to_bits(), Ordering::Relaxed);
    }
}

/// Copies the words into `dst`, one `Relaxed` load per sample: the first
/// `dst.len().min(src.len())` of them.
#[inline]
pub fn load_samples<T: SampleWord>(src: &[T::Word], dst: &mut [T]) {
    for (sample, word) in dst.iter_mut().zip(src) {
        *sample = T::load(word);
    }
}

/// Copies `src` into the words, one `Relaxed` store per sample: the first
/// `dst.len().min(src.len())` of them.
#[inline]
pub fn store_samples<T: SampleWord>(dst: &[T::Word], src: &[T]) {
    for (word, sample) in dst.iter().zip(src) {
        T::store(word, *sample);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    /// A store then a load returns the very bits, a NaN payload and a negative
    /// zero included, at either width.
    fn round_trips_bits<T: SampleWord>(samples: &[T], same_bits: impl Fn(T, T) -> bool)
    where
        T::Word: Default,
    {
        let cells: Vec<T::Word> = samples.iter().map(|_| T::Word::default()).collect();
        store_samples(&cells, samples);
        let mut back = vec![T::default(); samples.len()];
        load_samples(&cells, &mut back);
        for (a, b) in samples.iter().zip(&back) {
            assert!(same_bits(*a, *b), "a sample changed bits");
        }
    }

    #[test]
    fn an_f32_run_round_trips_its_bits() {
        let nan = f32::from_bits(0x7fc0_1234);
        round_trips_bits(&[nan, -0.0f32, 1.5, f32::MIN_POSITIVE / 2.0], |a, b| {
            a.to_bits() == b.to_bits()
        });
    }

    #[test]
    fn an_f64_run_round_trips_its_bits() {
        let nan = f64::from_bits(0x7ff8_0000_dead_beef);
        round_trips_bits(&[nan, -0.0f64, 1.5, f64::MIN_POSITIVE / 2.0], |a, b| {
            a.to_bits() == b.to_bits()
        });
    }
}
