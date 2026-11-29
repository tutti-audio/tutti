//! Modulation on control lanes declared in a patch: renders, removals, swaps,
//! takes and the node-side declarations.
//!
//! Every test declares through [`Session::patch`], runs the session's updates,
//! and asserts on what the graph renders: the nodes are `common::declared`'s
//! (`Level` writes the value its cutoff port reads to its output, so a render
//! is the delivered value frame by frame). The session is rendered between
//! updates, as a device would.

use crate::committed::committed;
use crate::common;
#[cfg(feature = "export")]
use crate::common::declared::DECLICK;
use crate::common::declared::{
    BLOCK, BurstConfig, HalveConfig, HeldConfig, LATE, LateConfig, LevelConfig, Parts, RATE, STEP,
    assert_holds, last, lfo_tolerance, lfo_value, macro_patch, settle,
};
use crate::offline::offline_48k;

use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_modulation::{Adsr, Law, Lfo, Macro, Polarity};
use tutti_nodes::automation::{Breakpoint, RecordMode, Trajectory};
use tutti_session::{
    AutomateDecl, AutomationTake, KeyError, MainOutput, Mention, ModProblem, ModulatorDecl,
    NodeDecl, RangeDecl, Session, WireStart,
};
use tutti_units::LineRange;
use tutti_units::{Amplitude, Beat, BeatsPerCycle, Bipolar, Gain, Hz, Samples, Seconds};

// --------------------------------------------------------- export --

/// **An export plays the knob written after the lanes were built.** A 3 Hz sine
/// on a cutoff (`0..=1000`, depth 0.3), the knob moved from 500 to 450 once the
/// lane is built (a knob is the node's cell, which a fork reads); the export
/// (over the fork of the graph) from beat 0 is `450 + 300 sin(2 pi 3 Hz t)` at
/// every frame past the connect's declick.
#[cfg(feature = "export")]
#[test]
fn an_export_plays_a_knob_written_after_the_lanes_were_built() {
    use crate::bounced::bounced;
    use tutti_fixtures::WavePlanes;
    use tutti_session::{Bounce, BounceLatency, BounceTail, ExportClock, Range, ToMemory};
    use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};
    use tutti_units::{Bpm, SampleRate};

    const TOTAL: usize = 24_000;
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(Hz::new(3.0)));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(0.3))]);
    d.extend([lfo]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    s.patch(d).unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 8, BLOCK);
    let key = s.key::<LevelConfig>(&"level").unwrap();
    s.set(key.cutoff().to(Hz::new(450.0))).unwrap();
    let _ = s.update();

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
    assert!(export[0].len() >= TOTAL, "{} frames", export[0].len());
    let h = std::f64::consts::TAU * 3.0 * STEP as f64 / RATE;
    let tolerance = h * h / 8.0 * 300.0 + 1e-3;
    for (f, &v) in export[0].iter().enumerate().take(TOTAL).skip(DECLICK) {
        let want = 450.0 + 300.0 * (std::f64::consts::TAU * 3.0 * f as f64 / RATE).sin();
        assert!(
            (f64::from(v) - want).abs() < tolerance,
            "frame {f}: {v} vs {want}"
        );
    }
}

// ------------------------------------------ removal and the knob --

/// A level node on `0..=1` at knob 0.5 with an LFO (four cycles a second) at
/// depth 0.1 and, when `kick` names a burst node, a follower of it routed in at
/// depth -0.2; the nodes are on the main output.
fn scene(follower: bool) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new());
    let kick = NodeDecl::new("kick", BurstConfig::new().from(0).to(2_400));
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    )]);
    d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(0.1))]);
    if follower {
        let follower = ModulatorDecl::follower("follower", common::meter(), &kick);
        d.extend([follower.modulate(level.ends().cutoff(), Bipolar::of(-0.2))]);
        d.extend([follower]);
    }
    d.extend([lfo]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d.extend([kick]);
    d
}

/// **A source left out of the patch leaves no node and no layer.** A follower
/// of a kick and an LFO on one cutoff; the patch that leaves the follower (and
/// its route) out takes its node out of the graph, and the lane keeps the LFO's
/// layer: from then on the render is the LFO's figure alone, where the follower
/// ducked it.
#[test]
fn a_removed_source_leaves_no_node_and_no_layer() {
    let mut s = offline_48k();
    s.patch(scene(true)).unwrap();
    settle(&mut s);
    let node = s
        .modulator_node(&"follower")
        .unwrap()
        .expect("the follower has a node");
    assert!(s.graph_ref().contains(node));
    s.play().expect("room");
    let ducked = common::render(&mut s, 4, BLOCK);
    assert!(
        ducked
            .iter()
            .enumerate()
            .any(|(f, &v)| { f > 2 * STEP && f64::from(v) < lfo_value(0.1, f) - 0.05 }),
        "the follower ducks the kick's burst"
    );

    s.patch(scene(false)).unwrap();
    settle(&mut s);
    assert_eq!(
        s.modulator_node(&"follower"),
        Err(KeyError::Undeclared("follower")),
        "nothing held for it"
    );
    assert!(!s.graph_ref().contains(node), "its node is gone");
    let _ = common::render(&mut s, 4, BLOCK);
    let at = 8 * BLOCK;
    let out = common::render(&mut s, 40, BLOCK);
    for (i, &v) in out.iter().enumerate().skip(STEP) {
        let want = lfo_value(0.1, at + i);
        assert!(
            (f64::from(v) - want).abs() < lfo_tolerance(0.1),
            "the LFO alone, frame {}: {v} vs {want}",
            at + i
        );
    }
}

