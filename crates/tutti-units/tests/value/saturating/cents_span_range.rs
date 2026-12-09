//! `CentsSpan` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{CentsSpan, CentsSpanOutOfRange, Interval, Unit};

/// A cents span is within `0..=f64::MAX`: NaN, the infinities and every negative are refused.
#[test]
fn a_cents_span_is_within_zero_and_f64_max() {
    let c = RangeContract {
        new: CentsSpan::new,
        get: CentsSpan::get,
        of: Some(CentsSpan::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 12.0, 1200.0, f64::MAX],
        invalid: &[-0.001, -50.0, f64::NEG_INFINITY, f64::INFINITY, f64::NAN],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(CentsSpan::try_from(-50.0), Err(CentsSpanOutOfRange(-50.0)));
    assert!(CentsSpanOutOfRange(-50.0).to_string().contains("-50"));
    assert!(
        CentsSpanOutOfRange(-50.0)
            .to_string()
            .contains("0..=f64::MAX"),
        "{}",
        CentsSpanOutOfRange(-50.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(CentsSpan::from_raw(-1.0), CentsSpan::MIN);
    assert_eq!(CentsSpan::from_raw(-1e300), CentsSpan::ZERO);
    assert_eq!(CentsSpan::from_raw(f64::MAX), CentsSpan::MAX);
    assert_eq!(CentsSpan::from_raw(f64::INFINITY), CentsSpan::MAX);
    assert_eq!(CentsSpan::from_raw(f64::NEG_INFINITY), CentsSpan::MIN);
    assert_eq!(CentsSpan::from_raw(f64::NAN), CentsSpan::NEUTRAL);
    assert_eq!(CentsSpan::clamped(f64::NAN), CentsSpan::NEUTRAL);
    assert_eq!(CentsSpan::from_raw(12.0).get(), 12.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(CentsSpan::default(), CentsSpan::NEUTRAL);
    assert_eq!(CentsSpan::new(0.0), Some(CentsSpan::default()));
    assert_eq!(CentsSpan::ZERO, CentsSpan::NEUTRAL);
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        CentsSpan::new(-0.0).unwrap(),
        CentsSpan::from_raw(-0.0),
        CentsSpan::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, CentsSpan::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(CentsSpan::MIN < CentsSpan::MAX);
    assert_eq!(CentsSpan::MIN.min(CentsSpan::MAX), CentsSpan::MIN);
    assert_eq!(CentsSpan::MIN.max(CentsSpan::MAX), CentsSpan::MAX);
    assert_eq!(
        CentsSpan::of(12.0).clamp(CentsSpan::MIN, CentsSpan::MAX),
        CentsSpan::of(12.0)
    );
    assert_eq!(
        CentsSpan::NEUTRAL.clamp(CentsSpan::MAX, CentsSpan::MAX),
        CentsSpan::MAX
    );
}
