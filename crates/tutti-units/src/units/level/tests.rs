use super::*;
use crate::Normalized;

/// What is deliberately *absent* is as load-bearing as what is present.
/// These must not compile; the ledger is here so a future contributor does
/// not "helpfully" add them.
///
/// - `Db * f64` — squares the amplitude rather than doubling the gain.
/// - `Db / Db` — a quotient of logarithms is not a quantity.
/// - `Amplitude + Amplitude` — cascading gains multiply; summing is what
///   the *signals* do, not their gains.
///   A ramp between two amplitudes is [`Amplitude::lerp`].
/// - `Gain * f64`, `f64 * Gain`, `Gain / f64` — `Amplitude` is `Scalable`, so
///   the same `x * 0.5` would read as scaling the gain there and as applying
///   it here. `Gain::apply` applies a gain to a sample; compose with
///   `Gain * Gain`.
/// - `Gain / Gain`, `Gain::to_db` — a quotient divides by a zero gain, and a
///   negative gain has no logarithm. `Gain::recip` refuses a non-finite
///   reciprocal; `to_amplitude` gives the `Amplitude` whose `to_db` is the level.
/// - `From<Gain> for Amplitude` — a negative gain has no amplitude. `to_amplitude`
///   refuses it; `magnitude` names dropping the sign. (`From<Amplitude> for Gain`
///   is present: total and lossless.)
/// - an `f32` twin of a unit or of a converter (`Db::to_amplitude_f32`): the level units are
///   `f64`, and a kernel that runs in `f32` narrows the value once per block, not per call.
/// - `From<raw> for Unit`, `From<Unit> for raw`, so `.into()` between a unit and
///   its bare number — a bare float must not become a unit unnamed at the call
///   site, and a unit must not leave as a float by an `.into()` that hides which
///   quantity it was. Build with `new`, read with `get` (generic code: the
///   `Unit` trait's `from_raw` / `to_raw`).
///
/// The body is empty and this test cannot fail; see the note in `units/tests.rs`.
#[test]
fn omitted_operators_are_documented() {}

#[test]
fn db_round_trips_through_amplitude() {
    assert_eq!(Db::UNITY.to_amplitude(), Amplitude(1.0));
    // -6 dB is very nearly half amplitude: 10^(-0.3).
    assert!((Db(-6.0).to_amplitude().get() - 0.501_187_233_627_272_3).abs() < 1e-15);
    // +6 dB exceeds 1.0 — amplitude is not a 0..1 quantity.
    assert!(Db(6.0).to_amplitude().get() > 1.99);

    let round = Db::from_amplitude(Db(-12.0).to_amplitude());
    assert!((round.get() - -12.0).abs() < 1e-12);
}

#[test]
fn db_leaves_the_silence_floor_to_its_consumer() {
    // The conversion itself applies no floor. This is the property that
    // makes it a single-answer conversion, and therefore a `From`.
    assert!(Db::from_amplitude(Amplitude(0.0)).get().is_infinite());
    assert!(Db::from(Amplitude::SILENT).get().is_infinite());

    // -inf is what round-trips exactly: 10^(-inf/20) is 0.0, while
    // 10^(-144/20) is merely very small. A floor applied here would lose
    // that.
    assert_eq!(
        Db::from_amplitude(Amplitude::SILENT).to_amplitude(),
        Amplitude::SILENT
    );
    assert!(Db::FLOOR.to_amplitude().get() > 0.0);

    // `Db::FLOOR` still exists — it is what the consumers pin *to*, and
    // the three that do are the dynamics detectors, `ms_ratio`, and the
    // true-peak reading. It is simply not applied by the conversion.
    assert!(Db::FLOOR.get().is_finite());
}

#[test]
fn amplitude_is_not_a_normalized_scale() {
    // A gain routinely exceeds 1.0 — this is not a normalized `0..1`
    // scale. +6 dB is roughly a doubling.
    assert!(Db(6.0).to_amplitude() > Amplitude::UNITY);
    assert_eq!(Db::UNITY.to_amplitude(), Amplitude::UNITY);
    assert_eq!(Db::from(Amplitude::UNITY), Db::UNITY);

    // Scalable, because trimming a gain is meaningful.
    assert_eq!(Amplitude(2.0) * 0.5, Amplitude::UNITY);
}

