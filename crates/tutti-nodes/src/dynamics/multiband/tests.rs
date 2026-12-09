use super::*;
use crate::test_support::{RATE, mean, prepared, render_chunked, render_f64, sine};
use core::f64::consts::PI;
use tutti_fixtures::signal::amplitude_at;
use tutti_graph_node::{IntoNode, ParamNode};
use tutti_node_contract::{Direct, drive};
use tutti_units::UnitAddr;

const FS: f64 = 48_000.0;
/// Whole periods of every 5 Hz-grid tone, and of 3 kHz (16 samples).
const WINDOW: usize = 9_600;
const SETTLE: usize = 24_000;
// The tests other than the `f64` ones pin the `f32` instantiation, the session's audio
// format, so their tolerances are `f32`'s.

/// Frames a 5 ms ramp takes at 48 kHz.
const RAMP: usize = 240;
/// The crossover's flatness tolerance: the `f32` rounding of the input, each band and the
/// sum, which the lock-in only averages down.
const TOL: f64 = 1e-6;

/// A node's params by band and crossover, over its [`ParamSet`].
struct Ctl {
    set: ParamSet,
    bands: usize,
}

/// One band's params, under the names the settings have.
struct Bd<'a>(&'a Ctl, u8);

impl Ctl {
    fn new<F: Float + SimdLanes + Lerp>(n: &MultibandCompressorNode<F>) -> Self {
        Self {
            set: n.param_set(),
            bands: n.bands(),
        }
    }

    fn band(&self, b: usize) -> Bd<'_> {
        Bd(self, b as u8)
    }

    /// Writes `v` to `kind` at `index`; the node must have it. The write goes
    /// straight into the row's cell, the way a value `ParamSet::set` refuses
    /// (NaN, an infinity) can still arrive.
    fn put(&self, kind: UnitParam, index: u8, v: f32) {
        crate::testing::write_cell(&self.set, UnitAddr::new(kind, index), f64::from(v));
    }

    fn set_crossover(&self, i: usize, hz: Hz) {
        // A param word is an `f32`.
        self.put(UnitParam::Cutoff, i as u8, hz.get() as f32);
    }
}

impl Bd<'_> {
    fn put(&self, kind: UnitParam, v: f32) {
        self.0.put(kind, self.1, v);
    }
    fn set_threshold(&self, db: f32) {
        self.put(UnitParam::Threshold, db);
    }
    fn set_knee(&self, db: f32) {
        self.put(UnitParam::Knee, db);
    }
    fn set_ratio(&self, r: f32) {
        self.put(UnitParam::Ratio, r);
    }
    fn set_attack(&self, s: f32) {
        self.put(UnitParam::Attack, s);
    }
    fn set_release(&self, s: f32) {
        self.put(UnitParam::Release, s);
    }
    fn set_makeup(&self, db: f32) {
        self.put(UnitParam::GainDb, db);
    }
    fn set_bypass(&self, on: bool) {
        self.put(UnitParam::Bypass, f32::from(on));
    }
    fn set_solo(&self, on: bool) {
        self.put(UnitParam::Solo, f32::from(on));
    }
}

/// The port the node's shape gives the param of `kind` at `index`: a driven read finds a port by
/// its address, never by a position.
fn port_of<F: Float + SimdLanes + Lerp>(
    n: &MultibandCompressorNode<F>,
    kind: UnitParam,
    index: u8,
) -> usize {
    let addr = UnitAddr::new(kind, index);
    n.shape()
        .params
        .as_slice()
        .iter()
        .position(|&a| a == addr)
        .unwrap_or_else(|| panic!("a port at {addr:?}"))
}

fn node(bands: u8) -> (MultibandCompressorNode<f32>, Ctl) {
    let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::MONO,
        MultibandBands::new(bands).unwrap(),
    ));
    let c = Ctl::new(&n);
    (n, c)
}

/// Every band at unity ratio and no makeup: nothing is reduced.
fn unity(c: &Ctl) {
    for b in 0..c.bands {
        c.band(b).set_ratio(1.0);
    }
}

/// The warped frequency ratio of the bilinear transform.
fn warp(f: f64, fc: f64) -> f64 {
    libm::tan(PI * f / FS) / libm::tan(PI * fc / FS)
}

/// How far a constant `0.5` can sit from its fixed point in an `f32` section of the split
/// `fc` (`k = sqrt 2`, `g = tan(pi fc / fs)`, `a1 = 1 / (1 + g (g + k))`, `d = 1 - a1`, `a2 =
/// g a1`, `a3 = g a2`): an offset `e` of `ic2` from the input holds `ic1` at `a2 e / d`, and
/// the section's restoring step `a2 ic1 + a3 v3 = e (a2^2 / d + a3)` rounds away once it is
/// under half an ulp of the state, `2^-25`, so the offset stalls at `2^-25 / (a2^2 / d +
/// a3)`. The node is `f32`, so its state is `f32` by design and the stall is its floor. It is an
/// upper bound: `2^-25` is half an ulp of a state at or above 0.5, the largest half-ulp the
/// constant's state can have.
fn dead_band(fc: f64) -> f64 {
    let g = libm::tan(PI * fc / FS);
    let h = g * (g + core::f64::consts::SQRT_2);
    let a1 = 1.0 / (1.0 + h);
    let (d, a2) = (h * a1, g * a1);
    2f64.powi(-25) / (a2 * a2 / d + g * a2)
}

/// A unit sine through `node`, steady-state amplitude at `hz`.
fn gain_at(node: &mut MultibandCompressorNode<f32>, hz: f64) -> f64 {
    let x = sine(hz, FS, SETTLE + WINDOW);
    let out = render_chunked(node, &[x], 512);
    amplitude_at(&out[0][SETTLE..], Hz::new(hz), SampleRate::of(FS))
}

/// An `f32` node holds its crossover in `f32`. A 4-band tree has 3 splits of 3 sections each
/// (the shared first stage and the two second stages) and 3 all-passes (one per band split
/// off before a later split): 12 sections. Each rounds its state and its tap at most four
/// times a frame at a half-ulp of `2^-24` of a value of at most 1, and a section is a
/// recursive integrator whose state carries a rounding with a gain of up to `1 / g`, `g` the
/// prewarped integrator gain `tan(pi fc / fs)` of the lowest split (120 Hz): the
/// unit-magnitude sum is within `12 * 4 * 2^-24 / g` of 1.
#[test]
fn an_f32_node_sums_its_bands_within_the_rounding_of_its_sections() {
    let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::MONO,
        MultibandBands::of(4),
    ));
    let c = Ctl::new(&n);
    unity(&c);
    let mut n = prepared(n);
    let a = gain_at(&mut n, 185.0);
    let g = (std::f64::consts::PI * 120.0 / FS).tan();
    let bound = 12.0 * 4.0 * 2f64.powi(-24) / g;
    assert!((a - 1.0).abs() < bound, "{a}");
}

