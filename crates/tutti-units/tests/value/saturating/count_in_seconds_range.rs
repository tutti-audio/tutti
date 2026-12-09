//! `CountInSeconds` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{CountInSeconds, CountInSecondsOutOfRange, Interval, Seconds, Unit};

/// A lead is within `0..=f64::MAX` seconds, so a count-in never begins after its start.
#[test]
fn a_lead_is_within_zero_and_f64_max() {
    let c = RangeContract {
        new: CountInSeconds::new,
        get: CountInSeconds::get,
        of: Some(CountInSeconds::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 1.0, 4.0, f64::MAX],
        invalid: &[-1e-300, -4.0, f64::NEG_INFINITY, f64::INFINITY, f64::NAN],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(
        CountInSeconds::try_from(-1.0),
        Err(CountInSecondsOutOfRange(-1.0))
    );
    assert!(CountInSecondsOutOfRange(-1.0).to_string().contains("-1"));
    assert!(
        CountInSecondsOutOfRange(-1.0)
            .to_string()
            .contains("0..=f64::MAX"),
        "{}",
        CountInSecondsOutOfRange(-1.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(CountInSeconds::from_raw(-1.0), CountInSeconds::MIN);
    assert_eq!(CountInSeconds::from_raw(-1e300), CountInSeconds::ZERO);
    assert_eq!(CountInSeconds::from_raw(f64::MAX), CountInSeconds::MAX);
    assert_eq!(CountInSeconds::from_raw(f64::INFINITY), CountInSeconds::MAX);
    assert_eq!(
        CountInSeconds::from_raw(f64::NEG_INFINITY),
        CountInSeconds::MIN
    );
    assert_eq!(CountInSeconds::from_raw(f64::NAN), CountInSeconds::NEUTRAL);
    assert_eq!(CountInSeconds::clamped(f64::NAN), CountInSeconds::NEUTRAL);
    assert_eq!(CountInSeconds::from_raw(1.5).get(), 1.5);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(CountInSeconds::default(), CountInSeconds::NEUTRAL);
    assert_eq!(CountInSeconds::new(0.0), Some(CountInSeconds::default()));
    assert_eq!(CountInSeconds::ZERO, CountInSeconds::NEUTRAL);
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        CountInSeconds::new(-0.0).unwrap(),
        CountInSeconds::from_raw(-0.0),
        CountInSeconds::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, CountInSeconds::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(CountInSeconds::MIN < CountInSeconds::MAX);
    assert_eq!(
        CountInSeconds::MIN.min(CountInSeconds::MAX),
        CountInSeconds::MIN
    );
    assert_eq!(
        CountInSeconds::MIN.max(CountInSeconds::MAX),
        CountInSeconds::MAX
    );
    assert_eq!(
        CountInSeconds::of(1.5).clamp(CountInSeconds::MIN, CountInSeconds::MAX),
        CountInSeconds::of(1.5)
    );
    assert_eq!(
        CountInSeconds::NEUTRAL.clamp(CountInSeconds::MAX, CountInSeconds::MAX),
        CountInSeconds::MAX
    );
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
