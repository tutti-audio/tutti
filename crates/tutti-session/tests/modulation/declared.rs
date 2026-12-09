//! Modulation declared in a patch: sources, routes, ranges and automation by
//! the app's keys, applied by the session's modulation phase.
//!
//! The render tests stand on analytic figures: a sine route renders
//! `knob + span * depth * sin`, a follower's closed form ducks a param. Each
//! edit kind is pinned by what it does to the plan sent (a value edit sends
//! none) and to the derived node (a swap keeps its key, a readd does not).

use crate::committed::committed;
use crate::common;
#[cfg(feature = "export")]
use crate::common::declared::lfo_value;
use crate::common::declared::{
    BLOCK, BurstConfig, DECLICK, HalveConfig, HumConfig, LevelConfig, Parts, RATE, STEP, cutoff,
    lfo_patch, lfo_patch_in, lfo_tolerance, render_lfo, settle,
};
use crate::offline::offline_48k;
use tutti_session::Target;

use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_graph_node::NodeKey;
use tutti_modulation::{Exponent, Law, Lfo, Macro, Polarity};
use tutti_nodes::automation::{Breakpoint, RecordMode, Trajectory};
use tutti_session::{
    AutomateDecl, AutomationTake, End, KeyError, MainOutput, Mention, ModTargetError,
    ModulatorDecl, NodeDecl, PatchError, RangeDecl, Session, ValueErrorKind, Wires,
};
use tutti_units::LineRange;
use tutti_units::{
    Ballistics, Beat, BeatsPerCycle, Bipolar, Gain, Hz, Seconds, UnitAddr, UnitParam,
};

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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(0.6)).unwrap(),
    );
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
    let range = RangeDecl::new(
        pad.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
    let range = RangeDecl::new(
        pad.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
        let range = RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        );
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
        let range = RangeDecl::new(
            end.clone(),
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        );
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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
    let Err(PatchError::DuplicateRoute { from: source, end }) = s.patch(d) else {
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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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

/// **A param route at the address a node's mix is driven at is refused at the
/// patch**: the mix has its own end (`NodeDecl::mix`), and no param is there.
#[test]
fn a_param_route_at_the_mix_address_is_refused() {
    let mut s = offline_48k();
    let hum = NodeDecl::new("hum", HumConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
    let route = lfo.modulate(hum.ends().wet_at(u8::MAX), Bipolar::of(0.1));
    let mut d = Parts::default();
    d.extend([hum]);
    d.extend([lfo]);
    d.extend([route]);
    let err = s.patch(d).unwrap_err();
    assert!(
        matches!(err, PatchError::NoSuchParam(End::Param("hum", addr)) if addr == UnitAddr::new(UnitParam::Wet, u8::MAX)),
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
    let range = RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    );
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
                from: "follower",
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

// ---------------------------------------------------------- gain ends --

/// A level of 0.5 into a halving node over a weighted wire at gain 1 (ranged
/// `0..=2`, span 2), an LFO of four cycles a second routed into the wire's
/// gain at `depth`, and the node on the main output.
fn gain_patch(depth: f64) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new());
    let halve = NodeDecl::new("halve", HalveConfig::new(ChannelLayout::MONO));
    let wire = Mention::new("level")
        .output(0)
        .connect(Mention::new("halve").input(0))
        .unfaded()
        .initial_gain(Gain::UNITY);
    let gain = wire.gain();
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let range = RangeDecl::new(
        gain.clone(),
        LineRange::new(Gain::new(0.0), Gain::new(2.0)).unwrap(),
    );
    let route = lfo.modulate(gain, Bipolar::of(depth));
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([halve]);
    d.extend([wire]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    d.extend([Mention::new("halve").connect(MainOutput).unfaded()]);
    d
}

/// The halved level (0.5) at the wire's gain `1 + swing * sin(2 pi * 4 Hz * t)`:
/// a route of depth `d` over the span 2 swings the gain by `2d`.
fn gain_figure(swing: f64, f: usize) -> f64 {
    0.25 * (1.0 + swing * (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin())
}

/// Renders `blocks` blocks after the `done` frames already rendered, and checks
/// them against `gain_figure(swing, ..)` from frame `from`.
fn render_gain(s: &mut Session, done: usize, blocks: usize, swing: f64, from: usize) {
    let out = common::render(s, blocks, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + i;
        if f >= from {
            let want = gain_figure(swing, f);
            assert!(
                (f64::from(v) - want).abs() < lfo_tolerance(swing),
                "frame {f}: {v} vs {want}"
            );
        }
    }
}

/// **An LFO routed into a declared wire's gain renders `g (1 + d sin)`**, and a
/// patch that declares the route at half the depth halves the swing with no
/// plan sent: the depth is a value, on a gain as on a param.
#[test]
fn a_declared_lfo_on_a_wires_gain_renders_its_swing_and_a_depth_edit_commits_nothing() {
    let mut s = offline_48k();
    s.patch(gain_patch(0.4)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    render_gain(&mut s, 0, 40, 0.8, 4 * BLOCK);

    let patched = s.patch(gain_patch(0.2)).unwrap();
    assert!(patched.rebuilt.is_empty() && patched.readded.is_empty());
    assert_eq!(committed(&s.update()), 0, "a depth is a value: no plan");
    let _ = common::render(&mut s, 2, BLOCK);
    render_gain(&mut s, 42 * BLOCK, 38, 0.4, 42 * BLOCK);
}

/// **A gain end names a wire the patch declares**: a wire the patch leaves out
/// is refused, with nothing applied; a route into a gain needs a range.
#[test]
fn a_gain_end_on_a_wire_not_in_the_patch_or_without_a_range_is_refused() {
    let mut s = offline_48k();
    let wire = Mention::new("level")
        .output(0)
        .connect(Mention::new("halve").input(0));
    let gain = wire.gain();
    let parts = |wired: bool, ranged: bool| {
        let mut d = Parts::default();
        d.extend([NodeDecl::new("level", LevelConfig::new())]);
        d.extend([NodeDecl::new(
            "halve",
            HalveConfig::new(ChannelLayout::MONO),
        )]);
        let lfo = ModulatorDecl::lfo("lfo", Lfo::sine());
        d.extend([lfo.modulate(gain.clone(), Bipolar::of(0.1))]);
        d.extend([lfo]);
        d.extend(ranged.then(|| {
            RangeDecl::new(
                gain.clone(),
                LineRange::new(Gain::new(0.0), Gain::new(2.0)).unwrap(),
            )
        }));
        d.extend(wired.then(|| wire.clone()));
        d
    };
    let ends = tutti_session::ChannelEnds {
        source: tutti_session::Owner::App("level"),
        output: 0,
        sink: tutti_session::Owner::App("halve"),
        input: 0,
    };
    assert_eq!(
        s.patch(parts(false, true)).unwrap_err(),
        PatchError::NoSuchWire(End::Gain(ends.clone()))
    );
    assert_eq!(
        s.patch(parts(true, false)).unwrap_err(),
        PatchError::NoRange(End::Gain(ends))
    );
    assert!(matches!(
        s.key::<LevelConfig>(&"level"),
        Err(KeyError::Undeclared("level"))
    ));
}

// ------------------------------------------------------- value writes --

/// Checks `blocks` blocks after the `done` frames rendered against `want(f)`.
fn render_figure(
    s: &mut Session,
    done: usize,
    blocks: usize,
    from: usize,
    depth: f64,
    want: impl Fn(usize) -> f64,
) {
    let out = common::render(s, blocks, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + i;
        if f >= from {
            assert!(
                (f64::from(v) - want(f)).abs() < lfo_tolerance(depth),
                "frame {f}: {v} vs {}",
                want(f)
            );
        }
    }
}

/// **A depth written through its declared form `(source, end)` lands at once**:
/// the swing halves with no plan sent.
#[test]
fn a_depth_written_by_source_and_end_halves_the_swing() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    render_lfo(&mut s, 0, 40, 0.3, DECLICK);

    let depth = s.depth_of(&"lfo", &cutoff()).unwrap();
    s.set(depth.to(Bipolar::of(0.15))).unwrap();
    assert_eq!(committed(&s.update()), 0, "a depth is a value: no plan");
    let _ = common::render(&mut s, 2, BLOCK);
    render_lfo(&mut s, 42 * BLOCK, 38, 0.15, 42 * BLOCK);
}

/// **A polarity, a law and a range written through the declared forms
/// republish the lane with no plan sent.** A unipolar route moves the value
/// from the knob (0.5) by `d (1 + sin) / 2`; a `Hold` law then holds the
/// magnitude below its end, so the value is the knob; a range of `0..=0.6`
/// holds the swing of span 0.6 (bipolar again, linear) to its top.
#[test]
fn a_polarity_a_law_and_a_range_written_by_source_and_end_reshape_the_lane() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let mut done = 0;
    let mut check = |s: &mut Session, want: &dyn Fn(usize) -> f64| {
        assert_eq!(committed(&s.update()), 0, "values: no plan");
        let _ = common::render(s, 2, BLOCK);
        done += 2 * BLOCK;
        render_figure(s, done, 20, done, 0.3, want);
        done += 20 * BLOCK;
    };
    let sin = |f: usize| (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();

    let polarity = s.polarity_of(&"lfo", &cutoff()).unwrap();
    s.set(polarity.to(Polarity::Unipolar)).unwrap();
    check(&mut s, &|f| 0.5 + 0.3 * (1.0 + sin(f)) / 2.0);

    let curve = s.curve_of(&"lfo", &cutoff()).unwrap();
    s.set(curve.to(Law::Hold)).unwrap();
    check(&mut s, &|_| 0.5);

    s.set(polarity.to(Polarity::Bipolar)).unwrap();
    s.set(curve.to(Law::Linear)).unwrap();
    let range = s.range_of(&cutoff()).unwrap();
    s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(0.6)).unwrap()))
        .unwrap();
    check(&mut s, &|f| (0.5 + 0.3 * 0.6 * sin(f)).min(0.6));
}

/// Patches `parts`, applies it and renders `blocks` blocks of the figure
/// `want`, after the `done` frames rendered; returns the frames rendered.
fn repatch_and_check(
    s: &mut Session,
    parts: Parts,
    done: usize,
    depth: f64,
    want: impl Fn(usize) -> f64,
) -> usize {
    s.patch(parts).unwrap();
    assert_eq!(committed(&s.update()), 0, "values: no plan");
    let _ = common::render(s, 2, BLOCK);
    let done = done + 2 * BLOCK;
    render_figure(s, done, 20, done, depth, want);
    done + 20 * BLOCK
}

/// **A depth the app wrote stands across a patch that declares the depth the
/// last patch declared**, and a patch that declares another depth takes it:
/// a patch writes a declared value only when it changes it.
#[test]
fn a_written_depth_stands_across_a_patch_declaring_the_same_depth() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let depth = s.depth_of(&"lfo", &cutoff()).unwrap();
    s.set(depth.to(Bipolar::of(0.15))).unwrap();
    let sin = |f: usize| (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();
    let mut done = 0;
    done = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.15, |f| 0.5 + 0.15 * sin(f));
    done = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.15, |f| 0.5 + 0.15 * sin(f));
    let _ = repatch_and_check(&mut s, lfo_patch(0.2), done, 0.2, |f| 0.5 + 0.2 * sin(f));
}

