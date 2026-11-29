//! Modulation in the session: the declarations applied by `Phase::Modulation`,
//! committed once and resynced by `Phase::Commit`.
//!
//! The tests on the session's own declarations ([`Session::mods`]), which stay
//! until `Mods` is deleted, use the probe nodes of `tests/common/probe.rs`; the
//! steady state of a patch's modulation is pinned at the end.

use crate::committed::committed;
use crate::common;
use crate::offline::offline_48k;

use std::time::Duration;
use tutti_platform::Instant;

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph::NodeKey;
use tutti_modulation::ControlProgram;
use tutti_modulation::{Lfo, Polarity, TargetKey};
use tutti_nodes::automation::{ControlLaneNode, UnitLaneConfig};
use tutti_session::{
    ModTarget, PHASES, ParamRef, PhaseCx, Problem, RouteSpec, Session, SessionEvent, TargetName,
};
use tutti_units::{Bipolar, Hz, UnitParam};

use common::probe::ProbeUnit;

/// Every phase at `now`: one update, at a time the test picks.
fn update_at(s: &mut Session, now: Instant) -> Vec<SessionEvent> {
    let cx = PhaseCx::at(now);
    let mut out = Vec::new();
    for &phase in PHASES {
        s.run_phase(phase, cx, &mut out);
    }
    out
}

/// Updates until nothing is left to resolve: nodes committed, then lanes.
fn settle(s: &mut Session) {
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(
        s.mod_state().problems().next(),
        None,
        "the declarations apply"
    );
}

/// **The unresolved warning fires after 4 s of `now`, not after N
/// updates.** A target whose key names no node stays unresolved: a
/// thousand updates at one instant report nothing, nor does one at 3.9 s;
/// the one at 4 s reports it, once, and later ones do not repeat it.
#[test]
fn the_unresolved_warning_fires_after_four_seconds_not_n_updates() {
    let mut s = offline_48k();
    let ghost = ParamRef::unit(NodeKey(999), UnitParam::Cutoff);
    let mut m = s.mods_mut();
    m.range_raw(ghost, 0.0, 1_000.0).unwrap();
    let lfo = m.lfo(Lfo::sine().rate(Hz::new(3.0)));
    m.route(RouteSpec::new(lfo, ghost, Bipolar::of(0.3)))
        .unwrap();
    let t0 = Instant::now();
    let warnings = |events: Vec<SessionEvent>| -> Vec<(ModTarget, Duration)> {
        events
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Modulation(Problem::Unresolved {
                    target: TargetName::Own(target),
                    waited,
                }) => Some((target, waited)),
                _ => None,
            })
            .collect()
    };

    for _ in 0..1_000 {
        assert_eq!(warnings(update_at(&mut s, t0)), vec![]);
    }
    let early = t0 + Duration::from_millis(3_900);
    assert_eq!(warnings(update_at(&mut s, early)), vec![]);
    let due = t0 + Duration::from_secs(4);
    assert_eq!(
        warnings(update_at(&mut s, due)),
        vec![(ModTarget::Param(ghost), Duration::from_secs(4))],
        "reported once it has waited 4 s"
    );
    for later in 1..10 {
        let at = due + Duration::from_secs(later);
        assert_eq!(warnings(update_at(&mut s, at)), vec![], "and once only");
    }
}

/// **A refusal names the node and the param** (doc 030 T5): a route whose
/// target lost its range (`clear_range` after the route was made) is refused
/// by the compile, and the `Problem` says which param of which node, in its
/// `Display`. Reported once, held while it lasts, and cleared when the range
/// returns.
#[test]
fn a_refusal_names_the_node_and_the_param() {
    let mut s = offline_48k();
    let probe = s.graph().add(ProbeUnit::new(500.0));
    let cutoff = ParamRef::unit(probe, UnitParam::Cutoff);
    let mut m = s.mods_mut();
    let lfo = m.lfo(Lfo::sine().rate(Hz::new(2.0)));
    m.range_raw(cutoff, 0.0, 1_000.0).unwrap();
    m.route(RouteSpec::new(lfo, cutoff, Bipolar::of(0.5)))
        .unwrap();
    assert!(m.clear_range(cutoff));

    let refused: Vec<Problem> = s
        .update()
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::Modulation(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 1, "reported once: {refused:?}");
    let Problem::Uncompilable { at, .. } = &refused[0] else {
        panic!("a refusal: {:?}", refused[0]);
    };
    assert_eq!(*at, Some(TargetName::Own(cutoff.into())));
    let text = refused[0].to_string();
    assert!(
        text.contains("Cutoff") && text.contains(&format!("node {}", probe.erase().0)),
        "names the param and its node: {text}"
    );
    assert_eq!(s.mod_state().problems().collect::<Vec<_>>(), [&refused[0]]);
    assert!(
        !s.update()
            .iter()
            .any(|e| matches!(e, SessionEvent::Modulation(_))),
        "not repeated while it lasts"
    );

    s.mods_mut().range_raw(cutoff, 0.0, 1_000.0).unwrap();
    let _ = s.update();
    assert_eq!(
        s.mod_state().problems().next(),
        None,
        "cleared once it applies"
    );
}

