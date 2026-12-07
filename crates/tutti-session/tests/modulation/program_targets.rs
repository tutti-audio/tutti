//! A modulation program's values: a write to a declared route's polarity or
//! curve is staged, the update publishes it as one republish of the lanes it
//! reaches, and a lane that republishes keeps its LFO's phase; a depth lands at
//! once.

use crate::common;
use crate::common::declared::{
    BLOCK, DECLICK, LevelConfig, Parts, RATE, STEP, assert_holds, cutoff, last, lfo_patch,
    lfo_tolerance, macro_patch, render_lfo, settle,
};
use crate::offline::offline_48k;
use tutti_session::Target;

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_modulation::RATE_ANCHOR_MARGIN;
use tutti_modulation::{Law, Lfo, Polarity};
use tutti_nodes::automation::{Breakpoint, Trajectory};
use tutti_session::{
    AutomateDecl, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session, WireStart,
    Wires,
};
use tutti_units::LineRange;
use tutti_units::{Beat, BeatsPerCycle, Bipolar, Hz, PhaseIncrement};

// ---------------------------------------------------------- declared --

/// **A read before the update is the pending value, and the lane still plays the
/// one in force.** A polarity written to unipolar reads unipolar at once; the
/// block rendered before the update is still the bipolar figure, the block after
/// it the unipolar one, `0.5 + d (1 + sin) / 2`.
#[test]
fn a_get_before_the_update_is_the_pending_value() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    render_lfo(&mut s, 0, 20, 0.3, DECLICK);
    let polarity = s.polarity_of(&"lfo", &cutoff()).unwrap();
    assert_eq!(s.get(polarity).unwrap(), Polarity::Bipolar);

    s.set(polarity.to(Polarity::Unipolar)).unwrap();
    assert_eq!(s.get(polarity).unwrap(), Polarity::Unipolar, "pending");
    render_lfo(&mut s, 20 * BLOCK, 20, 0.3, 20 * BLOCK);

    let _ = s.update();
    assert_eq!(s.get(polarity).unwrap(), Polarity::Unipolar);
    let done = 40 * BLOCK;
    let _ = common::render(&mut s, 2, BLOCK);
    let out = common::render(&mut s, 20, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + 2 * BLOCK + i;
        let sin = (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();
        let want = 0.5 + 0.3 * (1.0 + sin) / 2.0;
        assert!(
            (f64::from(v) - want).abs() < lfo_tolerance(0.3),
            "frame {f}: {v} vs {want}"
        );
    }
}

/// A level at 0.5 on `0..=1` with a sine of `per_cycle` beats a cycle, at depth
/// 0.3, `phase` cycles in.
fn beats_patch(per_cycle: f64, phase: f64) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo(
        "lfo",
        Lfo::sine()
            .phase(PhaseIncrement::new(phase))
            .rate(BeatsPerCycle::of(per_cycle)),
    );
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    )]);
    d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(0.3))]);
    d.extend([lfo]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d
}

/// A beat is 24 000 frames at 120 BPM and 48 kHz.
fn beats_value(per_cycle: f64, phase: f64, f: usize) -> f64 {
    0.5 + 0.3 * (std::f64::consts::TAU * (f as f64 / 24_000.0 / per_cycle + phase)).sin()
}

/// **A rate in beats per cycle is bar-locked: the layer is at `beat / per_cycle`
/// cycles**, and a phase offset keeps: at 4 beats a cycle and a quarter cycle in,
/// beat 2 is at 0.75 cycles.
#[test]
fn an_lfo_rate_in_beats_per_cycle_is_bar_locked() {
    let mut s = offline_48k();
    s.patch(beats_patch(4.0, 0.25)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let out = common::render(&mut s, 400, BLOCK);
    for f in [24_000, 36_000, 48_000] {
        let at = f - f % STEP + STEP;
        assert!(
            (f64::from(out[at]) - beats_value(4.0, 0.25, at)).abs() < 1e-3,
            "frame {at}: {} vs {}",
            out[at],
            beats_value(4.0, 0.25, at)
        );
    }
    let (lo, hi) = out
        .iter()
        .fold((f32::MAX, f32::MIN), |(l, h), &x| (l.min(x), h.max(x)));
    assert!(lo < 0.35 && hi > 0.75, "it swings about 0.5: {lo}..{hi}");
}

/// **A change of beats per cycle is bar-locked, with no anchor**: the layer is at
/// `beat / per_cycle` cycles on either side of the update, so the phase at a beat
/// follows the new span at once.
#[test]
fn an_lfo_beats_rate_change_is_bar_locked_with_no_anchor() {
    let mut s = offline_48k();
    s.patch(beats_patch(4.0, 0.0)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let before = common::render(&mut s, 100, BLOCK);
    for (f, &v) in before.iter().enumerate().skip(DECLICK) {
        assert!(
            (f64::from(v) - beats_value(4.0, 0.0, f)).abs() < 1e-3,
            "frame {f}"
        );
    }

    s.patch(beats_patch(2.0, 0.0)).unwrap();
    let _ = s.update();
    let _ = common::render(&mut s, 2, BLOCK);
    let done = 102 * BLOCK;
    let after = common::render(&mut s, 400, BLOCK);
    for (i, &v) in after.iter().enumerate() {
        let f = done + i;
        assert!(
            (f64::from(v) - beats_value(2.0, 0.0, f)).abs() < 1e-3,
            "the new span at once, frame {f}: {v} vs {}",
            beats_value(2.0, 0.0, f)
        );
    }
}

/// **A macro stays a constant when its value is declared again, so its lane stays
/// steady**: every frame is the new value's figure, which is what keeps the lane
/// from walking a grid.
#[test]
fn a_macro_set_keeps_the_lane_steady() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 1_000.0, &[("knob", 0.5, 0.4)]))
        .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 700.0, "the macro at 0.5");

    s.patch(macro_patch(500.0, 1_000.0, &[("knob", -0.25, 0.4)]))
        .unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 4, BLOCK);
    let out = common::render(&mut s, 16, BLOCK);
    assert!(out.iter().all(|&v| v == out[0]), "steady: {:?}", &out[..4]);
    assert!((f64::from(out[0]) - 400.0).abs() < 1e-3, "{}", out[0]);
}

