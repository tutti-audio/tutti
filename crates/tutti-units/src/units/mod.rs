//! Unit newtypes for DSP and transport parameters.
//!
//! Each newtype is `#[repr(transparent)]` around its raw number (a float for a
//! continuous quantity, an integer for a count) — zero-cost at runtime, but
//! distinct at compile time so `Hz` and `Seconds` cannot be swapped by
//! accident. The [`Unit`] marker trait carries the raw type as an
//! associated type so a parameter cell can be generic over the unit.
//!
//! [`SampleRate`] is defined here too, the one type a rate is spelled with.
//!
//! # Some units are labels, some are checked
//!
//! A `unit!` type is a name on a float, not a validated value: `Confidence::new(-3.0)`
//! builds. The range such a type documents is what its named constructors and
//! methods produce (`new_clamped`, `wrapped`, `wrap`), not what a value built
//! with `new` holds. The range-checked units (`new` returns an `Option`) are
//! [`Bpm`], [`Bipolar`], [`Pan`], [`Balance`], [`Spread`], [`Feedback`], [`Mix`], [`BitDepth`] and
//! [`HoldFactor`], which no hand-built value leaves. Those with a declared
//! neutral also saturate through [`Unit::from_raw`], a NaN reading the neutral
//! and an infinity the nearer bound.
//!
//! # Non-finite input
//!
//! One rule for every `new_clamped` (`Confidence`, `Correlation`, `StereoBalance`, `Velocity`,
//! `StretchFactor`, `CompressionRatio` and `Q`, the units `unit!` builds): a NaN comes out as
//! NaN, and an infinity saturates at the bound on its side (an unbounded side stays
//! infinite). A constructor never invents a finite value for a NaN, so a caller that guards
//! non-finite values downstream, by holding the last good one, still sees the
//! NaN and can do so. Where no finite value must reach a cell, the caller
//! guards before the constructor.
//!
//! The wraps ([`Phase::wrapped`], [`Azimuth::wrap`], [`Beat::fract`],
//! [`SamplePosition::fract`], [`BeatDuration::rem_euclid`]) give their
//! half-open range for every finite input, and NaN for NaN or an infinite
//! input, where the range cannot hold. [`Radians::wrapped_signed`] is one of
//! them, with `pi` the `f32` constant.
//!
//! # Operators are opt-in, and every omission is deliberate
//!
//! A unit gets exactly the algebra it has. `Db * 2.0` squares the amplitude
//! rather than doubling the gain; `Beat + Beat` adds two timeline positions and
//! has no origin to add them about; [`Azimuth`] has no ordering because a circle
//! has no ends. Each type's own docs name the omission and the method that
//! replaces it, and the ledger is enumerated in each family's tests.
//!
//! **An omission must ship with its replacement.** Naming a substitute method
//! and not writing it is worse than the operator: call sites escape to raw
//! floats, and the type stops being consulted at all.
//!
//! # Defining a unit
//!
//! Every unit is one `unit!` call (`macros.rs`). The raw type decides the
//! derives and serde; the ability list decides the algebra, with
//! one arm per ability name in `macros.rs`.
//!
//! # Measurements are not controls
//!
//! [`Correlation`], [`StereoBalance`] and [`Confidence`] are values the engine
//! *reports*; [`Bipolar`], [`Pan`], [`Balance`] and [`Mix`] are values a user
//! *sets*. The ranges coincide and the meanings do not, so they are distinct types — swapping a reading for a
//! control is otherwise silent. [`Q`] and [`Resonance`] split on the same line.

use crate::Ranged;

#[macro_use]
mod macros;

mod amounts;
mod angles;
mod ballistics;
mod distance;
mod frames;
mod level;
mod measures;
mod modulation;
mod ratios;
mod time;
mod transport;

// The frame-count vocabulary is integer-backed and lives next door in
// `samples.rs`; the families name it through this import.
use crate::samples::Samples;

