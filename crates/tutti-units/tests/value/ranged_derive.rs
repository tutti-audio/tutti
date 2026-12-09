//! `#[derive(Ranged)]` writes the range-checked contract over a predicate, and `of` is a
//! constant.

use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Interval, Quantity, Ranged, Unit};

/// A finite value in `0..=2`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = ClosedOutOfRange, what = "finite and within 0..=2", valid = |raw| raw >= 0.0 && raw <= 2.0)]
struct Closed(f64);

/// A count of `1..=8`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = CountOutOfRange, what = "within 1..=8", valid = |k| k >= 1 && k <= 8)]
struct Count(u8);

/// A tilt in `-1..=1`, neutral `0`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = TiltOutOfRange, min = -1.0, max = 1.0, neutral = 0.0)]
struct Tilt(f64);

/// A level in `0..=4`, neutral `1`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = LevelOutOfRange, min = 0.0, max = 4.0, neutral = 1.0)]
struct Level(f64);

/// A value from `0` to the largest float, neutral `0`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = BigOutOfRange, min = 0.0, max = f64::MAX, neutral = 0.0)]
struct Big(f64);

const TWO: Closed = Closed::of(2.0);

/// The range of a predicate is exactly the raws it accepts: a NaN and an infinity fail the
/// comparisons, and nothing is clamped.
#[test]
fn a_float_predicate_refuses_nan_and_the_infinities() {
    check_range_contract(&RangeContract {
        new: Closed::new,
        get: Closed::get,
        of: Some(Closed::of),
        valid: &[0.0, 1.0, 2.0],
        invalid: &[-0.0001, 2.0001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY],
    });
    check_range_contract(&RangeContract {
        new: Count::new,
        get: Count::get,
        of: Some(Count::of),
        valid: &[1, 8],
        invalid: &[0, 9, u8::MAX],
    });
}

/// `of` is usable in a constant and a refused literal panics with the range's words.
#[test]
fn of_is_const_and_a_refused_literal_panics_naming_the_range() {
    assert_eq!(TWO.get(), 2.0);
    let panic = std::panic::catch_unwind(|| Count::of(9)).expect_err("9 is refused");
    let text = panic
        .downcast_ref::<&str>()
        .copied()
        .expect("a str payload");
    assert_eq!(text, "not within 1..=8");
}

/// The refused raw rides in the error, whose text names it and the range.
#[test]
fn try_from_carries_the_refused_raw() {
    assert_eq!(Count::try_from(9), Err(CountOutOfRange(9)));
    assert_eq!(
        CountOutOfRange(9).to_string(),
        "9 is not within 1..=8".to_string()
    );
    assert_eq!(u8::from(Count::of(3)), 3);
}

/// An `f64` raw is a `Quantity` reading its raw.
#[test]
fn an_f64_raw_is_a_quantity_reading_its_raw() {
    assert_eq!(Closed::of(1.5).value(), 1.5);
}

/// A non-`Unit` `f64` raw gets its `Quantity` from the derive, and an interval type is a
/// `Unit`, so it already has the blanket one and the two cannot overlap.
#[test]
fn quantity_is_written_for_a_non_unit_and_an_interval_type_is_a_unit() {
    fn quantity<Q: Quantity>(_: Q) {}
    fn unit<U: tutti_units::Unit>(_: U) {}
    quantity(tutti_units::FramesPerBeat::new(24_000.0).expect("in range"));
    unit(tutti_units::Normalized::new(0.5).expect("in range"));
}

/// The interval form refuses outside its literals and writes its words from them.
#[test]
fn an_interval_is_checked_against_its_literals() {
    check_range_contract(&RangeContract {
        new: Level::new,
        get: Level::get,
        of: Some(Level::of),
        valid: &[0.0, 1.0, 4.0],
        invalid: &[-0.1, 4.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY],
    });
    assert_eq!(LevelOutOfRange(5.0).to_string(), "5.0 is not within 0..=4");
}

