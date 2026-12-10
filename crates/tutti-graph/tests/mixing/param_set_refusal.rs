//! `ParamSet::set` refuses what the param's declared unit refuses, whole: the
//! cell keeps its value, and "no such param" and "refused value" are two
//! named errors.
//!
//! - a unit with no range of its own refuses NaN and the infinities only;
//! - a range-checked unit refuses by its own `new`, never by a copy of its range;
//! - a stepped switch (`bool`) refuses what is not one of its steps;
//! - an address the node lacks, at any index, is `NoSuchParam`.

use std::sync::atomic::Ordering;

use tutti_graph_node::{DeclaredUnit, ParamSet, ParamValue, SetError};
use tutti_rt::{Param, ParamCell};
use tutti_units::{
    Balance, BitDepth, Elevation, Feedback, HoldFactor, Hz, Mix, Normalized, Pan, Resonance,
    Spread, StereoWidth, UnitAddr, UnitParam,
};

/// A set of one param, declared in `U`, holding `initial`; and its cell.
fn one<U: ParamValue>(param: UnitParam, initial: f64) -> (ParamSet, ParamCell) {
    let cell: ParamCell = Param::new(Hz::new(initial)).as_atomic().into();
    let set = ParamSet::builder()
        .param(DeclaredUnit::of::<U>(), param, cell.clone())
        .build();
    (set, cell)
}

/// Writes `value` and checks it was refused and the cell kept `kept`.
fn assert_refused(set: &ParamSet, cell: &ParamCell, param: UnitParam, value: f64, kept: f64) {
    match set.set(param, value) {
        // NaN is not equal to itself: the refusal names the value by its bits.
        Err(SetError::Refused {
            param: at,
            value: got,
        }) => {
            assert_eq!(at, UnitAddr::from(param));
            assert_eq!(got.to_bits(), value.to_bits(), "{param:?} {value}");
        }
        other => panic!("{param:?} {value}: {other:?}"),
    }
    assert_eq!(cell.load(Ordering::Acquire), kept, "{param:?} {value}");
    assert_eq!(set.get(param), Some(kept));
}

/// A unit without a range of its own takes any finite number and refuses
/// NaN and the infinities.
#[test]
fn a_finite_only_unit_refuses_nan_and_infinity_and_keeps_its_value() {
    let (set, cell) = one::<Hz>(UnitParam::Cutoff, 1_000.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_refused(&set, &cell, UnitParam::Cutoff, bad, 1_000.0);
    }
    assert_eq!(set.set(UnitParam::Cutoff, -3.0e30), Ok(()));
    assert_eq!(set.get(UnitParam::Cutoff), Some(-3.0e30));
}

/// A range-checked unit refuses by its own `new`: a value outside its range
/// is refused as NaN is, and a value inside lands.
#[test]
fn a_ranged_unit_refuses_what_its_own_constructor_refuses() {
    let (set, cell) = one::<Normalized>(UnitParam::Wet, 0.25);
    for bad in [f64::NAN, f64::INFINITY, 1.5, -0.001] {
        assert_refused(&set, &cell, UnitParam::Wet, bad, 0.25);
    }
    for good in [0.0, 1.0, 0.75] {
        assert_eq!(set.set(UnitParam::Wet, good), Ok(()));
        assert_eq!(set.get(UnitParam::Wet), Some(good));
    }
}

/// A saturating unit refuses, through its own `new`, every value outside its range and every
/// non-finite one, and the cell keeps `kept`; a value on either end lands.
fn assert_range_refused<U: ParamValue>(
    param: UnitParam,
    kept: f64,
    ends: [f64; 2],
    past: [f64; 2],
) {
    let (set, cell) = one::<U>(param, kept);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, past[0], past[1]] {
        assert_refused(&set, &cell, param, bad, kept);
    }
    for end in ends {
        assert_eq!(set.set(param, end), Ok(()));
        assert_eq!(set.get(param), Some(end));
    }
}