/// **A block that adopts a republished program or automation curve allocates
/// nothing**: the writes and the update run outside the gate, and the audio side
/// only lends.
#[test]
fn blocks_adopting_a_republished_program_and_curve_do_not_allocate() {
    let patch = |rate: f64, curve: Arc<Trajectory<Hz>>| {
        let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
        let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(Hz::new(rate)));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend([AutomateDecl::new(level.ends().cutoff(), curve)]);
        d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(0.5))]);
        d.extend([lfo]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d
    };
    let mut s = offline_48k();
    s.patch(patch(2.0, Arc::new(ramp(100.0, 900.0)))).unwrap();
    settle(&mut s);
    let mut block = vec![0.0f32; 2 * BLOCK];
    let render = |s: &mut Session, block: &mut Vec<f32>| {
        assert_no_alloc::assert_no_alloc(|| {
            s.render(&mut InterleavedMut::new(block, ChannelLayout::STEREO).unwrap());
        });
    };
    render(&mut s, &mut block);
    let before = block.clone();

    let route = s.polarity_of(&"lfo", &cutoff()).unwrap();
    let curve = s.curve_of(&"lfo", &cutoff()).unwrap();
    s.set((route.to(Polarity::Unipolar), curve.to(Law::Hold)))
        .unwrap();
    s.patch(patch(7.0, Arc::new(ramp(900.0, 100.0)))).unwrap();
    s.set((route.to(Polarity::Unipolar), curve.to(Law::Hold)))
        .unwrap();
    let _ = s.update();
    for _ in 0..8 {
        render(&mut s, &mut block);
    }
    // The transport is stopped at beat 0. The route is `Hold`, which offsets
    // nothing below full scale, so the cutoff is the new ramp's first value, 900,
    // within the `f32` the block holds.
    let want = 900.0f64;
    let got = f64::from(block[2 * 127]);
    assert!(
        (got - want).abs() < 4.0 * f64::from(f32::EPSILON) * want,
        "the republished curve and program are adopted: {got} is not {want}"
    );
    // The program before the update read at most 100 + 0.5 * 1000 there.
    assert!(
        f64::from(before[2 * 127]) <= 600.0 + 1e-3,
        "the block before the update is on the old program"
    );
}

/// **An automation curve set lands at the update, and the param follows it.** A
/// cutoff automated from 100 Hz at beat 0 to 900 Hz at beat 4 reads 100 on the
/// stopped transport and 500 at beat 2; set to a ramp from 900 down to 100 it
/// reads 900 stopped and 500 at beat 2. A read before the update is the pending
/// curve, and a param with no declared automation has no target.
#[test]
fn an_automation_curve_set_lands_at_the_update_and_the_param_follows_it() {
    let patch = |automated: bool, first: &Arc<Trajectory<Hz>>| {
        let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(300.0)));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend(automated.then(|| AutomateDecl::new(level.ends().cutoff(), Arc::clone(first))));
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d
    };
    let first = Arc::new(ramp(100.0, 900.0));
    let mut s = offline_48k();
    s.patch(patch(false, &first)).unwrap();
    assert!(
        s.automation_of(&cutoff()).is_err(),
        "no automation declared: no target"
    );
    s.patch(patch(true, &first)).unwrap();
    settle(&mut s);
    let target = s.automation_of(&cutoff()).unwrap();
    assert_eq!(s.get(target).unwrap(), first);
    assert_eq!(last(&mut s, 8), 100.0, "beat 0, stopped");

    let second = Arc::new(ramp(900.0, 100.0));
    s.set(target.to(Arc::clone(&second))).unwrap();
    assert_eq!(s.get(target).unwrap(), second, "pending");
    assert_eq!(last(&mut s, 8), 100.0, "the lane still plays the first");
    let _ = s.update();
    assert_eq!(s.get(target).unwrap(), second);
    assert_eq!(last(&mut s, 8), 900.0, "beat 0 on the second curve");

    // Rolling: the second curve reads 700 at beat 1 and 500 at beat 2.
    let mut rolling = offline_48k();
    rolling.patch(patch(true, &second)).unwrap();
    settle(&mut rolling);
    rolling.play().expect("room");
    let out = common::render(&mut rolling, 2 * 24_000 / BLOCK + 1, BLOCK);
    for (f, want) in [(24_000, 700.0), (48_000, 500.0)] {
        assert!(
            (f64::from(out[f]) - want).abs() < 0.5,
            "frame {f}: {}",
            out[f]
        );
    }
}