/// **A removed feed node leaves its source unfed, not every apply refused.** A
/// follower's feed node is removed through the session after a steady state: the
/// follower is reported `ModProblem::Unfed` and nothing else, its node goes, the
/// LFO keeps the lane and an unrelated lane keeps its figure (`0.1 + 0.5` of a
/// macro of 1 over `0..=1`).
#[test]
fn a_removed_feed_node_leaves_its_source_unfed() {
    let mut s = offline_48k();
    let mut d = scene(true);
    let steady = NodeDecl::new("steady", LevelConfig::new().cutoff(Hz::new(0.1)));
    let one = ModulatorDecl::macro_("one", Macro(1.0));
    d.extend([RangeDecl::new(
        steady.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    )]);
    d.extend([one.modulate(steady.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([one]);
    d.extend([steady]);
    s.patch(d).unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 8, BLOCK);
    let node = s
        .modulator_node(&"follower")
        .unwrap()
        .expect("fed and built");
    let kick = s.key::<BurstConfig>(&"kick").unwrap();

    s.remove(kick).unwrap();
    let mut events = Vec::new();
    for _ in 0..4 {
        events.extend(s.update());
        let _ = common::render(&mut s, 8, BLOCK);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, tutti_session::SessionEvent::Modulation(_))),
        "nothing is refused: {events:?}"
    );
    assert_eq!(
        s.modulation_problems(),
        vec![ModProblem::Unfed { source: "follower" }]
    );
    assert_eq!(s.modulator_node(&"follower"), Ok(None), "the follower went");
    assert!(!s.graph_ref().contains(node), "its node is gone");
    let steady = s.key::<LevelConfig>(&"steady").unwrap();
    assert!(
        (s.get(steady.cutoff().effective()).unwrap().get() - 0.6).abs() < 1e-6,
        "the other lane runs"
    );
}