#[test]
fn a_pan_refuses_what_is_outside_minus_one_to_one() {
    assert_range_refused::<Pan>(UnitParam::Pan, 0.25, [-1.0, 1.0], [-1.5, 1.5]);
}

#[test]
fn a_balance_refuses_what_is_outside_minus_one_to_one() {
    assert_range_refused::<Balance>(UnitParam::Balance, -0.5, [-1.0, 1.0], [-2.0, 1.0001]);
}

#[test]
fn a_spread_refuses_what_is_outside_zero_to_one() {
    assert_range_refused::<Spread>(UnitParam::Spread, 0.5, [0.0, 1.0], [-0.001, 1.5]);
}

#[test]
fn a_stereo_width_refuses_what_is_outside_zero_to_twelve() {
    assert_range_refused::<StereoWidth>(UnitParam::StereoWidth, 1.0, [0.0, 12.0], [-0.5, 12.5]);
}

/// A delay's feedback cell holds a `Feedback`: the stability bound lands, unity does not.
#[test]
fn a_feedback_refuses_what_is_outside_zero_to_the_stable_bound() {
    assert_range_refused::<Feedback>(
        UnitParam::Feedback,
        0.3,
        [0.0, Feedback::MAX_STABLE.get()],
        [-0.001, 1.0],
    );
}

/// A reverb's size or diffusion cell holds a `Mix`: both ends land, a value past one or a
/// non-finite one does not.
#[test]
fn a_mix_refuses_what_is_outside_zero_to_one() {
    assert_range_refused::<Mix>(UnitParam::Diffusion, 0.5, [0.0, 1.0], [-0.001, 1.001]);
}

/// The ladder's `Q` cell holds a `Resonance`.
#[test]
fn a_resonance_refuses_what_is_outside_zero_to_one() {
    assert_range_refused::<Resonance>(UnitParam::Q, 0.3, [0.0, 1.0], [-0.001, 1.5]);
}

#[test]
fn an_elevation_refuses_what_is_outside_the_poles() {
    assert_range_refused::<Elevation>(UnitParam::Elevation, 10.0, [-90.0, 90.0], [-91.0, 91.0]);
}

#[test]
fn a_bit_depth_refuses_what_is_outside_one_to_thirty_two() {
    assert_range_refused::<BitDepth>(UnitParam::BitDepth, 12.0, [1.0, 32.0], [0.5, 33.0]);
}

#[test]
fn a_hold_factor_refuses_what_is_below_one_or_beyond_a_frame_count() {
    assert_range_refused::<HoldFactor>(
        UnitParam::HoldFactor,
        4.0,
        [1.0, 4_294_967_295.0],
        [0.5, 4_294_967_296.0],
    );
}

/// A switch takes its two steps, 0 and 1, and refuses every other number, NaN
/// and the infinities, keeping its value.
#[test]
fn a_switch_refuses_what_is_not_a_step_and_keeps_its_value() {
    let (set, cell) = one::<bool>(UnitParam::Bypass, 1.0);
    for bad in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.49,
        1.5,
        2.0,
        -1.0,
    ] {
        assert_refused(&set, &cell, UnitParam::Bypass, bad, 1.0);
    }
    assert_eq!(set.set(UnitParam::Bypass, 0.0), Ok(()));
    assert_eq!(set.get(UnitParam::Bypass), Some(0.0));
}

/// An address the set lacks is `NoSuchParam`: another kind, and the declared
/// kind at an index it does not have, and nothing is written.
#[test]
fn an_absent_address_is_no_such_param_at_any_index() {
    let (set, cell) = one::<Hz>(UnitParam::Cutoff, 1_000.0);
    for absent in [
        UnitAddr::from(UnitParam::Q),
        UnitAddr::new(UnitParam::Cutoff, 1),
    ] {
        assert_eq!(set.set(absent, 5.0), Err(SetError::NoSuchParam(absent)));
        assert_eq!(set.get(absent), None);
    }
    assert_eq!(cell.load(Ordering::Acquire), 1_000.0);
}
