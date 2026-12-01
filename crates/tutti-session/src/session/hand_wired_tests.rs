//! A device restart and a clock switch over a session whose graph is wired by
//! hand: a graph that no longer compiles leaves the stream stopped but
//! recoverable, a rate change re-rates the plan and its published latency and
//! compensation, and a refused hook leaves the device placement as it was.
//! The declared patch refuses a graph that does not compile and cannot wire
//! one main output channel apart from the next, so these run over the
//! session's own graph.

#![cfg(feature = "device")]

use tutti_buffers::ChannelTopology;
use tutti_engine::{ManualStream, ManualStreamDriver};
use tutti_graph::{ForkByClone, NodeKey};
use tutti_nodes::testing::{Osc, Through};
use tutti_nodes::{LimiterConfig, LimiterControls, LimiterNode};
use tutti_timeline::MotionCommand;
use tutti_units::{At, Db, Frame, Hz, SampleRate, Samples};

use crate::{Error, InputPort, LiveSession, MainOutput, OutputPort, Session};

#[path = "../../tests/support/device_rig.rs"]
mod device_rig;
use device_rig::{period, play, spec_at, spec_with};

const OLD: f64 = 44_100.0;
const NEW: f64 = 48_000.0;

/// A session built at `rate` on a manual stream: a 1 kHz sine on output 0
/// and, through a lookahead limiter, on output 1, so the dry channel
/// pre-rolls by the limiter's latency.
fn engine_at(rate: f64) -> (LiveSession, ManualStream, NodeKey, NodeKey) {
    let (driver, stream) = ManualStreamDriver::new();
    let mut s = Session::builder()
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(rate), driver)
        .expect("builds with no device");
    let osc = s.graph().add(ForkByClone(Osc::sine(Hz::new(1_000.0))));
    let lim = s.graph().add(LimiterNode::<f32>::from(
        LimiterConfig::new(ChannelTopology::MONO).controls(LimiterControls {
            threshold: Db::new(0.0),
            ceiling: Db::new(0.0),
            ..LimiterControls::DEFAULT
        }),
    ));
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(osc, 0)])
        .unwrap();
    s.graph()
        .set_sources(MainOutput::channel(0), [OutputPort::new(osc, 0)])
        .unwrap();
    s.graph()
        .set_sources(MainOutput::channel(1), [OutputPort::new(lim, 0)])
        .unwrap();
    let _ = s.update();
    (s, stream, osc.erase(), lim.erase())
}

/// [`engine_at`] at the old rate.
fn engine() -> (LiveSession, ManualStream, NodeKey, NodeKey) {
    engine_at(OLD)
}

