//! Modulation in the session: the declarations applied by `Phase::Modulation`,
//! committed once and resynced by `Phase::Commit`.
//!
//! The nodes are `common::declared`'s: `Level` writes the value its cutoff port
//! reads to its output, so a render is the delivered value frame by frame.

use crate::committed::committed;
use crate::common;
use crate::common::declared::{Halve, HalveConfig, LevelConfig, Parts, settle};
use crate::offline::offline_48k;

use std::time::Duration;
use tutti_platform::Instant;

use tutti_buffers::ChannelLayout;
use tutti_graph::{Fade, Params};
use tutti_modulation::{ControlProgram, Macro};
use tutti_nodes::automation::{ControlLaneNode, UnitLaneConfig};
use tutti_session::{
    ChannelEnds, End, MainOutput, Mention, ModProblem, ModulatorDecl, NodeDecl, PHASES, PhaseCx,
    RangeDecl, Replacement, Session, SessionEvent, WireStart,
};
use tutti_units::LineRange;
use tutti_units::{Bipolar, Gain, Samples, UnitParam};

/// Every phase at `now`: one update, at a time the test picks.
fn update_at(s: &mut Session, now: Instant) -> Vec<SessionEvent> {
    let cx = PhaseCx::at(now);
    let mut out = Vec::new();
    for &phase in PHASES {
        s.run_phase(phase, cx, &mut out);
    }
    out
}

/// A level into the second input of a stereo halving node over a wire at unity
/// gain, and a macro routed onto that wire's gain over `-2..=2`.
fn wire_route() -> Parts {
    let wire = Mention::new("a")
        .output(0)
        .connect(Mention::new("sum").input(1))
        .unfaded()
        .initial_gain(Gain::UNITY);
    let source = ModulatorDecl::macro_("macro", Macro(0.5));
    let mut d = Parts::default();
    d.extend([NodeDecl::new("a", LevelConfig::new())]);
    d.extend([NodeDecl::new(
        "sum",
        HalveConfig::new(ChannelLayout::STEREO),
    )]);
    d.extend([Mention::new("sum").connect(MainOutput).unfaded()]);
    d.extend([RangeDecl::new(
        wire.gain(),
        LineRange::new(Gain::new(-2.0), Gain::new(2.0)).unwrap(),
    )]);
    d.extend([source.modulate(wire.gain(), Bipolar::of(0.25))]);
    d.extend([source]);
    d.extend([wire]);
    d
}

/// **A route onto a wire a narrower re-insert dropped is unresolved, never a
/// refusal, and the unresolved warning fires after 4 s of `now`, not after N
/// updates.** The node the wire ends at is replaced by a mono one: the route
/// stays declared and reads unresolved, no commit is refused, and a thousand
/// updates at one instant report nothing, nor does one at 3.9 s; the one at 4 s
/// reports it once, and later ones do not repeat it.
#[test]
fn the_unresolved_warning_fires_after_four_seconds_not_n_updates() {
    let mut s = offline_48k();
    s.patch(wire_route()).unwrap();
    settle(&mut s);
    let sum = s.key::<HalveConfig>(&"sum").unwrap();
    s.graph()
        .replace(
            sum,
            Replacement::new(Params(Halve::from(HalveConfig::new(ChannelLayout::MONO))))
                .fade(Fade::new(Samples::new(0))),
        )
        .expect("the node is there");
    let end = End::Gain(ChannelEnds {
        source: "a",
        output: 0,
        sink: "sum",
        input: 1,
    });
    let warnings = |events: Vec<SessionEvent>| -> Vec<Duration> {
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
            "the commit is not refused: {events:?}"
        );
        events
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Modulation(ModProblem::Unresolved { end: named, waited }) => {
                    assert_eq!(named, end, "the event names the declared wire's end");
                    Some(waited)
                }
                _ => None,
            })
            .collect()
    };

    let t0 = Instant::now();
    for _ in 0..1_000 {
        assert_eq!(warnings(update_at(&mut s, t0)), vec![]);
    }
    assert_eq!(
        s.modulation_problems(),
        vec![ModProblem::Unresolved {
            end: end.clone(),
            waited: Duration::ZERO
        }],
        "one problem, the dropped wire's end"
    );
    let early = t0 + Duration::from_millis(3_900);
    assert_eq!(warnings(update_at(&mut s, early)), vec![]);
    let due = t0 + Duration::from_secs(4);
    assert_eq!(
        warnings(update_at(&mut s, due)),
        vec![Duration::from_secs(4)],
        "reported once it has waited 4 s"
    );
    for later in 1..10 {
        let at = due + Duration::from_secs(later);
        assert_eq!(warnings(update_at(&mut s, at)), vec![], "and once only");
    }
}

/// **The update frees the program a block held across a republish of a lane
/// the app added with `Graph::add`**: the session sweeps only the lanes it
/// wired, so the node's own reclaimer is what frees this one.
#[test]
fn an_update_frees_a_program_a_block_held_across_a_hand_added_lanes_republish() {
    let mut s = offline_48k();
    let node = ControlLaneNode::from(UnitLaneConfig::new(
        UnitParam::Cutoff,
        ControlProgram::default(),
    ));
    let lane = node.controls();
    let _key = s.graph().add(node);
    let _ = s.update();

    let mut block = lane.probe_reader();
    {
        let _held = block.lend();
        lane.publish(ControlProgram::default());
        assert_eq!(lane.retired_programs(), 1, "republished, the old held");
    }
    let _ = s.update();
    assert_eq!(lane.retired_programs(), 0, "the update freed it");
}

/// **A steady update applies nothing.** A level riding an LFO, declared in a patch
/// and settled: every further update sends no plan and reports nothing. After an
/// update whose apply committed (a follower routed in), the next one is as steady
/// as any.
#[test]
fn a_steady_update_sends_nothing_and_reports_nothing() {
    use crate::common::declared::{BurstConfig, lfo_patch};
    use tutti_session::{ModulatorDecl, NodeDecl};

    let steady = |s: &mut Session| {
        for _ in 0..8 {
            let events = s.update();
            assert!(
                events.is_empty(),
                "no plan was sent, and nothing to report: {events:?}"
            );
        }
    };
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    steady(&mut s);

    let mut d = lfo_patch(0.3);
    let level = NodeDecl::new("level", LevelConfig::new());
    let kick = NodeDecl::new("kick", BurstConfig::new());
    let follower = ModulatorDecl::follower("follower", common::meter(), &kick);
    d.extend([follower.modulate(level.ends().cutoff(), Bipolar::of(0.25))]);
    d.extend([follower]);
    d.extend([kick]);
    s.patch(d).unwrap();
    let events = s.update();
    assert_eq!(
        committed(&events),
        1,
        "the follower's node and edge were committed"
    );
    settle(&mut s);
    steady(&mut s);
}