/// Unity-ratio, zero-makeup bands reproduce the crossover's sum, which is
/// allpass: unit magnitude at every frequency, for 2, 3 and 4 bands, in an `f64` graph to
/// the rounding of the sections: a 4-band tree is at most 12 sections, each rounding its
/// state and its tap at most four times a frame at a half-ulp of `2^-53` of a value of at
/// most 1, with the state's gain of up to `1 / g`, `g` the prewarped integrator gain of
/// the lowest split (120 Hz).
#[test]
fn unity_ratio_reproduces_the_allpass_sum() {
    let g = (PI * 120.0 / FS).tan();
    let bound = 12.0 * 4.0 * 2f64.powi(-53) / g;
    for bands in 2..=4 {
        for i in 0..16 {
            let hz = (20.0 * (16_000.0f64 / 20.0).powf(f64::from(i) / 15.0) / 5.0).round() * 5.0;
            let n = MultibandCompressorNode::<f64>::from(MultibandCompressorConfig::new(
                ChannelTopology::MONO,
                MultibandBands::new(bands).unwrap(),
            ));
            unity(&Ctl::new(&n));
            let x: Vec<f64> = sine(hz, FS, SETTLE + WINDOW);
            let out = render_f64(n, RATE, &[&x], x.len());
            let a = amplitude_at(&out[0][SETTLE..], Hz::new(hz), SampleRate::of(FS));
            assert!((a - 1.0).abs() < bound, "{bands} bands at {hz} Hz: {a}");
        }
    }
}

/// The signal of the static-curve tests: a loud DC level (the band-0
/// content with an exact detector reading) and a quiet 3 kHz tone (band 2).
fn dc_and_tone(dc: f32, tone: f32) -> Vec<f32> {
    sine::<f32>(3_000.0, FS, SETTLE + WINDOW)
        .into_iter()
        .map(|s| dc + tone * s)
        .collect()
}

/// Loud low content compresses its own band by the compressor's static
/// curve and leaves a quiet tone in band 2 alone.
///
/// The loud content is a constant 0.5 (-6.02 dB): it is all in band 0 once
/// the crossover settles, and a constant is the one input whose detector
/// reading is exact, so the settled reduction is the curve's value and not
/// a ripple. With a -20 dB threshold at 4:1 the reduction is
/// `(-6.02 + 20) * 0.75` dB, and a 2 dB makeup rides on it.
///
/// The settled follower is the curve's value to far under the `f32` output's rounding of
/// the level, so the tolerance (5e-6 of the level) is generous.
///
/// The tone is 0.01 (-40 dB), under every band's -18 dB threshold. Band
/// 0 carries `1 / (1 + 25^4) = 2.6e-6` of it, so it is unchanged to far
/// less than the `f32` floor: the input, band 0's output and the sum
/// each round the 0.5 background to a grid of half-ulp `3e-8`, and
/// that rounding repeats at the tone's 16-sample period, so the tone's
/// bin is good to six half-ulps, `2e-7`.
#[test]
fn a_loud_low_band_follows_the_static_curve_and_a_quiet_band_is_left_alone() {
    let (n, c) = node(4);
    let b0 = c.band(0);
    b0.set_threshold(-20.0);
    b0.set_ratio(4.0);
    b0.set_attack(0.001);
    b0.set_release(0.001);
    b0.set_makeup(2.0);
    let mut n = prepared(n);
    let out = render_chunked(&mut n, &[dc_and_tone(0.5, 0.01)], 512);
    let y = &out[0][SETTLE..];

    let level_db = 20.0 * libm::log10(0.5);
    let reduction = (level_db + 20.0) * (1.0 - 1.0 / 4.0);
    let expected = 0.5 * libm::pow(10.0, (2.0 - reduction) / 20.0);
    let dc = mean(y);
    assert!(
        (dc - expected).abs() < 5e-6 * expected,
        "band 0 settled at {dc}, the curve says {expected}"
    );
    let tone = amplitude_at(y, Hz::new(3_000.0), SampleRate::of(FS));
    assert!((tone - 0.01).abs() < 2e-7, "the quiet tone is {tone}");

    // The meter reads the reduction the curve gives, and only on band 0.
    let meter = n.gain_reduction_db(0).get();
    assert!(
        (meter - reduction).abs() < 1e-3,
        "meter {meter} dB vs {reduction}"
    );
    // The DC's onset is a step through the crossover, which rings the
    // upper bands over their threshold for a moment; their 100 ms release
    // has taken all but a hair of it off by the end.
    for b in 1..4 {
        let held = n.gain_reduction_db(b);
        assert!(held < Db::new(1e-3), "band {b} still reduces {held:?}");
    }
    assert_eq!(n.gain_reduction_db(9), Db::UNITY);
}

/// Makeup is applied per band, after reduction, on every band.
///
/// Two bands split at 1 kHz: DC is all band 0, and 10 kHz is
/// `x^4 / (1 + x^4)` band 1 with `x` the warped ratio, the rest
/// (`1e-4`) band 0. Band 0 -3 dB and band 1 +6 dB.
#[test]
fn makeup_applies_per_band() {
    let (n, c) = node(2);
    unity(&c);
    c.band(0).set_makeup(-3.0);
    c.band(1).set_makeup(6.0);
    let mut n = prepared(n);
    let tone: Vec<f32> = sine::<f32>(10_000.0, FS, SETTLE + WINDOW)
        .into_iter()
        .map(|s| 0.5 + 0.1 * s)
        .collect();
    let out = render_chunked(&mut n, &[tone], 512);
    let y = &out[0][SETTLE..];
    let dc = mean(y);
    let want_dc = 0.5 * libm::pow(10.0, -3.0 / 20.0);
    assert!((dc - want_dc).abs() < 1e-6, "{dc} vs {want_dc}");
    let g1 = libm::pow(10.0, 6.0 / 20.0);
    let leak = 1.0 / (1.0 + warp(10_000.0, 1_000.0).powi(4));
    // Band 0's `leak` of the tone runs at -3 dB instead of +6 dB.
    let tol = 0.1 * leak * (g1 - 0.7) + 1e-6;
    let amp = amplitude_at(y, Hz::new(10_000.0), SampleRate::of(FS));
    assert!((amp - 0.1 * g1).abs() < tol, "{amp} vs {}", 0.1 * g1);
}

/// A bypassed band passes unreduced and without makeup; releasing the
/// bypass compresses again. In an `f64` graph the bypassed sum is the input to the
/// rounding of the sections, and the compressed level is the curve's value to the rounding
/// of the gain.
#[test]
fn bypass_passes_the_band_unprocessed() {
    let n = MultibandCompressorNode::<f64>::from(MultibandCompressorConfig::new(
        ChannelTopology::MONO,
        MultibandBands::of(4),
    ));
    let c = Ctl::new(&n);
    let b0 = c.band(0);
    b0.set_threshold(-30.0);
    b0.set_ratio(8.0);
    b0.set_makeup(6.0);
    b0.set_attack(0.001);
    b0.set_release(0.001);
    b0.set_bypass(true);
    let mut d = Direct::<_, f64>::with_format(n, RATE, SETTLE + WINDOW);
    d.inputs_mut().plane_mut(0).samples_mut().fill(0.5);
    d.block();
    let g = (PI * 120.0 / FS).tan();
    let rounding = 12.0 * 4.0 * 2f64.powi(-53) / g;
    assert!((mean(&d.output().plane(0).samples()[SETTLE..]) - 0.5).abs() < rounding);
    assert_eq!(d.node.gain_reduction_db(0), Db::UNITY);
    b0.set_bypass(false);
    d.block();
    let out = [d.output().plane(0).samples().to_vec()];
    // Over -30 dB at 8:1 the 0.5 DC (-6.02 dB) is reduced by
    // `(30 - 6.02) * 7/8`, and the 6 dB makeup rides on it.
    let reduction = (30.0 + 20.0 * libm::log10(0.5)) * 7.0 / 8.0;
    let want = 0.5 * libm::pow(10.0, (6.0 - reduction) / 20.0);
    let dc = mean(&out[0][SETTLE..]);
    assert!((dc - want).abs() < rounding * want, "{dc} vs {want}");
    let meter = d.node.gain_reduction_db(0).get();
    assert!((meter - reduction).abs() < 1e-3, "{meter} vs {reduction}");
}