/// **A range the app wrote stands across a patch that declares the range the
/// last patch declared**, and a patch that declares another takes it. A
/// range of `0..=top` at depth 0.3 on knob 0.5 swings `0.3 * top`, held to
/// `top`.
#[test]
fn a_written_range_stands_across_a_patch_declaring_the_same_range() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let range = s.range_of(&cutoff()).unwrap();
    s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(0.6)).unwrap()))
        .unwrap();
    let sin = |f: usize| (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();
    let mut done = 0;
    let held = |f: usize| (0.5 + 0.3 * 0.6 * sin(f)).min(0.6);
    done = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.3, held);
    done = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.3, held);
    let _ = repatch_and_check(
        &mut s,
        lfo_patch_in(0.3, 0.8, Law::Linear),
        done,
        0.3,
        |f| 0.5 + 0.3 * 0.8 * sin(f),
    );
}

/// **A law the app wrote stands across a patch that declares the law the last
/// patch declared**, and a patch that declares another takes it: held to the
/// knob under `Hold`, linear again once a patch changes the declared law back.
#[test]
fn a_written_curve_stands_across_a_patch_declaring_the_same_curve() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let curve = s.curve_of(&"lfo", &cutoff()).unwrap();
    s.set(curve.to(Law::Hold)).unwrap();
    // The write stays staged: no update publishes it before the patches.
    let sin = |f: usize| (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();
    let mut done = 0;
    done = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.3, |_| 0.5);
    done = repatch_and_check(&mut s, lfo_patch_in(0.3, 1.0, Law::Hold), done, 0.3, |_| {
        0.5
    });
    let _ = repatch_and_check(&mut s, lfo_patch(0.3), done, 0.3, |f| 0.5 + 0.3 * sin(f));
}

