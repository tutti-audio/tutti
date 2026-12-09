//! [`VelvetNoise`] and the [`Decorrelator`] built on it.
//!
//! Velvet noise (Karjalainen and Jarvelainen 2007) is a sparse sequence of `+1` and `-1`
//! impulses: one impulse in each period `Td = fs / density` frames, at the position
//! `round(k Td + r_k (Td - 1))` for the period `k` and a uniform `r_k` in `[0, 1)`, with a sign
//! from a fair coin. The positions fall in `[round(k Td), round((k + 1) Td) - 1]`, so they
//! are distinct and rise with `k`. A sequence of `length` seconds holds `floor(length * density)`
//! impulses (at least one).
//!
//! A decorrelator (Alary, Politis and Valimaki 2017) is a sparse FIR on each channel whose taps
//! are a velvet sequence under a decaying envelope: tap `k` is `s_k e(m_k)` at the position
//! `m_k`, with `e` falling 60 dB over the length, scaled by `1 / sqrt(sum e(m_k)^2)` so that
//! white noise keeps its power: the energy gain `sum h^2` is exactly 1. Each channel draws its
//! own sequence from the seed, and two sequences' zero-lag inner product, `sum h_a[n] h_b[n]`,
//! is the correlation of their outputs to one white input. The convolution visits only the
//! nonzero taps.

use crate::BlockMismatch;
use crate::block::expect_widths;
use tutti_buffers::{ChannelLayout, Float, InputOutput};
use tutti_rt::SplitMix64;
use tutti_units::{Db, Gain, Hz, Ranged, SampleRate, SampleSpan, Samples, Seconds};

use crate::delay::DelayRing;

/// The impulses a second of velvet noise holds: `1..=20000`. Above the sample rate a
/// sequence has one impulse a frame.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(
    error = VelvetDensityError,
    what = "a density from 1 to 20000 impulses a second",
    valid = |raw| raw.get() >= 1.0 && raw.get() <= 20_000.0
)]
pub struct VelvetDensity(Hz);

impl VelvetDensity {
    /// This density, lowered to `rate` when it is past it: a sequence has at most one impulse
    /// a frame, so a density in impulses a second above the rate in frames a second is
    /// [`VelvetNoise::new`]'s refusal. The result is the density to build at, at least 1 Hz
    /// for a rate of 1 Hz or more; a lower rate keeps the density and is refused there.
    #[must_use]
    pub fn clamped_to_rate(self, rate: SampleRate) -> Self {
        Self::new(self.get().min(Hz::new(rate.get()))).unwrap_or(self)
    }

    /// 2000 impulses a second: Alary et al.'s density for a decorrelator, past the point
    /// where the sequence sounds like noise rather than a train of clicks.
    pub const DEFAULT: Self = Self(Hz::new(2_000.0));
}

impl Default for VelvetDensity {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How long a velvet sequence is: above zero and at most one second.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(
    error = VelvetLengthError,
    what = "a length above 0 and at most 1 second",
    valid = |raw| raw.get() > 0.0 && raw.get() <= 1.0
)]
pub struct VelvetLength(Seconds);

impl VelvetLength {
    /// 50 ms: 100 impulses at the default density.
    pub const DEFAULT: Self = Self(Seconds::new(0.05));
}

impl Default for VelvetLength {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What [`VelvetNoise::new`] refused.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum VelvetNoiseError {
    /// The density is past the rate: a sequence has one impulse in each period of
    /// `Td = rate / density` frames, and `Td` is at least 1.
    #[error(
        "a density of {} impulses a second is past the rate of {} frames a second",
        density.get().get(),
        rate.get()
    )]
    DensityPastRate {
        /// The density given.
        density: VelvetDensity,
        /// The rate given.
        rate: SampleRate,
    },
}

/// One impulse of a [`VelvetNoise`] sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VelvetPulse {
    /// The frame it sits on.
    pub position: Samples,
    /// Its sign: [`Gain::UNITY`] or [`Gain::INVERTING`].
    pub sign: Gain,
}

/// A velvet-noise sequence: the impulses in order of position.
#[derive(Clone, Debug, PartialEq)]
pub struct VelvetNoise {
    pulses: Vec<VelvetPulse>,
    /// The length in frames, which every position is below.
    length: Samples,
}

impl VelvetNoise {
    /// The sequence of `length` at `density` and `rate` that the stream `seed` names: for each
    /// period, one word for the position and one for the sign, in order. Allocates.
    ///
    /// # Errors
    ///
    /// [`VelvetNoiseError::DensityPastRate`] when `density` is above `rate` (`Td >= 1` keeps
    /// the positions distinct); [`VelvetDensity::clamped_to_rate`] is the caller's lowering.
    pub fn new(
        density: VelvetDensity,
        length: VelvetLength,
        rate: SampleRate,
        seed: u64,
    ) -> Result<Self, VelvetNoiseError> {
        if density.get().get() > rate.get() {
            return Err(VelvetNoiseError::DensityPastRate { density, rate });
        }
        let density = density.get();
        let period = density
            .period()
            .and_then(|t| SampleSpan::from_seconds(t, rate))
            .map_or(1.0, SampleSpan::get);
        let count = (libm::floor(length.get().get() * density.get()) as usize).max(1);
        let mut rng = SplitMix64::new(seed);
        let pulses = (0..count)
            .map(|k| {
                let r = f64::from_fraction_bits(rng.next_u64());
                let position = libm::round(k as f64 * period + r * (period - 1.0)) as usize;
                let sign = if rng.next_u64() >> 63 == 0 {
                    Gain::UNITY
                } else {
                    Gain::INVERTING
                };
                VelvetPulse {
                    position: Samples::new(position),
                    sign,
                }
            })
            .collect();
        Ok(Self {
            pulses,
            length: length.get().to_samples_ceil(rate),
        })
    }

