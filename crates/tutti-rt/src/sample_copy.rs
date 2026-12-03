//! [`load_samples`] and [`store_samples`]: a run of samples copied through the
//! atomic words of a [`RingSample`] format.
//!
//! Memory another process writes while this one reads (a shared slab's samples)
//! is accessed only through these words, each sample whole and at one size on
//! both sides, so a copy that overlaps the peer's is no data race and yields,
//! per sample, a value one side stored. The copies are `Relaxed`: the ordering
//! that says which block the samples belong to is the caller's
//! ([`BlockSeq`](crate::BlockSeq)).
//!
//! ```
//! use tutti_rt::{RingSample, load_samples, store_samples};
//!
//! let cells = [f32::atom(0.0), f32::atom(0.0)];
//! store_samples(&cells, &[0.5f32, -1.0]);
//! let mut back = [0.0f32; 2];
//! load_samples(&cells, &mut back);
//! assert_eq!(back, [0.5, -1.0]);
//! ```

use crate::RingSample;

/// Copies the words into `dst`, one `Relaxed` load per sample: the first
/// `dst.len().min(src.len())` of them.
#[inline]
pub fn load_samples<T: RingSample>(src: &[T::Atom], dst: &mut [T]) {
    for (sample, word) in dst.iter_mut().zip(src) {
        *sample = T::load(word);
    }
}

/// Copies `src` into the words, one `Relaxed` store per sample: the first
/// `dst.len().min(src.len())` of them.
#[inline]
pub fn store_samples<T: RingSample>(dst: &[T::Atom], src: &[T]) {
    for (word, sample) in dst.iter().zip(src) {
        T::store(word, *sample);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use tutti_buffers::Float;

    /// A store then a load returns the very bits, a NaN payload and a negative
    /// zero included, at either width.
    fn round_trips_bits<T: RingSample + Float>(samples: &[T], same_bits: impl Fn(T, T) -> bool) {
        let cells: Vec<T::Atom> = samples.iter().map(|_| T::atom(T::default())).collect();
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