#[test]
fn db_adds_because_gain_stages_cascade() {
    // Two -6 dB stages in series is -12 dB. This is why `Db` is additive
    // while `Beat` is not.
    assert_eq!(Db(-6.0) + Db(-6.0), Db(-12.0));
    assert_eq!(-Db(6.0), Db(-6.0));
    assert!(Db(-3.0) > Db(-6.0));
}

/// Silence is `-inf`, as `Db::from_amplitude` says, and the figures are the
/// decibel definition: `20 · log10(2) = 6.0206`.
#[test]
fn amplitude_to_db_leaves_silence_at_minus_infinity() {
    assert_eq!(Amplitude::SILENT.to_db().get(), f64::NEG_INFINITY);
    assert_eq!(Amplitude::UNITY.to_db(), Db::UNITY);
    assert!((Amplitude(2.0).to_db().get() - 6.020_599_913_279_624).abs() < 1e-12);
    assert!((Amplitude(0.5).to_db().get() + 6.020_599_913_279_624).abs() < 1e-12);
    assert!((Amplitude(0.1).to_db().get() + 20.0).abs() < 1e-12);
    // The floor is the caller's: it is a different, finite number.
    assert_ne!(Amplitude::SILENT.to_db(), Db::FLOOR);
}

/// The metering floor is 144 dB below full scale, about one 24-bit step
/// (`6.02 dB` a bit, 24 bits).
#[test]
fn the_metering_floor_is_144_db_down() {
    assert_eq!(Db::FLOOR.get(), -144.0);
    let amp = Db::FLOOR.to_amplitude().get();
    assert!((amp - 6.309_573_444_801_93e-8).abs() < 1e-22, "{amp:e}");
}

/// Signs multiply and magnitudes multiply: two inversions cancel.
#[test]
fn gains_compose_by_multiplying_their_signs() {
    assert_eq!(Gain(0.5) * Gain(4.0), Gain(2.0));
    assert_eq!(Gain(-0.5) * Gain(4.0), Gain(-2.0));
    assert_eq!(Gain::INVERTING * Gain::INVERTING, Gain::UNITY);
    assert_eq!(Gain(-3.0) * Gain::SILENT, Gain::SILENT);
    assert_eq!(Gain(-3.0) * Gain::UNITY, Gain(-3.0));
    let mut g = Gain(-2.0);
    g *= Gain(-0.25);
    assert_eq!(g, Gain(0.5));
}

/// Parallel paths sum, and a path and its inversion cancel.
#[test]
fn gains_sum_and_negate() {
    assert_eq!(Gain(0.75) + Gain(0.25), Gain::UNITY);
    assert_eq!(Gain::UNITY + Gain::INVERTING, Gain::SILENT);
    assert_eq!(Gain(0.5) - Gain(2.0), Gain(-1.5));
    assert_eq!(-Gain(0.5), Gain(-0.5));
    let mut g = Gain(1.0);
    g += Gain(-3.0);
    g -= Gain(0.5);
    assert_eq!(g, Gain(-2.5));
    assert!(Gain(-2.0) < Gain(-1.0));
    assert_eq!(Gain(-2.0).clamp(Gain(-1.0), Gain(1.0)), Gain(-1.0));
}

#[test]
fn a_gain_applies_to_a_sample_with_its_sign() {
    assert_eq!(Gain(0.5).apply(0.8), 0.4);
    assert_eq!(Gain::INVERTING.apply(0.25), -0.25);
    assert_eq!(Gain::UNITY.apply(0.3), 0.3);
    assert_eq!(Gain(-2.0).apply(0.5), -1.0);
    assert_eq!(Gain::SILENT.apply(0.5), 0.0);
}

#[test]
fn a_gain_converts_to_and_from_an_amplitude() {
    assert_eq!(Gain::from(Amplitude(0.5)), Gain(0.5));
    assert_eq!(Gain::from(Amplitude::UNITY), Gain::UNITY);

    assert_eq!(Gain(2.0).to_amplitude(), Some(Amplitude(2.0)));
    assert_eq!(Gain::SILENT.to_amplitude(), Some(Amplitude::SILENT));
    assert_eq!(Gain(-0.0).to_amplitude(), Some(Amplitude::SILENT));
    assert_eq!(Gain(-2.0).to_amplitude(), None);
    assert_eq!(Gain(f64::NAN).to_amplitude(), None);

    assert_eq!(Gain(0.5).to_amplitude(), Some(Amplitude(0.5)));
    assert_eq!(Gain(-0.5).to_amplitude(), None);
    assert_eq!(
        Gain(1.0).to_amplitude().map(Amplitude::to_db),
        Some(Db::UNITY)
    );
    for a in [0.0_f64, 0.25, 1.0, 8.0] {
        assert_eq!(Gain::from(Amplitude(a)).to_amplitude(), Some(Amplitude(a)));
    }
}

