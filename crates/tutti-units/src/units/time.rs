// Time and frequency.

use super::*;

unit! {
    /// Frequency in Hertz. Used for filter cutoffs, LFO rates, EQ centers.
    pub struct Hz(f64): Unit, Ordered, Bounded, Additive, Scalable, Ratio;
}

unit! {
    /// Time in seconds, short or long: attack/release, delay times, lookahead,
    /// and a position or duration in a project.
    ///
    /// `f64`-backed: 53 bits of mantissa keep the spacing below a
    /// nanosecond out to an hour and about a microsecond at a thousand years,
    /// far finer than a frame at any sample rate. (An `f32` second has 24 bits:
    /// 0.24 ms apart at one hour, more than a frame at 48 kHz past about
    /// 256 s.) A DSP kernel that runs in `f32` narrows once at its edge
    /// (`secs.get() as f32`), where the value is a short control time.
    pub struct Seconds(f64): Unit, Ordered, Bounded, Additive, Scalable, Ratio;
}

unit! {
    /// A fractional count of SMPTE timecode frames: how many labelled frames
    /// of an SMPTE ST 12-1 timecode frame rate a time spans, with the part of
    /// a frame kept. Not a graph [`Frame`](crate::Frame),
    /// which is one value per channel at the sample rate.
    ///
    /// The count is the frames elapsed, not a label: a drop-frame label skips
    /// numbers, and the label of a count belongs to the timecode that owns
    /// the rate. [`round`](Self::round) and [`floor`](Self::floor) are the
    /// ways back to a whole count, named for the rounding.
    pub struct TimecodeFrames(f64): Unit, Ordered, Bounded, Additive, Signed, Scalable;
}

// Deliberately absent, and the omissions are load-bearing:
//
// - `Mul<TimecodeFrames>` — frames squared is no quantity. Scaling is
//   `Mul<f64>` (`Scalable`).
// - `Div<TimecodeFrames> -> f64` (`Ratio`) — the quotient of two counts at one
//   rate is a speed ratio; a comparison is `<`, and the whole frames in a span
//   are its `floor`.
// - `Rem` (`Modular`) — a label wraps by its own fields (seconds, minutes,
//   hours), and the drop-frame wrap is `SmpteTimecode::from_frame_count`, not a
//   remainder of the count.
// - `From<f64>` / `From<TimecodeFrames> for f64` — `new` and `get`.
// - a signed `floor` or `round` — `floor` and `round` count from zero, so a
//   count before zero is 0; a position before zero splits with `split`.

/// The count of frames from which a whole number is no longer exact in an `f64`.
const EXACT_FRAMES: f64 = (1u64 << 53) as f64;

impl TimecodeFrames {
    /// No frames.
    pub const ZERO: TimecodeFrames = TimecodeFrames(0.0);

    /// The count of a whole number of frames, exact up to 2^53.
    #[inline]
    #[must_use]
    pub const fn from_count(count: u64) -> Self {
        Self(count as f64)
    }

    /// The magnitude of the count, for a distance that has no direction.
    #[inline]
    #[must_use]
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    /// The whole count nearest this one, half away from zero: the frame a
    /// time a float's width short of a boundary reads as. A NaN or negative
    /// count gives 0, and one past `u64::MAX` saturates.
    #[inline]
    #[must_use]
    pub fn round(self) -> u64 {
        libm::round(self.0) as u64
    }

    /// The whole frames fully elapsed, rounded **down**; the remainder is
    /// `self - TimecodeFrames::from_count(self.floor())`. A NaN or negative count
    /// gives 0, and one past `u64::MAX` saturates.
    #[inline]
    #[must_use]
    pub fn floor(self) -> u64 {
        libm::floor(self.0) as u64
    }

    /// The whole frames below this count, rounded **down** and signed (-1.5
    /// is -2), and what is left above them, in `0..1`: `self` is the sum. The
    /// way a count before zero reaches a label ([`floor`](Self::floor) gives 0
    /// for it). `None` for a NaN, an infinity and a count of 2^53 frames or
    /// more, whose whole part is no longer exact.
    #[inline]
    #[must_use]
    pub fn split(self) -> Option<(i64, TimecodeFrames)> {
        if !self.0.is_finite() || self.0.abs() >= EXACT_FRAMES {
            return None;
        }
        let whole = libm::floor(self.0);
        // `whole` is a whole number below 2^53 in magnitude, so both casts are exact.
        Some((whole as i64, Self(self.0 - whole)))
    }
}

