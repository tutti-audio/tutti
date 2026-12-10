#![doc = include_str!("../README.md")]
//! ## What this is
//!
//! The measurement vocabulary every other tutti crate shares rather than
//! duplicating: the `Unit` marker trait, the quantities themselves (`Hz`,
//! `Seconds`, `Db`, `Beat`, `Bpm`, `SampleRate`, ...), the bar counts `BarNumber` and `BarCount`, the integer frame count
//! `Samples` and its partners `Frame` and `At`, the `Latency` and `Tail` a node
//! reports, `Text`, a bounded UTF-8 string held inline, and `UnitParam`, the name of the quantity a parameter carries. Use
//! it directly when you need only the vocabulary (a crate that only needs
//! `Beat`); otherwise reach it through the `tutti` umbrella.
//!
//! **The root is the API.** Every name is exported there, so `tutti_units::Bpm`
//! and `tutti_units::Samples` resolve directly; the modules are private.
//! [`Ranged`] is the derive any crate writes a range-checked type of its own with.
//!
//! ## What this crate does not own
//!
//! Anything that allocates, shares state between threads, renders, decodes or
//! opens a device. It is the **root leaf**: depending on no workspace crate but the proc-macro
//! crate `tutti-derive` (its outside dependencies are `libm` and `thiserror`, plus
//! `serde` behind its feature), `no_std` with no `alloc`, no atomics, and `#![forbid(unsafe_code)]`.
//! Unit newtypes are mandatory across the engine, so their home has to be
//! reachable from everywhere: a crate that only needs `Beat` gets `Beat` and
//! nothing else.
//!
//! ## Example: the measurement vocabulary
//!
//! Cross a family boundary with the **named converter**, never with arithmetic
//! on the inner float.
//!
//! ```rust
//! use tutti_units::{Cents, Db, SampleRate, Samples, Seconds, Semitones};
//!
//! // dB → linear gain. `Db` is logarithmic, so this is a conversion, not a cast.
//! let trim = Db::new(-6.0);
//! assert!((trim.to_amplitude().get() - 0.501_187).abs() < 1e-5);
//!
//! // Cascaded gain stages ADD in dB: that operator is opted in because it
//! // means something. Multiplication is NOT: scaling the dB value squares the
//! // amplitude, so `trim * 2.0` would be a quarter of the signal, not half of
//! // it. `Db` has no `Mul`; a factor of two lives in the amplitude domain.
//! assert_eq!(trim + trim, Db::new(-12.0));
//! let quartered = Db::new(-12.0).to_amplitude().get();
//! let squared = trim.to_amplitude().get() * trim.to_amplitude().get();
//! assert!((quartered - squared).abs() < 1e-6);
//!
//! // Seconds → frames. The rounding is IN THE NAME because allocating a delay
//! // line and counting elapsed frames want different answers from one span.
//! let rate = SampleRate::SR_48K;
//! let block = Seconds::new(0.010_51); // 504.48 frames
//! assert_eq!(block.to_samples_floor(rate), Samples::new(504)); // frames elapsed
//! assert_eq!(block.to_samples_ceil(rate), Samples::new(505)); // frames to allocate
//!
//! // Pitch offsets convert too: `cents.get() / 100.0` would compile and return
//! // `Cents`, a value wrong by 100x whose type claims it is fine.
//! assert_eq!(Cents::new(1200.0).to_semitones(), Semitones::new(12.0));
//! ```
//!
//! ## Some units are labels, some are checked
//!
//! A unit built with `unit!` is a name on a float, not a validated value: the range
//! such a type documents is what its `new_clamped` or wrap produces, and
//! `new_clamped` passes NaN through (see the `units` module docs). The checked
//! types refuse a raw they cannot hold: `SampleRate`, `Bpm`, `Bipolar`, `Pan`,
//! `Balance`, `Spread`, `Feedback`, `Mix`, `BitDepth`, `HoldFactor`, `Metres`, `Speed`,
//! `FrequencyRatio` and `ModulationIndex`. `SampleRate::new` (finite and above zero)
//! and `Pan::new` (finite, `-1..=1`) return `None` for one. A checked unit with a
//! declared neutral also saturates through `Unit::from_raw`, a NaN reading the neutral.
//!
//! ## Operators are opt-in, and every omission is deliberate
//!
//! A unit gets exactly the algebra it has. `Db * 2.0`, `Beat + Beat` and
//! `Azimuth: Ord` do not exist, because each would compile and mean the wrong
//! thing (a squared amplitude, two positions added with no origin, an ordering
//! on a circle). Each type's docs name what it omits and the named method that
//! replaces it, so the answer to a missing operator is always a method, never an
//! escape to raw `f32`.
//!
//! ## Features
//!
//! Off by default (`default = []`).
//!
//! - `serde`: `Serialize`/`Deserialize` on the unit newtypes, `Samples`,
//!   `Resyncs`, `Frame`, `Latency`, `Tail` and `Text`. Not `UnitParam`. A float
//!   unit serializes and deserializes refusing NaN and keeping an infinity.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), no_std)]
#![deny(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// `units` is declared first and `#[macro_use]`d so `unit!`, the macro that
// defines every quantity, is in scope for the modules below: `macro_rules!`
// are textually scoped, so a module declared *before* the one defining them
// cannot see them.
//
// The macro stays crate-private rather than `#[macro_export]`ed: a name as
// generic as `unit!` would sit permanently at the root of a published crate,
// un-renameable and un-feature-gateable.
#[macro_use]
mod units;