/// Toggling the bypass ramps the band to unity over 5 ms (240 frames at 48 kHz), and the
/// compressor keeps running meanwhile.
///
/// DC 0.5 through band 0 at -30 dB, 2:1 is reduced by `(30 - 6.02) / 2` dB: 0.1253
/// before the bypass. Bypassed, the output climbs to 0.5 in 240 equal steps, so the
/// first frame is within 1.5 steps of 0.1253; releasing it ramps back down to the
/// *running* detector's gain (0.1253 again, to 1e-3: a detector reset by
/// the bypass would end near 0.5).
#[test]
fn toggling_bypass_ramps_and_keeps_the_compressor_warm() {
    let (n, c) = node(2);
    let b0 = c.band(0);
    b0.set_threshold(-30.0);
    b0.set_ratio(2.0);
    b0.set_attack(0.001);
    b0.set_release(0.001);
    let mut n = prepared(n);
    render_chunked(&mut n, &[vec![0.5f32; SETTLE]], 512);
    let reduced = 0.5 * libm::pow(10.0, -(30.0 + 20.0 * libm::log10(0.5)) / 2.0 / 20.0);
    let step = (0.5 - reduced) / RAMP as f64;

    b0.set_bypass(true);
    let up = render_chunked(&mut n, &[vec![0.5f32; RAMP]], 64).remove(0);
    assert!(
        (up[0] as f64 - reduced).abs() <= 1.5 * step,
        "first {}",
        up[0]
    );
    assert!((up[RAMP - 1] - 0.5).abs() < 1e-6, "last {}", up[RAMP - 1]);
    assert!(up.windows(2).all(|w| w[1] >= w[0]), "monotone rise");
    // Held bypassed for a while, then released.
    render_chunked(&mut n, &[vec![0.5f32; 4_800]], 512);
    assert_eq!(n.gain_reduction_db(0), Db::UNITY);
    b0.set_bypass(false);
    let down = render_chunked(&mut n, &[vec![0.5f32; RAMP]], 64).remove(0);
    assert!(
        (down[0] - 0.5).abs() as f64 <= 1.5 * step,
        "first {}",
        down[0]
    );
    assert!(
        (down[RAMP - 1] as f64 - reduced).abs() < 1e-3,
        "last {}",
        down[RAMP - 1]
    );
    assert!(down.windows(2).all(|w| w[1] <= w[0]), "monotone fall");
}

/// The meter holds the largest reduction of the block, not what was reached since the
/// start.
///
/// DC 0.5 reduced 10.48 dB (-20 dB, 4:1), then a block of silence with a
/// 1 ms release: band 0's level (the low-pass's slow tail) starts the
/// block near 0.5 and the follower falls across it, so the first block's
/// largest reduction is nearly the full one, and the blocks after it, with the
/// follower released, read nearly none.
#[test]
fn the_meter_holds_the_blocks_largest_reduction() {
    let (n, c) = node(2);
    let b0 = c.band(0);
    b0.set_threshold(-20.0);
    b0.set_ratio(4.0);
    b0.set_attack(0.001);
    b0.set_release(0.001);
    let mut n = prepared(n);
    render_chunked(&mut n, &[vec![0.5f32; SETTLE]], 512);
    render_chunked(&mut n, &[vec![0.0f32; 64]], 64);
    let first = n.gain_reduction_db(0);
    assert!(first > Db::new(10.0), "{first:?}");
    render_chunked(&mut n, &[vec![0.0f32; 4_096]], 64);
    let later = n.gain_reduction_db(0);
    assert!(later < Db::new(1.0), "the meter still holds {later:?}");
}

/// Two soloed bands are both heard, and the bands being phase-aligned, their
/// amplitudes add.
///
/// Bands 1 and 2 of four at 3 kHz: band 1 is `HP(120) * LP(1 kHz)` (and a
/// unit all-pass), band 2 `HP(120) * HP(1 kHz) * LP(6 kHz)`.
#[test]
fn several_solos_are_all_heard() {
    let (n, c) = node(4);
    unity(&c);
    c.band(1).set_solo(true);
    c.band(2).set_solo(true);
    let mut n = prepared(n);
    let out = render_chunked(&mut n, &[dc_and_tone(0.5, 0.2)], 512);
    let y = &out[0][SETTLE..];
    let hp = |fc: f64| {
        let x4 = warp(3_000.0, fc).powi(4);
        x4 / (1.0 + x4)
    };
    let lp = |fc: f64| 1.0 / (1.0 + warp(3_000.0, fc).powi(4));
    let want = 0.2 * hp(120.0) * (lp(1_000.0) + hp(1_000.0) * lp(6_000.0));
    let amp = amplitude_at(y, Hz::new(3_000.0), SampleRate::of(FS));
    assert!((amp - want).abs() < 1e-6, "{amp} vs {want}");
    assert!(
        mean(y).abs() < 1e-6,
        "the DC (band 0) is heard: {}",
        mean(y)
    );
}

/// Releasing a solo brings the muted bands back over 5 ms, rising.
#[test]
fn un_soloing_ramps_the_bands_back() {
    let (n, c) = node(2);
    unity(&c);
    c.band(1).set_solo(true);
    let mut n = prepared(n);
    render_chunked(&mut n, &[vec![0.5f32; SETTLE]], 512);
    c.band(1).set_solo(false);
    let y = render_chunked(&mut n, &[vec![0.5f32; RAMP]], 64).remove(0);
    assert!(y[0].abs() <= 1.5 * 0.5 / RAMP as f32, "first {}", y[0]);
    assert!((y[RAMP - 1] - 0.5).abs() < 1e-6, "last {}", y[RAMP - 1]);
    assert!(y.windows(2).all(|w| w[1] >= w[0]), "monotone rise");
}

/// A band both soloed and bypassed is heard unprocessed; bypassing a band
/// another band's solo mutes leaves it muted.
#[test]
fn solo_and_bypass_combine() {
    let (n, c) = node(2);
    let b0 = c.band(0);
    b0.set_threshold(-30.0);
    b0.set_ratio(8.0);
    b0.set_makeup(6.0);
    b0.set_bypass(true);
    b0.set_solo(true);
    let mut n = prepared(n);
    let x = vec![0.5f32; SETTLE + WINDOW];
    let out = render_chunked(&mut n, std::slice::from_ref(&x), 512);
    assert!((mean(&out[0][SETTLE..]) - 0.5).abs() < TOL);
    b0.set_solo(false);
    c.band(1).set_solo(true);
    let out = render_chunked(&mut n, &[x], 512);
    assert!(
        mean(&out[0][SETTLE..]).abs() < TOL,
        "{}",
        mean(&out[0][SETTLE..])
    );
}