impl Hz {
    /// No frequency: a rate of zero.
    pub const ZERO: Hz = Hz(0.0);

    /// The period of this frequency (`1 / f`), or `None` for a zero, a negative or a
    /// non-finite frequency, which has none. The one route from a frequency to the time of
    /// a cycle: [`Seconds::frequency`] is its inverse.
    #[inline]
    #[must_use]
    pub fn period(self) -> Option<Seconds> {
        if self.0.is_finite() && self.0 > 0.0 {
            Some(Seconds(1.0 / self.0))
        } else {
            None
        }
    }

    /// The angle a phasor at this frequency turns in one frame at `rate`: `TAU * f / fs`,
    /// the digital angular frequency ω. The cycles per frame, `f / fs`, is formed first, so a
    /// whole fraction of the rate (a quarter, an eighth) turns an exact fraction of `TAU`.
    #[inline]
    #[must_use]
    pub fn angle_per_frame(self, rate: SampleRate) -> Radians {
        Radians::new(core::f64::consts::TAU * (self.get() / rate.get()))
    }
}

impl Seconds {
    /// No time.
    pub const ZERO: Seconds = Seconds(0.0);

    /// The frequency this is the period of (`1 / t`), or `None` for a zero, a negative or a
    /// non-finite time, and for a time whose frequency overflows. [`Hz::period`] is its
    /// inverse.
    #[inline]
    #[must_use]
    pub fn frequency(self) -> Option<Hz> {
        if !(self.0.is_finite() && self.0 > 0.0) {
            return None;
        }
        let hz = 1.0 / self.0;
        if hz.is_finite() { Some(Hz(hz)) } else { None }
    }

    /// Frames in this span at `sample_rate`, rounded to nearest.
    ///
    /// The *measurement* form: how long is this, in frames. Three named
    /// variants rather than one function with a rounding-mode argument —
    /// the name puts the choice in the signature instead of making a reader
    /// chase what a call site passed.
    ///
    /// A `Seconds` is `f64`, so a span built from a long frame count still
    /// names that frame: the spacing stays below a frame at any audio rate for
    /// every span a project can hold.
    ///
    /// A NaN, a negative span or a non-finite product gives zero frames, and
    /// a span too large for `usize` saturates.
    #[inline]
    pub fn to_samples(self, sample_rate: impl Into<SampleRate>) -> Samples {
        Self::frames(self.0 * sample_rate.into().get(), libm::round)
    }

    /// Frames fully elapsed in this span — rounds **down**.
    ///
    /// The *counting* form: how many whole frames have gone by.
    #[inline]
    pub fn to_samples_floor(self, sample_rate: impl Into<SampleRate>) -> Samples {
        Self::frames(self.0 * sample_rate.into().get(), libm::floor)
    }

    /// Frames needed to hold this span — rounds **up**.
    ///
    /// The *allocation* form: a delay line sized for `max_delay` must hold at
    /// least that long, so rounding to nearest would under-allocate for half
    /// of all inputs.
    #[inline]
    pub fn to_samples_ceil(self, sample_rate: impl Into<SampleRate>) -> Samples {
        Self::frames(self.0 * sample_rate.into().get(), libm::ceil)
    }

