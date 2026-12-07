//! A modulation route onto the **mix of a declared node** (`node.mix()`) gives
//! the node a driven mix lane, as a route onto a param gives a port one, and the
//! mix cell is the lane's knob (the mix target is the one writer).
//!
//! The figures are analytic. A constant `A` through a node that halves it: the
//! node's output is `y = A / 2`, its aligned input `x̂ = A` (the node has no
//! latency), and the render is `y * m + x̂ * (1 - m)` with `m` the lane's value
//! (a bipolar linear route: the knob, which the mix target holds, plus
//! `depth * macro * span`, clamped to the range; every figure is exact in
//! `f32`).

use crate::common::declared::{BLOCK, HalveConfig, LevelConfig, Parts, SpreadConfig, settle};
use crate::common::render;
use crate::offline::offline;
use tutti_session::Target;

use tutti_buffers::ChannelLayout;
use tutti_modulation::Macro;
use tutti_session::{
    End, MainOutput, Mention, ModProblem, ModulatorDecl, NodeDecl, PassError, Session,
    SessionEvent, SetRefusal, ValueErrorKind, WireStart, Wires,
};
use tutti_units::{Bipolar, Hz, Mix};

/// The constant source's level.
const A: f32 = 0.25;

/// `Level(A) -> Halve -> main output`, the halving node swapped by `tag`, and a
/// macro at `.0` routed at depth `.1` onto its mix.
fn rig(tag: u64, route: Option<(f64, f64)>) -> Parts {
    let halve = NodeDecl::new("halve", HalveConfig::new(ChannelLayout::MONO).tag(tag)).unfaded();
    let mut d = Parts::default();
    d.extend([NodeDecl::new(
        "source",
        LevelConfig::new().cutoff(Hz::new(f64::from(A))),
    )]);
    if let Some((value, depth)) = route {
        let source = ModulatorDecl::macro_("macro", Macro(value));
        d.extend([source.modulate(halve.mix(), Bipolar::of(depth))]);
        d.extend([source]);
    }
    d.extend([halve]);
    d.extend([Mention::new("source")
        .connect(Mention::new("halve"))
        .unfaded()]);
    d.extend([Mention::new("halve").connect(MainOutput).unfaded()]);
    d
}

fn blend(m: f32) -> f32 {
    (A * 0.5) * m + A * (1.0 - m)
}

/// Every frame past the lane's first block and the connect's declick is the
/// blend at `m`.
fn figure(s: &mut Session, m: f32, what: &str) {
    let got = render(s, 12, BLOCK);
    for (f, &x) in got.iter().enumerate().skip(512) {
        assert_eq!(x.to_bits(), blend(m).to_bits(), "{what}, frame {f}");
    }
}

/// A route onto a node's mix is the blend at the analytic mix, and the mix has
/// one writer: the mix target is the knob whether or not the node is routed. A mix
/// of `0.25` stays the base when a route arrives (the lane modulates around it),
/// the route moves it by `depth * macro * span` (over the range `0..=1`, macro
/// `0.5` at depth `0.5`: `0.25 + 0.25 = 0.5`), a base moved while routed moves
/// the modulated figure (`0.5 + 0.25 = 0.75`), the macro declared at another
/// value is the offset moved (`0.5 - 0.25 = 0.25`), a value past the range is
/// clamped (the knob written through the mix target to `0.875` and the macro back
/// to `0.5` is `1.125`, clamped to `1.0`), and with the route left out the mix
/// returns to the base the knob left, `0.875`, once the lane's source goes (the
/// declick), not to WET.
#[test]
fn a_route_onto_a_mix_modulates_around_the_base_the_mix_target_writes() {
    let mut s = offline();
    s.patch(rig(0, None)).unwrap();
    settle(&mut s);
    let node = s.key::<HalveConfig>(&"halve").unwrap();
    s.set(node.mix().to(Mix::new(0.25))).expect("a node");
    settle(&mut s);
    figure(&mut s, 0.25, "the base, before any route");

    s.patch(rig(0, Some((0.5, 0.5)))).unwrap();
    settle(&mut s);
    figure(&mut s, 0.5, "the base plus the route's offset");

    s.set(node.mix().to(Mix::new(0.5))).expect("a node");
    settle(&mut s);
    figure(&mut s, 0.75, "the base moved while routed");
    assert_eq!(
        s.get(node.mix()).unwrap(),
        Mix::new(0.5),
        "the base, not the lane"
    );

    s.patch(rig(0, Some((-0.5, 0.5)))).unwrap();
    settle(&mut s);
    figure(&mut s, 0.25, "the macro declared at another value");

    s.patch(rig(0, Some((0.5, 0.5)))).unwrap();
    s.set(node.mix().to(Mix::new(0.875))).expect("a node");
    settle(&mut s);
    figure(&mut s, 1.0, "clamped to the blend");
    assert_eq!(
        s.get(node.mix()).unwrap(),
        Mix::new(0.875),
        "the knob is the mix"
    );

    s.patch(rig(0, None)).unwrap();
    settle(&mut s);
    figure(&mut s, 0.875, "the route left out: the base the knob left");
}