/// **A knob written after a route edit is the knob.** The cutoff's knob is the
/// node's own cell, written through `Session::set`; a depth edit writes the
/// lane's depth cell and no knob, so the knob written before it and the one
/// written after it are each the base the LFO rides on.
#[test]
fn a_knob_written_after_a_route_edit_is_the_knob() {
    let mut s = offline_48k();
    let patch = |depth: f64| {
        let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
        let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend([lfo.modulate(level.ends().cutoff(), Bipolar::of(depth))]);
        d.extend([lfo]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d
    };
    s.patch(patch(0.3)).unwrap();
    settle(&mut s);
    s.play().expect("room");
    let _ = common::render(&mut s, 8, BLOCK);
    let key = s.key::<LevelConfig>(&"level").unwrap();

    s.set(key.cutoff().to(Hz::new(300.0))).unwrap();
    let _ = s.update();
    s.patch(patch(0.2)).unwrap();
    let _ = s.update();
    let mut played = 8 * BLOCK;
    let a = common::render(&mut s, 16, BLOCK);
    let at = played;
    played += a.len();
    s.set(key.cutoff().to(Hz::new(700.0))).unwrap();
    let _ = s.update();
    let b = common::render(&mut s, 16, BLOCK);
    let h = std::f64::consts::TAU * 4.0 * STEP as f64 / RATE;
    let tolerance = h * h / 8.0 * 1_000.0 * 0.2 + 1e-3;
    for (base, from, got) in [(300.0, at, &a), (700.0, played, &b)] {
        for (i, &v) in got.iter().enumerate().skip(2 * STEP) {
            let p = (from + i) as f64;
            let want = base + 200.0 * (std::f64::consts::TAU * 4.0 * p / RATE).sin();
            assert!(
                (f64::from(v) - want).abs() < tolerance,
                "knob {base}, frame {p}: {v} vs {want}"
            );
        }
    }
}

// ------------------------------------------------------- envelope --

/// A note envelope (sustain 0.4) of a note held from frame 10, routed into
/// `one` (`0..=1`, knob 0.2, depth 0.5); `two` (knob 0.1) has a lane reading a
/// macro of 0, and the envelope too when `also` says so. The nodes sum on the
/// main output.
fn held_envelope(adsr: Adsr, also: bool) -> Parts {
    let one = NodeDecl::new("one", LevelConfig::new().cutoff(Hz::new(0.2)));
    let two = NodeDecl::new("two", LevelConfig::new().cutoff(Hz::new(0.1)));
    let clip = NodeDecl::new("clip", HeldConfig::new());
    let env = ModulatorDecl::note_envelope("env", common::envelope(adsr), clip.event_output(0));
    let zero = ModulatorDecl::macro_("zero", Macro(0.0));
    let mut d = Parts::default();
    for node in [&one, &two] {
        d.extend([RangeDecl::new(
            node.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
        )]);
    }
    d.extend([env.modulate(one.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([zero.modulate(two.ends().cutoff(), Bipolar::of(0.5))]);
    if also {
        d.extend([env.modulate(two.ends().cutoff(), Bipolar::of(0.5))]);
    }
    d.extend([env]);
    d.extend([zero]);
    d.extend([Mention::new("one").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("two").connect(MainOutput).unfaded()]);
    d.extend([one]);
    d.extend([two]);
    d.extend([clip]);
    d
}

fn sustain() -> Adsr {
    Adsr {
        attack: Seconds::new(0.002),
        decay: Seconds::new(0.003),
        sustain: Amplitude::new(0.4),
        release: Seconds::new(0.2),
    }
}

/// The scene rendered into the sustain: the two nodes sum to `0.4` (the envelope
/// through `one`) plus `0.1` (`two` at its knob).
fn held_envelope_scene() -> Session {
    let mut s = offline_48k();
    s.patch(held_envelope(sustain(), false)).unwrap();
    settle(&mut s);
    let got = common::render(&mut s, 32, BLOCK);
    assert!(
        (got[4_095] - 0.5).abs() < 1e-6,
        "one in the sustain, two at its knob: {}",
        got[4_095]
    );
    s
}

/// What the scene renders `blocks` blocks on, from the first grid piece: `want`.
fn assert_sum(s: &mut Session, blocks: usize, want: f32) {
    let got = common::render(s, blocks, BLOCK);
    for (f, &v) in got.iter().enumerate().skip(STEP) {
        assert!((v - want).abs() < 1e-6, "frame {f}: {v} vs {want}");
    }
}

/// **A held note envelope newly routed reads its level at once.** A route from
/// the envelope to `two` is declared in the sustain: from the first grid piece
/// after the frame it lands in, `two` reads `0.1 + 0.5 * 0.4`, not its knob until
/// the next note.
#[test]
fn a_held_note_envelope_newly_routed_reads_its_level_at_once() {
    let mut s = held_envelope_scene();
    s.patch(held_envelope(sustain(), true)).unwrap();
    let _ = s.update();
    assert_eq!(
        s.mod_state().pending_resyncs(),
        0,
        "the resync went with the update's commit"
    );
    assert_sum(&mut s, 4, 0.4 + 0.3);
}

/// **A route dropped and added back reads the held envelope at once too.** The
/// route from the envelope to `two` is declared, left out (the lane frees the
/// envelope's input slot: `two` is at its knob again) and declared back: the
/// lane's program newly reads the envelope, so it is owed a resync, and `two`
/// reads `0.1 + 0.5 * 0.4` from the first grid piece, not its knob until the next
/// note.
#[test]
fn a_route_dropped_and_added_back_reads_the_held_envelope_at_once() {
    let mut s = held_envelope_scene();
    s.patch(held_envelope(sustain(), true)).unwrap();
    settle(&mut s);
    assert_sum(&mut s, 8, 0.4 + 0.3);

    s.patch(held_envelope(sustain(), false)).unwrap();
    settle(&mut s);
    assert_sum(&mut s, 8, 0.4 + 0.1);

    s.patch(held_envelope(sustain(), true)).unwrap();
    let _ = s.update();
    assert_eq!(s.mod_state().pending_resyncs(), 0, "sent with the commit");
    assert_sum(&mut s, 4, 0.4 + 0.3);
}

/// **A rebuilt source resyncs.** The envelope's declaration is edited, so its
/// node is rebuilt, a fresh node that has sent nothing: its lane would hold the
/// old node's `0.4` until the new one sent. The update's commit schedules a
/// resync for it, the rebuilt envelope sends where it stands (0), and `one` reads
/// its knob from the first grid piece.
#[test]
fn a_rebuilt_source_resyncs_so_its_lane_does_not_hold_the_old_value() {
    let mut s = held_envelope_scene();
    let before = s.modulator_node(&"env").unwrap().expect("a node");
    let slower = Adsr {
        attack: Seconds::new(0.004),
        ..sustain()
    };
    s.patch(held_envelope(slower, false)).unwrap();
    let _ = s.update();
    assert_eq!(s.mod_state().pending_resyncs(), 0, "sent with the commit");
    assert_eq!(
        s.modulator_node(&"env").unwrap(),
        Some(before),
        "at its key"
    );
    assert_sum(&mut s, 4, 0.2 + 0.1);
}

/// The most resyncs a patch's updates leave owed to a commit: read as the
/// modulation phase of each update ends, since the commit that follows it sends
/// them.
fn most_owed(s: &mut Session, patch: Parts) -> usize {
    s.patch(patch).unwrap();
    let mut most = 0;
    for _ in 0..6 {
        let cx = tutti_session::PhaseCx::at(tutti_platform::Instant::now());
        let mut out = Vec::new();
        for &phase in tutti_session::PHASES {
            s.run_phase(phase, cx, &mut out);
            if phase == tutti_session::Phase::Modulation {
                most = most.max(s.mod_state().pending_resyncs());
            }
        }
        let _ = common::render(s, 1, BLOCK);
    }
    assert_eq!(s.modulation_problems(), vec![], "the routes apply");
    most
}

/// **A follower is owed no resync, where a note envelope is**: a follower sends
/// on every grid point while it is not silent, so a route from one leaves
/// nothing owed to the commit, while the lane of a route from a held note
/// envelope newly reads a source that sends only on change, and is owed one.
#[test]
fn a_follower_route_owes_no_resync_where_an_envelope_route_does() {
    let mut s = offline_48k();
    s.patch(scene(false)).unwrap();
    settle(&mut s);
    assert_eq!(most_owed(&mut s, scene(true)), 0, "a follower");
    assert!(s.modulator_node(&"follower").unwrap().is_some(), "built");

    let mut s = held_envelope_scene();
    assert!(
        most_owed(&mut s, held_envelope(sustain(), true)) >= 1,
        "an envelope"
    );
}

/// **A note envelope whose event feed node is removed keeps its node and reports
/// nothing**: it is fed nothing, which is not a problem.
#[test]
fn a_removed_event_feed_leaves_the_envelope_fed_nothing() {
    let mut s = offline_48k();
    s.patch(held_envelope(sustain(), false)).unwrap();
    settle(&mut s);
    assert!(s.modulator_node(&"env").unwrap().is_some(), "precondition");
    let clip = s.key::<HeldConfig>(&"clip").unwrap();
    s.remove(clip).unwrap();
    let mut events = Vec::new();
    for _ in 0..4 {
        events.extend(s.update());
        let _ = common::render(&mut s, 8, BLOCK);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, tutti_session::SessionEvent::Modulation(_))),
        "nothing is refused: {events:?}"
    );
    assert!(
        !s.graph_ref().contains(clip.erase()),
        "the feed node is gone"
    );
    assert_eq!(s.modulation_problems(), vec![], "unfed, not a problem");
    assert!(
        s.modulator_node(&"env").unwrap().is_some(),
        "the envelope stays"
    );
}

/// **A note envelope fed from an event output its node does not have is
/// refused**, naming the source: the lane would read a feed the node cannot
/// take. Nothing is built.
#[test]
fn a_note_envelope_fed_from_a_missing_event_output_is_a_problem() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(0.5)));
    let feed = NodeDecl::new("feed", LevelConfig::new());
    let env =
        ModulatorDecl::note_envelope("env", common::envelope(sustain()), feed.event_output(3));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    )]);
    d.extend([env.modulate(level.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([env]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d.extend([feed]);
    s.patch(d).unwrap();
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(
        s.modulation_problems(),
        vec![ModProblem::WrongFeed { source: "env" }]
    );
    assert_eq!(s.modulator_node(&"env").unwrap(), None, "nothing built");
}

// ----------------------------------------------------------- takes --

/// **A latch take ends only when it is stopped.** A cutoff (knob 300) automated
/// to 800; the recorder is touched and released: a latch take stays open (it
/// holds the released value), and `AutomationTake::stop` makes its trajectory the
/// automation on the next update, so 650 plays.
#[test]
fn a_latch_take_becomes_the_automation_when_stopped() {
    let mut s = offline_48k();
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(300.0)));
    let end = level.ends().cutoff();
    let mut lane = Trajectory::new().with_range(Hz::new(0.0), Hz::new(1_000.0));
    lane.add_breakpoint(Breakpoint::new(Beat::new(0.0), Hz::new(800.0)));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        end.clone(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([AutomateDecl::new(end.clone(), Arc::new(lane))]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    s.patch(d).unwrap();
    settle(&mut s);
    s.record_automation(
        &end,
        AutomationTake::record(RecordMode::Latch, Hz::new(0.0), Hz::new(1_000.0)),
    )
    .unwrap();
    let take = s.automation_take_mut(&end).expect("the take is open");
    take.recorder_mut().touch(Beat::new(0.0), Hz::new(650.0));
    take.recorder_mut().release(Beat::new(1.0), Hz::new(650.0));
    let _ = s.update();
    assert!(
        s.automation_take_mut(&end).is_some(),
        "a released latch take stays open"
    );

    s.automation_take_mut(&end).unwrap().stop();
    let _ = s.update();
    assert!(s.automation_take_mut(&end).is_none(), "stopped");
    assert_eq!(last(&mut s, 4), 650.0, "the take's trajectory plays");
}

// ----------------------------------------------- one plan, swaps, removals --

/// **A patch that adds a node and the modulation onto it sends one plan, and the
/// lane modulates from its first frame.** The nodes, a cutoff range `0..=1000`
/// and a macro of 1 at depth 0.25, a mix route (macro -0.5, depth 0.5 over the
/// mix's `0..=1`) and a wire gain route (macro 0.5, depth 0.25 over `-2..=2`) are
/// declared in one patch: the lanes bind to the cells the nodes made when they
/// were staged, so exactly one plan is sent, and the first block reads
/// `500 + 0.25 * 1000` on the param, the blend at 0.75 on the mix and
/// the weight at `1 + 0.25 * 0.5 * 4` on the wire. The mix is 1 (wet) with
/// the macro at -0.5: `1 - 0.25 = 0.75`.
#[test]
fn a_patch_that_adds_nodes_and_their_modulation_sends_one_plan() {
    const A: f32 = 0.25;
    let mut s = offline_48k();
    settle(&mut s);

    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
    let source = NodeDecl::new("source", LevelConfig::new().cutoff(Hz::new(f64::from(A))));
    let halve = NodeDecl::new("halve", HalveConfig::new(ChannelLayout::MONO));
    let pass = NodeDecl::new("pass", HalveConfig::new(ChannelLayout::MONO));
    let wire = Mention::new("source")
        .output(0)
        .connect(Mention::new("pass").input(0))
        .unfaded()
        .initial_gain(Gain::UNITY);
    let offset = ModulatorDecl::macro_("offset", Macro(1.0));
    let half = ModulatorDecl::macro_("half", Macro(0.5));
    let neg = ModulatorDecl::macro_("neg", Macro(-0.5));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([RangeDecl::new(
        wire.gain(),
        LineRange::new(Gain::new(-2.0), Gain::new(2.0)).unwrap(),
    )]);
    d.extend([offset.modulate(level.ends().cutoff(), Bipolar::of(0.25))]);
    d.extend([neg.modulate(halve.mix(), Bipolar::of(0.5))]);
    d.extend([half.modulate(wire.gain(), Bipolar::of(0.25))]);
    d.extend([offset]);
    d.extend([half]);
    d.extend([neg]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("source")
        .connect(Mention::new("halve"))
        .unfaded()]);
    d.extend([Mention::new("halve").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("pass").connect(MainOutput).unfaded()]);
    d.extend([wire]);
    d.extend([level]);
    d.extend([source]);
    d.extend([halve]);
    d.extend([pass]);
    s.patch(d).unwrap();

    let events = s.update();
    assert_eq!(s.modulation_problems(), vec![], "the routes resolved");
    assert_eq!(
        committed(&events),
        1,
        "one plan for the nodes and their lanes"
    );
    let out = common::render(&mut s, 1, BLOCK);
    // The param (500 + 250), the source's blend at 0.75 and the source halved at
    // the wire's weight 1.5 sum on the left.
    let blend = f64::from(A) * 0.5 * 0.75 + f64::from(A) * 0.25;
    let want = 750.0 + blend + 1.5 * f64::from(A) * 0.5;
    for (what, got) in [("first", out[0]), ("last", out[BLOCK - 1])] {
        assert!(
            (f64::from(got) - want).abs() < 1e-3,
            "the {what} frame: {got} vs {want}"
        );
    }
}

/// **A lane to a node added in the same update goes out in that update's one
/// plan, and its latency is published with it.** A follower of a latent node
/// (`LATE` frames) is routed to a node declared in the next patch, alone on the
/// main output: the apply binds the lane to the node's staged cells, so the one
/// commit sends the node, the follower and the lane, that plan has `LATE` frames
/// on the output (the follower's path in front of the node's param port), and
/// the session publishes its total before the update returns.
#[test]
fn a_lane_to_a_node_added_in_the_update_sends_one_plan_with_its_latency() {
    let mut s = offline_48k();
    s.patch(NodeDecl::new("late", LateConfig::new())).unwrap();
    let _ = s.update();
    assert_eq!(
        s.latency(),
        Samples::new(0),
        "precondition: nothing latent out"
    );

    let late = NodeDecl::new("late", LateConfig::new());
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
    let follower = ModulatorDecl::follower("follower", common::meter(), &late);
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([follower.modulate(level.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([follower]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d.extend([late]);
    s.patch(d).unwrap();

    let events = s.update();
    assert_eq!(s.modulation_problems(), vec![], "the lane is built");
    assert_eq!(committed(&events), 1, "one plan for the node and its lane");
    assert_eq!(s.latency(), Samples::new(LATE), "the plan's latency");
}

/// **A node swapped for another structure keeps modulating.** A macro's `+250` on
/// a cutoff level (knob 500); the node is declared again with another structure
/// (its tag), swapped with no fade, with its knob at 400. The update that sends
/// the swap sends one plan (the lane is bound to the new unit's staged range
/// cell), the new node plays `400 + 250` with the declared range intact, and a
/// range written after it lands on the new node (`+500`).
#[test]
fn a_node_swapped_for_another_structure_keeps_modulating() {
    let patch = |knob: f64, tag: u64| {
        let level =
            NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(knob)).tag(tag)).unfaded();
        let offset = ModulatorDecl::macro_("offset", Macro(1.0));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend([offset.modulate(level.ends().cutoff(), Bipolar::of(0.25))]);
        d.extend([offset]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d
    };
    let mut s = offline_48k();
    s.patch(patch(500.0, 0)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 750.0, "precondition: modulated");

    let patched = s.patch(patch(400.0, 1)).unwrap();
    assert_eq!(patched.rebuilt.len(), 1, "the node is swapped");
    // The update's one commit sends the node and the rebound lane: the first
    // block it plays is modulated.
    let events = s.update();
    assert_eq!(s.modulation_problems(), vec![], "the route resolved");
    assert_eq!(committed(&events), 1, "one plan for the swap and the lane");
    assert_holds(&mut s, 16, 650.0, "the new node, modulated");

    let range = s.range_of(&crate::common::declared::cutoff()).unwrap();
    s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(2_000.0)).unwrap()))
        .unwrap();
    let _ = s.update();
    assert_holds(&mut s, 16, 900.0, "a later range write lands");
}

/// **A patch that leaves a node out takes its modulation with it**: its param
/// route and its mix route go with it, nothing is left to refuse or to report,
/// and a second node's lane keeps its figure.
#[test]
fn a_node_left_out_of_the_patch_takes_its_routes_with_it() {
    let patch = |both: bool| {
        let gone = NodeDecl::new("gone", HalveConfig::new(ChannelLayout::MONO));
        let kept = NodeDecl::new("kept", LevelConfig::new().cutoff(Hz::new(100.0)));
        let source = NodeDecl::new("source", LevelConfig::new().cutoff(Hz::new(0.25)));
        let offset = ModulatorDecl::macro_("offset", Macro(1.0));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            kept.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend([offset.modulate(kept.ends().cutoff(), Bipolar::of(0.25))]);
        if both {
            d.extend([offset.modulate(gone.mix(), Bipolar::of(0.5))]);
            d.extend([gone]);
            d.extend([Mention::new("source")
                .connect(Mention::new("gone"))
                .unfaded()]);
            d.extend([Mention::new("gone").connect(MainOutput).unfaded()]);
        }
        d.extend([offset]);
        d.extend([Mention::new("kept").connect(MainOutput).unfaded()]);
        d.extend([kept]);
        d.extend([source]);
        d
    };
    let mut s = offline_48k();
    s.patch(patch(true)).unwrap();
    settle(&mut s);
    let gone = s.key::<HalveConfig>(&"gone").unwrap();

    s.patch(patch(false)).unwrap();
    for _ in 0..8 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "nothing to warn of");
    assert_eq!(
        s.key::<HalveConfig>(&"gone").unwrap_err(),
        KeyError::Undeclared("gone")
    );
    assert!(!s.graph_ref().contains(gone.erase()), "the node went");
    assert_holds(&mut s, 16, 350.0, "the other lane keeps its figure");
}

// ------------------------------- properties of the declarations --
//
// Each is asserted on the lanes.

/// **Two routes onto one param sum, and leaving one out takes only its share.**
/// Two macros at 1 on a cutoff (knob 500 in `0..=1000`) at depths 0.1 and 0.2 add
/// 100 and 200: 800. The patch without the second route leaves 600; declared
/// again, 800; and without either route the param is at its knob, 500.
#[test]
fn two_routes_on_one_param_sum_and_leaving_one_out_takes_its_share() {
    let mut s = offline_48k();
    s.patch(macro_patch(
        500.0,
        1_000.0,
        &[("a", 1.0, 0.1), ("b", 1.0, 0.2)],
    ))
    .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 800.0, "both routes");

    s.patch(macro_patch(500.0, 1_000.0, &[("a", 1.0, 0.1)]))
        .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "one left out");

    s.patch(macro_patch(
        500.0,
        1_000.0,
        &[("a", 1.0, 0.1), ("b", 1.0, 0.2)],
    ))
    .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 800.0, "declared again");

    s.patch(macro_patch(500.0, 1_000.0, &[])).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 500.0, "no route left");
}