/// **A law staged and not yet published is replaced by a patch that changes
/// the declared law**: the update publishes the patch's (`PowerIn(1)` is
/// linear), not the staged `Hold`.
#[test]
fn a_patch_changing_the_curve_replaces_a_staged_write() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let curve = s.curve_of(&"lfo", &cutoff()).unwrap();
    s.set(curve.to(Law::Hold)).unwrap();
    let sin = |f: usize| (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin();
    let power = Law::PowerIn(Exponent::of(1.0));
    let _ = repatch_and_check(&mut s, lfo_patch_in(0.3, 1.0, power), 0, 0.3, |f| {
        0.5 + 0.3 * sin(f)
    });
}

/// **An undeclared route, range or automation is a named error at the call**,
/// and a target made before the declaration went is refused at its write:
/// nothing is written to nothing.
#[test]
fn a_write_to_an_undeclared_route_or_range_is_a_named_error_at_the_call() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    let mix = Mention::new("level").mix();
    assert_eq!(
        s.depth_of(&"lfo", &mix).unwrap_err(),
        ModTargetError::NoRoute {
            modulator: "lfo",
            end: End::Mix("level")
        }
    );
    assert_eq!(
        s.polarity_of(&"ghost", &cutoff()).unwrap_err(),
        ModTargetError::NoRoute {
            modulator: "ghost",
            end: End::Param("level", UnitAddr::first(UnitParam::Cutoff))
        }
    );
    assert_eq!(
        s.range_of(&mix).unwrap_err(),
        ModTargetError::NoRange(End::Mix("level"))
    );
    assert_eq!(
        s.automation_of(&cutoff()).unwrap_err(),
        ModTargetError::NoAutomation(End::Param("level", UnitAddr::first(UnitParam::Cutoff)))
    );

    let depth = s.depth_of(&"lfo", &cutoff()).unwrap();
    let range = s.range_of(&cutoff()).unwrap();
    let mut d = Parts::default();
    d.extend([NodeDecl::new("level", LevelConfig::new())]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    settle(&mut s);
    assert!(s.depth_of(&"lfo", &cutoff()).is_err());
    assert!(s.range_of(&cutoff()).is_err());
    assert!(
        s.set(depth.to(Bipolar::of(0.1))).is_err(),
        "no route to write"
    );
    assert!(
        s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap()))
            .is_err()
    );
}

