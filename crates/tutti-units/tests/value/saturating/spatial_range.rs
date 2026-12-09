//! `StereoWidth` and `Elevation` keep the range-checked contract: `new` refuses, `TryFrom` and
//! serde agree with it, and `Unit::from_raw` saturates.

#[cfg(feature = "serde")]
use tutti_fixtures::check_range_serde;
use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{
    ArcDegrees, Elevation, ElevationOutOfRange, Interval, StereoWidth, StereoWidthOutOfRange, Unit,
};

/// A stereo width is finite and within `0.0..=12.0`, both ends included.
#[test]
fn a_stereo_width_is_finite_and_within_its_range() {
    let c = RangeContract {
        new: StereoWidth::new,
        get: StereoWidth::get,
        of: Some(StereoWidth::of),
        valid: &[0.0, 0.5, 1.0, 2.0, 12.0],
        invalid: &[
            -0.0000001,
            12.0000001,
            12.5,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(
        StereoWidth::try_from(12.5),
        Err(StereoWidthOutOfRange(12.5))
    );
}

/// The ceiling is the widest figure the engine produces: a panner offsetting each virtual
/// source by 15 degrees per unit of width reaches half a turn at 12.
#[test]
fn the_ceiling_puts_a_fifteen_degree_offset_at_half_a_turn() {
    assert_eq!(StereoWidth::MAX.get() * 15.0, 180.0);
    assert_eq!(StereoWidth::MONO, StereoWidth::MIN);
    assert_eq!(StereoWidth::NATURAL.get(), 1.0);
}

/// `from_raw` holds the range whatever it is handed: a value past an end lands on that end,
/// an infinity on its nearer end, and a NaN reads the neutral.
#[test]
fn a_width_from_raw_saturates_and_a_nan_reads_natural() {
    assert_eq!(StereoWidth::from_raw(-3.0), StereoWidth::MIN);
    assert_eq!(StereoWidth::from_raw(40.0), StereoWidth::MAX);
    assert_eq!(StereoWidth::from_raw(f64::INFINITY), StereoWidth::MAX);
    assert_eq!(StereoWidth::from_raw(f64::NEG_INFINITY), StereoWidth::MIN);
    assert_eq!(StereoWidth::from_raw(f64::NAN).get(), 1.0);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn a_width_default_is_the_valid_neutral() {
    assert_eq!(StereoWidth::default().get(), 1.0);
    assert_eq!(StereoWidth::new(1.0), Some(StereoWidth::default()));
}

/// The type orders by its raw.
#[test]
fn the_width_ends_order() {
    assert!(StereoWidth::MIN < StereoWidth::MAX);
    assert_eq!(StereoWidth::MIN.min(StereoWidth::MAX), StereoWidth::MIN);
}

/// A height is finite and within `-90.0..=90.0`, both poles included.
#[test]
fn a_height_is_finite_and_within_the_poles() {
    let c = RangeContract {
        new: Elevation::new,
        get: Elevation::get,
        of: Some(Elevation::of),
        valid: &[-90.0, -45.0, 0.0, 45.0, 90.0],
        invalid: &[
            -90.0000001,
            90.0000001,
            91.0,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ],
    };
    check_range_contract(&c);
    #[cfg(feature = "serde")]
    check_range_serde(&c);
    assert_eq!(Elevation::try_from(91.0), Err(ElevationOutOfRange(91.0)));
}

/// `from_raw` holds the range whatever it is handed: a value past a pole lands on it, an
/// infinity on its nearer pole, and a NaN reads level.
#[test]
fn from_raw_saturates_and_a_nan_reads_level() {
    assert_eq!(Elevation::from_raw(120.0), Elevation::UP);
    assert_eq!(Elevation::from_raw(-120.0), Elevation::DOWN);
    assert_eq!(Elevation::from_raw(f64::INFINITY), Elevation::UP);
    assert_eq!(Elevation::from_raw(f64::NEG_INFINITY), Elevation::DOWN);
    assert_eq!(Elevation::from_raw(f64::NAN), Elevation::LEVEL);
}

/// The default is the neutral, and it is a valid value.
#[test]
fn an_elevation_default_is_the_valid_neutral() {
    assert_eq!(Elevation::default(), Elevation::LEVEL);
    assert_eq!(Elevation::new(0.0), Some(Elevation::default()));
}

/// The poles order and negate into each other.
#[test]
fn the_poles_order_and_negate_into_each_other() {
    assert!(Elevation::DOWN < Elevation::UP);
    assert_eq!(Elevation::DOWN.min(Elevation::UP), Elevation::DOWN);
    assert_eq!(-Elevation::UP, Elevation::DOWN);
    assert_eq!(-Elevation::DOWN, Elevation::UP);
}

/// A tilt past a pole stops there, and an interpolation never leaves the poles.
#[test]
fn tilt_by_saturates_at_the_poles_and_lerp_stays_between_them() {
    assert_eq!(Elevation::UP.tilt_by(ArcDegrees::new(10.0)), Elevation::UP);
    assert_eq!(
        Elevation::DOWN.tilt_by(ArcDegrees::new(-10.0)),
        Elevation::DOWN
    );
    assert_eq!(
        Elevation::LEVEL.tilt_by(ArcDegrees::new(30.0)),
        Elevation::of(30.0)
    );
    for t in [-2.0, 0.0, 0.25, 1.0, 3.0] {
        let e = Elevation::DOWN.lerp(Elevation::UP, t);
        assert!((-90.0..=90.0).contains(&e.get()), "t {t}: {e:?}");
    }
}
