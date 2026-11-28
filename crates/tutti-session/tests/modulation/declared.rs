//! Modulation declared in a patch: sources, routes, ranges and automation by
//! the app's keys, applied by the session's modulation phase.
//!
//! The render tests stand on analytic figures: a sine route renders
//! `knob + span * depth * sin`, a follower's closed form ducks a param. Each
//! edit kind is pinned by what it does to the plan sent (a value edit sends
//! none) and to the derived node (a swap keeps its key, a readd does not).

use crate::committed::committed;
use crate::common;
use crate::common::declared::{BurstConfig, HalveConfig, HumConfig, LevelConfig};
use crate::offline::offline_48k;

use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_graph::NodeKey;
use tutti_modulation::{Lfo, Macro, Polarity};
use tutti_nodes::automation::{Breakpoint, Trajectory};
use tutti_session::{
    AutomateDecl, Declarations, End, Graph, KeyError, MainOutput, Mention, ModulatorDecl, NodeDecl,
    PatchError, RangeDecl, Session, WireStart,
};
use tutti_units::{Ballistics, Beat, BeatsPerCycle, Bipolar, Hz, Seconds, UnitAddr, UnitParam};

const RATE: f64 = 48_000.0;
/// A lane's control step (`tutti_modulation::CONTROL_GRID`).
const STEP: usize = 32;
/// A port's connect crossfade: `DECLICK` at 48 kHz.
const DECLICK: usize = 240;
const BLOCK: usize = 128;

type Parts = Declarations<&'static str, Graph>;

/// Updates until nothing is left to resolve: nodes committed, then lanes.
fn settle(s: &mut Session) {
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
}

/// A level node at 0.5 on `0..=1`, an LFO of four cycles a second routed into
/// its cutoff at `depth`, and the node on the main output.
fn lfo_patch(depth: f64) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let range = RangeDecl::new(level.ends().cutoff(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = lfo.modulate(level.ends().cutoff(), Bipolar::of(depth));
    let wire = Mention::new("level").connect(MainOutput).unfaded();
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    d.extend([wire]);
    d
}

/// `0.5 + depth * sin(2 pi * 4 Hz * t)` at frame `f`: a bipolar linear sine
/// route on a `0..=1` param with knob 0.5 (span 1).
fn lfo_value(depth: f64, f: usize) -> f64 {
    0.5 + depth * (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin()
}

/// The bound for a linear sine at 4 Hz on the 32-frame grid (a chord of the
/// sine, `h^2 / 8` of its swing) times the swing, plus `f32` rounding.
fn lfo_tolerance(depth: f64) -> f64 {
    let h = std::f64::consts::TAU * 4.0 * STEP as f64 / RATE;
    h * h / 8.0 * depth + 1e-4
}

/// Renders `blocks` blocks after the `done` frames already rendered, and
/// checks them against `lfo_value(depth, ..)` from frame `from`.
fn render_lfo(s: &mut Session, done: usize, blocks: usize, depth: f64, from: usize) {
    let out = common::render(s, blocks, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + i;
        if f < from {
            continue;
        }
        let want = lfo_value(depth, f);
        assert!(
            (f64::from(v) - want).abs() < lfo_tolerance(depth),
            "frame {f}: {v} vs {want}"
        );
    }
}

/// **An LFO route declared in a patch renders its analytic swing**, and a patch
/// that declares the same route at half the depth halves the swing with no
/// plan sent: a depth is a value.
#[test]
fn a_declared_lfo_renders_its_swing_and_a_depth_edit_commits_nothing() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    render_lfo(&mut s, 0, 40, 0.3, DECLICK);

    let patched = s.patch(lfo_patch(0.15)).unwrap();
    assert!(patched.rebuilt.is_empty() && patched.readded.is_empty());
    let sent = committed(&s.update());
    assert_eq!(sent, 0, "a depth is a value: no plan");
    // The edit lands in the lane's next evaluations.
    let _ = common::render(&mut s, 2, BLOCK);
    render_lfo(&mut s, 42 * BLOCK, 38, 0.15, 42 * BLOCK);
}

/// **A range confines the lane**: a sine of depth 1 on a `0..=0.6` param at
/// knob 0.5 swings the span of 0.6 and is held to the range's top.
#[test]
fn a_declared_range_confines_the_lane() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let end = level.ends().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(0.6)).unwrap();
    let route = lfo.modulate(end, Bipolar::of(1.0));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let out = common::render(&mut s, 40, BLOCK);
    let out = &out[DECLICK..];
    let top = out.iter().copied().fold(f32::MIN, f32::max);
    let bottom = out.iter().copied().fold(f32::MAX, f32::min);
    assert!((top - 0.6).abs() < 1e-5, "held to the range's top: {top}");
    assert!((f64::from(bottom) - (0.5 - 0.6)).abs() < 0.1 || bottom >= 0.0);
    assert!(bottom >= 0.0, "held to the range's bottom: {bottom}");
}