/// The gain end of the wire `gain_patch` declares.
fn wire_gain() -> tutti_session::GainEnd<&'static str> {
    Mention::new("level")
        .output(0)
        .connect(Mention::new("halve").input(0))
        .gain()
}

/// The slots a wire's declarations make live: depth, polarity, curve, range,
/// automation, and the polarity of a scaled route's scale.
struct GainTargets {
    depth: tutti_session::SlotTarget<tutti_session::DepthKind>,
    polarity: tutti_session::SlotTarget<tutti_session::PolarityKind>,
    scale_polarity: tutti_session::SlotTarget<tutti_session::PolarityKind>,
    curve: tutti_session::SlotTarget<tutti_session::CurveKind>,
    range: tutti_session::RangeTarget<Gain>,
    automation: tutti_session::AutomationTarget<Gain>,
}

impl GainTargets {
    /// Writes each slot once and says the write is refused as no such target,
    /// at the call, with no update between.
    fn assert_retired(&self, s: &mut Session) {
        let no_such = |r: Result<_, tutti_session::ValueError<&'static str>>| {
            assert_eq!(r.unwrap_err().kind, ValueErrorKind::NoSuchTarget);
        };
        no_such(s.set(self.depth.to(Bipolar::of(0.2))));
        no_such(s.set(self.polarity.to(Polarity::Unipolar)));
        no_such(s.set(self.scale_polarity.to(Polarity::Unipolar)));
        no_such(s.set(self.curve.to(Law::Hold)));
        no_such(
            s.set(
                self.range
                    .to(LineRange::new(Gain::new(0.0), Gain::new(2.0)).unwrap()),
            ),
        );
        no_such(s.set(self.automation.to(Arc::new(Trajectory::new()))));
    }
}