/// A crossover above the prepare rate's limit does not freeze the others.
///
/// Four bands at 22.05 kHz with the top crossover at 15 kHz (over
/// Nyquist): it is held under the rate (fitted, not refused), and moving the lowest
/// crossover still reaches the filter: band 0 soloed at unity is `1 / (1 + x^4)` of a
/// tone, which at the split itself is a half.
#[test]
fn a_crossover_above_the_rate_does_not_freeze_the_others() {
    let (n, c) = node(4);
    unity(&c);
    c.band(0).set_solo(true);
    c.set_crossover(2, Hz::new(15_000.0));
    let mut n = tutti_node_contract::prepared(n, SampleRate::SR_22K05, 1024);
    c.set_crossover(0, Hz::new(150.0));
    // 150 Hz at 22.05 kHz is 147 samples a period.
    let x = sine(150.0, 22_050.0, 12_000 + 5_880);
    let out = render_chunked(&mut n, &[x], 512);
    let amp = amplitude_at(&out[0][12_000..], Hz::new(150.0), SampleRate::of(22_050.0));
    assert!((amp - 0.5).abs() < TOL, "{amp}");
}

/// A soloed band is all that is heard: the output is that band's
/// analytic share of the input.
///
/// Band 2 of four (1 kHz to 6 kHz) of a 3 kHz tone is
/// `HP(120) * HP(1 kHz) * LP(6 kHz)`, each `x^4/(1+x^4)` or `1/(1+x^4)`
/// with the warped ratio; a constant is in band 0 and must vanish.
#[test]
fn solo_plays_only_the_soloed_band() {
    let (n, c) = node(4);
    unity(&c);
    c.band(2).set_solo(true);
    let mut n = prepared(n);
    let out = render_chunked(&mut n, &[dc_and_tone(0.5, 0.2)], 512);
    let y = &out[0][SETTLE..];
    let hp = |fc: f64| {
        let x4 = warp(3_000.0, fc).powi(4);
        x4 / (1.0 + x4)
    };
    let lp = 1.0 / (1.0 + warp(3_000.0, 6_000.0).powi(4));
    let want = 0.2 * hp(120.0) * hp(1_000.0) * lp;
    let amp = amplitude_at(y, Hz::new(3_000.0), SampleRate::of(FS));
    assert!((amp - want).abs() < 1e-6, "{amp} vs {want}");
    assert!(
        mean(y).abs() < 1e-6,
        "the unsoloed DC is heard: {}",
        mean(y)
    );
    // Un-soloing restores the whole sum.
    c.band(2).set_solo(false);
    let out = render_chunked(&mut n, &[dc_and_tone(0.5, 0.2)], 512);
    // The constant passes the low band's four sections (the split at 120 Hz twice, the
    // all-passes of the splits above it), each within its own dead band.
    let stall = 2.0 * dead_band(120.0) + dead_band(1_000.0) + dead_band(6_000.0);
    assert!((mean(&out[0][SETTLE..]) - 0.5).abs() < stall);
}

/// Soloing mutes the other bands over 5 ms, not at once.
///
/// DC through band 0, then band 1 soloed: the next 240 frames fall
/// from the old level to 0 in 240 equal steps, so the first frame is
/// within a step and a half of 0.5 and the last is 0.
#[test]
fn a_solo_ramps_the_mute() {
    let (n, c) = node(2);
    unity(&c);
    let mut n = prepared(n);
    let settle = vec![0.5f32; SETTLE];
    render_chunked(&mut n, &[settle], 512);
    c.band(1).set_solo(true);
    let y = render_chunked(&mut n, &[vec![0.5f32; RAMP]], 64).remove(0);
    assert!(
        (y[0] - 0.5).abs() <= 1.5 * 0.5 / RAMP as f32,
        "first {}",
        y[0]
    );
    assert!(y[RAMP - 1].abs() < 1e-6, "last {}", y[RAMP - 1]);
    assert!(y.windows(2).all(|w| w[1] <= w[0]), "monotone fall");
}

/// Detection is linked across channels within a band: a quiet channel is
/// reduced by what the loud one drives.
///
/// L = 0.05 and R = 0.5 as DC through band 0 at -20 dB, 4:1. Unlinked,
/// L (-26 dB) is under the threshold and untouched; linked, both are
/// scaled by the one gain the loud channel sets.
#[test]
fn detection_is_linked_across_channels() {
    let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::STEREO,
        MultibandBands::of(2),
    ));
    let c = Ctl::new(&n);
    let b0 = c.band(0);
    b0.set_threshold(-20.0);
    b0.set_ratio(4.0);
    b0.set_attack(0.005);
    b0.set_release(0.005);
    let mut n = prepared(n);
    let len = 12_000;
    let out = render_chunked(&mut n, &[vec![0.05; len], vec![0.5; len]], 512);
    let (l, r) = (mean(&out[0][len - 2_000..]), mean(&out[1][len - 2_000..]));
    let gain = r / 0.5;
    let want = libm::pow(10.0, -(20.0 * libm::log10(0.5) + 20.0) * 0.75 / 20.0);
    assert!((gain - want).abs() < 1e-5, "{gain} vs {want}");
    assert!(
        (l / 0.05 - gain).abs() < 1e-5,
        "L gain {} vs R {gain}",
        l / 0.05
    );
}

/// A node has the band count it was made with and a width of the bus it was made over,
/// the empty bus (no ports) included.
#[test]
fn a_node_has_the_bands_and_width_it_was_made_with() {
    for bands in 2..=4u8 {
        let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
            ChannelTopology::STEREO,
            MultibandBands::new(bands).unwrap(),
        ));
        let bands = usize::from(bands);
        assert_eq!(
            (n.bands(), n.clone().into_parts().controls.bands()),
            (bands, bands)
        );
        assert_eq!(n.layout(), ChannelLayout::STEREO);
    }
    let empty = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::EMPTY,
        MultibandBands::of(3),
    ));
    assert_eq!(empty.layout(), ChannelLayout::EMPTY);
    assert_eq!(empty.shape().audio_in().count(), 0);
}

/// The defaults for each band count: the crossovers, and each band's
/// settings.
#[test]
fn the_defaults_are_the_documented_ones() {
    let at = |c: &Ctl, kind, i| c.set.get(UnitAddr::new(kind, i));
    let (_, c) = node(4);
    let cross = [0, 1, 2, 3].map(|i| at(&c, UnitParam::Cutoff, i));
    assert_eq!(cross, [Some(120.0), Some(1_000.0), Some(6_000.0), None]);
    assert_eq!(at(&node(3).1, UnitParam::Cutoff, 1), Some(3_000.0));
    assert_eq!(at(&node(2).1, UnitParam::Cutoff, 0), Some(1_000.0));
    for b in 0..4 {
        let got = BAND_PARAMS.map(|k| at(&c, k, b));
        let want = [-18.0, 0.0, 2.0, 0.010, 0.100, 0.0].map(Some);
        assert_eq!(got, want, "band {b}");
        assert_eq!(at(&c, UnitParam::Bypass, b), Some(0.0));
        assert_eq!(at(&c, UnitParam::Solo, b), Some(0.0));
    }
    assert_eq!(at(&c, UnitParam::Threshold, 4), None);
}

