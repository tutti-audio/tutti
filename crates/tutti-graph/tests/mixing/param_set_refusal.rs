//! `ParamSet::set` refuses what the param's declared unit refuses, whole: the
//! cell keeps its value, and "no such param" and "refused value" are two
//! named errors.
//!
//! - a unit with no range of its own refuses NaN and the infinities only;
//! - a range-checked unit refuses by its own `new`, never by a copy of its range;
//! - a switch (`bool`) refuses NaN and the infinities only;
//! - an address the node lacks, at any index, is `NoSuchParam`.

use std::sync::atomic::Ordering;

use tutti_graph::{DeclaredUnit, ParamSet, ParamValue, SetError};
use tutti_rt::{Param, ParamCell};
use tutti_units::{Hz, Normalized, UnitAddr, UnitParam};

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
        assert!(Normalized::new(bad).is_none(), "{bad}");
        assert_refused(&set, &cell, UnitParam::Wet, bad, 0.25);
    }
    for good in [0.0, 1.0, 0.75] {
        assert!(Normalized::new(good).is_some(), "{good}");
        assert_eq!(set.set(UnitParam::Wet, good), Ok(()));
        assert_eq!(set.get(UnitParam::Wet), Some(good));
    }
}

/// A switch takes any finite number (at or above one half is on) and refuses
/// NaN and the infinities.
#[test]
fn a_switch_refuses_nan_and_infinity_and_keeps_its_value() {
    let (set, cell) = one::<bool>(UnitParam::Bypass, 1.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_refused(&set, &cell, UnitParam::Bypass, bad, 1.0);
    }
    assert_eq!(set.set(UnitParam::Bypass, 0.49), Ok(()));
    assert_eq!(set.get(UnitParam::Bypass), Some(0.49));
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
