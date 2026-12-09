//! `Balance` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree
//! with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Balance, BalanceOutOfRange, Interval, Unit};

/// A balance is finite and within `-1.0..=1.0`, both ends included.
#[test]
fn a_balance_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: Balance::new,
        get: Balance::get,
        of: Some(Balance::of),
        valid: &[-1.0, -0.25, 0.0, 0.75, 1.0],
        invalid: &[
            -1.0000001,
            1.0000001,
            3.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Balance::try_from(3.0), Err(BalanceOutOfRange(3.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Balance::from_raw(-1.0).get(), -1.0);
    assert_eq!(Balance::from_raw(1.0).get(), 1.0);
    assert_eq!(Balance::from_raw(f64::INFINITY), Balance::MAX);
    assert_eq!(Balance::from_raw(f64::NEG_INFINITY), Balance::MIN);
    assert_eq!(Balance::from_raw(f64::MAX), Balance::MAX);
    assert_eq!(Balance::from_raw(f64::NAN).get(), 0.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Balance::default().get(), 0.0);
    assert_eq!(Balance::new(0.0), Some(Balance::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(Balance::MIN < Balance::MAX);
    assert_eq!(Balance::MIN.min(Balance::MAX), Balance::MIN);
}

/// A symmetric range negates inside itself.
#[test]
fn negation_swaps_the_ends() {
    assert_eq!(-Balance::MAX, Balance::MIN);
    assert_eq!(-Balance::MIN, Balance::MAX);
}