/// **A route's polarity and curve are its own, declared with it and written in
/// place.** A macro at 0.5, depth 0.4, on a cutoff (knob 500 in `0..=1000`):
/// bipolar linear adds `1000 * 0.4 * 0.5` = 200; unipolar maps 0.5 to
/// `(0.5 + 1) / 2` = 0.75 and adds 300; bipolar `Hold` is 0 below full scale and
/// adds nothing. A write lands at the next update (the block before it is still
/// the old figure), and the patch that declares them with the route is the same
/// figure.
#[test]
fn a_routes_polarity_and_curve_reach_the_render() {
    let patch = |polarity: Polarity, curve: Law| {
        let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
        let knob = ModulatorDecl::macro_("knob", Macro(0.5));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        d.extend([knob
            .modulate(level.ends().cutoff(), Bipolar::of(0.4))
            .polarity(polarity)
            .curve(curve)]);
        d.extend([knob]);
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d
    };
    let mut s = offline_48k();
    s.patch(patch(Polarity::Bipolar, Law::Linear)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 700.0, "bipolar linear");

    let polarity = s
        .polarity_of(&"knob", &crate::common::declared::cutoff())
        .unwrap();
    s.set(polarity.to(Polarity::Unipolar)).unwrap();
    assert_holds(&mut s, 16, 700.0, "a write lands at the update");
    settle(&mut s);
    assert_holds(&mut s, 16, 800.0, "unipolar");

    s.patch(patch(Polarity::Bipolar, Law::Hold)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 500.0, "bipolar hold");

    s.patch(patch(Polarity::Unipolar, Law::Linear)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 800.0, "declared unipolar");
}