/// The key a session `ParamRef` names is its node's key bits.
#[test]
fn a_param_ref_round_trips_through_its_key() {
    let node = NodeKey(42);
    let p = ParamRef::unit(node, UnitParam::Cutoff);
    assert_eq!(p.key().node(), Some(42));
    assert_eq!(ParamRef::from_key(p.key()), Some(p));
    assert_eq!(
        ParamRef::from_key(TargetKey::edge(42)),
        None,
        "an edge is no param"
    );
}

/// **The update frees a lane's program a block held across its
/// replacement**: a route's polarity edited while a borrow on the lane's cell
/// (a block in progress) is held republishes the lane's program, and once
/// the borrow goes the next update's `Reclaim` phase frees the old one with
/// nothing published again. The lanes are inserted by the apply, not
/// through `Graph::add`, so the session sweeps them itself.
#[test]
fn an_update_frees_a_program_a_block_held_across_a_route_edit() {
    let mut s = offline_48k();
    let probe = s.graph().add(ProbeUnit::new(500.0));
    let cutoff = ParamRef::unit(probe, UnitParam::Cutoff);
    let mut m = s.mods_mut();
    m.range_raw(cutoff, 0.0, 1_000.0).unwrap();
    let lfo = m.lfo(Lfo::sine().rate(Hz::new(2.0)));
    let route = m
        .route(RouteSpec::new(lfo, cutoff, Bipolar::of(0.5)))
        .unwrap();
    settle(&mut s);
    let (_, lane) = s.mod_state().lane(cutoff.key()).expect("the lane");
    let lane = lane.clone();
    assert_eq!(lane.retired_programs(), 0, "settled");

    let mut block = lane.probe_reader();
    {
        let _held = block.lend();
        s.set(route.polarity().to(Polarity::Unipolar)).unwrap();
        let _ = s.update();
        assert_eq!(lane.retired_programs(), 1, "republished, the old held");
    }
    let _ = s.update();
    assert_eq!(lane.retired_programs(), 0, "the update freed it");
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

/// **An edit through `Session::mods` after a steady state applies.** The
/// session keeps its own declarations built between edits, and an
/// update skips an apply whose inputs are all unchanged; a route edit,
/// a range edit and a new route each reach the graph on the next update.
#[test]
fn an_own_edit_after_a_steady_state_applies() {
    let mut s = offline_48k();
    let probe = s.graph().add(ProbeUnit::new(500.0));
    let cutoff = ParamRef::unit(probe, UnitParam::Cutoff);
    let mut m = s.mods_mut();
    m.range(probe.cutoff(), Hz::new(0.0)..Hz::new(1_000.0))
        .unwrap();
    let lfo = m.lfo(Lfo::sine().rate(Hz::new(2.0)));
    let route = m
        .route(RouteSpec::new(lfo, cutoff, Bipolar::of(0.5)))
        .unwrap();
    settle(&mut s);
    for _ in 0..4 {
        let _ = s.update();
    }
    let program = |s: &Session| {
        s.mod_state()
            .lane(cutoff.key())
            .expect("a lane")
            .1
            .program()
    };
    let before = program(&s);

    s.set(route.polarity().to(Polarity::Unipolar)).unwrap();
    let _ = s.update();
    assert!(
        !std::sync::Arc::ptr_eq(&before, &program(&s)),
        "the polarity edit is republished"
    );

    s.set(probe.cutoff().range().to(Hz::new(0.0)..Hz::new(2_000.0)))
        .unwrap();
    let _ = s.update();
    let range = s.mods().range_of(probe.cutoff()).expect("a declared range");
    assert_eq!(*range.end(), 2_000.0, "the range edit is stored");
}

/// **A play start applies again.** An LFO's rate edit while stopped is dated
/// from an anchor that is only valid within the play epoch: after the edit
/// applies and settles, starting the transport moves the epoch, and the next
/// update republishes the lane's program without the anchor.
#[test]
fn a_play_start_republishes_an_anchored_program() {
    let mut s = offline_48k();
    let probe = s.graph().add(ProbeUnit::new(500.0));
    let cutoff = ParamRef::unit(probe, UnitParam::Cutoff);
    let mut m = s.mods_mut();
    m.range_raw(cutoff, 0.0, 1_000.0).unwrap();
    let lfo = m.lfo(Lfo::sine().rate(Hz::new(2.0)));
    m.route(RouteSpec::new(lfo, cutoff, Bipolar::of(0.5)))
        .unwrap();
    settle(&mut s);
    s.set(lfo.rate().to(Hz::new(3.0))).unwrap();
    let _ = s.update();
    let program = |s: &Session| {
        s.mod_state()
            .lane(cutoff.key())
            .expect("a lane")
            .1
            .program()
    };
    let anchored = program(&s);
    let _ = s.update();
    assert!(std::sync::Arc::ptr_eq(&anchored, &program(&s)), "steady");

    s.play().expect("room");
    let mut buf = vec![0.0f32; 256];
    s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    let _ = s.update();
    assert!(
        !std::sync::Arc::ptr_eq(&anchored, &program(&s)),
        "the play start dropped the anchor from the program"
    );
}

/// **A steady update applies nothing.** A level riding an LFO, declared in a patch
/// and settled: every further update sends no plan and reports nothing. After an
/// update whose apply committed (a follower routed in), the next one is as steady
/// as any.
#[test]
fn a_steady_update_sends_nothing_and_reports_nothing() {
    use crate::common::declared::{BurstConfig, LevelConfig, lfo_patch, settle as declared_settle};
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
    declared_settle(&mut s);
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
    declared_settle(&mut s);
    steady(&mut s);
}