/// `from_raw` holds the interval: past an end it lands on the end, an infinity on its nearer
/// end, a NaN on the neutral, and a value inside passes untouched.
#[test]
fn an_interval_saturates_through_from_raw() {
    assert_eq!(Level::from_raw(9.0), Level::MAX);
    assert_eq!(Level::from_raw(-9.0), Level::MIN);
    assert_eq!(Level::from_raw(f64::INFINITY), Level::MAX);
    assert_eq!(Level::from_raw(f64::NEG_INFINITY), Level::MIN);
    assert_eq!(Level::from_raw(f64::NAN).get(), 1.0);
    assert_eq!(Level::from_raw(2.5).get(), 2.5);
    assert_eq!(Level::clamped(f64::NAN), Level::default());
    assert_eq!(Level::of(3.0).to_raw(), 3.0);
}

/// A unit with a declared interval is a `Quantity` through the blanket impl, orders, prints
/// its raw and has the interval's `min`, `max` and `clamp`.
#[test]
fn an_interval_orders_prints_and_clamps() {
    assert_eq!(Level::of(2.5).value(), 2.5);
    assert!(Level::MIN < Level::MAX);
    assert_eq!(Level::of(2.5).to_string(), "2.5");
    assert_eq!(Level::of(1.0).max(Level::of(3.0)), Level::of(3.0));
    assert_eq!(Level::of(1.0).min(Level::of(3.0)), Level::of(1.0));
    assert_eq!(
        Level::of(3.5).clamp(Level::of(1.0), Level::of(2.0)),
        Level::of(2.0)
    );
    assert_eq!(
        Level::of(0.5).clamp(Level::of(1.0), Level::of(2.0)),
        Level::of(1.0)
    );
    assert_eq!(
        Level::of(1.5).clamp(Level::of(1.0), Level::of(2.0)),
        Level::of(1.5)
    );
}

/// `clamp` refuses an inverted pair, as `f64::clamp` does.
#[test]
#[should_panic(expected = "lower end")]
fn clamp_panics_when_the_ends_are_inverted() {
    let _ = Level::of(1.0).clamp(Level::of(2.0), Level::of(1.0));
}

/// A symmetric interval negates inside itself and defaults to its neutral.
#[test]
fn a_symmetric_interval_negates() {
    assert_eq!(-Tilt::MAX, Tilt::MIN);
    assert_eq!(-Tilt::of(0.25), Tilt::of(-0.25));
    assert_eq!(Tilt::default().get(), 0.0);
    assert_eq!(Level::default().get(), 1.0);
}

/// An `f64` bound may be `f64::MAX`: the error names it, and an infinity lands on it.
#[test]
fn an_interval_may_end_at_f64_max() {
    assert_eq!(Big::MAX.get(), f64::MAX);
    assert_eq!(Big::new(f64::INFINITY), None);
    assert_eq!(Big::from_raw(f64::INFINITY), Big::MAX);
    assert_eq!(Big::from_raw(-1.0), Big::MIN);
    assert_eq!(
        BigOutOfRange(-1.0).to_string(),
        "-1.0 is not within 0..=f64::MAX"
    );
}

/// No `f64` unit holds negative zero: `new`, `from_raw`, `clamped` and `Neg` of either form
/// store positive zero, for a range that starts at zero and one that crosses it.
#[test]
fn negative_zero_is_held_as_positive_zero() {
    let held = [
        Closed::new(-0.0).unwrap().get(),
        Big::new(-0.0).unwrap().get(),
        Big::from_raw(-0.0).get(),
        Big::clamped(-0.0).get(),
        Tilt::new(-0.0).unwrap().get(),
        Tilt::from_raw(-0.0).get(),
        Tilt::clamped(-0.0).get(),
        (-Tilt::of(0.0)).get(),
    ];
    for raw in held {
        assert_eq!(raw, 0.0);
        assert!(raw.is_sign_positive());
    }
}