// ----------------------------------------------- engine nodes, followers --

/// **A bus strip's volume and balance take lanes.** The strip declares its params
/// itself, so a route onto either resolves to a lane on its port, with nothing
/// refused.
#[test]
fn a_bus_strips_volume_and_balance_take_lanes() {
    use tutti_buffers::ChannelTopology;
    use tutti_nodes::BusStripConfig;
    use tutti_units::Balance;

    let mut s = offline_48k();
    let strip = NodeDecl::new("strip", BusStripConfig::new(ChannelTopology::STEREO));
    let offset = ModulatorDecl::macro_("offset", Macro(0.5));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        strip.ends().volume(),
        LineRange::new(Amplitude::new(0.0), Amplitude::new(1.0)).unwrap(),
    )]);
    d.extend([RangeDecl::new(
        strip.ends().balance(),
        LineRange::new(Balance::new(-1.0), Balance::new(1.0)).unwrap(),
    )]);
    d.extend([offset.modulate(strip.ends().volume(), Bipolar::of(0.5))]);
    d.extend([offset.modulate(strip.ends().balance(), Bipolar::of(0.5))]);
    d.extend([offset]);
    d.extend([Mention::new("strip").connect(MainOutput).unfaded()]);
    d.extend([strip]);
    s.patch(d).unwrap();
    settle(&mut s);
}

