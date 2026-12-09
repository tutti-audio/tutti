//! [`ReadsAs`]: the formats a float reads from a resident wave.

use crate::{Float, I24, Sample};

/// A [`Sample`] format a float `F` reads: `F` itself, or an integer format
/// (`i16`, [`I24`], `i32`), whose value is the [`Sample`] rule `x / 2^(n-1)`.
///
/// This is the bound of a reader that holds a [`Wave`](crate::Wave) in its
/// own format and computes in `F`: it takes one value at a time, so the
/// wave is never copied to `F` whole. A float of the other width is no
/// implementor (`f64` is not `ReadsAs<f32>`): narrowing or widening a float
/// wave is a [`map`](crate::Wave::map) the caller states. `i8` and the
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
}

impl<F: Float> ReadsAs<F> for F {
    #[inline]
    fn read_as(self) -> F {
        self
    }
}

macro_rules! int_reads_as {
    ($($t:ty),*) => {$(
        impl<F: Float> ReadsAs<F> for $t {
            #[inline]
            fn read_as(self) -> F {
                self.convert_to::<F>()
            }
        }
    )*};
}

int_reads_as!(i16, I24, i32);
