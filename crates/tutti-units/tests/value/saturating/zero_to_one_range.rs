//! `Spread`, `Resonance` and `Mix`, the units over `0.0..=1.0`, and `Feedback`, over `0.0..=0.99`, keep the range-checked contract: `new`
//! refuses, `TryFrom` and serde agree with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{
    Feedback, FeedbackOutOfRange, Interval, Mix, MixOutOfRange, Resonance, ResonanceOutOfRange,
    Spread, SpreadOutOfRange, Unit,
};

/// A spread is finite and within `0.0..=1.0`, both ends included.
#[test]
fn a_spread_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: Spread::new,
        get: Spread::get,
        of: Some(Spread::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 1.0],
        invalid: &[
            -f64::MIN_POSITIVE,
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
    assert_eq!(Spread::try_from(2.0), Err(SpreadOutOfRange(2.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(Spread::from_raw(0.0).get(), 0.0);
    assert_eq!(Spread::from_raw(1.0).get(), 1.0);
    assert_eq!(Spread::from_raw(f64::INFINITY), Spread::MAX);
    assert_eq!(Spread::from_raw(f64::NEG_INFINITY), Spread::MIN);
    assert_eq!(Spread::from_raw(f64::MAX), Spread::MAX);
    assert_eq!(Spread::from_raw(f64::NAN).get(), 0.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(Spread::default().get(), 0.0);
    assert_eq!(Spread::new(0.0), Some(Spread::default()));
}

/// The type orders by its raw.
#[test]
fn the_ends_order() {
    assert!(Spread::MIN < Spread::MAX);
    assert_eq!(Spread::MIN.min(Spread::MAX), Spread::MIN);
}

/// A resonance is finite and within `0.0..=1.0`, the self-oscillation threshold included.
#[test]
fn a_resonance_is_finite_and_within_zero_to_one() {
    let c = RangeContract {
        new: Resonance::new,
        get: Resonance::get,
        of: Some(Resonance::of),
        valid: &[0.0, 0.3, 0.999_999, 1.0 - f64::EPSILON, 1.0],
        invalid: &[
            -0.0000001,
            1.0000001,
            4.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Resonance::try_from(1.5), Err(ResonanceOutOfRange(1.5)));
    assert_eq!(Resonance::try_from(-0.5), Err(ResonanceOutOfRange(-0.5)));
    assert_eq!(Resonance::new(1.0), Some(Resonance::SELF_OSCILLATION));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads none.
#[test]
fn a_resonance_from_raw_saturates_and_a_nan_reads_none() {
    assert_eq!(Resonance::from_raw(1.5), Resonance::SELF_OSCILLATION);
    assert_eq!(Resonance::from_raw(-1.0), Resonance::NONE);
    assert_eq!(
        Resonance::from_raw(f64::INFINITY),
        Resonance::SELF_OSCILLATION
    );
    assert_eq!(Resonance::from_raw(f64::NEG_INFINITY), Resonance::NONE);
    assert_eq!(Resonance::from_raw(f64::NAN), Resonance::NONE);
}

/// The default is none, and it is a valid value.
#[test]
fn a_resonance_default_is_the_valid_none() {
    assert_eq!(Resonance::default(), Resonance::NONE);
    assert_eq!(Resonance::new(0.0), Some(Resonance::default()));
}

/// A feedback coefficient is finite and within `0.0..=0.99`: the stability bound is valid, unity is not.
#[test]
fn a_feedback_is_finite_and_below_unity() {
    let c = RangeContract {
        new: Feedback::new,
        get: Feedback::get,
        of: Some(Feedback::of),
        valid: &[0.0, 0.3, 0.98, 0.99],
        invalid: &[
            -f64::MIN_POSITIVE,
            0.990_000_1,
            1.0,
            2.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Feedback::try_from(1.0), Err(FeedbackOutOfRange(1.0)));
    assert_eq!(Feedback::new(0.99), Some(Feedback::MAX_STABLE));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads none.
#[test]
fn from_raw_saturates_and_a_nan_reads_none() {
    assert_eq!(Feedback::from_raw(1.5), Feedback::MAX_STABLE);
    assert_eq!(Feedback::from_raw(-0.2), Feedback::NONE);
    assert_eq!(Feedback::from_raw(f64::INFINITY), Feedback::MAX_STABLE);
    assert_eq!(Feedback::from_raw(f64::NEG_INFINITY), Feedback::NONE);
    assert_eq!(Feedback::from_raw(f64::NAN), Feedback::NONE);
}

/// The default is none, and it is a valid value; the ceiling is below the unity at which a loop never decays.
#[test]
fn the_default_is_none_and_the_ceiling_decays() {
    assert_eq!(Feedback::default(), Feedback::NONE);
    assert_eq!(Feedback::new(0.0), Some(Feedback::default()));
    assert!(Feedback::MAX_STABLE.get() < 1.0);
}

/// A mix is finite and within `0.0..=1.0`, both ends included.
#[test]
fn a_mix_is_finite_and_within_zero_to_one() {
    let c = RangeContract {
        new: Mix::new,
        get: Mix::get,
        of: Some(Mix::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 1.0],
        invalid: &[
            -f64::MIN_POSITIVE,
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
    assert_eq!(Mix::try_from(1.5), Err(MixOutOfRange(1.5)));
    assert_eq!(Mix::new(0.0), Some(Mix::DRY));
    assert_eq!(Mix::new(1.0), Some(Mix::WET));
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral, which is wet.
#[test]
fn a_mix_from_raw_saturates_and_a_nan_reads_wet() {
    assert_eq!(Mix::from_raw(1.5), Mix::WET);
    assert_eq!(Mix::from_raw(-0.5), Mix::DRY);
    assert_eq!(Mix::from_raw(f64::INFINITY), Mix::WET);
    assert_eq!(Mix::from_raw(f64::NEG_INFINITY), Mix::DRY);
    assert_eq!(Mix::from_raw(f64::NAN), Mix::WET);
    assert_eq!(Mix::from_raw(0.25).get(), 0.25);
}

/// The default is wet, the node as it is, and it is a valid value; the ends are the consts.
#[test]
fn a_mix_default_is_the_valid_wet() {
    assert_eq!(Mix::default(), Mix::WET);
    assert_eq!(Mix::new(1.0), Some(Mix::default()));
    assert_eq!((Mix::DRY, Mix::WET), (Mix::MIN, Mix::MAX));
}

/// The type orders by its raw.
#[test]
fn a_mix_orders_by_its_raw() {
    assert!(Mix::DRY < Mix::WET);
    assert_eq!(Mix::DRY.min(Mix::WET), Mix::DRY);
    assert_eq!(Mix::of(0.5).clamp(Mix::DRY, Mix::of(0.25)), Mix::of(0.25));
}
