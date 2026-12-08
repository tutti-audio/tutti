use super::*;
use crate::{GlideTime, PortamentoConfig, PortamentoMode, UnisonConfig, UnisonVoices};
use tutti_fixtures::{RangeContract, check_range_contract};

/// **The SVF's Q runs from 0.01 to 1000**, the range its coefficients are solved and stable
/// in: both ends are valid, and a Q at or below zero, past the ceiling, or NaN is refused.
#[test]
fn svf_q_takes_exactly_the_stable_range() {
    check_range_contract(&RangeContract {
        new: SvfQ::new,
        get: SvfQ::get,
        of: Some(SvfQ::of),
        valid: &[
            Q::new(SvfControls::MIN_Q),
            Q::BUTTERWORTH,
            Q::new(SvfControls::MAX_Q),
        ],
        invalid: &[
            Q::new(0.0),
            Q::new(-1.0),
            Q::new(0.009_999),
            Q::new(1_000.001),
            Q::new(f64::NAN),
            Q::new(f64::INFINITY),
        ],
    });
}

/// **The sound types' defaults are the documented ones**: no filter modulation, a glide
/// that is off with a tenth of a second at constant time, and a unison stack of one at no
/// detune and a point spread.
#[test]
fn the_sound_types_default_to_the_documented_values() {
    let m = FilterModConfig::new();
    assert_eq!(m.mod_wheel_depth, Bipolar::of(0.0));
    assert_eq!(m.velocity_depth, Bipolar::of(0.0));
    assert_eq!(m.lfo_rate, None);
    assert_eq!(m.lfo_depth, Bipolar::of(0.0));

    let p = PortamentoConfig::new();
    assert_eq!(p.mode, PortamentoMode::Off);
    assert_eq!(p.curve, tutti_curve::Law::Linear);
    assert_eq!(p.time, GlideTime::of(tutti_units::Seconds::new(0.1)));
    assert!(p.constant_time);

    let u = UnisonConfig::new();
    assert_eq!(u.structure.voice_count, UnisonVoices::ONE);
    assert_eq!(u.detune, tutti_units::CentsSpan::ZERO);
    assert_eq!(u.spread, tutti_units::Spread::POINT);
    assert!(!u.structure.phase_randomize);
}
