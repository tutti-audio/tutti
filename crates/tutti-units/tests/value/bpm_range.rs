//! `Bpm` keeps the range-checked contract: `new` refuses, `TryFrom` and serde
//! agree with it.
#![cfg(feature = "serde")]

use tutti_fixtures::{RangeContract, check_range_contract, check_range_serde};
use tutti_units::{Bpm, BpmOutOfRange};

/// A tempo is finite and at least the smallest normal `f64`, with no musical
/// ceiling: a subnormal is refused.
#[test]
fn a_tempo_is_finite_and_at_least_the_smallest_normal_f64() {
    let c = RangeContract {
        new: Bpm::new,
        get: Bpm::get,
        of: Some(Bpm::of),
        valid: &[f64::MIN_POSITIVE, 0.014, 1.0, 120.0, 999.0, 6.0e7, f64::MAX],
        invalid: &[
            0.0,
            -0.0,
            f64::from_bits(1),
            -120.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    check_range_serde(&c);
    assert_eq!(Bpm::try_from(0.0), Err(BpmOutOfRange(0.0)));
    assert!(BpmOutOfRange(-5.0).to_string().contains("-5"));
}

/// The default is in range.
#[test]
fn the_default_is_120() {
    assert_eq!(Bpm::default(), Bpm::of(120.0));
}