/// **A chorus's rate and a phaser's mix take lanes.** The chorus declares its rate
/// as a param and every node's mix is a port at the graph's reserved address
/// (`node.mix()`), so a route onto each resolves to a lane, with nothing refused.
/// What a lane on them sounds like is pinned where the nodes live (`tutti-nodes`'
/// `a_lane_modulates_a_chorus_rate_around_its_own_cell` and
/// `each_fed_param_is_the_one_the_dsp_reads`).
#[test]
fn a_chorus_rate_and_a_phaser_mix_take_lanes() {
    use tutti_buffers::ChannelTopology;
    use tutti_nodes::{ModDelayConfig, PhaserConfig, PhaserControls, Stages, Stagger};

    let mut s = offline_48k();
    let chorus = NodeDecl::new("chorus", ModDelayConfig::chorus(ChannelTopology::STEREO));
    let phaser = NodeDecl::new(
        "phaser",
        PhaserConfig::new(ChannelTopology::STEREO, Stages::of(4), Stagger::NONE)
            .unwrap()
            .controls(PhaserControls::DEFAULT),
    );
    let offset = ModulatorDecl::macro_("offset", Macro(0.5));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        chorus.ends().rate(),
        LineRange::new(Hz::new(0.0), Hz::new(1.0)).unwrap(),
    )]);
    d.extend([offset.modulate(chorus.ends().rate(), Bipolar::of(0.5))]);
    d.extend([offset.modulate(phaser.mix(), Bipolar::of(0.5))]);
    d.extend([offset]);
    d.extend([Mention::new("chorus").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("phaser").connect(MainOutput).unfaded()]);
    d.extend([chorus]);
    d.extend([phaser]);
    s.patch(d).unwrap();
    settle(&mut s);
}

/// **A synth declared in the patch is a modulation target.** A `PolySynth`
/// declared like any node; a route into its volume resolves (nothing refused,
/// nothing unresolved), and the lane's value is the synth's own volume cell: a
/// write through the synth's volume is what the effective value rides on.
#[cfg(feature = "synth")]
#[test]
fn a_declared_synth_is_a_modulation_target() {
    use tutti_polysynth::SynthConfig;

    let mut s = offline_48k();
    let synth = NodeDecl::new("synth", SynthConfig::new());
    let offset = ModulatorDecl::macro_("offset", Macro(1.0));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        synth.ends().volume(),
        LineRange::new(Amplitude::new(0.0), Amplitude::new(1.0)).unwrap(),
    )]);
    d.extend([offset.modulate(synth.ends().volume(), Bipolar::of(0.25))]);
    d.extend([offset]);
    d.extend([Mention::new("synth").connect(MainOutput).unfaded()]);
    d.extend([synth]);
    s.patch(d).unwrap();
    settle(&mut s);
    let key = s.key::<SynthConfig>(&"synth").unwrap();
    for v in [0.37, 0.5] {
        s.set(key.volume().to(Amplitude::new(v))).unwrap();
        let _ = common::render(&mut s, 8, BLOCK);
        let got = s.get(key.volume().effective()).unwrap().get();
        assert!(
            (got - (v + 0.25).min(1.0)).abs() < 1e-6,
            "{got} rides on {v}"
        );
    }
}

/// **A follower route sends one plan, and a value edit none.** A level on a
/// cutoff rides an LFO; the patch that adds a follower of a held-level node and a
/// route from it commits exactly once over the updates after it, and then the
/// lane modulates: the knob 500 plus the follower's `0.8 * 0.15 * 1000`, 620.
#[test]
fn a_follower_route_sends_exactly_one_plan() {
    let patch = |follower: bool| {
        let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
        let pulse = NodeDecl::new("pulse", LevelConfig::new().cutoff(Hz::new(0.8)));
        let mut d = Parts::default();
        d.extend([RangeDecl::new(
            level.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
        )]);
        if follower {
            let kick = ModulatorDecl::follower("kick", common::meter(), &pulse);
            d.extend([kick.modulate(level.ends().cutoff(), Bipolar::of(0.15))]);
            d.extend([kick]);
        }
        d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
        d.extend([level]);
        d.extend([pulse]);
        d
    };
    let mut s = offline_48k();
    s.patch(patch(false)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 500.0, "the knob alone");

    s.patch(patch(true)).unwrap();
    let mut plans = 0;
    for _ in 0..6 {
        plans += committed(&s.update());
        let _ = common::render(&mut s, 1, BLOCK);
    }
    assert_eq!(plans, 1, "a follower route sends exactly one plan");
    assert_eq!(s.modulation_problems(), vec![]);
    let out = common::render(&mut s, 100, BLOCK);
    let last = f64::from(*out.last().unwrap());
    assert!((last - 620.0).abs() < 0.5, "the follower raises it: {last}");
}