/// A non-finite threshold, makeup or crossover written mid-stream reads as
/// unchanged.
///
/// The crossover cells have two guards (`LastGood` and `set_frequencies`'s own check),
/// so either alone is enough by design.
#[test]
fn non_finite_writes_never_reach_the_state() {
    for (bad, bad_hz) in [
        (f32::NAN, f64::NAN),
        (f32::INFINITY, f64::INFINITY),
        (f32::NEG_INFINITY, f64::NEG_INFINITY),
    ] {
        let (n, c) = node(3);
        let mut n = prepared(n);
        let x = sine(440.0, FS, 2_048);
        let finite = |n: &mut MultibandCompressorNode<f32>| {
            render_chunked(n, std::slice::from_ref(&x), 512)[0]
                .iter()
                .all(|s| s.is_finite())
        };
        assert!(finite(&mut n));
        c.band(1).set_threshold(bad);
        c.band(1).set_makeup(bad);
        c.band(2).set_makeup(bad);
        c.band(2).set_knee(bad);
        c.band(2).set_ratio(bad);
        c.band(0).set_attack(bad);
        c.band(0).set_release(bad);
        c.set_crossover(0, Hz::new(bad_hz));
        c.set_crossover(1, Hz::new(bad_hz));
        assert!(finite(&mut n), "{bad}");
        c.band(1).set_threshold(-30.0);
        c.band(1).set_makeup(0.0);
        c.band(2).set_makeup(0.0);
        assert!(finite(&mut n), "{bad} then finite");
    }
}

/// A fork has its own meter: the live node's reads unity while the fork
/// reduces.
#[test]
fn a_fork_has_its_own_meter() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-20.0);
    c.band(0).set_ratio(4.0);
    let mut fork = prepared(n.fork_fresh());
    render_chunked(&mut fork, &[vec![0.5f32; 4_096]], 512);
    assert!(fork.gain_reduction_db(0) > Db::new(5.0));
    assert_eq!(n.gain_reduction_db(0), Db::UNITY);
}

/// A fork of a node that has run clears no meter of the live node: the fork's `reset` clears
/// its own.
#[test]
fn a_fork_leaves_the_live_nodes_meter_where_it_was() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-20.0);
    c.band(0).set_ratio(4.0);
    let mut live = prepared(n);
    render_chunked(&mut live, &[vec![0.5f32; 4_096]], 512);
    let metered = live.gain_reduction_db(0);
    assert!(metered > Db::new(5.0));
    let fork = live.fork_fresh();
    assert_eq!(fork.gain_reduction_db(0), Db::UNITY);
    assert_eq!(live.gain_reduction_db(0), metered);
}

/// A toggle is a whole step: a bypass or solo of a fraction is refused by name and writes
/// nothing, and a whole step lands.
#[test]
fn a_toggle_set_takes_a_whole_step_only() {
    let (_, c) = node(3);
    for kind in [UnitParam::Bypass, UnitParam::Solo] {
        let addr = UnitAddr::new(kind, 1);
        assert_eq!(
            c.set.set(addr, 0.7),
            Err(tutti_graph_node::SetError::Refused {
                param: addr,
                value: 0.7
            })
        );
        assert_eq!(c.set.get(addr), Some(0.0));
        assert_eq!(c.set.set(addr, 1.0), Ok(()));
        assert_eq!(c.set.get(addr), Some(1.0));
        assert_eq!(c.set.get(UnitAddr::new(kind, 0)), Some(0.0));
    }
}

/// The fork the graph takes (`into_parts().fork`) renders from the values
/// set when it was taken, not from later writes, and leaves the live
/// node's meter alone.
///
/// Band 0 at -20 dB, 4:1 reduces a DC of 0.5 by the analytic 10.48 dB.
/// After the fork is taken the live node is bypassed and given +20 dB of
/// makeup: a fork sharing either cell would not render the reduced level.
#[test]
fn the_graphs_fork_renders_from_the_values_it_took() {
    use tutti_graph_node::RenderMode;
    let (n, _) = node(2);
    let parts = n.into_parts();
    let live = Ctl {
        set: parts.controls.params().clone(),
        bands: parts.controls.bands(),
    };
    let b0 = live.band(0);
    b0.set_threshold(-20.0);
    b0.set_ratio(4.0);
    b0.set_attack(0.001);
    b0.set_release(0.001);
    let forked = parts.fork.unwrap().fork(RenderMode::Offline).unwrap();
    b0.set_bypass(true);
    b0.set_makeup(20.0);
    b0.set_solo(false);
    let mut fork = forked.node;
    fork.prepare(&Prepare::new(
        RATE,
        tutti_buffers::MaxBlock::of(tutti_units::Samples::new(1024)),
    ));
    let out = render_chunked(fork.as_mut(), &[vec![0.5f32; SETTLE]], 512);
    let reduction = (20.0 * libm::log10(0.5) + 20.0) * 0.75;
    let want = 0.5 * libm::pow(10.0, -reduction / 20.0);
    let dc = mean(&out[0][SETTLE - WINDOW..]);
    assert!((dc - want).abs() < 5e-6 * want, "{dc} vs {want}");
    assert_eq!(
        parts.controls.gain_reduction_db(0),
        Db::UNITY,
        "the fork wrote the live meter"
    );
}

/// The meters are reachable from the controls once inserted, and read
/// what the node measured: the analytic 10.48 dB on band 0, nothing on
/// the bands without content, unity past the last.
#[test]
fn the_controls_read_the_meters_after_insertion() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-20.0);
    c.band(0).set_ratio(4.0);
    c.band(0).set_attack(0.001);
    c.band(0).set_release(0.001);
    let mut parts = n.into_parts();
    parts.node.prepare(&Prepare::new(
        RATE,
        tutti_buffers::MaxBlock::of(tutti_units::Samples::new(1024)),
    ));
    render_chunked(parts.node.as_mut(), &[vec![0.5f32; SETTLE]], 512);
    let reduction = (20.0 * libm::log10(0.5) + 20.0) * 0.75;
    let m = parts.controls.gain_reduction_db(0).get();
    assert!((m - reduction).abs() < 1e-3, "{m} vs {reduction}");
    assert!(parts.controls.gain_reduction_db(1) < Db::new(1e-3));
    assert_eq!(parts.controls.gain_reduction_db(2), Db::UNITY);
}

/// Zero latency, `Tail::Unknown`, heavy, and one param port per band
/// parameter then per crossover: 27 at four bands, within the graph's cap.
#[test]
fn the_shape_declares_the_indexed_ports() {
    let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::STEREO,
        MultibandBands::of(4),
    ));
    let s = n.shape();
    assert_eq!((s.audio_in().count(), s.audio_out().count()), (2, 2));
    assert_eq!(s.latency, tutti_units::Latency::default());
    assert_eq!(s.tail, Tail::Unknown);
    assert_eq!(s.cost, Cost::Heavy);
    assert_eq!(s.params.len(), 4 * 6 + 3);
    assert!(s.params.len() <= MAX_PARAM_PORTS);
    // Field-major: each kind across the bands, then the crossovers.
    let want: Vec<_> = BAND_PARAMS
        .into_iter()
        .flat_map(|k| (0..4).map(move |b| UnitAddr::new(k, b)))
        .chain((0..3).map(|i| UnitAddr::new(UnitParam::Cutoff, i)))
        .collect();
    assert_eq!(s.params.as_slice(), &want[..]);
    for bands in 2..=4u8 {
        let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
            ChannelTopology::MONO,
            MultibandBands::new(bands).unwrap(),
        ));
        let b = usize::from(bands);
        assert_eq!(n.shape().params.len(), 6 * b + (b - 1));
    }
}

