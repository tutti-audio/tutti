//! [`LineRange`] and [`ArcRange`]: no end is NaN, a line is in order.

use tutti_units::{ArcDegrees, ArcRange, Azimuth, Hz, LineRange, ParamRange};

/// A NaN at either end is no line; an infinite end is a line; the ends come
/// back as written.
#[test]
fn a_line_range_holds_no_nan_end() {
    let hz = Hz::new;
    assert_eq!(LineRange::new(hz(f64::NAN), hz(1.0)), None);
    assert_eq!(LineRange::new(hz(0.0), hz(f64::NAN)), None);
    assert_eq!(LineRange::new(hz(f64::NAN), hz(f64::NAN)), None);
    let open = LineRange::new(hz(f64::NEG_INFINITY), hz(f64::INFINITY)).expect("infinite ends");
    assert_eq!(ParamRange::from(open), ParamRange::UNBOUNDED);
    let r = LineRange::new(hz(-1.0), hz(2.0)).expect("finite ends");
    assert_eq!((r.lo(), r.hi()), (hz(-1.0), hz(2.0)));
}

/// A line is in order: `lo > hi` is no line, and `lo == hi` is a point.
#[test]
fn a_line_range_is_in_order() {
    let hz = Hz::new;
    assert_eq!(LineRange::new(hz(2.0), hz(1.0)), None);
    assert!(LineRange::new(hz(1.0), hz(1.0)).is_some());
}

/// **An arc holds no NaN and no infinite centre**: a NaN centre or half-span is
/// no arc; an infinite half-span is the whole circle.
#[test]
fn an_arc_holds_no_nan_end() {
    let deg = ArcDegrees::new;
    assert_eq!(ArcRange::new(Azimuth::new(f64::NAN), deg(20.0)), None);
    assert_eq!(ArcRange::new(Azimuth::new(0.0), deg(f64::NAN)), None);
    assert_eq!(ArcRange::new(Azimuth::new(f64::INFINITY), deg(20.0)), None);
    assert!(ArcRange::new(Azimuth::new(0.0), deg(f64::INFINITY)).is_some());
    let behind = ArcRange::new(Azimuth::new(180.0), deg(-20.0)).expect("a finite arc");
    assert_eq!(
        (behind.centre(), behind.half()),
        (Azimuth::new(180.0), deg(20.0))
    );
}