    /// Signed frames in this span at `sample_rate`, rounded to nearest, half
    /// away from zero.
    ///
    /// The *offset* form of [`to_samples`](Self::to_samples): a shift of a
    /// position can be negative (a device that reports too much latency, a
    /// peer's clock ahead of ours), and `to_samples` clamps a negative span to
    /// zero. A NaN gives 0, and a span too large for `i64` (an infinite one
    /// included) saturates.
    ///
    /// It returns a bare `i64` because tutti has no signed frame unit:
    /// [`Frame`](crate::Frame) is a `u64` position. A
    /// [`core::time::Duration`] is unsigned, so a caller holding one builds a
    /// `Seconds` from it and signs it by direction.
    ///
    /// ```
    /// use tutti_units::{SampleRate, Seconds};
    /// assert_eq!(Seconds::new(-0.5).to_frame_offset(SampleRate::SR_48K), -24_000);
    /// ```
    #[inline]
    pub fn to_frame_offset(self, sample_rate: impl Into<SampleRate>) -> i64 {
        let raw = self.0 * sample_rate.into().get();
        // `as` saturates out-of-range and infinite values into `i64`.
        if raw.is_nan() {
            0
        } else {
            libm::round(raw) as i64
        }
    }

    /// The per-sample coefficient of a one-pole smoother with this time
    /// constant at `rate`: `c = 1 − exp(−1 / (τ · rate))`, the fraction of
    /// the remaining gap one sample closes (`y += c · (x − y)`; 1 is
    /// instant, 0 holds).
    ///
    /// After `τ` seconds of a unit step the smoother reads `1 − e⁻¹`. A
    /// decay length `τ · rate` that is not above zero (a zero, negative or
    /// NaN time constant) is instant: 1. An infinite one holds: 0.
    ///
    /// Computed in `f64`, so a long time constant keeps its own rate (`c` is small
    /// but representable, where an `f32` `1 − exp(…)` would cancel to 0). `τ · rate`
    /// is a decay length, not a frame count, so none of the `to_samples*` rounding
    /// applies. A design coefficient, in `f64`; a bank narrows it once.
    #[inline]
    pub fn one_pole_coeff(self, rate: impl Into<SampleRate>) -> f64 {
        Self::one_pole(self.0 * rate.into().get())
    }

    /// The fraction of the gap a one-pole smoother with this time constant leaves each sample
    /// at `rate`: `r = exp(−1 / (τ · rate))`, the complement of
    /// [`one_pole_coeff`](Self::one_pole_coeff) (`y = x + r · (y − x)`; 0 is instant, 1 holds).
    ///
    /// Designed directly, never as `1 − c`: for a time constant under a frame `c` is within
    /// rounding of 1 and `1 − c` loses `r`'s digits, where `exp` keeps them. A decay length
    /// that is not above zero (a zero, negative or NaN time constant) is instant: 0. An
    /// infinite one holds: 1. A design figure, in `f64`; a bank narrows it once.
    #[inline]
    #[must_use]
    pub fn one_pole_leave(self, rate: impl Into<SampleRate>) -> f64 {
        let n = self.0 * rate.into().get();
        if n > 0.0 { libm::exp(-1.0 / n) } else { 0.0 }
    }

    /// The coefficient of a one-pole smoother with this time constant
    /// stepped once per `step` of audio time: `1 − exp(−step / τ)`, as
    /// [`one_pole_coeff`](Self::one_pole_coeff) with the step in seconds
    /// rather than one sample. For a smoother stepped once per block or per
    /// display frame.
    ///
    /// A time constant that is not above zero (or NaN) is instant: 1. A
    /// step that is not above zero (or NaN), with a positive time constant,
    /// moves nothing: 0. A design coefficient, in `f64`; a bank narrows it once.
    #[inline]
    #[must_use]
    pub fn one_pole_coeff_over(self, step: Seconds) -> f64 {
        if self.0 > 0.0 {
            if step.0 > 0.0 {
                Self::one_pole(self.0 / step.0)
            } else {
                0.0
            }
        } else {
            1.0
        }
    }

    /// `1 − exp(−1 / n)` for a decay length of `n` steps: 1 for an `n`
    /// that is not above zero (or NaN), 0 for an infinite one. The
    /// exponential is `libm`'s, so the coefficient is the same on every
    /// target.
    #[inline]
    fn one_pole(n: f64) -> f64 {
        if n > 0.0 {
            1.0 - libm::exp(-1.0 / n)
        } else {
            1.0
        }
    }

