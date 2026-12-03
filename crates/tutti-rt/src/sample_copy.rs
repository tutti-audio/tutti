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

use std::fmt::Debug;

use crate::sync::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use tutti_buffers::{Float, I24, Sample};

mod sealed {
    /// Keeps [`RingSample`](super::RingSample) to the formats this crate maps
    /// to an atomic word.
    pub trait Sealed {}
}

/// A [`Sample`] format whose every value is one atomic word of its own width: the
/// width bound of a [`PosRing`](crate::PosRing) and of a shared slab's sample copy
/// ([`load_samples`](crate::load_samples), [`store_samples`](crate::store_samples)).
///
/// A run of samples is a run of such words, each loaded and stored whole and at
/// that width, so a slip in a protocol is a wrong sample, never undefined
/// behaviour, and two processes that name the same cell at the same width never
/// race.
///
/// Implemented for every [`Sample`] format (`i8`, `i16`, [`I24`], `i32`,
/// `f32`, `f64`) and sealed.
pub trait RingSample: Sample + sealed::Sealed {
    /// The atomic word one sample occupies.
    type Atom: Debug + Send + Sync;

    /// A word holding `v`.
    fn atom(v: Self) -> Self::Atom;

    /// The sample the word holds, a `Relaxed` load.
    fn load(word: &Self::Atom) -> Self;

    /// Stores `v` in the word, a `Relaxed` store.
    fn store(word: &Self::Atom, v: Self);
}

/// A [`Float`] [`RingSample`]: `f32` or `f64`, the formats a [`PosRing`](crate::PosRing) and a
/// shared slab hold.
pub trait RingFloat: Float + RingSample {}

impl<F: Float + RingSample> RingFloat for F {}

macro_rules! ring_sample {
    ($t:ty, $atom:ident, $to:expr, $from:expr) => {
        impl sealed::Sealed for $t {}

        impl RingSample for $t {
            type Atom = $atom;
            #[inline]
            fn atom(v: Self) -> $atom {
                $atom::new($to(v))
            }
            #[inline]
            fn load(word: &$atom) -> Self {
                $from(word.load(Ordering::Relaxed))
            }
            #[inline]
            fn store(word: &$atom, v: Self) {
                word.store($to(v), Ordering::Relaxed);
            }
        }
    };
}

ring_sample!(i8, AtomicU8, |v: i8| v as u8, |r: u8| r as i8);
ring_sample!(i16, AtomicU16, |v: i16| v as u16, |r: u16| r as i16);
ring_sample!(i32, AtomicU32, |v: i32| v as u32, |r: u32| r as i32);
// A word only ever holds a value stored from a valid `I24` (or the initial
// silence), so the range check cannot fail on a load.
ring_sample!(I24, AtomicU32, |v: I24| v.get() as u32, |r: u32| {
    I24::new(r as i32).expect("a slot holds only values stored from an I24")
});
ring_sample!(f32, AtomicU32, f32::to_bits, f32::from_bits);
ring_sample!(f64, AtomicU64, f64::to_bits, f64::from_bits);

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