/// **A restart onto a 48 kHz device re-rates everything.** One second at
/// 44.1 kHz, rolling at 120 BPM with a stop scheduled at `Frame::new(66 150)`
/// (1.5 s at 44.1 kHz); then the restart, and one second on the new device:
///
/// - the 1 kHz sine is 48 frames a cycle, not 44.1 (the graph runs at the
///   device's rate);
/// - the first block on the new device plays: the re-prepare finished in the
///   restart's hook, so there is no silent checked-out block;
/// - the beat carries on from 2.0 without a jump: 2.02 after the first
///   480-frame block;
/// - the stop keeps its wall-clock time: it lands 0.5 s after the restart, on
///   frame 72 000 (beat 3.0 to the frame);
/// - a play scheduled *after* the restart, at 48 kHz frame 84 000, is not
///   rescaled a second time when the engine adopts the rate: it lands on its
///   frame (beat 3.5 half a beat later, to the frame);
/// - the graph's rate, the transport's rate, and the PDC figures (the
///   published total and the dry channel's pre-roll) are the new ones
///   **before the first block**: the limiter's lookahead is a time, so its
///   latency in samples moved, and a disk source seeking in that block
///   pre-rolls by the new figure.
///
/// Not pinned: `Schedule::rescale`
/// ignoring the `mark_rate_change` boundary. The engine adopts the rate (`follow_rate`, rescaling the
/// commands in flight) inside the restart's hook, before the host's thread can
/// send anything, so a command sent "after the mark" cannot be in flight at
/// the rescale on one thread: the play at 84 000 below is asserted to land
/// on its frame, but it would also land there without the boundary.
#[test]
fn a_restart_at_a_new_rate_re_rates_the_graph_and_everything_on_it() {
    let (mut s, old, _, lim) = engine();
    let t = s.transport_handle();
    t.play().expect("room");
    t.schedule(At::Frame(Frame::new(66_150)), MotionCommand::stop_unfaded())
        .expect("room");
    let before = play(|| s.update(), &old, 441, 100);
    assert!(
        (period(&before[4_410..]) - 44.1).abs() < 0.01,
        "1 kHz at 44.1 kHz"
    );
    assert!(
        (s.playhead().beat().get() - 1.98).abs() < 1e-9,
        "one second, less the last block the playhead has not reached"
    );
    let old_latency = s.graph_ref().node_latency(lim).unwrap();
    assert_eq!(s.latency(), old_latency, "the 44.1 kHz figure is published");

    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(spec_at(NEW), driver, None, None)
        .expect("restarts");
    assert!(!old.is_open() && new.is_open(), "on the new device");
    assert_eq!(s.sample_rate(), SampleRate::of(NEW), "the transport's rate");
    // Before the first block: the re-prepare finished inside the hook, and
    // the figures a disk source pre-rolls by are the new rate's.
    let new_latency = s.graph_ref().node_latency(lim).unwrap();
    assert_ne!(new_latency, old_latency, "the lookahead moved in samples");
    assert_eq!(
        s.latency(),
        new_latency,
        "the new figure is published before the first block"
    );
    assert_eq!(
        s.compensation().to_vec().first().copied(),
        Some(new_latency),
        "and the dry channel's pre-roll with it"
    );

    // Sent after the restart, before the first block at the new rate: already
    // in 48 kHz frames (1.75 s of wall clock), so the rate's adoption must
    // leave it where it is.
    t.schedule(At::Frame(Frame::new(84_000)), MotionCommand::Play)
        .expect("room");

    let mut after = play(|| s.update(), &new, 480, 1);
    assert!(
        after.iter().any(|x| x.abs() > 0.5),
        "the first block at the new rate plays the graph, not the silence \
         of a re-prepare with its units out"
    );
    assert!(
        (s.playhead().beat().get() - 2.0).abs() < 1e-9,
        "the first block at the new rate starts at beat 2.0, not at {}",
        s.playhead().beat().get()
    );
    after.extend(play(|| s.update(), &new, 480, 54));
    // One frame of 48 kHz is 1/24 000 of a beat: 1e-9 pins the frame.
    assert!(!s.playhead().playing(), "the stop landed");
    assert!(
        (s.playhead().beat().get() - 3.0).abs() < 1e-9,
        "the stop lands on 1.5 s of wall clock, frame 72 000 (beat 3), not at beat {}",
        s.playhead().beat().get()
    );
    after.extend(play(|| s.update(), &new, 480, 45));
    assert!(s.playhead().playing(), "the later play landed");
    assert!(
        (s.playhead().beat().get() - 3.48).abs() < 1e-9,
        "rolling again from frame 84 000, one block short of beat 3.5, not beat {}",
        s.playhead().beat().get()
    );
    assert!(
        (period(&after[4_800..]) - 48.0).abs() < 0.01,
        "1 kHz at 48 kHz, measured {}",
        period(&after[4_800..])
    );

    let new_latency = s.graph_ref().node_latency(lim).unwrap();
    assert_ne!(new_latency, old_latency, "the lookahead moved in samples");
    assert_eq!(s.latency(), new_latency);
    assert_eq!(
        s.compensation().to_vec().first().copied(),
        Some(new_latency),
        "the dry channel pre-rolls by the new latency"
    );
}

/// **After a hook fails, a restart onto the old device and rate plays again.**
/// The hook fails with the stream stopped (here: an edit the update has not
/// committed feeds the limiter from a node it feeds, so the graph no longer
/// compiles and its re-prepare refuses); the device keeps the old spec and
/// graph rate. Then the wiring is put back, and a restart at 44.1 kHz moves
/// nothing and renders the 1 kHz sine at 44.1 frames a cycle.
#[test]
fn a_restart_after_a_failed_hook_recovers_on_the_old_device() {
    let (mut s, old, osc, lim) = engine();
    let loop_back = s.graph().add(ForkByClone(Through::mono()));
    s.graph()
        .set_sources(InputPort::new(loop_back, 0), [OutputPort::new(lim, 0)])
        .unwrap();
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(loop_back, 0)])
        .unwrap();
    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(spec_at(NEW), driver, None, None)
        .expect_err("the graph no longer compiles");
    assert!(!old.is_open() && !new.is_open(), "left stopped");
    assert_eq!(s.device().spec().sample_rate, SampleRate::of(OLD));
    assert_eq!(s.device().spec().sample_rate, SampleRate::of(OLD));

    // The declared wiring writes the limiter's input back.
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(osc, 0)])
        .unwrap();
    s.remove(loop_back).unwrap();
    let _ = s.update();
    let (driver, back) = ManualStreamDriver::new();
    s.restart_on(spec_at(OLD), driver, None, None)
        .expect("recovers");
    assert!(back.is_open());
    let out = play(|| s.update(), &back, 441, 20);
    assert!(
        (period(&out[4_410..]) - 44.1).abs() < 0.01,
        "plays again at 44.1 kHz"
    );
}