/// Port `k`'s base is the cell of the address the shape names for it,
/// for every port of every band count, and the toggles have a cell but no
/// port.
#[test]
fn each_port_reads_the_cell_of_its_address() {
    for bands in 2..=4 {
        let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
            ChannelTopology::MONO,
            MultibandBands::new(bands).unwrap(),
        ));
        let set = n.param_set();
        let ports = n.shape().params;
        for (k, &addr) in ports.as_slice().iter().enumerate() {
            let v = 100.0 + k as f32;
            assert_eq!(set.set(addr, f64::from(v)), Ok(()));
            assert_eq!(
                n.param_base(k),
                Some(f64::from(v)),
                "{bands} bands, port {k}: {addr:?}"
            );
        }
        assert_eq!(n.param_base(ports.len()), None);
        let cells: Vec<_> = set.params().collect();
        assert_eq!(cells.len(), ports.len() + 2 * usize::from(bands));
        for b in 0..bands {
            for kind in [UnitParam::Bypass, UnitParam::Solo] {
                let a = UnitAddr::new(kind, b);
                assert!(cells.contains(&a) && !ports.as_slice().contains(&a));
            }
        }
    }
}

/// A write to one band's address reaches that band and no other: with
/// the band-1 ratio at 1 the 10 kHz tone it carries is not reduced, with
/// the band-0 ratio at 1 it still is.
///
/// The tone (0.5, -6 dB) is over the default -18 dB threshold in band 1;
/// band 0 sees 1e-4 of it, far under. A 2:1 band-1 reduction is about
/// 6 dB; at ratio 1 the detector's target is exactly zero.
#[test]
fn a_write_to_band_1_reaches_band_1_only() {
    let (n, c) = node(2);
    for b in 0..2 {
        c.band(b).set_attack(0.001);
        c.band(b).set_release(0.001);
    }
    let mut n = prepared(n);
    let tone: Vec<f32> = sine::<f32>(10_000.0, FS, 8_192)
        .into_iter()
        .map(|s| 0.5 * s)
        .collect();
    render_chunked(&mut n, std::slice::from_ref(&tone), 512);
    assert!(
        n.gain_reduction_db(1) > Db::new(3.0),
        "{:?}",
        n.gain_reduction_db(1)
    );
    c.band(0).set_ratio(1.0);
    render_chunked(&mut n, std::slice::from_ref(&tone), 512);
    assert!(
        n.gain_reduction_db(1) > Db::new(3.0),
        "band 0's write moved band 1"
    );
    c.band(1).set_ratio(1.0);
    render_chunked(&mut n, std::slice::from_ref(&tone), 512);
    render_chunked(&mut n, std::slice::from_ref(&tone), 512);
    assert!(
        n.gain_reduction_db(1) < Db::new(1e-4),
        "{:?}",
        n.gain_reduction_db(1)
    );
}

/// The knee follows the static curve: DC 0.5 (-6.02 dB) over a -10 dB
/// threshold, 4:1, 12 dB wide, is inside the knee and reduced by
/// `slope * (x - (T - W / 2))^2`, `slope = (1 - 1/R) / (2W)`: 3.11 dB,
/// where the hard knee gives 2.98 dB.
#[test]
fn the_knee_follows_the_static_curve() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-10.0);
    c.band(0).set_ratio(4.0);
    c.band(0).set_knee(12.0);
    c.band(0).set_attack(0.001);
    c.band(0).set_release(0.001);
    let mut n = prepared(n);
    let out = render_chunked(&mut n, &[vec![0.5f32; SETTLE + WINDOW]], 512);
    let x = 20.0 * libm::log10(0.5) - (-10.0 - 6.0);
    let reduction = 0.75 / 24.0 * x * x;
    let want = 0.5 * libm::pow(10.0, -reduction / 20.0);
    let dc = mean(&out[0][SETTLE..]);
    assert!((dc - want).abs() < 5e-6 * want, "{dc} vs {want}");
}

/// A toggle is on at 0.5 and above, off below, and a NaN is off.
///
/// DC 0.5 through band 0 at -30 dB, 8:1 reduces by `(-6.02 + 30) * 7/8`;
/// bypassed it is not reduced at all.
#[test]
fn a_toggle_is_on_from_one_half() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-30.0);
    c.band(0).set_ratio(8.0);
    let mut n = prepared(n);
    let x = vec![0.5f32; 4_096];
    for (v, bypassed) in [(0.49, false), (0.5, true), (f32::NAN, false), (1.0, true)] {
        c.put(UnitParam::Bypass, 0, v);
        for _ in 0..4 {
            render_chunked(&mut n, std::slice::from_ref(&x), 512);
        }
        let reduced = n.gain_reduction_db(0) > Db::new(1.0);
        assert_eq!(!reduced, bypassed, "bypass at {v}");
    }
}

/// Raw writes are clamped as the node reads them: a ratio under 1 is 1
/// (no expansion), negative times are 0.
///
/// A band-0 threshold of -40 dB on a DC of 0.5 with a ratio written 0.25
/// would expand by 100 dB if the ratio were taken raw; clamped, the DC
/// passes untouched.
#[test]
fn raw_writes_are_clamped_as_the_node_reads_them() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-40.0);
    c.band(0).set_ratio(0.25);
    c.band(0).set_attack(-1.0);
    c.band(0).set_release(-1.0);
    let mut n = prepared(n);
    let out = render_chunked(&mut n, &[vec![0.5f32; 4_096]], 512);
    assert!(out[0].iter().all(|s| s.is_finite()));
    assert_eq!(
        n.gain_reduction_db(0),
        Db::UNITY,
        "no expansion, no reduction"
    );
    assert!((mean(&out[0][3_000..]) - 0.5).abs() < 1e-5);
}

/// The crossover param moves the split: with band 0 soloed at unity, a
/// 2 kHz tone is `1 / (1 + x^4)` of itself, `x` the warped ratio to the
/// split, and at a 2 kHz split that is 0.5 (each branch -6.02 dB).
#[test]
fn a_crossover_param_moves_the_split() {
    let (n, c) = node(2);
    unity(&c);
    c.band(0).set_solo(true);
    let mut n = prepared(n);
    let before = gain_at(&mut n, 2_000.0);
    assert!((before - 1.0 / (1.0 + warp(2_000.0, 1_000.0).powi(4))).abs() < TOL);
    c.set_crossover(0, Hz::new(2_000.0));
    let after = gain_at(&mut n, 2_000.0);
    assert!((after - 0.5).abs() < TOL, "{after}");
}

/// Crossover writes that are out of order, not above 0 or not finite are
/// refused as a whole and the last good set stands; a consistent set
/// lands.
///
/// Band 0 soloed at unity is half of a tone at its split (120 Hz), and nearly all of
/// it once the split is at 5 kHz.
#[test]
fn a_bad_crossover_set_is_held_until_consistent() {
    let (n, c) = node(4);
    unity(&c);
    c.band(0).set_solo(true);
    let mut n = prepared(n);
    // 120 Hz is 400 samples a period: 4000 frames is ten of them.
    let x = sine(120.0, FS, 4_000);
    let amp = |n: &mut MultibandCompressorNode<f32>| {
        render_chunked(n, std::slice::from_ref(&x), 500);
        amplitude_at(
            &render_chunked(n, std::slice::from_ref(&x), 500)[0],
            Hz::new(120.0),
            SampleRate::of(FS),
        )
    };
    for bad in [5_000.0, -1.0, 0.0, f64::NAN] {
        c.set_crossover(0, Hz::new(bad));
        let a = amp(&mut n);
        assert!((a - 0.5).abs() < 2e-3, "{bad}: {a}");
    }
    // Written top-down with a block between: the set stays out of order
    // (the lowest cell still reads 0) until the last write.
    c.set_crossover(2, Hz::new(9_000.0));
    assert!((amp(&mut n) - 0.5).abs() < 2e-3);
    c.set_crossover(1, Hz::new(8_000.0));
    assert!((amp(&mut n) - 0.5).abs() < 2e-3);
    c.set_crossover(0, Hz::new(5_000.0));
    let a = amp(&mut n);
    assert!(a > 0.99, "the consistent set arrived: {a}");
}

