//! `Pan` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree
//! with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, Pan, PanOutOfRange, Unit};

/// A pan position is finite and within `-1.0..=1.0`, both ends included.
#[test]
fn a_pan_position_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: Pan::new,
        get: Pan::get,
        of: Some(Pan::of),
        valid: &[-1.0, -0.5, 0.0, 0.5, 1.0],
        invalid: &[
            -1.0000001,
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
    assert_eq!(Pan::try_from(2.0), Err(PanOutOfRange(2.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Pan::from_raw(-1.0).get(), -1.0);
    assert_eq!(Pan::from_raw(1.0).get(), 1.0);
    assert_eq!(Pan::from_raw(f64::INFINITY), Pan::MAX);
    assert_eq!(Pan::from_raw(f64::NEG_INFINITY), Pan::MIN);
    assert_eq!(Pan::from_raw(f64::MAX), Pan::MAX);
    assert_eq!(Pan::from_raw(f64::NAN).get(), 0.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Pan::default().get(), 0.0);
    assert_eq!(Pan::new(0.0), Some(Pan::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(Pan::MIN < Pan::MAX);
    assert_eq!(Pan::MIN.min(Pan::MAX), Pan::MIN);
}

/// A symmetric range negates inside itself.
#[test]
fn negation_swaps_the_ends() {
    assert_eq!(-Pan::MAX, Pan::MIN);
    assert_eq!(-Pan::MIN, Pan::MAX);
}
