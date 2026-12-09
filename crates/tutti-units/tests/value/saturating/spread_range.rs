//! `Spread` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree
//! with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, Spread, SpreadOutOfRange, Unit};

/// A spread is finite and within `0.0..=1.0`, both ends included.
#[test]
fn a_spread_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: Spread::new,
        get: Spread::get,
        of: Some(Spread::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 1.0],
        invalid: &[
            -f64::MIN_POSITIVE,
            1.0000001,
            2.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Spread::try_from(2.0), Err(SpreadOutOfRange(2.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Spread::from_raw(0.0).get(), 0.0);
    assert_eq!(Spread::from_raw(1.0).get(), 1.0);
    assert_eq!(Spread::from_raw(f64::INFINITY), Spread::MAX);
    assert_eq!(Spread::from_raw(f64::NEG_INFINITY), Spread::MIN);
    assert_eq!(Spread::from_raw(f64::MAX), Spread::MAX);
    assert_eq!(Spread::from_raw(f64::NAN).get(), 0.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Spread::default().get(), 0.0);
    assert_eq!(Spread::new(0.0), Some(Spread::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(Spread::MIN < Spread::MAX);
    assert_eq!(Spread::MIN.min(Spread::MAX), Spread::MIN);
}
