//! [`ParamRange`]: a bound is never NaN.

use tutti_units::ParamRange;

/// A NaN at either end is no range; an infinite end is a range; `of` is
/// `new` for bounds that are not NaN.
#[test]
fn a_range_holds_no_nan_bound() {
    assert_eq!(ParamRange::new(f64::NAN, 1.0), None);
    assert_eq!(ParamRange::new(0.0, f64::NAN), None);
    assert_eq!(ParamRange::new(f64::NAN, f64::NAN), None);
    let open = ParamRange::new(f64::NEG_INFINITY, f64::INFINITY).expect("infinite bounds");
    assert_eq!(open, ParamRange::UNBOUNDED);
    let r = ParamRange::new(-1.0, 2.0).expect("finite bounds");
    assert_eq!(r, ParamRange::of(-1.0, 2.0));
    assert_eq!((r.min(), r.max()), (-1.0, 2.0));
}

/// `of` refuses a NaN bound by panicking, as a literal's error.
#[test]
#[should_panic(expected = "not NaN")]
fn of_panics_on_a_nan_bound() {
    let _ = ParamRange::of(f64::NAN, 0.0);
}