/// A follower's analytic level (attack `ta`, release `tr`) of a 0.8 burst on
/// frames `4800..7200`, one control step late and linear between grid points,
/// ducking a `0..=1` param with knob 0.8 at depth -0.6.
fn ducked(f: usize, ta: f64, tr: f64) -> f64 {
    let pole = |tau: f64| (-1.0 / (tau * RATE)).exp();
    let (ca, cr) = (pole(ta), pole(tr));
    let env = |g: usize| -> f64 {
        if g <= 4_800 {
            0.0
        } else if g <= 7_200 {
            0.8 * (1.0 - ca.powi(g as i32 - 4_800))
        } else {
            0.8 * (1.0 - ca.powi(2_400)) * cr.powi(g as i32 - 7_200)
        }
    };
    let g = f / STEP * STEP;
    let x = if g < STEP {
        0.0
    } else {
        let (a, b) = (env(g - STEP), env(g));
        a + (b - a) * (f - g) as f64 / STEP as f64
    };
    0.8 - 0.6 * x
}

fn times(attack: f64, release: f64) -> Ballistics {
    Ballistics::new(Seconds::new(attack), Seconds::new(release)).expect("valid times")
}

/// The pad ducked by a follower of `kick` with the times `ballistics`: the
/// kick is a burst starting at `from`.
fn duck_patch(ballistics: Ballistics, kick: &'static str, from: u64) -> Parts {
    let pad = NodeDecl::new("pad", LevelConfig::new().cutoff(Hz::new(0.8)));
    let main = NodeDecl::new("kick", BurstConfig::new().from(4_800).to(7_200));
    let other = NodeDecl::new("kick2", BurstConfig::new().from(from).to(from + 2_400));
    let feed = if kick == "kick" { &main } else { &other };
    let follower = ModulatorDecl::follower("follower", ballistics, feed);
    let range = RangeDecl::new(pad.ends().cutoff(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = follower.modulate(pad.ends().cutoff(), Bipolar::of(-0.6));
    let wire = Mention::new("pad").connect(MainOutput).unfaded();
    let mut d = Parts::default();
    d.extend([pad]);
    d.extend([main]);
    d.extend([other]);
    d.extend([follower]);
    d.extend([range]);
    d.extend([route]);
    d.extend([wire]);
    d
}

fn render_ducked(s: &mut Session, done: usize, blocks: usize, ta: f64, tr: f64) {
    let out = common::render(s, blocks, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + i;
        let want = ducked(f, ta, tr);
        assert!(
            (f64::from(v) - want).abs() < 1e-4,
            "frame {f}: {v} vs {want}"
        );
    }
}

/// **A declared follower ducks a param analytically.**
#[test]
fn a_declared_follower_ducks_its_target_analytically() {
    let mut s = offline_48k();
    s.patch(duck_patch(common::meter(), "kick", 40_000))
        .unwrap();
    settle(&mut s);
    assert!(
        s.modulator_node(&"follower").unwrap().is_some(),
        "the follower has a node"
    );
    s.play().expect("room");
    render_ducked(&mut s, 0, 100, 0.005, 0.1);
}

/// **A follower fed from another node is rebuilt under its key and restarts
/// from zero**: the pad, ducked by the first kick when the patch lands, is at
/// its knob again straight after, where a follower that kept its level would
/// still be ducking (0.8 - 0.6 * x, x a tenth of a second's release from 0.8).
#[test]
fn a_follower_fed_from_another_node_keeps_its_node_and_restarts_its_level() {
    let mut s = offline_48k();
    s.patch(duck_patch(common::meter(), "kick", 40_000))
        .unwrap();
    settle(&mut s);
    s.play().expect("room");
    // Into the burst: the follower is at its level.
    let before = common::render(&mut s, 50, BLOCK);
    let ducking = before[6_399];
    assert!(ducking < 0.4, "ducked by the kick: {ducking}");
    let node = s.modulator_node(&"follower").unwrap().expect("a node");

    let patched = s
        .patch(duck_patch(common::meter(), "kick2", 40_000))
        .unwrap();
    assert!(patched.readded.is_empty());
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(
        s.modulator_node(&"follower").unwrap(),
        Some(node),
        "the source keeps its node"
    );
    let after = common::render(&mut s, 8, BLOCK);
    // Past the lane's grid step, the follower reads silence: the pad is at its
    // knob.
    let late = &after[4 * BLOCK..];
    assert!(
        late.iter().all(|&v| (f64::from(v) - 0.8).abs() < 1e-4),
        "restarted from zero: {:?}",
        &late[..4]
    );
}

/// **A follower declared again with another attack reaches its analytic level
/// on the new time constant**, rebuilt under the same key.
#[test]
fn a_follower_with_another_attack_follows_the_new_time_constant() {
    let mut s = offline_48k();
    s.patch(duck_patch(common::meter(), "kick", 40_000))
        .unwrap();
    settle(&mut s);
    let node = s.modulator_node(&"follower").unwrap().expect("a node");
    s.patch(duck_patch(times(0.02, 0.1), "kick", 40_000))
        .unwrap();
    settle(&mut s);
    assert_eq!(s.modulator_node(&"follower").unwrap(), Some(node));
    s.play().expect("room");
    render_ducked(&mut s, 0, 100, 0.02, 0.1);
}

/// **A source declared as another kind is a new source**: a follower declared
/// again as an LFO has no node, and the route reads the declared depth.
#[test]
fn a_source_of_another_kind_is_a_new_source_and_its_route_reads_the_declared_depth() {
    let mut s = offline_48k();
    s.patch(duck_patch(common::meter(), "kick", 40_000))
        .unwrap();
    settle(&mut s);
    assert!(s.modulator_node(&"follower").unwrap().is_some());

    let pad = NodeDecl::new("pad", LevelConfig::new().cutoff(Hz::new(0.5)));
    let lfo = ModulatorDecl::lfo("follower", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let range = RangeDecl::new(pad.ends().cutoff(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = lfo.modulate(pad.ends().cutoff(), Bipolar::of(0.25));
    let wire = Mention::new("pad").connect(MainOutput).unfaded();
    let mut d = Parts::default();
    d.extend([pad]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    d.extend([wire]);
    s.patch(d).unwrap();
    settle(&mut s);
    assert_eq!(
        s.modulator_node(&"follower").unwrap(),
        None,
        "a time source has no node"
    );
    s.play().expect("room");
    render_lfo(&mut s, 0, 40, 0.25, DECLICK);
}

/// **A route scaled by a macro swings by the product**: an LFO at depth 0.4
/// scaled by a macro at 0.5 through depth 1 renders the swing of depth 0.2, and
/// the macro declared at another value moves it with no plan sent.
#[test]
fn a_route_scaled_by_a_macro_swings_by_the_product() {
    let parts = |value: f64| {
        let level = NodeDecl::new("level", LevelConfig::new());
        let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
        let scale = ModulatorDecl::macro_("scale", Macro(value));
        let range = RangeDecl::new(level.ends().cutoff(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
        let route = lfo
            .modulate(level.ends().cutoff(), Bipolar::of(0.4))
            .scaled_by(&scale, Bipolar::of(1.0));
        let mut d = Parts::default();
        d.extend([level]);
        d.extend([lfo]);
        d.extend([scale]);
        d.extend([range]);
        d.extend([route]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d
    };
    let mut s = offline_48k();
    s.patch(parts(0.5)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    render_lfo(&mut s, 0, 40, 0.2, DECLICK);

    s.patch(parts(1.0)).unwrap();
    assert_eq!(committed(&s.update()), 0, "a macro's value is a value");
    let _ = common::render(&mut s, 2, BLOCK);
    render_lfo(&mut s, 42 * BLOCK, 38, 0.4, 42 * BLOCK);
}

/// **An automation declared in a patch plays in place of the knob, and leaving
/// it out returns the param to its knob.**
#[test]
fn a_declared_automation_replaces_the_knob_until_it_is_left_out() {
    let parts = |automated: bool| {
        let level = NodeDecl::new("level", LevelConfig::new());
        let end = level.ends().cutoff();
        let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
        let mut curve = Trajectory::new();
        curve.add_breakpoint(Breakpoint::new(Beat::new(0.0), Hz::new(0.8)));
        let automation = AutomateDecl::new(end, Arc::new(curve));
        let mut d = Parts::default();
        d.extend([level]);
        d.extend([range]);
        d.extend(automated.then_some(automation));
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d
    };
    let mut s = offline_48k();
    s.patch(parts(true)).unwrap();
    settle(&mut s);
    let out = common::render(&mut s, 4, BLOCK);
    assert_eq!(*out.last().unwrap(), 0.8, "the curve, not the knob (0.5)");

    s.patch(parts(false)).unwrap();
    settle(&mut s);
    let out = common::render(&mut s, 4, BLOCK);
    assert_eq!(*out.last().unwrap(), 0.5, "the knob again");
}

/// **A route onto a node's mix drives the blend with its aligned input.** A
/// constant `A` through a node that halves it, blended at the mix `m`, renders
/// `A/2 * m + A * (1 - m)`; a macro at -0.5 routed at depth 0.5 over the mix's
/// range `0..=1` moves the mix from 1 to 0.75, and the range is the mix's own
/// unless declared.
#[test]
fn a_route_onto_a_declared_mix_renders_the_blend() {
    const A: f64 = 0.25;
    let mut s = offline_48k();
    let source = NodeDecl::new("source", LevelConfig::new().cutoff(Hz::new(A)));
    let halve = NodeDecl::new("halve", HalveConfig::new(ChannelLayout::MONO));
    let level = ModulatorDecl::macro_("macro", Macro(-0.5));
    let route = level.modulate(halve.mix(), Bipolar::of(0.5));
    let mut d = Parts::default();
    d.extend([source]);
    d.extend([halve]);
    d.extend([level]);
    d.extend([route]);
    d.extend([Mention::new("source")
        .connect(Mention::new("halve"))
        .unfaded()]);
    d.extend([Mention::new("halve").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    settle(&mut s);
    let out = common::render(&mut s, 12, BLOCK);
    let m = 0.75;
    let want = A / 2.0 * m + A * (1.0 - m);
    for (f, &x) in out.iter().enumerate().skip(512) {
        assert!(
            (f64::from(x) - want).abs() < 1e-6,
            "frame {f}: {x} vs {want}"
        );
    }
}

/// **A patch that declares no modulation takes down what the last one built**:
/// the param is at its knob again, and the source's node is gone.
#[test]
fn a_patch_without_modulation_returns_the_param_to_its_knob() {
    let mut s = offline_48k();
    s.patch(duck_patch(common::meter(), "kick", 4_800)).unwrap();
    settle(&mut s);
    assert!(s.modulator_node(&"follower").unwrap().is_some());

    let mut d = Parts::default();
    d.extend([NodeDecl::new(
        "pad",
        LevelConfig::new().cutoff(Hz::new(0.8)),
    )]);
    d.extend([NodeDecl::new("kick", BurstConfig::new())]);
    d.extend([NodeDecl::new("kick2", BurstConfig::new())]);
    d.extend([Mention::new("pad").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    settle(&mut s);
    assert_eq!(
        s.modulator_node(&"follower"),
        Err(KeyError::Undeclared("follower"))
    );
    s.play().expect("room");
    let out = common::render(&mut s, 100, BLOCK);
    assert!(
        out.iter().all(|&v| (f64::from(v) - 0.8).abs() < 1e-6),
        "the knob, never ducked by the kick"
    );
}

/// **A key no patch declared as a source is an error, not a source with no
/// node**: a time source answers `None`, an undeclared key `Undeclared`.
#[test]
fn modulator_node_names_a_key_that_declares_no_source() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    assert_eq!(s.modulator_node(&"lfo"), Ok(None));
    assert_eq!(
        s.modulator_node(&"ghost"),
        Err(KeyError::Undeclared("ghost"))
    );
}

fn nothing_applied(s: &Session) {
    assert!(
        matches!(
            s.key::<LevelConfig>(&"level"),
            Err(KeyError::Undeclared("level"))
        ),
        "a refused patch adds no node"
    );
}

/// **A second route from one source into one end is refused**, with nothing
/// applied.
#[test]
fn a_second_route_between_a_source_and_an_end_is_refused() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let end = level.ends().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let a = lfo.modulate(end.clone(), Bipolar::of(0.1));
    let b = lfo
        .modulate(end, Bipolar::of(0.2))
        .polarity(Polarity::Unipolar);
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([a]);
    d.extend([b]);
    let Err(PatchError::DuplicateRoute { source, end }) = s.patch(d) else {
        panic!("a second route is refused");
    };
    assert_eq!(source, "lfo");
    assert!(matches!(end, End::Param("level", _)));
    nothing_applied(&s);
}

/// **A route from a source no part declares is refused.**
#[test]
fn a_route_from_an_undeclared_source_is_refused() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let end = level.ends().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = lfo.modulate(end, Bipolar::of(0.1));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([range]);
    d.extend([route]);
    assert_eq!(s.patch(d).unwrap_err(), PatchError::Undeclared("lfo"));
    nothing_applied(&s);
}

/// **An end on a key no part declares is refused.**
#[test]
fn an_end_on_an_undeclared_node_is_refused() {
    let mut s = offline_48k();
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let end = Mention::new("ghost").ends::<LevelConfig>().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = lfo.modulate(end, Bipolar::of(0.1));
    let mut d = Parts::default();
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    assert_eq!(s.patch(d).unwrap_err(), PatchError::Undeclared("ghost"));
}

/// **A param the declared node is not the type of is refused.**
#[test]
fn a_param_of_another_node_type_is_refused() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let end = Mention::new("level").ends::<HumConfig>().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = lfo.modulate(end, Bipolar::of(0.1));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    let err = s.patch(d).unwrap_err();
    assert!(
        matches!(err, PatchError::NoSuchParam(End::Param("level", addr)) if addr == UnitAddr::first(UnitParam::Cutoff)),
        "{err:?}"
    );
    nothing_applied(&s);
}

/// **A route into a param with no declared range is refused.**
#[test]
fn a_route_into_a_param_without_a_range_is_refused() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let route = lfo.modulate(level.ends().cutoff(), Bipolar::of(0.1));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([route]);
    assert!(matches!(
        s.patch(d).unwrap_err(),
        PatchError::NoRange(End::Param("level", _))
    ));
    nothing_applied(&s);
}

/// **A route from a follower of a node into that node's own param closes a
/// cycle** the patch refuses before it changes anything.
#[test]
fn a_route_that_closes_a_cycle_is_refused_with_nothing_applied() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new());
    let follower = ModulatorDecl::follower("follower", common::meter(), &level);
    let end = level.ends().cutoff();
    let range = RangeDecl::new(end.clone(), Hz::new(0.0)..=Hz::new(1.0)).unwrap();
    let route = follower.modulate(end, Bipolar::of(0.5));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([follower]);
    d.extend([range]);
    d.extend([route]);
    let err = s.patch(d).unwrap_err();
    assert!(
        matches!(
            err,
            PatchError::ModulationCycle {
                source: "follower",
                ..
            }
        ),
        "{err:?}"
    );
    nothing_applied(&s);
}

/// **A key names a node or a source, not both.**
#[test]
fn a_source_key_is_not_a_node_key() {
    let mut s = offline_48k();
    let mut d = Parts::default();
    d.extend([NodeDecl::new("level", LevelConfig::new())]);
    d.extend([ModulatorDecl::macro_("level", Macro(0.5))]);
    assert_eq!(s.patch(d).unwrap_err(), PatchError::DuplicateKey("level"));
    nothing_applied(&s);
}

/// **A session has one modulation declarer**: a patch that declares modulation
/// while `mods_mut` holds a declaration is refused, with nothing applied.
#[test]
fn a_patch_with_modulation_is_refused_while_mods_mut_holds_some() {
    let mut s = offline_48k();
    let _ = s.mods_mut().lfo(Lfo::sine());
    assert_eq!(
        s.patch(lfo_patch(0.3)).unwrap_err(),
        PatchError::TwoModulationDeclarers
    );
    nothing_applied(&s);
}

/// **The converse: `mods_mut` declaring after a patch did is refused at the
/// update**, holding both back and naming the two declarers.
#[test]
fn mods_mut_declaring_after_a_patch_is_a_named_problem() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    let _ = s.mods_mut().lfo(Lfo::sine());
    let _ = s.update();
    assert_eq!(
        s.modulation_problems(),
        vec![tutti_session::ModProblem::TwoDeclarers]
    );
}

/// A node key that does not exist, so `NodeKey` stays imported for the test
/// that names the derived node of a source.
#[allow(dead_code)]
fn _node(_: NodeKey) {}
