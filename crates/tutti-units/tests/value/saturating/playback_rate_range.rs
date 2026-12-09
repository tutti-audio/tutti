//! `PlaybackRate` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, PlaybackRate, PlaybackRateOutOfRange, Unit};

/// A rate is within `0.25..=4.0`, both ends included; NaN, the infinities, zero and negatives are refused.
#[test]
fn a_rate_is_within_a_quarter_and_four() {
    let c = RangeContract {
        new: PlaybackRate::new,
        get: PlaybackRate::get,
        of: Some(PlaybackRate::of),
        valid: &[0.25, 0.5, 1.0, 2.0, 4.0],
        invalid: &[
            0.2499,
            4.0001,
            0.0,
            -0.0,
            -1.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(
        PlaybackRate::try_from(8.0),
        Err(PlaybackRateOutOfRange(8.0))
    );
    assert!(PlaybackRateOutOfRange(8.0).to_string().contains("8"));
    assert!(
        PlaybackRateOutOfRange(8.0).to_string().contains("0.25..=4"),
        "{}",
        PlaybackRateOutOfRange(8.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(PlaybackRate::from_raw(8.0), PlaybackRate::MAX);
    assert_eq!(PlaybackRate::from_raw(10.0).get(), 4.0);
    assert_eq!(PlaybackRate::from_raw(0.1), PlaybackRate::MIN);
    assert_eq!(PlaybackRate::from_raw(1e300), PlaybackRate::MAX);
    assert_eq!(PlaybackRate::from_raw(f64::NAN).get(), 1.0);
    assert_eq!(PlaybackRate::from_raw(f64::INFINITY), PlaybackRate::MAX);
    assert_eq!(PlaybackRate::from_raw(f64::NEG_INFINITY), PlaybackRate::MIN);
    assert_eq!(PlaybackRate::from_raw(f64::NAN), PlaybackRate::NEUTRAL);
    assert_eq!(PlaybackRate::clamped(f64::NAN), PlaybackRate::NEUTRAL);
    assert_eq!(PlaybackRate::from_raw(2.0).get(), 2.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(PlaybackRate::default(), PlaybackRate::NEUTRAL);
    assert_eq!(PlaybackRate::new(1.0), Some(PlaybackRate::default()));
    assert_eq!(PlaybackRate::UNITY, PlaybackRate::NEUTRAL);
    assert_eq!(PlaybackRate::default().get(), 1.0);
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(PlaybackRate::MIN < PlaybackRate::MAX);
    assert_eq!(PlaybackRate::MIN.min(PlaybackRate::MAX), PlaybackRate::MIN);
    assert_eq!(PlaybackRate::MIN.max(PlaybackRate::MAX), PlaybackRate::MAX);
    assert_eq!(
        PlaybackRate::of(2.0).clamp(PlaybackRate::MIN, PlaybackRate::MAX),
        PlaybackRate::of(2.0)
    );
    assert_eq!(
        PlaybackRate::NEUTRAL.clamp(PlaybackRate::MAX, PlaybackRate::MAX),
        PlaybackRate::MAX
    );
}