    /// Shared tail: apply `round`, then clamp into `usize`.
    ///
    /// Non-finite and negative inputs collapse to zero. `NaN as usize` is
    /// already `0` in Rust and a negative cast already saturates, so this
    /// changes no behaviour — it makes the behaviour *stated* rather than
    /// inherited from a cast rule most readers do not have memorized.
    #[inline]
    fn frames(raw: f64, round: fn(f64) -> f64) -> Samples {
        if !raw.is_finite() || raw <= 0.0 {
            return Samples::ZERO;
        }
        Samples::new(round(raw) as usize)
    }
}

// ── Sample rates ────────────────────────────────────────────────────────────

/// Audio sample rate in Hertz.
///
/// `f64`-backed because sample rates routinely exceed `f32`'s
/// integer-precision range (192 kHz is exact, but `1.0 / 48_000.0` in `f32`
/// carries ~6e-8 of relative error, and a phase accumulator integrating
/// that over a long render drifts audibly).
///
/// Defined once, here, so every crate names the same type.
///
/// A rate is finite and above zero: [`new`](Self::new) refuses anything else
/// and [`of`](Self::of) panics on it, for a literal or a constant. The common
/// rates are named constants (`SR_44K1`, `SR_48K`, ...).
///
/// There is no `Default` (a missing rate is visible where it is missing; the
/// placeholder before a device's is known is [`DEFAULT`](Self::DEFAULT)) and
/// no `Unit` impl (its `from_raw` could not refuse). A `u32` (file headers,
/// device configs) goes through [`from_hz`](Self::from_hz), which refuses zero.
/// Deliberately **not** from `f32`: that widening is lossless in isolation, but
/// an `f32` rate has nearly always already lost precision upstream, and an
/// implicit conversion would launder it in silently. A site that genuinely
/// holds one writes `SampleRate::new(f64::from(x))`, where review can see it.
///
/// `new` and `of` take Hertz; serde reads and writes the bare `f64` and
/// refuses what `new` refuses.
/// [`get`](Self::get) is for a boundary the unit types do not cross (C ABI,
/// IPC, WIT), not for arithmetic the type deliberately omits.
#[repr(transparent)]
#[derive(PartialOrd)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "f64", into = "f64"))]
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = SampleRateOutOfRange, what = "a sample rate: finite and above zero", valid = |raw| raw > 0.0 && raw < f64::INFINITY)]
pub struct SampleRate(f64);

impl SampleRate {
    /// The rate of a whole number of Hertz (a file header, a device config),
    /// or `None` for zero.
    #[inline]
    #[must_use]
    pub const fn from_hz(hz: u32) -> Option<Self> {
        Self::new(hz as f64)
    }

    /// Returns the smaller of the two, in this unit.
    #[inline]
    #[must_use]
    pub fn min(self, other: Self) -> Self {
        Self(f64::min(self.0, other.0))
    }

    /// Returns the larger of the two, in this unit.
    #[inline]
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self(f64::max(self.0, other.0))
    }

    /// Clamps into `lo..=hi`, in this unit.
    ///
    /// # Panics
    ///
    /// Panics if `lo > hi`, matching `f64::clamp`.
    #[inline]
    #[must_use]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        Self(f64::clamp(self.0, lo.0, hi.0))
    }
}

impl core::fmt::Display for SampleRate {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, f)
    }
}

// Deliberately absent, and the omissions are load-bearing:
//
// - `Add` / `Sub` (`Additive`) — 44.1 kHz plus 48 kHz is not a rate.
// - `Mul<f64>` / `Div<f64>` (`Scalable`) — a scaled rate is a *different
//   device rate*; re-derive it from the device rather than scaling a stale one.
// - `Div<SampleRate> -> f64` (`Ratio`) — that quotient is `SrcRatio`, and
//   `SrcRatio::for_rates` owns the derivation along with its unity tolerance
//   and its non-positive guard. A bare operator here would let callers bypass
//   both.
//
// `Mul<f64>`'s replacement is `nyquist` / `nyquist_scaled` below, per the rule
// that an omission ships with the method that supersedes it. Without them the
// scaling escapes to raw floats (`sample_rate * 0.499`,
// `sample_rate.get() / 2.0`), each an unlabelled anti-aliasing margin.

impl SampleRate {
    /// 44.1 kHz — the historic CD-audio rate.
    pub const SR_44K1: Self = Self(44_100.0);

