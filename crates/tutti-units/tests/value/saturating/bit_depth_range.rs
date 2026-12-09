//! `BitDepth` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree
//! with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{BitDepth, BitDepthOutOfRange, Interval, Unit};

/// A bit depth is finite and within `1.0..=32.0`, both ends included.
#[test]
fn a_bit_depth_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: BitDepth::new,
        get: BitDepth::get,
        of: Some(BitDepth::of),
        valid: &[1.0, 3.5, 8.0, 24.0, 32.0],
        invalid: &[
            0.9999999,
            32.0000001,
            0.0,
            64.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(BitDepth::try_from(64.0), Err(BitDepthOutOfRange(64.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(BitDepth::from_raw(1.0).get(), 1.0);
    assert_eq!(BitDepth::from_raw(32.0).get(), 32.0);
    assert_eq!(BitDepth::from_raw(f64::INFINITY), BitDepth::MAX);
    assert_eq!(BitDepth::from_raw(f64::NEG_INFINITY), BitDepth::MIN);
    assert_eq!(BitDepth::from_raw(f64::MAX), BitDepth::MAX);
    assert_eq!(BitDepth::from_raw(f64::NAN).get(), 8.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(BitDepth::default().get(), 8.0);
    assert_eq!(BitDepth::new(8.0), Some(BitDepth::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(BitDepth::MIN < BitDepth::MAX);
    assert_eq!(BitDepth::MIN.min(BitDepth::MAX), BitDepth::MIN);
}