/// The targets of the routes onto the wire's gain (the second scaled by a
/// macro) and of the range and automation declared on it, each written once to
/// show it is live.
fn live_gain_targets(s: &mut Session) -> GainTargets {
    let mut parts = gain_patch(0.4);
    parts.extend([AutomateDecl::new(
        wire_gain(),
        Arc::new(Trajectory::<Gain>::new()),
    )]);
    let second = ModulatorDecl::lfo("second", Lfo::sine().rate(BeatsPerCycle::of(1.0)));
    let scale = ModulatorDecl::macro_("scale", Macro(0.5));
    let scaled = second
        .modulate(wire_gain(), Bipolar::of(0.1))
        .scaled_by(&scale, Bipolar::of(1.0));
    parts.extend([second]);
    parts.extend([scale]);
    parts.extend([scaled]);
    s.patch(parts).unwrap();
    settle(s);
    let targets = GainTargets {
        depth: s.depth_of(&"lfo", &wire_gain()).unwrap(),
        polarity: s.polarity_of(&"lfo", &wire_gain()).unwrap(),
        scale_polarity: s.scale_polarity_of(&"second", &wire_gain()).unwrap(),
        curve: s.curve_of(&"lfo", &wire_gain()).unwrap(),
        range: s.range_of(&wire_gain()).unwrap(),
        automation: s.automation_of(&wire_gain()).unwrap(),
    };
    s.set(targets.depth.to(Bipolar::of(0.1)))
        .expect("the route is live");
    s.set(targets.polarity.to(Polarity::Bipolar))
        .expect("the polarity is live");
    s.set(targets.scale_polarity.to(Polarity::Bipolar))
        .expect("the scale's polarity is live");
    s.set(targets.curve.to(Law::Hold))
        .expect("the curve is live");
    s.set(
        targets
            .range
            .to(LineRange::new(Gain::new(0.0), Gain::new(1.0)).unwrap()),
    )
    .expect("the range is live");
    s.set(targets.automation.to(Arc::new(Trajectory::new())))
        .expect("the automation is live");
    targets
}

/// **A wire's declared slots go the moment a node of the wire is removed by
/// hand**: the depth, polarity, scale polarity, curve, range and automation
/// written a moment
/// before are refused at the call as no such target, with no update between.
#[test]
fn removing_a_wires_node_by_hand_retires_the_wires_declared_slots() {
    let mut s = offline_48k();
    let targets = live_gain_targets(&mut s);
    let halve = s.key::<HalveConfig>(&"halve").unwrap();
    let _ = s.remove(halve).unwrap();
    targets.assert_retired(&mut s);
}