/// **A depth set lands at once**: the lane reads the depth from a cell, so no
/// update has run when the next block carries the new offset. A macro at 0.5 on a
/// route of depth 0.4 over a span of 1000 offsets the knob (500) by
/// `0.4 * 0.5 * 1000 = 200`; set to -0.2 the offset is `-100`.
#[test]
fn a_depth_set_lands_at_once() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 1_000.0, &[("source", 0.5, 0.4)]))
        .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 700.0, "declared");

    let depth = s.depth_of(&"source", &cutoff()).unwrap();
    assert_eq!(s.get(depth).unwrap(), Bipolar::of(0.4));
    s.set(depth.to(Bipolar::of(-0.2))).unwrap();
    assert_eq!(s.get(depth).unwrap(), Bipolar::of(-0.2));
    // No update ran: the next block is the new figure.
    assert_holds(&mut s, 16, 400.0, "no update between");

    // Inverted and zero: the offset follows the depth.
    s.set(depth.to(Bipolar::of(-0.4))).unwrap();
    assert_holds(&mut s, 16, 300.0, "inverted");
    s.set(depth.to(Bipolar::ZERO)).unwrap();
    assert_holds(&mut s, 16, 500.0, "zero");
}

// ---------------------------------------------------------- helpers --

/// A trajectory in `Hz` that moves linearly from `from` at beat 0 to `to` at
/// beat 4.
fn ramp(from: f64, to: f64) -> Trajectory<Hz> {
    let mut curve = Trajectory::new();
    curve.add_breakpoint(Breakpoint::new(Beat::new(0.0), Hz::new(from)));
    curve.add_breakpoint(Breakpoint::new(Beat::new(4.0), Hz::new(to)));
    curve
}

/// A level at knob 500 on `0..=1000` under a sine of `hz` at depth 0.5, on the
/// main output.
fn sine_patch(hz: f64) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(Hz::new(hz)));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([lfo]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d
}

/// **A rate set lands at the update with the LFO's phase continuing.** A 2 Hz
/// sine declared again at 5 Hz is dated by an anchor a margin past the frames
/// already played (`RATE_ANCHOR_MARGIN`): before it the render is the 2 Hz sine,
/// after it the sine of 5 Hz from where 2 Hz left the phase (`2 * at / rate`
/// cycles, not 0), so the render is continuous across the anchor and advances 5
/// cycles a second from it.
#[test]
fn an_lfo_rate_set_lands_at_the_update_and_the_phase_continues() {
    let mut s = offline_48k();
    s.patch(sine_patch(2.0)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let played = 20 * BLOCK;
    let _ = common::render(&mut s, 20, BLOCK);

    s.patch(sine_patch(5.0)).unwrap();
    let _ = s.update();
    let at = (played + RATE_ANCHOR_MARGIN.get()) as f64;
    let blocks = (RATE_ANCHOR_MARGIN.get() + 12 * BLOCK) / BLOCK;
    let out = common::render(&mut s, blocks, BLOCK);
    let cycles = |f: f64| {
        if f < at {
            2.0 * f / RATE
        } else {
            2.0 * at / RATE + 5.0 * (f - at) / RATE
        }
    };
    // A chord of the 5 Hz sine on the control grid, times the swing.
    let h = std::f64::consts::TAU * 5.0 * STEP as f64 / RATE;
    let tolerance = h * h / 8.0 * 500.0 + 1e-3;
    let mut checked_after = 0;
    for (i, &v) in out.iter().enumerate() {
        let f = (played + i) as f64;
        if f < DECLICK as f64 || (f - at).abs() < 2.0 * STEP as f64 {
            continue;
        }
        let want = 500.0 + 500.0 * (std::f64::consts::TAU * cycles(f)).sin();
        assert!(
            (f64::from(v) - want).abs() < tolerance,
            "frame {f} (anchor {at}): {v} vs {want}"
        );
        checked_after += usize::from(f > at);
    }
    assert!(
        checked_after > 10 * BLOCK,
        "the render runs past the anchor"
    );
}
