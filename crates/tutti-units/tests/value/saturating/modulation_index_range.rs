//! `ModulationIndex` keeps the range-checked contract: `new` refuses, `TryFrom` and serde agree with it,
//! and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, ModulationIndex, ModulationIndexOutOfRange, Unit};

/// A modulation index is within `0..=f64::MAX`: zero is an index, a negative is not.
#[test]
fn a_modulation_index_is_within_zero_and_f64_max() {
    let c = RangeContract {
        new: ModulationIndex::new,
        get: ModulationIndex::get,
        of: Some(ModulationIndex::of),
        valid: &[0.0, f64::MIN_POSITIVE, 0.5, 8.0, f64::MAX],
        invalid: &[
            -1.0,
            -f64::MIN_POSITIVE,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(
        ModulationIndex::try_from(-5.0),
        Err(ModulationIndexOutOfRange(-5.0))
    );
    assert!(ModulationIndexOutOfRange(-5.0).to_string().contains("-5"));
    assert!(
        ModulationIndexOutOfRange(-5.0)
            .to_string()
            .contains("0..=f64::MAX"),
        "{}",
        ModulationIndexOutOfRange(-5.0)
    );
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn from_raw_saturates_and_a_nan_reads_the_neutral() {
    assert_eq!(ModulationIndex::from_raw(-1.0), ModulationIndex::MIN);
    assert_eq!(ModulationIndex::from_raw(-1e300), ModulationIndex::ZERO);
    assert_eq!(ModulationIndex::from_raw(f64::MAX), ModulationIndex::MAX);
    assert_eq!(
        ModulationIndex::from_raw(f64::INFINITY),
        ModulationIndex::MAX
    );
    assert_eq!(
        ModulationIndex::from_raw(f64::NEG_INFINITY),
        ModulationIndex::MIN
    );
    assert_eq!(
        ModulationIndex::from_raw(f64::NAN),
        ModulationIndex::NEUTRAL
    );
    assert_eq!(ModulationIndex::clamped(f64::NAN), ModulationIndex::NEUTRAL);
    assert_eq!(ModulationIndex::from_raw(1.25).get(), 1.25);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn the_default_is_the_valid_neutral() {
    assert_eq!(ModulationIndex::default(), ModulationIndex::NEUTRAL);
    assert_eq!(ModulationIndex::new(0.0), Some(ModulationIndex::default()));
    assert_eq!(ModulationIndex::ZERO, ModulationIndex::NEUTRAL);
}

/// A negative zero is accepted and held as positive zero, so no value reads its sign.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        ModulationIndex::new(-0.0).unwrap(),
        ModulationIndex::from_raw(-0.0),
        ModulationIndex::clamped(-0.0),
    ];
    for value in held {
        assert!(value.get().is_sign_positive(), "{value}");
        assert_eq!(value, ModulationIndex::NEUTRAL);
    }
}

/// The type orders by its raw, and `Interval` is its min, max and clamp.
#[test]
fn the_ends_order_and_clamp_through_interval() {
    assert!(ModulationIndex::MIN < ModulationIndex::MAX);
    assert_eq!(
        ModulationIndex::MIN.min(ModulationIndex::MAX),
        ModulationIndex::MIN
    );
    assert_eq!(
        ModulationIndex::MIN.max(ModulationIndex::MAX),
        ModulationIndex::MAX
    );
    assert_eq!(
        ModulationIndex::of(1.25).clamp(ModulationIndex::MIN, ModulationIndex::MAX),
        ModulationIndex::of(1.25)
    );
    assert_eq!(
        ModulationIndex::NEUTRAL.clamp(ModulationIndex::MAX, ModulationIndex::MAX),
        ModulationIndex::MAX
    );
}
