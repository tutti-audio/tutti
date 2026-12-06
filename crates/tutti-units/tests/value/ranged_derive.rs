//! `#[derive(Ranged)]` writes the range-checked contract over a predicate, and `of` is a
//! constant.

use tutti_fixtures::{RangeContract, check_range_contract};
use tutti_units::{Quantity, Ranged};

/// A finite value in `0..=2`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = ClosedOutOfRange, what = "finite and within 0..=2", valid = |raw| raw >= 0.0 && raw <= 2.0)]
struct Closed(f64);

/// A count of `1..=8`.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(error = CountOutOfRange, what = "within 1..=8", valid = |k| k >= 1 && k <= 8)]
struct Count(u8);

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

/// A non-`Unit` `f64` raw gets its `Quantity` from the derive, and a `no_quantity` type is a
/// `Unit`, so it already has the blanket one and the two cannot overlap.
#[test]
fn quantity_is_written_for_a_non_unit_and_a_no_quantity_type_is_a_unit() {
    fn quantity<Q: Quantity>(_: Q) {}
    fn unit<U: tutti_units::Unit>(_: U) {}
    quantity(tutti_units::FramesPerBeat::new(24_000.0).expect("in range"));
    unit(tutti_units::Normalized::new(0.5).expect("in range"));
}
