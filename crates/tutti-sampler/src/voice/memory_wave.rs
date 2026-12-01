//! [`MemoryWave`]: the resident wave a [`MemorySource`](super::MemorySource)
//! holds, in the float the voice computes in or an integer format it reads
//! into that float.

use std::sync::Arc;
use tutti_buffers::{ChannelLayout, Float, I24, Wave};
use tutti_units::{SamplePosition, SampleRate, Samples, Seconds};

use super::interp::{Place, read_frame, read_looped_frame};
use super::loop_span::LoopSpan;
use crate::PlaceError;

/// A resident wave held in memory: at the voice's own float width `F`, or in
/// an integer format (`i16`, [`I24`], `i32`) that the voice reads into `F` one
/// value at a time, so a 16-bit file takes the memory of a 16-bit file.
///
/// The variants are exactly the formats [`ReadsAs<F>`](tutti_buffers::ReadsAs) names. A float
/// wave of the other width is no variant: it is refused at compile time, and
/// the caller narrows or widens it with [`Wave::map`] where it means to.
///
/// It is made from an `Arc<Wave<S>>` (or a `Wave<S>`) with `From` and compares
/// by the identity of the allocation, so two configs over one wave are one
/// structure.
///
/// ```
/// use std::sync::Arc;
/// use tutti_sampler::{MemoryWave, Wave};
/// use tutti_units::SampleRate;
///
/// let pcm = Arc::new(Wave::<i16>::new(2, SampleRate::SR_48K));
/// let held = MemoryWave::<f32>::from(Arc::clone(&pcm));
/// assert_eq!(held, MemoryWave::from(pcm));
/// ```
pub enum MemoryWave<F: Float> {
    /// A wave at the voice's own width.
    Float(Arc<Wave<F>>),
    /// A 16-bit integer wave.
    I16(Arc<Wave<i16>>),
    /// A 24-bit integer wave.
    I24(Arc<Wave<I24>>),
    /// A 32-bit integer wave. It reads into `f32` rounded to nearest even.
    I32(Arc<Wave<i32>>),
}

/// The wave of whichever format `$held` is, as `$w`.
macro_rules! each {
    ($held:expr, $w:ident => $body:expr) => {
        match $held {
            MemoryWave::Float($w) => $body,
            MemoryWave::I16($w) => $body,
            MemoryWave::I24($w) => $body,
            MemoryWave::I32($w) => $body,
        }
    };
}

impl<F: Float> MemoryWave<F> {
    /// The wave's length in frames.
    #[inline]
    pub(crate) fn len(&self) -> Samples {
        each!(self, w => w.len())
    }

    /// The wave's channel count.
    #[inline]
    pub(crate) fn channels(&self) -> usize {
        each!(self, w => w.channels())
    }

    /// The wave's own sample rate.
    #[inline]
    pub(crate) fn sample_rate(&self) -> SampleRate {
        each!(self, w => w.sample_rate())
    }

    /// The wave's length in seconds at its own rate.
    pub(crate) fn duration(&self) -> Seconds {
        each!(self, w => w.duration())
    }

    /// Where the wave's channels go in a frame of `width`:
    /// [`Place::for_wave`] of whichever format this is.
    pub(crate) fn place(&self, width: ChannelLayout) -> Result<Place<F>, PlaceError> {
        each!(self, w => Place::for_wave(w, width))
    }

    /// [`read_frame`] of whichever format this is.
    #[inline]
    pub(crate) fn read_frame(&self, place: &Place<F>, position: SamplePosition, out: &mut [F]) {
        each!(self, w => read_frame(w, place, position, out));
    }

    /// [`read_looped_frame`] of whichever format this is.
    #[inline]
    pub(crate) fn read_looped_frame(
        &self,
        place: &Place<F>,
        span: &LoopSpan,
        pos: SamplePosition,
        looped: bool,
        out: &mut [F],
    ) {
        each!(self, w => read_looped_frame(w, place, span, pos, looped, out));
    }
}

impl<F: Float> Clone for MemoryWave<F> {
    fn clone(&self) -> Self {
        match self {
            Self::Float(w) => Self::Float(Arc::clone(w)),
            Self::I16(w) => Self::I16(Arc::clone(w)),
            Self::I24(w) => Self::I24(Arc::clone(w)),
            Self::I32(w) => Self::I32(Arc::clone(w)),
        }
    }
}

impl<F: Float> PartialEq for MemoryWave<F> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Float(a), Self::Float(b)) => Arc::ptr_eq(a, b),
            (Self::I16(a), Self::I16(b)) => Arc::ptr_eq(a, b),
            (Self::I24(a), Self::I24(b)) => Arc::ptr_eq(a, b),
            (Self::I32(a), Self::I32(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl<F: Float> std::fmt::Debug for MemoryWave<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let format = match self {
            Self::Float(_) => F::FORMAT,
            Self::I16(_) => <i16 as tutti_buffers::Sample>::FORMAT,
            Self::I24(_) => <I24 as tutti_buffers::Sample>::FORMAT,
            Self::I32(_) => <i32 as tutti_buffers::Sample>::FORMAT,
        };
        f.debug_struct("MemoryWave")
            .field("format", &format)
            .field("frames", &self.len())
            .finish_non_exhaustive()
    }
}

/// `From` an `Arc<Wave<S>>` and a `Wave<S>` for each `S` that reads as `$f`.
macro_rules! held {
    ($f:ty: $($variant:ident($s:ty)),*) => {$(
        impl From<Arc<Wave<$s>>> for MemoryWave<$f> {
            fn from(wave: Arc<Wave<$s>>) -> Self {
                Self::$variant(wave)
            }
        }
        impl From<Wave<$s>> for MemoryWave<$f> {
            fn from(wave: Wave<$s>) -> Self {
                Self::$variant(Arc::new(wave))
            }
        }
    )*};
}

held!(f32: Float(f32), I16(i16), I24(I24), I32(i32));
held!(f64: Float(f64), I16(i16), I24(I24), I32(i32));
