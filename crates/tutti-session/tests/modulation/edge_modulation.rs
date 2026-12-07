//! A modulation route onto the **gain of a declared wire** (`wire.gain()`)
//! gives the wire's sink sum a driven lane, as a route onto a param gives a
//! port one.
//!
//! The figures are analytic. Two constant sources sum at main output 0; a macro
//! (a constant source) is routed onto the wire of the first at a depth over a
//! range, and the render is the weighted fold `(0.0 + w * a) + b` with
//! `w = base + depth * macro * span` (a bipolar linear route; the range clamps
//! it).

use crate::committed::committed;
use crate::common::declared::{BLOCK, HalveConfig, LevelConfig, Parts, settle};
use crate::common::render;
use crate::echo_node::{EchoConfig, RelayConfig};
use crate::offline::offline_48k;
use tutti_session::{Modulatable, Target};

use tutti_buffers::ChannelLayout;
use tutti_modulation::Macro;
use tutti_session::{
    End, FeedbackWires, GainEnd, GainKind, MainOutput, Mention, ModTargetError, ModulatorDecl,
    NodeDecl, RangeDecl, Session, SlotTarget, WireStart, Wires,
};
use tutti_units::LineRange;
use tutti_units::{Bipolar, Gain, Hz, Samples};

/// The sources' levels; the node they sum into halves the sum.
const A: f32 = 0.5;
const B: f32 = 0.25;

/// The two sources summed into a node that halves them, the wire of the first with its gain at
/// `base`, and `route` (a macro at `.0` of depth `.1`, over the range `.2`)
/// onto that gain.
fn mixer(route: Option<(f64, f64, (f64, f64))>, base: f64) -> Parts {
    let wire = Mention::new("a")
        .output(0)
        .connect(Mention::new("sum").input(0))
        .unfaded()
        .initial_gain(Gain::new(base));
    let mut d = Parts::default();
    d.extend([NodeDecl::new(
        "a",
        LevelConfig::new().cutoff(Hz::new(f64::from(A))),
    )]);
    d.extend([NodeDecl::new(
        "b",
        LevelConfig::new().cutoff(Hz::new(f64::from(B))),
    )]);
    d.extend([NodeDecl::new("sum", HalveConfig::new(ChannelLayout::MONO))]);
    d.extend([Mention::new("sum").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("b")
        .output(0)
        .connect(Mention::new("sum").input(0))
        .unfaded()]);
    if let Some((value, depth, (lo, hi))) = route {
        let source = ModulatorDecl::macro_("macro", Macro(value));
        d.extend([RangeDecl::new(
            wire.gain(),
            LineRange::new(Gain::new(lo), Gain::new(hi)).unwrap(),
        )]);
        d.extend([source.modulate(wire.gain(), Bipolar::of(depth))]);
        d.extend([source]);
    }
    d.extend([wire]);
    d
}

/// The end the route is declared on: the gain of the first source's wire.
fn gain_end() -> GainEnd<&'static str> {
    Mention::new("a")
        .output(0)
        .connect(Mention::new("sum").input(0))
        .gain()
}

/// The gain knob of the first source's wire.
fn knob(s: &Session) -> SlotTarget<GainKind> {
    s.gain(&gain_end()).expect("a lane")
}

/// Every frame past the lane's first block and the connect's declick is the
/// weighted fold at `w`, halved.
fn figure(s: &mut Session, w: f32, what: &str) {
    let got = render(s, 12, BLOCK);
    let want = ((0.0 + w * A) + B) * 0.5;
    for (f, &x) in got.iter().enumerate().skip(512) {
        assert_eq!(x.to_bits(), want.to_bits(), "{what}, frame {f}");
    }
}