#[test]
fn a_gain_magnitude_drops_the_sign_and_keeps_the_level() {
    assert_eq!(Gain(-0.5).magnitude(), Amplitude(0.5));
    assert_eq!(Gain(0.5).magnitude(), Amplitude(0.5));
    assert_eq!(Gain::INVERTING.magnitude(), Amplitude::UNITY);
    assert_eq!(Gain::SILENT.magnitude(), Amplitude::SILENT);
    assert_eq!(Gain(-0.0).magnitude().get().to_bits(), 0.0f64.to_bits());
    assert!(Gain(f64::NAN).magnitude().get().is_nan());
    for g in [-4.0, -1.0, -0.25, 0.0, 0.25, 1.0, 4.0] {
        assert_eq!(Gain(g).magnitude(), Gain(-g).magnitude());
        assert_eq!(Gain(g).magnitude().get(), g.abs());
    }
}

#[test]
fn a_gain_reciprocal_undoes_it_and_refuses_zero() {
    assert_eq!(Gain(4.0).recip(), Some(Gain(0.25)));
    assert_eq!(Gain(-0.5).recip(), Some(Gain(-2.0)));
    assert_eq!(Gain::SILENT.recip(), None);
    assert_eq!(Gain(-0.0).recip(), None);
    // 1 / 1e-320 overflows f64, and NaN has no reciprocal.
    assert_eq!(Gain::new(1e-320).recip(), None);
    assert_eq!(Gain(f64::NAN).recip(), None);
    assert_eq!(Gain(-4.0) * Gain(-4.0).recip().unwrap(), Gain::UNITY);
}

#[test]
fn a_gain_has_no_range_so_a_cell_holds_any_float() {
    assert_eq!(<Gain as Unit>::from_raw(-3.0), Gain(-3.0));
    assert!(<Gain as Unit>::from_raw(f64::NAN).get().is_nan());
}

#[test]
fn minus_twenty_db_is_a_tenth_of_the_amplitude() {
    assert!((Db(-20.0).to_amplitude().get() - 0.1).abs() < 1e-16);
    assert_eq!(Db(20.0).to_amplitude(), Amplitude(10.0));
}

#[test]
fn a_tenth_of_the_amplitude_is_minus_twenty_db() {
    assert!((Db::from_amplitude(Amplitude(0.1)).get() + 20.0).abs() < 1e-12);
}

#[test]
fn half_power_is_minus_three_point_zero_one_db() {
    assert!((Db::from_power(0.5).get() + 3.010_299_956_639_812).abs() < 1e-12);
    assert_eq!(Db::from_power(1.0), Db::UNITY);
    assert_eq!(Db::from_power(100.0), Db(20.0));
}

#[test]
fn power_is_the_square_of_amplitude_in_db() {
    let amp = Amplitude(0.25);
    let via_power = Db::from_power(amp.get() * amp.get()).get();
    assert!((via_power - Db::from_amplitude(amp).get()).abs() < 1e-12);
}

#[test]
fn zero_power_is_negative_infinity_not_the_floor() {
    assert_eq!(Db::from_power(0.0).get(), f64::NEG_INFINITY);
}

/// A negative power or amplitude has no logarithm: the conversion is NaN,
/// never a finite figure a caller could mistake for a level.
#[test]
fn a_negative_power_or_amplitude_is_nan() {
    assert!(Db::from_power(-1.0).get().is_nan());
    assert!(Db::from_amplitude(Amplitude(-0.5)).get().is_nan());
}