    /// The impulses, in order of position.
    #[must_use]
    pub fn pulses(&self) -> &[VelvetPulse] {
        &self.pulses
    }

    /// The length in frames: every impulse is before it.
    #[must_use]
    pub fn length(&self) -> Samples {
        self.length
    }
}

/// One channel's sparse FIR: its history ring and the taps, by distance back.
#[derive(Clone, Debug)]
struct Channel<F: Float> {
    ring: DelayRing<F>,
    /// `(frames back, gain)`, the position and the signed, enveloped, normalized tap.
    taps: Vec<(usize, F)>,
}

/// A velvet-noise decorrelator of any width: each channel through its own sparse FIR.
///
/// Built on the control side, where it allocates the rings and the taps; nothing it does
/// after that allocates.
#[derive(Clone, Debug)]
pub struct Decorrelator<F: Float> {
    sequences: Vec<VelvetNoise>,
    channels: Vec<Channel<F>>,
    tail: Samples,
}

impl<F: Float> Decorrelator<F> {
    /// A decorrelator of `width` channels (an empty layout has none) at `rate`. Channel `c`'s
    /// sequence is [`VelvetNoise::new`] of the `c`-th word of `seed`'s stream. Allocates.
    ///
    /// # Errors
    ///
    /// [`VelvetNoiseError::DensityPastRate`], as [`VelvetNoise::new`].
    pub fn new(
        width: ChannelLayout,
        density: VelvetDensity,
        length: VelvetLength,
        rate: SampleRate,
        seed: u64,
    ) -> Result<Self, VelvetNoiseError> {
        let mut seeds = SplitMix64::new(seed);
        let sequences = (0..width.count())
            .map(|_| VelvetNoise::new(density, length, rate, seeds.next_u64()))
            .collect::<Result<Vec<_>, _>>()?;
        let frames = length.get().get() * rate.get();
        let channels: Vec<Channel<F>> = sequences
            .iter()
            .map(|s| {
                let envelope = |p: &VelvetPulse| {
                    Db::new(-60.0 * p.position.get() as f64 / frames)
                        .to_amplitude()
                        .get()
                };
                let norm = 1.0
                    / s.pulses
                        .iter()
                        .map(|p| envelope(p).powi(2))
                        .sum::<f64>()
                        .sqrt();
                let last = s.pulses.last().map_or(0, |p| p.position.get());
                Channel {
                    ring: DelayRing::new(last + 2),
                    taps: s
                        .pulses
                        .iter()
                        .map(|p| {
                            let gain = p.sign.get() * envelope(p) * norm;
                            (p.position.get() + 1, F::from_design(gain))
                        })
                        .collect(),
                }
            })
            .collect();
        let tail = sequences
            .iter()
            .filter_map(|s| s.pulses.last())
            .map(|p| p.position)
            .max()
            .unwrap_or(Samples::ZERO);
        Ok(Self {
            sequences,
            channels,
            tail,
        })
    }

    /// Channel `c`'s velvet sequence, before its envelope and scale.
    #[must_use]
    pub fn sequence(&self, c: usize) -> Option<&VelvetNoise> {
        self.sequences.get(c)
    }

    /// How long it rings after its input stops: the latest impulse of any channel.
    #[must_use]
    pub fn tail(&self) -> Samples {
        self.tail
    }

    /// Back to silence. No allocation.
    pub fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.ring.clear();
        }
    }

    /// Runs `input` into `output`, channel by channel. No allocation.
    ///
    /// # Errors
    ///
    /// [`BlockMismatch`] when the block's input or output is not the bank's width in channels.
    pub fn process(&mut self, block: &mut InputOutput<'_, F>) -> Result<(), BlockMismatch> {
        let width = self.channels.len();
        expect_widths(block, width, width)?;
        let frames = block.frames().get();
        let (input, mut output) = block.split();
        for (c, channel) in self.channels.iter_mut().enumerate().take(width) {
            let x = &input.plane(c).samples()[..frames];
            let mut plane = output.plane_mut(c);
            for (y, &x) in plane.samples_mut()[..frames].iter_mut().zip(x) {
                channel.ring.push(x);
                let mut sum = F::ZERO;
                for &(back, gain) in &channel.taps {
                    sum += gain * channel.ring.back(back);
                }
                *y = sum;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
