//! [`AnyWave`]: a [`Wave`] whose sample format is a run-time value.

use core::any::Any;

use crate::{ChannelSet, Sample, SampleFormat, Wave};
use tutti_units::{SampleRate, Samples};

/// The sample format of an [`AnyWave`] was not the one asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the wave holds {found:?} samples, not {expected:?}")]
pub struct WrongFormat {
    /// The format asked for.
    pub expected: SampleFormat,
    /// The format the wave holds.
    pub found: SampleFormat,
}

/// `wave` as a `Wave<S>` when `T` and `S` are one type, else `wave` back.
fn same_format<T: Sample, S: Sample>(wave: Wave<T>) -> Result<Wave<S>, Wave<T>> {
    let mut held = Some(wave);
    if let Some(same) = (&mut held as &mut dyn Any).downcast_mut::<Option<Wave<S>>>()
        && let Some(wave) = same.take()
    {
        return Ok(wave);
    }
    match held {
        Some(wave) => Err(wave),
        None => unreachable!("a failed downcast leaves the stored wave in place"),
    }
}

macro_rules! any_wave {
    ($($variant:ident($t:ty)),* $(,)?) => {
        /// A [`Wave`] in whichever [`SampleFormat`] it was made in: the one answer for a
        /// format chosen at run time, such as the format a file holds its samples in.
        ///
        /// There is one variant per format. [`format`](Self::format) names it,
        /// `Wave::<S>::try_from` takes the wave back when the format is `S`, and
        /// [`into_wave`](Self::into_wave) converts to any `S` by the rule in [`Sample`].
        ///
        /// ```
        /// use tutti_buffers::{AnyWave, SampleFormat, Wave};
        /// use tutti_units::SampleRate;
        ///
        /// let any = AnyWave::from(Wave::<f32>::new(2, SampleRate::SR_48K));
        /// assert_eq!(any.format(), SampleFormat::F32);
        /// assert!(Wave::<f32>::try_from(any.clone()).is_ok());
        /// assert!(Wave::<i16>::try_from(any.clone()).is_err());
        /// assert_eq!(any.into_wave::<i16>().channels(), 2);
        /// ```
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub enum AnyWave {
            $(
                #[doc = concat!("A wave of `", stringify!($t), "` samples.")]
                $variant(Wave<$t>),
            )*
        }

        impl AnyWave {
            /// The format the samples are held in.
            #[must_use]
            pub const fn format(&self) -> SampleFormat {
                match self { $(Self::$variant(_) => <$t as Sample>::FORMAT,)* }
            }

            /// The channel count.
            #[must_use]
            pub fn channels(&self) -> usize {
                match self { $(Self::$variant(w) => w.channels(),)* }
            }

            /// The length in frames.
            #[must_use]
            pub fn frames(&self) -> Samples {
                match self { $(Self::$variant(w) => w.len(),)* }
            }

            /// The sample rate.
            #[must_use]
            pub fn sample_rate(&self) -> SampleRate {
                match self { $(Self::$variant(w) => w.sample_rate(),)* }
            }

            /// Which speaker each channel feeds: [`Wave::channel_set`].
            #[must_use]
            pub fn channel_set(&self) -> ChannelSet {
                match self { $(Self::$variant(w) => w.channel_set(),)* }
            }

            /// The wave as `S`. When the format is `S` the wave itself is returned,
            /// moved with no copy; any other format is converted into a new wave, each
            /// sample by [`Sample::convert_to`], with one copy. The rate, speakers and
            /// length stay.
            #[must_use]
            pub fn into_wave<S: Sample>(self) -> Wave<S> {
                match self {
                    $(Self::$variant(w) => match same_format::<$t, S>(w) {
                        Ok(w) => w,
                        Err(w) => w.map(Sample::convert_to::<S>),
                    },)*
                }
            }
        }

        $(
            impl From<Wave<$t>> for AnyWave {
                fn from(wave: Wave<$t>) -> Self {
                    Self::$variant(wave)
                }
            }

            /// The exact-format take: `Err` when the wave holds another format. Converting
            /// is [`AnyWave::into_wave`].
            impl TryFrom<AnyWave> for Wave<$t> {
                type Error = WrongFormat;

                fn try_from(any: AnyWave) -> Result<Self, WrongFormat> {
                    match any {
                        AnyWave::$variant(wave) => Ok(wave),
                        other => Err(WrongFormat {
                            expected: <$t as Sample>::FORMAT,
                            found: other.format(),
                        }),
                    }
                }
            }
        )*
    };
}

any_wave!(
    I8(i8),
    I16(i16),
    I24(crate::I24),
    I32(i32),
    U8(u8),
    U16(u16),
    U32(u32),
    F32(f32),
    F64(f64),
);

#[cfg(test)]
mod tests;