/// **A restart the hook refuses moves nothing of the engine's placement**: the
/// device the session reads is the old one, as it was stated, and the new
/// device's statement was never taken, so the old device is as it was when the
/// stream is restarted onto it.
#[test]
fn a_restart_the_hook_refuses_leaves_the_device_placement_as_it_was() {
    use tutti_buffers::{Bed, Placement};
    let (mut s, _old, _osc, lim) = engine();
    let before = s.output_device().expect("an engine renders it");
    assert_eq!(before.placement, Placement::Default);
    let loop_back = s.graph().add(ForkByClone(Through::mono()));
    s.graph()
        .set_sources(InputPort::new(loop_back, 0), [OutputPort::new(lim, 0)])
        .unwrap();
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(loop_back, 0)])
        .unwrap();
    let (driver, _new) = ManualStreamDriver::new();
    s.restart_on(
        spec_with(NEW, 6),
        driver,
        None,
        Some(Bed::Surround51.topology()),
    )
    .expect_err("the graph no longer compiles");
    assert_eq!(s.output_device(), Some(before), "still the stereo device");
    assert_eq!(
        s.graph_ref().outputs(),
        2,
        "and the main output was not widened for the refused device"
    );
}

/// **A rerate from 48 kHz to 96 kHz keeps the published compensation in
/// step with the plan.** A 1 kHz sine dry on output 0 and through a
/// lookahead limiter on output 1: the dry channel pre-rolls by the
/// limiter's latency, a time, so in samples it doubles with the rate. After
/// the restart, before any block at the new rate, the published table and
/// total are the figures of the plan the audio side holds (the re-prepare's
/// resumed plan), and they are the limiter's new latency.
#[test]
fn a_rerate_keeps_the_published_compensation_in_step_with_the_plan() {
    let (mut s, old, _, lim) = engine_at(48_000.0);
    let _ = s.update();
    old.render_block(Samples::new(480)).expect("open");
    let _ = s.update();

    let in_step = |s: &LiveSession, what: &str| -> Samples {
        let lim = s.graph_ref().node_latency(lim).unwrap();
        assert_eq!(s.latency(), lim, "{what}: the plan compensates the limiter");
        assert_eq!(
            s.compensation().to_vec().first().copied(),
            Some(lim),
            "{what}: dry pre-rolls"
        );
        lim
    };
    let at48 = in_step(&s, "48 kHz");
    assert!(at48 > Samples::new(0), "a lookahead to compensate");

    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(spec_at(96_000.0), driver, None, None)
        .expect("restarts");
    assert!(!old.is_open() && new.is_open(), "on the new device");
    assert_eq!(s.sample_rate(), SampleRate::SR_96K);
    let at96 = in_step(&s, "96 kHz, before the first block");
    assert_eq!(at96, at48 * 2, "the lookahead is a time");

    for _ in 0..4 {
        new.render_block(Samples::new(960)).expect("open");
        let _ = s.update();
    }
    in_step(&s, "96 kHz, after");
}

/// A system-clock session at 48 kHz in blocks of [`BLOCK`].
fn system() -> crate::SystemSession {
    Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .max_block(tutti_buffers::MaxBlock::of(Samples::new(BLOCK)))
        .system_clock()
        .build()
        .expect("a timer thread starts")
}

/// The timer's block, in frames.
const BLOCK: usize = 480;

/// Waits for the timer to have rendered past `than`, updating as a host does.
fn wait_past(s: &mut crate::SystemSession, than: u64) -> u64 {
    tutti_fixtures::wait_until(
        "the timer to render another block",
        tutti_fixtures::HANG_GUARD,
        || {
            let _ = s.update();
            s.playhead().frame().get() > than
        },
    );
    s.playhead().frame().get()
}

/// **A graph that does not compile fails the switch, and the timer starts
/// again**: the failure follows the stop, the card never started, and the
/// session is handed back running on the timer.
#[test]
fn a_graph_that_no_longer_compiles_fails_the_switch_and_the_timer_runs_again() {
    let mut s = system();
    s.play().expect("room");
    let osc = s
        .graph()
        .add(ForkByClone(tutti_nodes::testing::Const::mono(0.1)));
    let lim = s.graph().add(ForkByClone(Through::mono()));
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(osc, 0)])
        .unwrap();
    s.graph()
        .set_sources(MainOutput::channel(0), [OutputPort::new(lim, 0)])
        .unwrap();
    let _ = s.update();
    let before = wait_past(&mut s, 0);
    // An edit not yet committed feeds the node from a node it feeds.
    let loop_back = s.graph().add(ForkByClone(Through::mono()));
    s.graph()
        .set_sources(InputPort::new(loop_back, 0), [OutputPort::new(lim, 0)])
        .unwrap();
    s.graph()
        .set_sources(InputPort::new(lim, 0), [OutputPort::new(loop_back, 0)])
        .unwrap();
    let (driver, stream) = ManualStreamDriver::new();
    let err = s
        .into_device_on(spec_at(48_000.0), driver)
        .expect_err("the graph no longer compiles");
    assert!(
        matches!(err.error().error(), Error::Reprepare(_) | Error::Output(_)),
        "{}",
        err.error()
    );
    assert!(!stream.is_open(), "the card never started");
    let mut s = err.into_session();
    assert_eq!(s.stream_spec().sample_rate, SampleRate::SR_48K);
    assert_eq!(
        s.stream_spec().quantum,
        Some(tutti_engine::OutputQuantum::of(BLOCK))
    );
    wait_past(&mut s, before);
}
