//! [`ReadsAs`]: the formats a float reads from a resident wave.

use crate::{Float, I24, Sample, Wave};
use alloc::sync::Arc;

/// A [`Sample`] format a float `F` reads: `F` itself, or an integer format
/// (`i16`, [`I24`], `i32`), whose value is the [`Sample`] rule `x / 2^(n-1)`.
///
/// This is the bound of a reader that holds a [`Wave`] in its
/// own format and computes in `F`: it takes one value at a time, so the
/// wave is never copied to `F` whole. A float of the other width is no
/// implementor (`f64` is not `ReadsAs<f32>`): narrowing or widening a float
/// wave is a [`map`](Wave::map) the caller states. `i8` and the
/// offset-binary formats are no implementors either.
///
/// The read is exact for `i16` and [`I24`] into `f32` and `f64`, and for
/// `i32` into `f64`. `i32` into `f32` rounds to nearest even, as the
/// [`Sample`] rule does, since `f32` holds 24 bits.
///
/// ```
/// use tutti_buffers::{I24, ReadsAs};
///
/// assert_eq!(ReadsAs::<f32>::read_as(16384i16), 0.5);
/// assert_eq!(ReadsAs::<f64>::read_as(I24::of(-(1 << 23))), -1.0);
/// assert_eq!(ReadsAs::<f64>::read_as(0.25f64), 0.25);
/// ```
///
/// A float of the other width is refused:
///
/// ```compile_fail
/// use tutti_buffers::ReadsAs;
///
/// fn reads<S: ReadsAs<f32>>(_: S) {}
/// reads(0.5f64);
/// ```
pub trait ReadsAs<F: Float>: Sample {
    /// The value as `F`.
    #[must_use]
    fn read_as(self) -> F;

    /// An `Arc<Wave<Self>>` as the holder's constructor for its format: the
    /// one mapping from a format to a variant that needs no downcast.
    #[doc(hidden)]
    fn hold<H: HoldWave<F>>(wave: Arc<Wave<Self>>) -> H;
}

/// A holder of a wave in one of the formats [`ReadsAs<F>`] names: one
/// constructor per format. [`ReadsAs::hold`] picks the constructor of its own.
pub trait HoldWave<F: Float>: Sized {
    /// Holds a wave at the float width `F`.
    fn float(wave: Arc<Wave<F>>) -> Self;
    /// Holds a 16-bit integer wave.
    fn i16(wave: Arc<Wave<i16>>) -> Self;
    /// Holds a 24-bit integer wave.
    fn i24(wave: Arc<Wave<I24>>) -> Self;
    /// Holds a 32-bit integer wave.
    fn i32(wave: Arc<Wave<i32>>) -> Self;
}

impl<F: Float> ReadsAs<F> for F {
    #[inline]
    fn read_as(self) -> F {
        self
    }

    fn hold<H: HoldWave<F>>(wave: Arc<Wave<Self>>) -> H {
        H::float(wave)
    }
}

macro_rules! int_reads_as {
    ($($t:ty => $hold:ident),*) => {$(
        impl<F: Float> ReadsAs<F> for $t {
            #[inline]
            fn read_as(self) -> F {
                self.convert_to::<F>()
            }

            fn hold<H: HoldWave<F>>(wave: Arc<Wave<Self>>) -> H {
                H::$hold(wave)
            }
        }
    )*};
}

int_reads_as!(i16 => i16, I24 => i24, i32 => i32);