/// **A route onto a wire's gain modulates the sum by the analytic amount.** The
/// lane's value is its knob (the gain's base, unity) plus the route's offset,
/// `depth * macro * span`, clamped to the range: with a range of `-2..=2`
/// (span 4), macro 0.5 at depth 0.25 gives `w = 1.0 + 0.5 = 1.5`. Then the
/// macro is declared at -0.5 (`w = 0.5`), the knob moves (the gain target:
/// `w = -0.25 - 0.5`), a narrower range changes the span, one whose floor the
/// value is below clamps it, and the patch that leaves the route out returns the
/// wire to the base the knob left, `-0.25` (the knob is the wire's gain: one
/// cell).
#[test]
fn a_route_onto_a_wires_gain_modulates_the_sum_by_the_analytic_amount() {
    let mut s = offline_48k();
    s.patch(mixer(None, 1.0)).unwrap();
    settle(&mut s);
    figure(&mut s, 1.0, "unity before any route");

    s.patch(mixer(Some((0.5, 0.25, (-2.0, 2.0))), 1.0)).unwrap();
    settle(&mut s);
    figure(&mut s, 1.5, "knob + offset");

    s.patch(mixer(Some((-0.5, 0.25, (-2.0, 2.0))), 1.0))
        .unwrap();
    settle(&mut s);
    figure(&mut s, 0.5, "the macro declared at another value");

    s.patch(mixer(Some((-0.5, 0.25, (-2.0, 2.0))), -0.25))
        .unwrap();
    settle(&mut s);
    figure(&mut s, -0.75, "the base moved");

    let range = s.range_of(&gain_end()).unwrap();
    // The range is the route's span too: `-0.25 + 0.25 * -0.5 * 2`.
    s.set(range.to(LineRange::new(Gain::new(-2.0), Gain::new(0.0)).unwrap()))
        .unwrap();
    settle(&mut s);
    figure(&mut s, -0.5, "within the range");
    // Span 2.25: `-0.25 - 0.28125` is below the range's floor.
    s.set(range.to(LineRange::new(Gain::new(-0.25), Gain::new(2.0)).unwrap()))
        .unwrap();
    settle(&mut s);
    figure(&mut s, -0.25, "clamped to the range");

    s.patch(mixer(None, -0.25)).unwrap();
    settle(&mut s);
    figure(&mut s, -0.25, "the route left out: the base the knob left");
}

/// The gain has one writer. The wire's declared gain is the base whether or not
/// the wire is routed: a base of 0.5 stays the base when a route arrives (the lane
/// modulates around it, it does not snap to unity), a base moved while routed
/// moves the modulated figure, and leaving the route out returns to the base,
/// not unity.
///
/// With a range of `-2..=2` (span 4) the macro at 0.5 and depth 0.5 offsets by
/// `0.5 * 0.5 * 4 = 1.0`: `w = base + 1.0`, so `1.5`, then `1.25` once the base
/// moves to 0.25; gone, the base `0.25`.
#[test]
fn the_base_is_the_lanes_knob_and_a_route_returns_to_it() {
    let route = Some((0.5, 0.5, (-2.0, 2.0)));
    let mut s = offline_48k();
    s.patch(mixer(None, 0.5)).unwrap();
    settle(&mut s);
    figure(&mut s, 0.5, "the base, before any route");

    s.patch(mixer(route, 0.5)).unwrap();
    settle(&mut s);
    figure(&mut s, 1.5, "the base plus the route's offset");

    s.patch(mixer(route, 0.25)).unwrap();
    settle(&mut s);
    figure(&mut s, 1.25, "the base moved while routed");

    s.patch(mixer(None, 0.25)).unwrap();
    settle(&mut s);
    figure(&mut s, 0.25, "the route left out: the base, not unity");
}

/// **A gain reads its effective value beside its base**: the base with no
/// route, the lane's weight (`1.0 + 0.25 * 0.5 * 4 = 1.5`) while a route drives
/// it, the base again once the route is left out and its declick is over; the
/// base reads unity throughout.
#[test]
fn a_gain_reads_its_effective_value_beside_its_base() {
    let mut s = offline_48k();
    s.patch(mixer(None, 1.0)).unwrap();
    settle(&mut s);
    let _ = render(&mut s, 2, BLOCK);
    assert_eq!(s.get(knob(&s).effective()).unwrap(), Gain::UNITY);

    s.patch(mixer(Some((0.5, 0.25, (-2.0, 2.0))), 1.0)).unwrap();
    settle(&mut s);
    let _ = render(&mut s, 12, BLOCK);
    assert_eq!(s.get(knob(&s).effective()).unwrap(), Gain::new(1.5));
    assert_eq!(s.get(knob(&s)).unwrap(), Gain::UNITY, "the base stays");

    s.patch(mixer(None, 1.0)).unwrap();
    settle(&mut s);
    let _ = render(&mut s, 12, BLOCK);
    assert_eq!(s.get(knob(&s).effective()).unwrap(), Gain::UNITY);
}

