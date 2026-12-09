//! `Metres` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, Metres, MetresOutOfRange, Unit};

/// A distance is within `0..=f64::MAX`: zero is a distance, a negative or non-finite raw is not.
#[test]
fn a_distance_is_within_zero_and_f64_max() {
    let c = RangeContract {
        new: Metres::new,
        get: Metres::get,
        of: Some(Metres::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 343.0, f64::MAX],
        invalid: &[
            -1.0,
            -f64::MIN_POSITIVE,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Metres::try_from(-5.0), Err(MetresOutOfRange(-5.0)));
    assert!(MetresOutOfRange(-5.0).to_string().contains("-5"));
    assert!(
        MetresOutOfRange(-5.0).to_string().contains("0..=f64::MAX"),
        "{}",
        MetresOutOfRange(-5.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Metres::from_raw(-1.0), Metres::MIN);
    assert_eq!(Metres::from_raw(-1e300), Metres::ZERO);
    assert_eq!(Metres::from_raw(f64::MAX), Metres::MAX);
    assert_eq!(Metres::from_raw(f64::INFINITY), Metres::MAX);
    assert_eq!(Metres::from_raw(f64::NEG_INFINITY), Metres::MIN);
    assert_eq!(Metres::from_raw(f64::NAN), Metres::NEUTRAL);
    assert_eq!(Metres::clamped(f64::NAN), Metres::NEUTRAL);
    assert_eq!(Metres::from_raw(2.5).get(), 2.5);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Metres::default(), Metres::NEUTRAL);
    assert_eq!(Metres::new(0.0), Some(Metres::default()));
    assert_eq!(Metres::ZERO, Metres::NEUTRAL);
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        Metres::new(-0.0).unwrap(),
        Metres::from_raw(-0.0),
        Metres::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, Metres::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(Metres::MIN < Metres::MAX);
    assert_eq!(Metres::MIN.min(Metres::MAX), Metres::MIN);
    assert_eq!(Metres::MIN.max(Metres::MAX), Metres::MAX);
    assert_eq!(
        Metres::of(2.5).clamp(Metres::MIN, Metres::MAX),
        Metres::of(2.5)
    );
    assert_eq!(Metres::NEUTRAL.clamp(Metres::MAX, Metres::MAX), Metres::MAX);
}