/// A driven make-up port moves its own band: band 1 alone heard (band 0
/// soloed out), a 10 kHz tone at unity ratio is `x^4 / (1 + x^4)` of
/// itself through the high-pass, times the driven +6 dB; the cell stays
/// 0 dB.
#[test]
fn a_driven_makeup_port_moves_its_band() {
    let (n, c) = node(2);
    unity(&c);
    c.band(1).set_solo(true);
    let port = port_of(&n, UnitParam::GainDb, 1);
    let mut n = prepared(n);
    let x = sine(10_000.0, FS, SETTLE + WINDOW);
    let signal = [6.0f32; 512];
    let mut params: Vec<Option<&[f32]>> = vec![None; port + 1];
    let mut y = Vec::new();
    for chunk in x.chunks(512) {
        params[port] = Some(&signal[..chunk.len()]);
        y.extend_from_slice(&drive(&mut n, RATE, Planes::new(&[chunk]).unwrap(), &params)[0]);
    }
    let x4 = warp(10_000.0, 1_000.0).powi(4);
    let want = x4 / (1.0 + x4) * libm::pow(10.0, 6.0 / 20.0);
    let amp = amplitude_at(&y[SETTLE..], Hz::new(10_000.0), SampleRate::of(FS));
    assert!((amp - want).abs() < 1e-5, "{amp} vs {want}");
}

/// A driven threshold port is read per frame by its own band: band 0's port, driven to
/// -30 dB over a cell at 0 dB (nothing to reduce), reduces band 0 by the static curve;
/// band 1's port, driven alike, leaves band 0 alone.
///
/// DC 0.5 is all band 0, at 4:1 over -30 dB: `(-6.02 + 30) * 3/4` dB.
#[test]
fn a_driven_threshold_port_is_read_per_frame_by_its_band() {
    let meter_driving = |band: u8| {
        let (n, c) = node(2);
        let port = port_of(&n, UnitParam::Threshold, band);
        for b in 0..2 {
            c.band(b).set_threshold(0.0);
            c.band(b).set_ratio(4.0);
            c.band(b).set_attack(0.001);
            c.band(b).set_release(0.001);
        }
        let mut n = prepared(n);
        let signal = [-30.0f32; 512];
        let mut params: Vec<Option<&[f32]>> = vec![None; port + 1];
        for _ in 0..SETTLE / 512 {
            params[port] = Some(&signal);
            drive(
                &mut n,
                RATE,
                Planes::new(&[&[0.5f32; 512]]).unwrap(),
                &params,
            );
        }
        n.gain_reduction_db(0)
    };
    let reduction = (20.0 * libm::log10(0.5) + 30.0) * 0.75;
    let driven = meter_driving(0).get();
    assert!((driven - reduction).abs() < 0.01, "{driven} vs {reduction}");
    let other = meter_driving(1);
    assert!(
        other < Db::new(1e-3),
        "band 1's port reduced band 0: {other:?}"
    );
}

/// A driven control is sampled at the stream grid's solve frame, not at the block's last
/// frame: a ratio port that steps from 1 to 8 at frame 128 of a 256-frame block leaves
/// the first 128 frames unreduced (the grid point at 128 is the first to read the 8), and
/// the last is reduced.
///
/// Band 0 at -30 dB over a settled DC of 0.5, with a 1 ms attack: a block-end read would
/// have the ratio at 8 from frame 0.
#[test]
fn a_driven_control_is_sampled_on_the_grid_not_at_the_blocks_end() {
    let (n, c) = node(2);
    c.band(0).set_threshold(-30.0);
    c.band(0).set_ratio(1.0);
    c.band(0).set_attack(0.001);
    c.band(0).set_release(0.001);
    let mut n = prepared(n);
    // 24000 frames: the block that follows begins on a grid point.
    render_chunked(&mut n, &[vec![0.5f32; SETTLE]], 512);
    let port = port_of(&n, UnitParam::Ratio, 0);
    let mut signal = [1.0f32; 256];
    signal[128..].fill(8.0);
    let mut params: Vec<Option<&[f32]>> = vec![None; port + 1];
    params[port] = Some(&signal);
    let y = drive(
        &mut n,
        RATE,
        Planes::new(&[&[0.5f32; 256]]).unwrap(),
        &params,
    )
    .remove(0);
    assert!(
        y[..128].iter().all(|s| (s - 0.5).abs() < 1e-6),
        "reduced before the step: {}",
        y[..128].iter().fold(0.5f32, |m, s| m.min(*s))
    );
    assert!(y[255] < 0.3, "not reduced after it: {}", y[255]);
}

/// A driven crossover port moves its crossover: the port at `Cutoff` 0, and a driven 2 kHz
/// leaves a 2 kHz tone at half amplitude in band 0 (soloed).
#[test]
fn a_driven_crossover_port_moves_the_split() {
    let (n, c) = node(2);
    unity(&c);
    c.band(0).set_solo(true);
    let port = port_of(&n, UnitParam::Cutoff, 0);
    let mut n = prepared(n);
    let x = sine(2_000.0, FS, SETTLE + WINDOW);
    let signal = [2_000.0f32; 512];
    let mut params: Vec<Option<&[f32]>> = vec![None; port + 1];
    let mut y = Vec::new();
    for chunk in x.chunks(512) {
        params[port] = Some(&signal[..chunk.len()]);
        y.extend_from_slice(&drive(&mut n, RATE, Planes::new(&[chunk]).unwrap(), &params)[0]);
    }
    let amp = amplitude_at(&y[SETTLE..], Hz::new(2_000.0), SampleRate::of(FS));
    assert!((amp - 0.5).abs() < TOL, "{amp}");
}

/// A one-frame block and a full 1024-frame block both render.
#[test]
fn any_block_up_to_the_prepared_maximum_renders() {
    let (n, c) = node(4);
    c.set_crossover(0, Hz::new(200.0));
    let mut n = prepared(n);
    let x = sine(1_000.0, FS, 1_024);
    let big = drive(&mut n, RATE, Planes::new(&[&x]).unwrap(), &[]).remove(0);
    assert!(big.iter().all(|s| s.is_finite()) && big[1_023].abs() > 0.0);
    for s in &x[..8] {
        let one = drive(
            &mut n,
            RATE,
            Planes::new(&[std::slice::from_ref(s)]).unwrap(),
            &[],
        )
        .remove(0);
        assert!(one[0].is_finite());
    }
}
/// A cell write reaches the render at the next grid point of the stream, not at the next
/// block: a makeup written when the stream stands 8 frames past a grid point leaves the
/// 8 frames to the next one as they were, and from there the makeup ramps over its 240
/// frames, frame `k` at `12 k / 240` dB.
///
/// Unity bands over a settled DC of 0.5, all in band 0.
#[test]
fn a_cell_write_lands_at_the_next_grid_point() {
    let (n, c) = node(2);
    unity(&c);
    let mut n = prepared(n);
    // 48 blocks of 500 frames, then 8: the stream is 24 008 frames in, 8 past a grid
    // point (a multiple of 16).
    for _ in 0..48 {
        render_chunked(&mut n, &[vec![0.5f32; 500]], 500);
    }
    render_chunked(&mut n, &[vec![0.5f32; 8]], 8);
    c.band(0).set_makeup(12.0);
    let y = render_chunked(&mut n, &[vec![0.5f32; 24]], 24).remove(0);
    for (i, &v) in y[..8].iter().enumerate() {
        assert!(
            (v - 0.5).abs() < 1e-6,
            "frame {i} before the grid point: {v}"
        );
    }
    for k in 1..=16 {
        let want = 0.5 * libm::pow(10.0, 12.0 * k as f64 / RAMP as f64 / 20.0);
        let got = f64::from(y[7 + k]);
        assert!((got - want).abs() < 1e-5, "step {k}: {got} vs {want}");
    }
}