/// **The gain door answers by the wire's ends.** A wire declared without an
/// initial gain has no lane, and a wire the last patch left out is not
/// declared: each is `NoGain` naming the end. A wire the patch declares again
/// resolves again, and a write through the new door lands.
#[test]
fn the_gain_door_answers_by_the_wires_ends() {
    let mut s = offline_48k();
    s.patch(mixer(None, 1.0)).unwrap();
    settle(&mut s);
    let end = gain_end();
    s.set(s.gain(&end).unwrap().to(Gain::new(0.5))).unwrap();
    settle(&mut s);
    figure(&mut s, 0.5, "written through the door");

    s.patch(mixer(None, 1.0)).unwrap();
    settle(&mut s);
    s.set(s.gain(&end).unwrap().to(Gain::new(-0.25))).unwrap();
    settle(&mut s);
    figure(&mut s, -0.25, "the door of a wire declared again");

    let mut without = Parts::default();
    without.extend([NodeDecl::new("a", LevelConfig::new())]);
    without.extend([NodeDecl::new("sum", HalveConfig::new(ChannelLayout::MONO))]);
    without.extend([Mention::new("a")
        .output(0)
        .connect(Mention::new("sum").input(0))
        .unfaded()]);
    s.patch(without).unwrap();
    settle(&mut s);
    assert!(matches!(
        s.gain(&end),
        Err(ModTargetError::NoGain(End::Gain(_)))
    ));

    s.patch(Parts::default()).unwrap();
    settle(&mut s);
    assert!(matches!(
        s.gain(&end),
        Err(ModTargetError::NoGain(End::Gain(_)))
    ));
}

/// **A node declared after a route on a wire sends its own plan alone**: the
/// patch that adds an unrelated node commits once, and the route's figure is
/// what it was.
#[test]
fn an_unrelated_node_declared_beside_a_routed_wire_sends_its_own_plan_alone() {
    let mut s = offline_48k();
    s.patch(mixer(Some((0.5, 0.25, (-2.0, 2.0))), 1.0)).unwrap();
    settle(&mut s);
    figure(&mut s, 1.5, "routed");

    let mut more = mixer(Some((0.5, 0.25, (-2.0, 2.0))), 1.0);
    more.extend([NodeDecl::new("c", LevelConfig::new())]);
    s.patch(more).unwrap();
    let mut plans = 0;
    for _ in 0..6 {
        plans += committed(&s.update());
        let _ = render(&mut s, 1, BLOCK);
    }
    assert_eq!(plans, 1, "the edit's own plan alone");
    assert_eq!(s.modulation_problems(), vec![]);
    figure(&mut s, 1.5, "still routed");
}

/// **A route onto a feedback wire's gain moves the loop's echo.** `echo` adds a
/// unit impulse at frame 0 and `relay` carries it to the output and back into
/// `echo` by `DELAY` frames at the wire's gain (no node of the loop has
/// latency), so the echoes are at `k * DELAY` of amplitude `w^k`. The wire's
/// base is 0.25; a macro at 0.5 routed at depth 0.25 over `-2..=2` (span 4)
/// offsets it by `0.25 * 0.5 * 4 = 0.5`, so `w = 0.75`.
#[test]
fn a_route_onto_a_feedback_wire_modulates_the_echo() {
    /// The graph's largest block, the shortest feedback delay.
    const DELAY: usize = 1_024;
    let mut s = offline_48k();
    let back = Mention::new("relay")
        .output(0)
        .connect(Mention::new("echo").input(0))
        .feedback(Samples::new(DELAY))
        .unfaded()
        .initial_gain(Gain::new(0.25));
    let source = ModulatorDecl::macro_("macro", Macro(0.5));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        back.gain(),
        LineRange::new(Gain::new(-2.0), Gain::new(2.0)).unwrap(),
    )]);
    d.extend([source.modulate(back.gain(), Bipolar::of(0.25))]);
    d.extend([source]);
    d.extend([NodeDecl::new("echo", EchoConfig::new(ChannelLayout::MONO))]);
    d.extend([NodeDecl::new(
        "relay",
        RelayConfig::new(ChannelLayout::MONO),
    )]);
    d.extend([Mention::new("echo")
        .connect(Mention::new("relay"))
        .unfaded()]);
    d.extend([back]);
    d.extend([Mention::new("relay").connect(MainOutput).unfaded()]);
    s.patch(d).unwrap();
    settle(&mut s);

    let out = render(&mut s, 20, BLOCK);

    let mut want = vec![0.0f32; 20 * BLOCK];
    want[0] = 1.0;
    want[DELAY] = 0.75;
    want[2 * DELAY] = 0.5625;
    assert_eq!(out, want);
}