pub use amounts::{
    Balance, BalanceOutOfRange, Bipolar, BipolarOutOfRange, BitDepth, BitDepthOutOfRange, Drive,
    Feedback, FeedbackOutOfRange, Mix, MixOutOfRange, Pan, PanOutOfRange, Spread, SpreadOutOfRange,
    StereoWidth, StereoWidthOutOfRange,
};
pub use angles::{
    ArcDegrees, Azimuth, Direction, Elevation, ElevationOutOfRange, Phase, PhaseIncrement,
    PhaseStep, Radians, RunningPhase,
};
pub use ballistics::Ballistics;
pub use distance::{Metres, MetresOutOfRange, Speed, SpeedOutOfRange};
pub use frames::{ReadPosition, SampleSpan, SampleSpanOutOfRange};
pub use level::{Amplitude, Db, Gain, GainRefused};
pub use measures::{Confidence, Correlation, StereoBalance, Velocity};
pub use modulation::{
    FrequencyRatio, FrequencyRatioOutOfRange, ModulationIndex, ModulationIndexOutOfRange,
};
pub use ratios::{
    Cents, CentsSpan, CentsSpanOutOfRange, CompressionRatio, HoldFactor, HoldFactorOutOfRange, Q,
    Resonance, ResonanceOutOfRange, Semitones,
};
pub use time::{
    CountInSeconds, CountInSecondsOutOfRange, Hz, SampleRate, SampleRateOutOfRange, Seconds,
    TimecodeFrames,
};
pub use transport::{
    Beat, BeatDuration, BeatsPerCycle, BeatsPerCycleOutOfRange, Bpm, BpmOutOfRange, CountInBeats,
    CountInBeatsOutOfRange, FramesPerBeat, FramesPerBeatOutOfRange, PlaybackRate,
    PlaybackRateOutOfRange, ReadRate, SamplePosition, SrcRatio, StretchFactor,
};

/// Marker trait implemented by every unit newtype.
///
/// `Raw` is the underlying number: a float for a continuous quantity, an
/// integer for a count.
pub trait Unit: Copy + Clone + core::fmt::Debug + PartialEq {
    /// The underlying number.
    type Raw: Copy;
    /// Wraps a raw float, asserting it is already in this unit's denomination.
    ///
    /// No conversion and no validation: a caller passing seconds to `Hz::from_raw`
    /// gets a wrong-but-well-typed value. Prefer a named converter where one exists.
    fn from_raw(v: Self::Raw) -> Self;
    /// Unwraps to the raw float, discarding the unit.
    fn to_raw(self) -> Self::Raw;
}

/// A unit's ordered min, max and clamp, in the unit's own type.
///
/// `#[derive(Ranged)]` over a literal `min`, `max` and `neutral` writes the empty impl. An
/// implementor holds no NaN, so the order is total over its values; a type that can hold one
/// does not implement it.
pub trait Interval: Copy + PartialOrd {
    /// The smaller of the two.
    #[inline]
    #[must_use]
    fn min(self, other: Self) -> Self {
        if other < self { other } else { self }
    }

    /// The larger of the two.
    #[inline]
    #[must_use]
    fn max(self, other: Self) -> Self {
        if other > self { other } else { self }
    }

    /// `self` held within `lo..=hi`.
    ///
    /// # Panics
    ///
    /// Panics if `lo > hi`, matching `f64::clamp`.
    #[inline]
    #[must_use]
    fn clamp(self, lo: Self, hi: Self) -> Self {
        assert!(lo <= hi, "clamp: the lower end is above the upper end");
        if self < lo {
            lo
        } else if self > hi {
            hi
        } else {
            self
        }
    }
}

/// A checked value read as an `f64`: what crosses into data with
/// [`Real::from_unit`](crate::Real::from_unit). Every `Unit<Raw = f64>` is one,
/// and so is a `Ranged` type over `f64`. Counts and positions (integer raws)
/// are not.
pub trait Quantity: Copy {
    /// The value as an `f64`.
    fn value(self) -> f64;
}

impl<U: Unit<Raw = f64>> Quantity for U {
    #[inline]
    fn value(self) -> f64 {
        self.to_raw()
    }
}

// `From` for the conversions with exactly one answer.
//
// Between a unit and its own bare number there is no `From` at all: a bare
// float becomes a unit with `new` and leaves with `get` (`Unit::from_raw` and
// `to_raw` in generic code), so the quantity is named where the number is
// written. The omission ledgers in the family tests record it.
//
// The rule this file follows, stated once so the split is never accidental:
//
// A conversion is `From` when it is total, lossless, and there is only one
// sensible result. It stays a *named method* when any of those fails:
//
//   - It needs another input. `Seconds::to_samples` takes a `SampleRate`,
//     `BeatDuration::to_seconds` takes a `Bpm`. Not two-type conversions.
//   - The answer is not unique — the shape to watch for is a conversion with
//     a policy knob. If two call sites would want different results, a `From`
//     impl has to pick one and apply it silently at every `.into()`.
//
//     The policy belongs to the consumer that holds an opinion about it, not
//     to a default buried in the impl. `Amplitude` → `Db` is the worked
//     example: the silence floor is each caller's to pin, which leaves one
//     answer here (`-inf`) and makes the `From` impl honest.
//   - The target is a bare scalar. `Cents::to_pitch_ratio` and
//     `Semitones::to_pitch_ratio` both land on `f64`; as `From` impls they
//     would be two different meanings of one target type.
//
// The impls beside the types delegate to the inherent methods rather than repeating the
// arithmetic, so there is one implementation and two spellings.

#[cfg(test)]
mod tests;