/// The converters are the amplitude-decibel definition: 20 dB is a ratio of 10, a ratio of 100 is
/// 40 dB, a half is `20 log10 0.5`, silence is `-inf`, a negative ratio is NaN, and the pair
/// round-trips to `1e-12`.
#[test]
fn the_converters_are_the_amplitude_decibel_definition() {
    assert_eq!(Db(20.0).to_amplitude(), Amplitude(10.0));
    assert_eq!(Db(0.0).to_amplitude(), Amplitude::UNITY);
    assert_eq!(Db::from_amplitude(Amplitude(100.0)), Db(40.0));
    assert!((Db::from_amplitude(Amplitude(0.5)).get() + 6.020_599_913_279_624).abs() < 1e-12);
    assert!((Db::from_amplitude(Amplitude(2.0)).get() - 6.020_599_913_279_624).abs() < 1e-12);
    assert_eq!(
        Db::from_amplitude(Amplitude::SILENT).get(),
        f64::NEG_INFINITY
    );
    assert!(Db::from_amplitude(Amplitude(-1.0)).get().is_nan());
    for db in [-120.0, -60.0, -3.0, 0.0, 12.0] {
        let round = Db::from_amplitude(Db(db).to_amplitude()).get();
        assert!((round - db).abs() < 1e-12, "{db}");
    }
}

/// A kernel that runs in `f32` narrows a converter's `f64` once; the narrowed value is the `f32`
/// closed form to two ulps.
#[test]
fn a_decibel_narrows_to_the_f32_closed_form() {
    for db in [-60.0_f32, -6.0, -3.0, 0.0, 6.0, 12.0] {
        let narrowed = Db(f64::from(db)).to_amplitude().get() as f32;
        let closed = 10.0_f32.powf(db / 20.0);
        assert!(
            (narrowed - closed).abs() <= closed * f32::EPSILON * 2.0,
            "{db} dB: {narrowed} against {closed}"
        );
    }
    for amp in [0.001_f32, 0.25, 0.5, 2.0, 10.0] {
        let narrowed = Db::from_amplitude(Amplitude(f64::from(amp))).get() as f32;
        let closed = 20.0 * amp.log10();
        assert!(
            (narrowed - closed).abs() <= closed.abs() * f32::EPSILON * 2.0,
            "{amp}: {narrowed} against {closed}"
        );
    }
    for power in [0.001_f32, 0.5, 2.0, 100.0] {
        let narrowed = Db::from_power(f64::from(power)).get() as f32;
        let closed = 10.0 * power.log10();
        assert!(
            (narrowed - closed).abs() <= closed.abs() * f32::EPSILON * 2.0,
            "{power}: {narrowed} against {closed}"
        );
    }
}

/// +20 dB is exactly a factor of 10 and -6.0206 dB is a half.
#[test]
fn twenty_db_is_ten_and_minus_six_db_is_a_half() {
    assert_eq!(Db(20.0).to_amplitude().get(), 10.0);
    assert!((Db(-6.020_599_913_279_624).to_amplitude().get() - 0.5).abs() < 1e-12);
    assert_eq!(Db(0.0).to_amplitude().get(), 1.0);
}

#[test]
fn an_amplitude_lerp_is_its_ends_at_zero_and_one_and_the_mean_at_a_half() {
    let (a, b) = (Amplitude(0.25), Amplitude(1.75));
    assert_eq!(a.lerp(b, Normalized::of(0.0)), a);
    assert_eq!(a.lerp(b, Normalized::of(1.0)), b);
    assert_eq!(a.lerp(b, Normalized::of(0.5)), Amplitude(1.0));
}

#[test]
fn a_gain_is_finite_and_not_negative() {
    use super::GainRefused;
    assert_eq!(Amplitude::new(0.0).check_gain(), Ok(()));
    assert_eq!(Amplitude::new(4.0).check_gain(), Ok(()));
    assert_eq!(
        Amplitude::new(f64::NAN).check_gain(),
        Err(GainRefused::NotFinite)
    );
    assert_eq!(
        Amplitude::new(f64::INFINITY).check_gain(),
        Err(GainRefused::NotFinite)
    );
    assert_eq!(
        Amplitude::new(f64::NEG_INFINITY).check_gain(),
        Err(GainRefused::NotFinite)
    );
    assert_eq!(
        Amplitude::new(-0.5).check_gain(),
        Err(GainRefused::OutOfRange)
    );
    assert_eq!(GainRefused::OutOfRange.to_string(), "the gain is negative");
}