/// **A patch that stops declaring the wire's node retires the wire's slots
/// too.**
#[test]
fn a_patch_dropping_a_wires_node_retires_the_wires_declared_slots() {
    let mut s = offline_48k();
    let targets = live_gain_targets(&mut s);
    let mut d = Parts::default();
    d.extend([NodeDecl::new("level", LevelConfig::new())]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    targets.assert_retired(&mut s);
}

// --------------------------------------------------------------- takes --

/// **A take on a declared automation suspends it, and its finish is the
/// declaration's value.** A cutoff (knob 0.5) automated to 0.8 plays 0.8; a
/// touch take opened on it plays the knob; released at 0.65, the trajectory is
/// the automation's value and plays 0.65, and a patch that declares the
/// automation with that value (the app's re-patch) keeps playing 0.65.
#[test]
fn a_take_on_a_declared_automation_writes_its_finish_as_the_value() {
    let parts = |curve: Arc<Trajectory<Hz>>| {
        let level = NodeDecl::new("level", LevelConfig::new());
        let range = RangeDecl::new(
            cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        );
        let mut d = Parts::default();
        d.extend([level]);
        d.extend([range]);
        d.extend([AutomateDecl::new(cutoff(), curve)]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d
    };
    let last = |s: &mut Session| *common::render(s, 4, BLOCK).last().unwrap();
    let mut curve = Trajectory::new();
    curve.add_breakpoint(Breakpoint::new(Beat::new(0.0), Hz::new(0.8)));
    let mut s = offline_48k();
    s.patch(parts(Arc::new(curve))).unwrap();
    settle(&mut s);
    assert_eq!(last(&mut s), 0.8, "the automation plays");

    s.record_automation(
        &cutoff(),
        AutomationTake::record(
            RecordMode::Touch,
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        ),
    )
    .unwrap();
    s.automation_take_mut(&cutoff())
        .expect("the take is open")
        .recorder_mut()
        .touch(Beat::new(0.0), Hz::new(0.65));
    let _ = s.update();
    assert_eq!(last(&mut s), 0.5, "the knob plays under the take");

    s.automation_take_mut(&cutoff())
        .expect("still open")
        .recorder_mut()
        .release(Beat::new(1.0), Hz::new(0.65));
    let _ = s.update();
    assert!(
        s.automation_take_mut(&cutoff()).is_none(),
        "the take closed"
    );
    assert_eq!(last(&mut s), 0.65, "the take's trajectory plays");

    let finished = s.automation_of(&cutoff()).unwrap();
    let value = s.get(finished).unwrap();
    s.patch(parts(value)).unwrap();
    settle(&mut s);
    assert_eq!(last(&mut s), 0.65, "declared again with the finish");
}

/// **A take needs a declared automation**: a named error, the take dropped.
#[test]
fn a_take_on_an_end_with_no_declared_automation_is_refused() {
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    let refused = s.record_automation(
        &cutoff(),
        AutomationTake::record(
            RecordMode::Touch,
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        ),
    );
    assert_eq!(
        refused,
        Err(ModTargetError::NoAutomation(End::Param(
            "level",
            UnitAddr::first(UnitParam::Cutoff)
        )))
    );
    assert!(s.automation_take_mut(&cutoff()).is_none());
}

// -------------------------------------------------------------- export --

/// **Export equals live for a declared LFO route**: the live render and the
/// export of the same patch, from beat 0, are each the analytic figure
/// `0.5 + d sin(2 pi 4 Hz t)` at every frame past the connect's declick.
#[cfg(feature = "export")]
#[test]
fn a_declared_lfo_route_exports_and_plays_the_same_analytic_figure() {
    use crate::bounced::bounced;
    use tutti_fixtures::WavePlanes;
    use tutti_session::{Bounce, BounceLatency, BounceTail, ExportClock, Range, ToMemory};
    use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};
    use tutti_units::{Bpm, SampleRate};

    const TOTAL: usize = 24_000;
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    let timeline = Arc::new(OfflineTimeline::new(&OfflineTimelineConfig {
        start_beat: Beat::new(0.0),
        tempo_map: Arc::new(tutti_tempo::TempoMap::constant(Bpm::of(120.0)).expect("a tempo")),
        sample_rate: SampleRate::of(RATE),
        loop_range: None,
    }));
    let request = Bounce::new()
        .main_output(
            ToMemory::new().channels(tutti_buffers::ChannelSet::default_for(
                ChannelLayout::STEREO,
            )),
        )
        .range(Range::Frames(
            tutti_units::Frame::new(0),
            tutti_units::Frame::new(TOTAL as u64),
        ))
        .sample_rate(SampleRate::of(RATE))
        .clock(ExportClock::timeline(timeline))
        .latency(BounceLatency::Keep)
        .tail(BounceTail::None);
    let export = bounced(&mut s, request)
        .expect("the export runs")
        .into_main_output()
        .to_planes();

    s.play().expect("room");
    let live = common::render(&mut s, TOTAL.div_ceil(BLOCK), BLOCK);
    for (name, got) in [("live", live.as_slice()), ("export", &export[0])] {
        assert!(got.len() >= TOTAL, "{name}: {} frames", got.len());
        for (f, &v) in got.iter().enumerate().take(TOTAL).skip(DECLICK) {
            let want = lfo_value(0.3, f);
            assert!(
                (f64::from(v) - want).abs() < lfo_tolerance(0.3),
                "{name}, frame {f}: {v} vs {want}"
            );
        }
    }
}

/// A node key that does not exist, so `NodeKey` stays imported for the test
/// that names the derived node of a source.
#[allow(dead_code)]
fn _node(_: NodeKey) {}

/// **A patch error is a `std::error::Error` for a plain key type**: a field
/// named `source` would be taken as the error's source and `&str` is none.
#[test]
fn a_patch_error_is_a_std_error() {
    fn assert_error<E: std::error::Error>() {}
    assert_error::<PatchError<&'static str>>();
}
