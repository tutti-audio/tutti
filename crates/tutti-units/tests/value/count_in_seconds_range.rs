//! `CountInSeconds` keeps the range-checked contract: `new` refuses, `TryFrom` and serde
//! agree with it.
#![cfg(feature = "serde")]

use tutti_fixtures::{RangeContract, check_range_contract, check_range_serde};
use tutti_units::{CountInSeconds, CountInSecondsOutOfRange, Seconds};

/// A lead is finite and not below zero seconds, so a count-in never begins after its start.
#[test]
fn a_lead_is_finite_and_not_below_zero() {
    let c = RangeContract {
        new: CountInSeconds::new,
        get: CountInSeconds::get,
        of: Some(CountInSeconds::of),
        valid: &[0.0, -0.0, f64::MIN_POSITIVE, 0.5, 1.0, 4.0, f64::MAX],
        invalid: &[-1e-300, -4.0, f64::NEG_INFINITY, f64::INFINITY, f64::NAN],
    };
    check_range_contract(&c);
    check_range_serde(&c);
    assert_eq!(CountInSeconds::new(-0.0), Some(CountInSeconds::ZERO));
    assert_eq!(
        CountInSeconds::try_from(-1.0),
        Err(CountInSecondsOutOfRange(-1.0))
    );
    assert!(CountInSecondsOutOfRange(-2.0).to_string().contains("-2"));
}

/// The lead's span is the same length in the signed unit, and a negative span is refused.
#[test]
fn the_span_round_trips_and_refuses_a_negative_one() {
    let lead = CountInSeconds::of(1.5);
    assert_eq!(CountInSeconds::try_from(lead.span()), Ok(lead));
    assert_eq!(CountInSeconds::ZERO.span(), Seconds::new(0.0));
    assert_eq!(
        CountInSeconds::try_from(Seconds::new(-1.0)),
        Err(CountInSecondsOutOfRange(-1.0))
    );
}