// The derive writes `::tutti_units::Quantity`; this crate's own types derive it too.
extern crate self as tutti_units;

mod maths;
mod normalized;
mod param_range;
mod real;

mod bars;
mod counts;
mod delay_sync;
mod frame;
mod key_filter;
mod latency;
mod losses;
mod play;
mod samples;
mod tail;
mod text;
mod unit_param;

pub use bars::{BarCount, BarNumber};
pub use counts::{Blocks, Calls, Chunks, Messages, Recoveries, Resyncs, UndoSteps};
pub use delay_sync::DelaySync;
pub use frame::{At, Frame, Moment};
pub use key_filter::KeyFilter;
pub use latency::Latency;
pub use losses::Losses;
pub use normalized::{Normalized, NormalizedOutOfRange};
pub use param_range::{ArcRange, LineBounds, LineRange, ParamRange};
pub use play::PlayReading;
pub use real::Real;
pub use samples::Samples;
pub use tail::Tail;
pub use text::{Text, TextError};
/// Writes a range-checked type's `new`, const `of`, `get`, `TryFrom<Raw>`, `From<Self> for Raw`
/// and refused-raw error (derives `thiserror::Error`, so the calling crate depends on
/// `thiserror`), and [`Quantity`] over an `f64` raw. It emits no serde: a stored type adds
/// `cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(try_from =
/// "Raw", into = "Raw"))` itself, so a document cannot hold a refused raw. Test every type
/// with `tutti_fixtures::check_range_contract`.
///
/// The type derives `Clone`, `Copy`, `Debug` and `PartialEq` beside `Ranged`, as the
/// examples show: `get` takes `self` by value, which needs `Copy`.
///
/// `#[ranged(error = Err, what = "..", valid = |raw| expr)]` names the error struct, the
/// range's words and the predicate, a `const` expression over the raw that a NaN or an
/// infinity must fail. The error derives `Eq` exactly when the raw is a primitive integer,
/// so a float raw, or a unit raw such as `Db`, can use the derive. The raw is one name:
/// import a type before naming it here.
///
/// ```
/// use tutti_units::Ranged;
///
/// /// How many voices, `1..=8`.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = VoicesOutOfRange, what = "within 1..=8", valid = |raw| raw >= 1 && raw <= 8)]
/// pub struct Voices(u8);
///
/// fn eq<T: Eq>() {}
/// eq::<VoicesOutOfRange>();
/// assert_eq!(Voices::new(3).map(Voices::get), Some(3));
/// assert_eq!(Voices::new(0), None);
/// assert_eq!(Voices::try_from(9), Err(VoicesOutOfRange(9)));
/// ```
///
/// A unit raw keeps its own algebra, so its error is not `Eq`:
///
/// ```compile_fail
/// use tutti_units::{Db, Ranged};
///
/// /// A floor of at least -60 dB.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = NotAFloor, what = "a floor of at least -60 dB", valid = |raw| raw.get() >= -60.0)]
/// pub struct Floor(Db);
///
/// fn eq<T: Eq>() {}
/// eq::<NotAFloor>();
/// ```
///
/// `bits = W` in place of `what` and `valid` is the range `0..=(1 << W) - 1` of an unsigned integer
/// raw. It adds `pub const MAX` and `pub const fn masked(raw)`, which keeps the low `W` bits
/// of a raw the wire has just framed, and its error derives `Eq`.
///
/// ```
/// use tutti_units::Ranged;
///
/// /// A 5-bit field.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = FiveOutOfRange, bits = 5)]
/// pub struct Five(u8);
///
/// assert_eq!(Five::MAX.get(), 31);
/// assert_eq!(Five::new(32), None);
/// assert_eq!(Five::masked(33).get(), 1);
/// assert_eq!(Five::try_from(32), Err(FiveOutOfRange(32)));
/// ```
///
/// The raw is unsigned and a width as wide as the integer does not compile:
///
/// ```compile_fail
/// use tutti_units::Ranged;
///
/// /// A field as wide as its integer.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = FooOutOfRange, bits = 8)]
/// pub struct Foo(u8);
/// ```
///
/// A signed raw has no low-bits range and does not compile:
///
/// ```compile_fail
/// use tutti_units::Ranged;
///
/// /// A signed field.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = SignedOutOfRange, bits = 5)]
/// pub struct Signed(i8);
/// ```
///
/// `min = -1.0, max = 1.0, neutral = 0.0` (float literals or `f64::MAX`, an `f64` raw) in place of `what`
/// and `valid` states a closed interval once: `new` refuses outside it, and the derive
/// writes `pub const MIN` and `MAX`, a const `clamped` (a NaN is the neutral, an infinity its
/// nearer end), the [`Unit`] impl (`from_raw` is `clamped`), [`Interval`], `PartialOrd`,
/// `Display`, `Default` at the neutral and, when `min` is `-max`, `Neg`. It writes no
/// `Quantity`: the blanket impl over a `Unit` is the type's. The type derives neither `Default`
/// nor `PartialOrd`. An `f64` raw never holds negative zero: `new`, `from_raw` and `clamped`
/// store `raw + 0.0`, so a -0.0 reads as +0.0.
///
/// ```
/// use tutti_units::{Interval, Ranged, Unit};
///
/// /// A tilt, `-1..=1`.
/// #[derive(Clone, Copy, Debug, PartialEq, Ranged)]
/// #[ranged(error = TiltOutOfRange, min = -1.0, max = 1.0, neutral = 0.0)]
/// pub struct Tilt(f64);
///
/// assert_eq!(Tilt::new(2.0), None);
/// assert_eq!(Tilt::from_raw(f64::NAN), Tilt::default());
/// assert_eq!(Tilt::from_raw(f64::INFINITY), Tilt::MAX);
/// assert_eq!(-Tilt::MAX, Tilt::MIN);
/// assert_eq!(Tilt::of(0.5).max(Tilt::MIN), Tilt::of(0.5));
/// ```
pub use tutti_derive::Ranged;
pub use unit_param::{ParamAddr, ParamId, ParamKey, UnitAddr, UnitParam, UnitParamOutOfRange};
pub use units::{
    Amplitude, ArcDegrees, Azimuth, Balance, BalanceOutOfRange, Ballistics, Beat, BeatDuration,
    BeatsPerCycle, BeatsPerCycleOutOfRange, Bipolar, BipolarOutOfRange, BitDepth,
    BitDepthOutOfRange, Bpm, BpmOutOfRange, Cents, CentsSpan, CentsSpanOutOfRange,
    CompressionRatio, Confidence, Correlation, CountInBeats, CountInBeatsOutOfRange,
    CountInSeconds, CountInSecondsOutOfRange, Db, Direction, Drive, Elevation, ElevationOutOfRange,
    Feedback, FeedbackOutOfRange, FramesPerBeat, FramesPerBeatOutOfRange, FrequencyRatio,
    FrequencyRatioOutOfRange, Gain, GainRefused, HoldFactor, HoldFactorOutOfRange, Hz, Metres,
    MetresOutOfRange, Mix, MixOutOfRange, ModulationIndex, ModulationIndexOutOfRange, Pan,
    PanOutOfRange, Phase, PhaseIncrement, PhaseStep, PlaybackRate, PlaybackRateOutOfRange, Q,
    Radians, ReadPosition, ReadRate, Resonance, ResonanceOutOfRange, RunningPhase, SamplePosition,
    SampleRate, SampleRateOutOfRange, SampleSpan, SampleSpanOutOfRange, Seconds, Semitones, Speed,
    SpeedOutOfRange, Spread, SpreadOutOfRange, SrcRatio, StereoBalance, StereoWidth,
    StereoWidthOutOfRange, StretchFactor, TimecodeFrames, Unit, Velocity,
};
pub use units::{Interval, Quantity};
