//! `CountInBeats` keeps the range-checked contract: `new` refuses, `TryFrom` and serde
//! agree with it.
#![cfg(feature = "serde")]

use tutti_fixtures::{RangeContract, check_range_contract, check_range_serde};
use tutti_units::{BeatDuration, CountInBeats, CountInBeatsOutOfRange};

/// A lead is finite and not below zero beats, so a count-in never begins after its start.
#[test]
fn a_lead_is_finite_and_not_below_zero() {
    let c = RangeContract {
        new: CountInBeats::new,
        get: CountInBeats::get,
        of: Some(CountInBeats::of),
        valid: &[0.0, -0.0, f64::MIN_POSITIVE, 0.5, 1.0, 4.0, f64::MAX],
        invalid: &[-1e-300, -4.0, f64::NEG_INFINITY, f64::INFINITY, f64::NAN],
    };
    check_range_contract(&c);
    check_range_serde(&c);
    assert_eq!(CountInBeats::new(-0.0), Some(CountInBeats::ZERO));
    assert_eq!(
        CountInBeats::try_from(-1.0),
        Err(CountInBeatsOutOfRange(-1.0))
    );
    assert!(CountInBeatsOutOfRange(-2.0).to_string().contains("-2"));
}

/// The lead's span is the same length in the signed unit, and a negative span is refused.
#[test]
fn the_span_round_trips_and_refuses_a_negative_one() {
    let lead = CountInBeats::of(1.5);
    assert_eq!(CountInBeats::try_from(lead.span()), Ok(lead));
    assert_eq!(CountInBeats::ZERO.span(), BeatDuration::new(0.0));
    assert_eq!(
        CountInBeats::try_from(BeatDuration::new(-1.0)),
        Err(CountInBeatsOutOfRange(-1.0))
    );
}