// ------------------------------------------------------------- scale --

/// A macro of 1 at depth 0.2 on a cutoff (`0..=1000`, knob 500), scaled by a macro
/// of 0.5 at depth `scale` when that is given, and the half macro routed into the
/// cutoff at depth `half` when that is given: `1000 * 0.2 * (1 * 0.5)` = 100 over
/// the knob, so 600 at scale 1.
fn scaled(scale: Option<f64>, half: Option<f64>) -> Parts {
    scaled_by_polarity(scale, half, Polarity::Bipolar)
}

/// [`scaled`] with the scale mapping its source by `polarity`.
fn scaled_by_polarity(scale: Option<f64>, half: Option<f64>, polarity: Polarity) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(500.0)));
    let full = ModulatorDecl::macro_("full", Macro(1.0));
    let knob = ModulatorDecl::macro_("half", Macro(0.5));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    let route = full.modulate(level.ends().cutoff(), Bipolar::of(0.2));
    d.extend([match scale {
        Some(depth) => route.scaled_by_polarity(&knob, Bipolar::of(depth), polarity),
        None => route,
    }]);
    if let Some(depth) = half {
        d.extend([knob.modulate(level.ends().cutoff(), Bipolar::of(depth))]);
    }
    d.extend([full]);
    if scale.is_some() || half.is_some() {
        d.extend([knob]);
    }
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d
}

/// **A depth write to a route that another route scales lands from the cell.**
/// From the scene's 600, writing the scaled route's depth to 0.6 sends no plan
/// and the next block reads `1000 * 0.6 * 0.5` = 300 over the knob, so 800.
#[test]
fn a_depth_write_to_a_scaled_route_lands_from_its_cell() {
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "the scene");
    let depth = s
        .depth_of(&"full", &crate::common::declared::cutoff())
        .unwrap();
    s.set(depth.to(Bipolar::of(0.6))).unwrap();
    assert_eq!(committed(&s.update()), 0, "a depth write sent a plan");
    assert_holds(&mut s, 16, 800.0, "the depth, from its cell");
}

/// **A scale's own depth is a value**: declared again at 0.5 it republishes the
/// cutoff's program with no plan, and from the scene's scaled depth 0.2 and scale
/// `0.5 * 1` the figure is `1000 * 0.2 * (0.5 * 0.5)` = 50 over the knob, so 550.
#[test]
fn a_scales_own_depth_is_applied() {
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "the scene");
    s.patch(scaled(Some(0.5), None)).unwrap();
    assert_eq!(committed(&s.update()), 0, "a depth is a value: no plan");
    assert_holds(&mut s, 16, 550.0, "the scale's depth");
}

/// **One source can route into a target and scale a route into it.** A macro of
/// 0.5 routes into the cutoff (`0..=1000`, knob 500) at depth 0.1 and scales the
/// depth of a macro of 1's route at depth 0.2, itself at depth 1: `1000 * 0.2 *
/// 0.5` plus `1000 * 0.1 * 0.5` over the knob, so 650. Each of the two depths has
/// its own name; declaring the scale's depth at 0.5 reads `1000 * 0.2 * 0.25 + 50`
/// over the knob, 600, and the route into the cutoff written to 0.3 reads
/// `50 + 1000 * 0.3 * 0.5`, 700.
#[test]
fn a_source_routes_into_a_target_and_scales_a_route_into_it() {
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), Some(0.1))).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 650.0, "both");

    s.patch(scaled(Some(0.5), Some(0.1))).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "the scale's depth");
    let depth = s
        .depth_of(&"half", &crate::common::declared::cutoff())
        .unwrap();
    s.set(depth.to(Bipolar::of(0.3))).unwrap();
    assert_holds(&mut s, 16, 700.0, "the route's own depth");
}

/// **Leaving a scale out restores the unscaled figure, and so does leaving out
/// the scaling source.** From the scene's 600, the route without its scale reads
/// `1000 * 0.2 * 1` = 200 over the knob, so 700; declared scaled again it reads
/// 600, and a route scaled by a source no part declares is refused with nothing
/// changed.
#[test]
fn leaving_a_scale_out_restores_the_unscaled_figure() {
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "scaled");
    s.patch(scaled(None, None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 700.0, "the scale left out");
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "scaled again");

    let mut refused = scaled(Some(1.0), None);
    let level = NodeDecl::new("level", LevelConfig::new());
    let ghost = ModulatorDecl::macro_("ghost", Macro(0.0));
    let full = ModulatorDecl::macro_("full2", Macro(1.0));
    refused.extend([full
        .modulate(level.ends().cutoff(), Bipolar::of(0.1))
        .scaled_by(&ghost, Bipolar::of(1.0))]);
    refused.extend([full]);
    assert_eq!(
        s.patch(refused).unwrap_err(),
        tutti_session::PatchError::Undeclared("ghost")
    );
    assert_holds(&mut s, 16, 600.0, "nothing changed");
}

