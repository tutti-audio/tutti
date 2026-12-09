//! `SampleSpan` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, SampleSpan, SampleSpanOutOfRange, Unit};

/// A span of frames is within `0..=f64::MAX`: NaN, the infinities and every negative are refused, and a negative zero is held as zero.
#[test]
fn a_span_is_within_zero_and_f64_max() {
    let c = RangeContract {
        new: SampleSpan::new,
        get: SampleSpan::get,
        of: Some(SampleSpan::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 504.0, 1.0e12, f64::MAX],
        invalid: &[
            -f64::MIN_POSITIVE,
            -0.001,
            -50.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(
        SampleSpan::try_from(-50.0),
        Err(SampleSpanOutOfRange(-50.0))
    );
    assert!(SampleSpanOutOfRange(-50.0).to_string().contains("-50"));
    assert!(
        SampleSpanOutOfRange(-50.0)
            .to_string()
            .contains("0..=f64::MAX"),
        "{}",
        SampleSpanOutOfRange(-50.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(SampleSpan::from_raw(-1.0), SampleSpan::MIN);
    assert_eq!(SampleSpan::from_raw(-1e300), SampleSpan::ZERO);
    assert_eq!(SampleSpan::from_raw(f64::MAX), SampleSpan::MAX);
    assert_eq!(SampleSpan::from_raw(f64::INFINITY), SampleSpan::MAX);
    assert_eq!(SampleSpan::from_raw(f64::NEG_INFINITY), SampleSpan::MIN);
    assert_eq!(SampleSpan::from_raw(f64::NAN), SampleSpan::NEUTRAL);
    assert_eq!(SampleSpan::clamped(f64::NAN), SampleSpan::NEUTRAL);
    assert_eq!(SampleSpan::from_raw(504.0).get(), 504.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(SampleSpan::default(), SampleSpan::NEUTRAL);
    assert_eq!(SampleSpan::new(0.0), Some(SampleSpan::default()));
    assert_eq!(SampleSpan::ZERO, SampleSpan::NEUTRAL);
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        SampleSpan::new(-0.0).unwrap(),
        SampleSpan::from_raw(-0.0),
        SampleSpan::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, SampleSpan::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(SampleSpan::MIN < SampleSpan::MAX);
    assert_eq!(SampleSpan::MIN.min(SampleSpan::MAX), SampleSpan::MIN);
    assert_eq!(SampleSpan::MIN.max(SampleSpan::MAX), SampleSpan::MAX);
    assert_eq!(
        SampleSpan::of(504.0).clamp(SampleSpan::MIN, SampleSpan::MAX),
        SampleSpan::of(504.0)
    );
    assert_eq!(
        SampleSpan::NEUTRAL.clamp(SampleSpan::MAX, SampleSpan::MAX),
        SampleSpan::MAX
    );
}
