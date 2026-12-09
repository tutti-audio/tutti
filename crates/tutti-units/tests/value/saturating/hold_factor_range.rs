//! `HoldFactor` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree
//! with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{HoldFactor, HoldFactorOutOfRange, Interval, Unit};

/// A hold factor is finite and within `1.0..=4294967295.0`, both ends included.
#[test]
fn a_hold_factor_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: HoldFactor::new,
        get: HoldFactor::get,
        of: Some(HoldFactor::of),
        valid: &[1.0, 2.6, 91.0, 4294967295.0],
        invalid: &[
            0.9999999,
            4294967295.5,
            0.0,
            -4.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(HoldFactor::try_from(-4.0), Err(HoldFactorOutOfRange(-4.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(HoldFactor::from_raw(1.0).get(), 1.0);
    assert_eq!(HoldFactor::from_raw(4294967295.0).get(), 4294967295.0);
    assert_eq!(HoldFactor::from_raw(f64::INFINITY), HoldFactor::MAX);
    assert_eq!(HoldFactor::from_raw(f64::NEG_INFINITY), HoldFactor::MIN);
    assert_eq!(HoldFactor::from_raw(f64::MAX), HoldFactor::MAX);
    assert_eq!(HoldFactor::from_raw(f64::NAN).get(), 1.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(HoldFactor::default().get(), 1.0);
    assert_eq!(HoldFactor::new(1.0), Some(HoldFactor::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(HoldFactor::MIN < HoldFactor::MAX);
    assert_eq!(HoldFactor::MIN.min(HoldFactor::MAX), HoldFactor::MIN);
}

/// `+inf` saturates at `MAX`, the longest count of frames, which the hold stage reads as
/// `u32::MAX` frames.
#[test]
fn infinity_is_the_longest_hold() {
    assert_eq!(HoldFactor::from_raw(f64::INFINITY), HoldFactor::MAX);
    assert_eq!(HoldFactor::MAX.get(), f64::from(u32::MAX));
    assert_eq!(HoldFactor::new(f64::INFINITY), None);
}