/// **A node swapped under a mix route keeps its mix modulated.** The lane is
/// bound to the cells of the unit it drives, so a swap rebuilds it: with the
/// base left at `0.25` and a macro of `0.5` at depth `0.5` over `0..=1`, the
/// blend is the one at `0.5` before and after, as the first figure of the route.
#[test]
fn a_swapped_node_keeps_its_mix_route() {
    let mut s = offline();
    s.patch(rig(0, Some((0.5, 0.5)))).unwrap();
    settle(&mut s);
    let node = s.key::<HalveConfig>(&"halve").unwrap();
    s.set(node.mix().to(Mix::new(0.25))).expect("a node");
    settle(&mut s);
    figure(&mut s, 0.5, "before the swap");

    let patched = s.patch(rig(1, Some((0.5, 0.5)))).unwrap();
    assert_eq!(patched.rebuilt.len(), 1, "the node is swapped");
    let node = s.key::<HalveConfig>(&"halve").unwrap();
    s.set(node.mix().to(Mix::new(0.25))).expect("a node");
    settle(&mut s);
    figure(&mut s, 0.5, "after the swap");
}

/// **A route onto the mix of a node with no pass is a problem naming the end and
/// what the node would need to declare**, as the mix target refuses the same mix:
/// the lane would blend in a dry signal the graph would have to guess. The node
/// itself runs.
#[test]
fn a_route_onto_the_mix_of_a_node_with_no_pass_is_a_problem() {
    let mut s = offline();
    let spread = NodeDecl::new("spread", SpreadConfig::new());
    let source = ModulatorDecl::macro_("macro", Macro(0.5));
    let mut d = Parts::default();
    d.extend([source.modulate(spread.mix(), Bipolar::of(0.5))]);
    d.extend([source]);
    d.extend([NodeDecl::new(
        "source",
        LevelConfig::new().cutoff(Hz::new(f64::from(A))),
    )]);
    d.extend([Mention::new("source")
        .connect(Mention::new("spread"))
        .unfaded()]);
    d.extend([Mention::new("spread").connect(MainOutput).unfaded()]);
    d.extend([spread]);
    s.patch(d).unwrap();
    let mut events = Vec::new();
    for _ in 0..6 {
        events.extend(s.update());
    }
    let unplaced = ModProblem::Unplaced {
        end: End::Mix("spread"),
        error: PassError::Unplaced {
            inputs: 1,
            outputs: 2,
        },
    };
    assert_eq!(s.modulation_problems(), vec![unplaced.clone()]);
    let reported: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Modulation(problem) => Some(problem),
            _ => None,
        })
        .collect();
    assert_eq!(reported, [&unplaced], "reported once, by the declared key");
    let key = s.key::<SpreadConfig>(&"spread").unwrap();
    assert!(
        matches!(
            s.set(key.mix().to(Mix::new(0.5))).unwrap_err().kind,
            ValueErrorKind::Refused(SetRefusal::Unplaced(_))
        ),
        "the mix target refuses the same mix"
    );
}