/// Any block size gives the same bits: cell writes at fixed stream positions (a makeup, a
/// ratio, a bypass, a solo), a driven makeup, threshold and crossover ramping across the
/// stream, on a stereo node of three bands, in blocks from 1 to 1 000 frames.
#[test]
fn any_block_size_gives_the_same_bits() {
    let len = 4_000;
    let x: Vec<Vec<f32>> = (0..2)
        .map(|c| {
            (0..len)
                .map(|i| {
                    0.7 * libm::sin(0.021 * f64::from(c + 1) * i as f64) as f32
                        + 0.2 * libm::sin(0.9 * i as f64) as f32
                })
                .collect()
        })
        .collect();
    let ramp = |lo: f32, hi: f32| -> Vec<f32> {
        (0..len)
            .map(|i| lo + (hi - lo) * i as f32 / len as f32)
            .collect()
    };
    let makeup = ramp(0.0, 9.0);
    let threshold = ramp(-40.0, -10.0);
    let cutoff = ramp(300.0, 900.0);
    let render = |block: usize| {
        let n = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
            ChannelTopology::STEREO,
            MultibandBands::of(3),
        ));
        let c = Ctl::new(&n);
        let ports = n.shape().params.len();
        let (makeup_port, threshold_port, cutoff_port) = (
            port_of(&n, UnitParam::GainDb, 1),
            port_of(&n, UnitParam::Threshold, 0),
            port_of(&n, UnitParam::Cutoff, 0),
        );
        let mut n = prepared(n);
        let mut out = vec![Vec::new(), Vec::new()];
        // Cell writes at these stream frames, blocks cut there.
        let writes = [1_000usize, 2_500];
        let mut at = 0;
        while at < len {
            if at == writes[0] {
                c.band(0).set_ratio(6.0);
                c.band(1).set_bypass(true);
            } else if at == writes[1] {
                c.band(2).set_solo(true);
                c.band(0).set_makeup(-3.0);
            }
            let stop = writes.iter().copied().find(|&w| w > at).unwrap_or(len);
            let end = (at + block).min(stop);
            let mut params: Vec<Option<&[f32]>> = vec![None; ports];
            params[makeup_port] = Some(&makeup[at..end]);
            params[threshold_port] = Some(&threshold[at..end]);
            params[cutoff_port] = Some(&cutoff[at..end]);
            let inputs = [&x[0][at..end], &x[1][at..end]];
            for (o, y) in
                out.iter_mut()
                    .zip(drive(&mut n, RATE, Planes::new(&inputs).unwrap(), &params))
            {
                o.extend(y);
            }
            at = end;
        }
        out
    };
    let whole = render(1_000);
    assert!(
        whole.iter().flatten().all(|s| s.is_finite()) && whole[0].iter().any(|&s| s != 0.0),
        "the stream is not silence"
    );
    for block in [1, 5, 7, 16, 17, 63, 64, 100, 333, 1_024] {
        let got = render(block);
        for (c, (g, w)) in got.iter().zip(&whole).enumerate() {
            assert!(
                g.iter().zip(w).all(|(a, b)| a.to_bits() == b.to_bits()),
                "blocks of {block} differ on channel {c}"
            );
        }
    }
}

/// A reset node renders as a fresh one, the meters at unity: after a loud run with moved
/// cells, a reset and a changed cell, the render is the bits of a fresh node with that
/// cell from the start.
#[test]
fn a_reset_node_renders_as_a_fresh_one() {
    let x = sine(700.0, FS, 6_000);
    let (n, c) = node(3);
    c.band(0).set_threshold(-40.0);
    c.band(0).set_ratio(10.0);
    c.band(1).set_bypass(true);
    let mut n = prepared(n);
    render_chunked(&mut n, &[vec![0.9f32; 5_000]], 512);
    assert!(
        n.gain_reduction_db(0) > Db::new(10.0),
        "the node was reducing"
    );
    c.band(0).set_threshold(-18.0);
    c.band(0).set_ratio(3.0);
    c.band(1).set_bypass(false);
    c.band(2).set_makeup(4.0);
    n.reset();
    assert_eq!(n.gain_reduction_db(0), Db::UNITY);
    let got = render_chunked(&mut n, std::slice::from_ref(&x), 512);

    let (f, fc) = node(3);
    fc.band(0).set_threshold(-18.0);
    fc.band(0).set_ratio(3.0);
    fc.band(2).set_makeup(4.0);
    let mut f = prepared(f);
    let want = render_chunked(&mut f, std::slice::from_ref(&x), 512);
    assert!(
        got[0]
            .iter()
            .zip(&want[0])
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "a reset node differs from a fresh one"
    );
}

/// A fresh node, a reset one, a re-prepared one and a fork land their settings whole: a 6 dB
/// makeup under a 10 kHz split is at its full gain on frames 100 to 200 of the first block
/// (a ramp from 0 dB over the 5 ms gain ramp would still be climbing there), even when the
/// run before the reset moved the makeup elsewhere.
#[test]
fn the_first_block_after_a_reset_a_prepare_or_a_fork_lands_whole() {
    let want = 0.5 * 10f32.powf(6.0 / 20.0);
    let (n, c) = node(2);
    unity(&c);
    c.set_crossover(0, Hz::new(10_000.0));
    c.band(0).set_makeup(6.0);
    let mut n = prepared(n);
    let dc = [vec![0.5f32; 400]];
    let landed = |out: &[Vec<f32>], what: &str| {
        assert!(
            out[0][100..200].iter().all(|v| (v - want).abs() < 1e-3),
            "{what}: {:?}",
            &out[0][100..104]
        );
    };
    landed(&render_chunked(&mut n, &dc, 400), "fresh");
    c.band(0).set_makeup(-12.0);
    render_chunked(&mut n, &[vec![0.5f32; 2_000]], 512);
    c.band(0).set_makeup(6.0);
    n.reset();
    landed(&render_chunked(&mut n, &dc, 400), "reset");
    c.band(0).set_makeup(-12.0);
    render_chunked(&mut n, &[vec![0.5f32; 2_000]], 512);
    c.band(0).set_makeup(6.0);
    n.prepare(&Prepare::new(
        RATE,
        tutti_buffers::MaxBlock::of(tutti_units::Samples::new(1024)),
    ));
    landed(&render_chunked(&mut n, &dc, 400), "re-prepare");
    // A fork taken while the live node's makeup is mid-ramp is a clone, not a reset.
    c.band(0).set_makeup(-12.0);
    render_chunked(&mut n, &[vec![0.5f32; 2_000]], 512);
    c.band(0).set_makeup(6.0);
    render_chunked(&mut n, &[vec![0.5f32; 50]], 50);
    let mut fork = n.fork_fresh();
    landed(&render_chunked(&mut fork, &dc, 400), "fork");
}