    /// 48 kHz — the typical pro-audio default.
    pub const SR_48K: Self = Self(48_000.0);

    /// 88.2 kHz, twice the CD rate.
    pub const SR_88K2: Self = Self(88_200.0);

    /// 96 kHz.
    pub const SR_96K: Self = Self(96_000.0);

    /// 192 kHz.
    pub const SR_192K: Self = Self(192_000.0);

    /// 22.05 kHz, half the CD rate.
    pub const SR_22K05: Self = Self(22_050.0);

    /// 8 kHz, the telephone rate.
    pub const SR_8K: Self = Self(8_000.0);

    /// The placeholder rate for anything built before the device's is known.
    ///
    /// The **one** such constant. Everything that has not been given a rate
    /// must start from the *same* one, or a graph built before the device
    /// opens is inconsistent with itself, so the value has one owner and it is
    /// the unit's.
    ///
    /// 44.1 kHz. The placeholder is replaced before the first real block, so
    /// its value only affects rate-dependent defaults computed before
    /// `prepare` (a filter's initial coefficients).
    pub const DEFAULT: Self = Self::SR_44K1;

    /// The frames in one second at this rate, rounded up: what a buffer holding
    /// a second of audio needs. A rate is above zero, so at least one frame.
    #[inline]
    #[must_use]
    pub fn one_second(self) -> Samples {
        Seconds::new(1.0).to_samples_ceil(self)
    }

    /// The Nyquist frequency: the highest representable at this rate.
    ///
    /// Returns [`Hz`] because the result is a *signal* frequency — something to
    /// compare a cutoff against — not a clock rate. That crossing is the whole
    /// reason the method exists: it is the one sanctioned bridge between the
    /// two, so a filter clamping its cutoff does not reach for a raw float.
    #[inline]
    #[must_use]
    pub fn nyquist(self) -> Hz {
        Hz(self.0 * 0.5)
    }

    /// Nyquist scaled by `margin`, for filters that must stay *below* it.
    ///
    /// A biquad or ladder evaluated exactly at Nyquist is degenerate — `tan`
    /// diverges — so cutoffs clamp slightly under. The margin is the caller's
    /// because the safe distance is topology-specific (an SVF tolerates 0.499,
    /// an all-pass chain wants more headroom); naming it as an argument keeps
    /// that a stated choice rather than a bare literal beside a multiply.
    ///
    /// `margin` is clamped to `0.0..=1.0`: above 1.0 it would return a
    /// frequency *above* Nyquist, which is the bug this guards.
    #[inline]
    #[must_use]
    pub fn nyquist_scaled(self, margin: f64) -> Hz {
        Hz(self.0 * margin.clamp(0.0, 1.0) * 0.5)
    }
}

/// A count-in lead before a frame start, in seconds: finite and not below
/// zero, so the lead never places the count-in after the start it leads.
///
/// `new` and `of` take seconds, and serde reads and writes the bare `f64` and
/// refuses what `new` refuses. Negative zero is accepted and equals
/// [`ZERO`](Self::ZERO).
#[repr(transparent)]
#[derive(PartialOrd)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "f64", into = "f64"))]
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = CountInSecondsOutOfRange, what = "a count-in lead: finite and not below zero seconds", valid = |raw| raw >= 0.0 && raw <= f64::MAX, no_quantity)]
pub struct CountInSeconds(f64);

// NOT `Sub`, `Neg`, `Mul<f64>`: each can leave the range.
impl CountInSeconds {
    /// No lead: the count-in begins where the take starts.
    pub const ZERO: CountInSeconds = CountInSeconds(0.0);

    /// Returns the lead as [`Seconds`].
    #[inline]
    #[must_use]
    pub const fn span(self) -> Seconds {
        Seconds(self.0)
    }
}

impl TryFrom<Seconds> for CountInSeconds {
    type Error = CountInSecondsOutOfRange;

    #[inline]
    fn try_from(span: Seconds) -> Result<Self, CountInSecondsOutOfRange> {
        Self::try_from(span.0)
    }
}

#[cfg(test)]
mod tests;