/// **A scaled route's source is a time source.** A route made from a macro and
/// scaled, whose key the patch declares as a follower, is refused with nothing
/// changed: a signal source's depth is never scaled.
#[test]
fn a_scaled_route_from_a_key_declared_a_signal_source_is_refused() {
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    let level = NodeDecl::new("level", LevelConfig::new());
    let kick = NodeDecl::new("kick", BurstConfig::new().from(0).to(2_400));
    let full = ModulatorDecl::macro_("full", Macro(1.0));
    let knob = ModulatorDecl::macro_("half", Macro(0.5));
    let follower = ModulatorDecl::follower("full", common::meter(), &kick);
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([full
        .modulate(level.ends().cutoff(), Bipolar::of(0.2))
        .scaled_by(&knob, Bipolar::of(1.0))]);
    d.extend([follower]);
    d.extend([knob]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d.extend([kick]);
    assert_eq!(
        s.patch(d).unwrap_err(),
        tutti_session::PatchError::NotATimeSource("full")
    );
    assert_holds(&mut s, 16, 600.0, "nothing changed");
}

/// **A scale's polarity is its own target.** From the scene's 600 (scale `0.5`
/// at depth 1, bipolar), a unipolar scale maps the macro's 0.5 to `(0.5 + 1) / 2`
/// = 0.75: `1000 * 0.2 * 0.75` = 150 over the knob, so 650. The route's own
/// polarity is not the scale's: the route's macro at 1 stays 1 under unipolar, so
/// writing it moves nothing. A scale declared unipolar reads 650 from the patch,
/// and a route with no scale has no scale polarity to name.
#[test]
fn a_scales_polarity_shapes_the_scale_not_the_route() {
    let cutoff = crate::common::declared::cutoff();
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 600.0, "the scene");
    let scale = s.scale_polarity_of(&"full", &cutoff).unwrap();
    assert_eq!(s.get(scale).unwrap(), Polarity::Bipolar);
    s.set(scale.to(Polarity::Unipolar)).unwrap();
    assert_eq!(committed(&s.update()), 0, "a polarity is a value: no plan");
    assert_holds(&mut s, 16, 650.0, "a unipolar scale");

    let route = s.polarity_of(&"full", &cutoff).unwrap();
    s.set(route.to(Polarity::Unipolar)).unwrap();
    let _ = s.update();
    assert_holds(&mut s, 16, 650.0, "the route's polarity moves nothing");
    assert_eq!(s.get(scale).unwrap(), Polarity::Unipolar);

    let mut declared = offline_48k();
    declared
        .patch(scaled_by_polarity(Some(1.0), None, Polarity::Unipolar))
        .unwrap();
    settle(&mut declared);
    assert_holds(&mut declared, 16, 650.0, "declared unipolar");

    s.patch(scaled(None, None)).unwrap();
    assert_eq!(
        s.scale_polarity_of(&"full", &cutoff).unwrap_err(),
        tutti_session::ModTargetError::NoScale {
            modulator: "full",
            end: tutti_session::End::Param(
                "level",
                tutti_units::UnitAddr::first(tutti_units::UnitParam::Cutoff)
            )
        }
    );
}

/// **A scale's polarity written by the app stands across a patch that declares
/// it unchanged, and a changed declaration takes its own.** The scene's scale is
/// written unipolar (650); the same patch again leaves it (650); a patch
/// declaring the scale unipolar differs from the bipolar the last one declared,
/// so it is written (650 from the declaration), and one declaring it bipolar
/// again writes that back (600).
#[test]
fn a_scale_polarity_write_stands_across_an_unchanged_patch() {
    let cutoff = crate::common::declared::cutoff();
    let mut s = offline_48k();
    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    let scale = s.scale_polarity_of(&"full", &cutoff).unwrap();
    s.set(scale.to(Polarity::Unipolar)).unwrap();
    let _ = s.update();
    assert_holds(&mut s, 16, 650.0, "written");

    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_holds(
        &mut s,
        16,
        650.0,
        "the write stands over an unchanged patch",
    );
    assert_eq!(s.get(scale).unwrap(), Polarity::Unipolar);

    s.patch(scaled_by_polarity(Some(1.0), None, Polarity::Unipolar))
        .unwrap();
    settle(&mut s);
    assert_holds(&mut s, 16, 650.0, "declared unipolar");

    s.patch(scaled(Some(1.0), None)).unwrap();
    settle(&mut s);
    assert_eq!(
        s.get(scale).unwrap(),
        Polarity::Bipolar,
        "the declaration is its own"
    );
    assert_holds(&mut s, 16, 600.0, "declared bipolar again");
}

// ------------------------------------------------------------- fork --

/// **An export renders a modulated param as live does**, a knob written under
/// its modulation and a knob left as it was built alike. The constraint export by
/// `Editor::fork` rests on: a modulated param's cell is its lane's knob (one
/// writer), and its lane is a graph node, so the fork carries both. A macro at 1
/// by a fifth of `0..10` adds 2: the knob written to 6 reads 8, the one built at 1
/// reads 3, and the two sum on the output to 11, live and exported.
#[cfg(feature = "export")]
#[test]
fn an_export_renders_a_modulated_param_as_live_does() {
    use crate::bounced::{bounced, first_frames};
    use tutti_fixtures::WavePlanes;

    let mut s = offline_48k();
    let written = NodeDecl::new("written", LevelConfig::new().cutoff(Hz::new(1.0)));
    let built = NodeDecl::new("built", LevelConfig::new().cutoff(Hz::new(1.0)));
    let offset = ModulatorDecl::macro_("offset", Macro(1.0));
    let mut d = Parts::default();
    for node in [&written, &built] {
        d.extend([RangeDecl::new(
            node.ends().cutoff(),
            LineRange::new(Hz::new(0.0), Hz::new(10.0)).unwrap(),
        )]);
        d.extend([offset.modulate(node.ends().cutoff(), Bipolar::of(0.2))]);
    }
    d.extend([offset]);
    d.extend([Mention::new("written").connect(MainOutput).unfaded()]);
    d.extend([Mention::new("built").connect(MainOutput).unfaded()]);
    d.extend([written]);
    d.extend([built]);
    s.patch(d).unwrap();
    settle(&mut s);
    let key = s.key::<LevelConfig>(&"written").unwrap();
    s.set(key.cutoff().to(Hz::new(6.0))).unwrap();
    let _ = s.update();

    // Past the lanes' connect declick (256 frames).
    let live = last(&mut s, 4);
    let exported = bounced(&mut s, first_frames(1))
        .expect("every knob is forkable")
        .into_main_output()
        .to_planes();
    assert_eq!(
        live, 11.0,
        "the knobs written and built under their modulation, live"
    );
    assert_eq!(exported[0], [11.0], "and in the export");
}
