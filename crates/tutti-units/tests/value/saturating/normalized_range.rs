//! `Normalized` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, Normalized, NormalizedOutOfRange, Samples, Unit};

/// A normalized value is within `0..=1`, both ends included.
#[test]
fn a_normalized_value_is_within_zero_and_one() {
    let c = RangeContract {
        new: Normalized::new,
        get: Normalized::get,
        of: Some(Normalized::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.25, 0.5, 1.0],
        invalid: &[
            -f64::MIN_POSITIVE,
            -1.0,
            1.0 + f64::EPSILON,
            40.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Normalized::try_from(2.0), Err(NormalizedOutOfRange(2.0)));
    assert!(NormalizedOutOfRange(2.0).to_string().contains("2"));
    assert!(
        NormalizedOutOfRange(2.0).to_string().contains("0..=1"),
        "{}",
        NormalizedOutOfRange(2.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Normalized::from_raw(1.5), Normalized::MAX);
    assert_eq!(Normalized::from_raw(-0.5), Normalized::MIN);
    assert_eq!(Normalized::from_raw(20_000.0).get(), 1.0);
    assert_eq!(Normalized::from_raw(f64::NAN).get(), 0.0);
    assert_eq!(Normalized::from_raw(f64::INFINITY), Normalized::MAX);
    assert_eq!(Normalized::from_raw(f64::NEG_INFINITY), Normalized::MIN);
    assert_eq!(Normalized::from_raw(f64::NAN), Normalized::NEUTRAL);
    assert_eq!(Normalized::clamped(f64::NAN), Normalized::NEUTRAL);
    assert_eq!(Normalized::from_raw(0.5).get(), 0.5);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Normalized::default(), Normalized::NEUTRAL);
    assert_eq!(Normalized::new(0.0), Some(Normalized::default()));
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        Normalized::new(-0.0).unwrap(),
        Normalized::from_raw(-0.0),
        Normalized::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, Normalized::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(Normalized::MIN < Normalized::MAX);
    assert_eq!(Normalized::MIN.min(Normalized::MAX), Normalized::MIN);
    assert_eq!(Normalized::MIN.max(Normalized::MAX), Normalized::MAX);
    assert_eq!(
        Normalized::of(0.5).clamp(Normalized::MIN, Normalized::MAX),
        Normalized::of(0.5)
    );
    assert_eq!(
        Normalized::NEUTRAL.clamp(Normalized::MAX, Normalized::MAX),
        Normalized::MAX
    );
}

/// A plain value is not a normalized one: `new` refuses it and `clamped` saturates it, so
/// `set_parameter(id, 20_000.0)` against a `[10, 22050]` Hz cutoff cannot be mistaken for a
/// plain write.
#[test]
fn a_plain_value_cannot_masquerade_as_a_normalized_one() {
    assert_eq!(Normalized::clamped(20_000.0).get(), 1.0);
    assert_eq!(Normalized::new(20_000.0), None);
}

/// `progress` is `done / of` pinned onto `0..=1`: `of == 0` reads as arrived unless `done` is
/// 0 too.
#[test]
fn progress_is_done_over_of_pinned_onto_the_unit_interval() {
    let progress = |done, of| Normalized::progress(Samples::new(done), Samples::new(of));
    assert_eq!(progress(1, 4), Normalized::of(0.25));
    assert_eq!(progress(4, 4), Normalized::of(1.0));
    assert_eq!(progress(9, 4), Normalized::of(1.0));
    assert_eq!(progress(3, 0), Normalized::of(1.0));
    assert_eq!(progress(0, 0), Normalized::of(0.0));
}
