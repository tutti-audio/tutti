//! A restart of the output device, at whatever rate it now runs, through a
//! session on `ManualStreamDriver`s standing for the devices: the graph and
//! the transport are re-rated and every scheduled command keeps its wall-clock
//! time, a refused restart keeps playing, a wider device widens the main output, a
//! graph that no longer compiles leaves the stream stopped but recoverable,
//! and a crossfade asked for right after a restart lands at once.
//!
//! The plugin half is `plugin_latency.rs`'s, the MIDI clock's is
//! `device_midi_clock.rs`'s.

use tutti_buffers::{ChannelLayout, ChannelTopology, MaxBlock};
use tutti_engine::{ManualStream, ManualStreamDriver, OutputSpec};
use tutti_graph::ForkByClone;
use tutti_graph::NodeKey;
use tutti_nodes::testing::{Osc, Through};
use tutti_nodes::{LimiterConfig, LimiterControls, LimiterNode};
use tutti_session::{Error, InputPort, LiveSession, MainOutput, OutputPort, Session};
use tutti_timeline::MotionCommand;
use tutti_units::{At, Db, Frame, Hz, SampleRate, Samples};

#[path = "../support/echo_node.rs"]
mod echo_node;

const OLD: f64 = 44_100.0;
const NEW: f64 = 48_000.0;

fn spec_at(rate: f64) -> OutputSpec {
    spec_with(rate, 2)
}

fn spec_with(rate: f64, channels: usize) -> OutputSpec {
    OutputSpec::new(
        SampleRate::of(rate),
        ChannelLayout::try_from(channels).expect("a test width is small"),
        tutti_buffers::SampleFormat::F32,
    )
}

/// A session built at 44.1 kHz on a manual stream: a 1 kHz sine on output 0
/// and, through a lookahead limiter, on output 1, so the dry channel
/// pre-rolls by the limiter's latency.
fn engine() -> (LiveSession, ManualStream, NodeKey, NodeKey) {
    let (driver, stream) = ManualStreamDriver::new();
    let mut s = Session::builder()
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(OLD), driver)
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

/// Render `blocks` device blocks of `frames` on `stream`, an update of the
/// session after each (as a host's frames interleave with its callbacks): the
/// left channel.
fn play(s: &mut LiveSession, stream: &ManualStream, frames: usize, blocks: usize) -> Vec<f32> {
    let mut left = Vec::new();
    for _ in 0..blocks {
        let block = stream
            .render_block(Samples::new(frames))
            .expect("the stream is open");
        left.extend(block.iter().step_by(2));
        let _ = s.update();
    }
    left
}

/// Mean period, in frames, of the rising zero crossings in `x` (interpolated
/// between the two frames that straddle each).
fn period(x: &[f32]) -> f64 {
    let crossings: Vec<f64> = (1..x.len())
        .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
        .map(|i| (i - 1) as f64 + f64::from(x[i - 1] / (x[i - 1] - x[i])))
        .collect();
    assert!(crossings.len() > 10, "a tone to measure");
    (crossings[crossings.len() - 1] - crossings[0]) / (crossings.len() - 1) as f64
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
    let before = play(&mut s, &old, 441, 100);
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

    let mut after = play(&mut s, &new, 480, 1);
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
    after.extend(play(&mut s, &new, 480, 54));
    // One frame of 48 kHz is 1/24 000 of a beat: 1e-9 pins the frame.
    assert!(!s.playhead().playing(), "the stop landed");
    assert!(
        (s.playhead().beat().get() - 3.0).abs() < 1e-9,
        "the stop lands on 1.5 s of wall clock, frame 72 000 (beat 3), not at beat {}",
        s.playhead().beat().get()
    );
    after.extend(play(&mut s, &new, 480, 45));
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

/// **A block past the engine's capacity is refused before the stream stops**:
/// the old device plays on, at the old configuration, and the host gets the
/// graph's reason. The capacity is the engine's (`DEFAULT_BLOCK_CAPACITY`,
/// 8 192 frames). Within it, the same restart goes through.
#[test]
fn a_restart_past_the_block_capacity_is_refused_and_keeps_playing() {
    let (mut s, old, _, _) = engine();
    let (driver, new) = ManualStreamDriver::new();
    let err = s
        .restart_on(
            spec_at(NEW),
            driver,
            Some(MaxBlock::of(Samples::new(16_384))),
            None,
        )
        .expect_err("past the capacity");
    assert!(
        matches!(
            err.error(),
            Error::Reprepare(tutti_graph::CommitError::BlockTooLong {
                max_block: 16_384,
                limit: 8_192
            })
        ),
        "{err}"
    );
    assert!(old.is_open() && !new.is_open(), "the old device plays on");
    assert_eq!(s.device().spec().sample_rate, SampleRate::of(OLD));
    assert_eq!(s.device().spec().sample_rate, SampleRate::of(OLD));
    assert!(play(&mut s, &old, 441, 10).iter().any(|&x| x != 0.0));

    // Within it, the same restart goes through (the widening onto the 5.1
    // device it picks is `a_restart_onto_a_wider_device_widens_the_main_output`'s).
    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(
        spec_with(NEW, 6),
        driver,
        Some(MaxBlock::of(Samples::new(2_048))),
        None,
    )
    .expect("at a block the engine holds");
    assert!(new.is_open());
}

/// **A block longer than a feedback delay is refused before the stream
/// stops**: the old device plays on, and the host gets the graph's own reason,
/// the edge and its delay. A block the delay holds goes through.
#[test]
fn a_restart_to_a_block_past_a_feedback_delay_is_refused_and_keeps_playing() {
    use tutti_graph::{CommitError, CompileError};
    use tutti_session::{Mention, NodeDecl, WireStart};

    const DELAY: usize = 2_048;
    let (mut s, old, _, _) = engine();
    let mono = || echo_node::EchoConfig::new(ChannelLayout::MONO);
    s.patch((
        NodeDecl::new("a", mono()),
        NodeDecl::new("b", mono()),
        Mention::new("a").connect(Mention::new("b")),
        Mention::new("b")
            .connect(Mention::new("a"))
            .feedback(Samples::new(DELAY)),
    ))
    .expect("a loop closed by a feedback wire");
    let _ = s.update();

    let (driver, new) = ManualStreamDriver::new();
    let err = s
        .restart_on(
            spec_at(NEW),
            driver,
            Some(MaxBlock::of(Samples::new(DELAY + 1))),
            None,
        )
        .expect_err("past the delay");
    assert!(
        matches!(
            err.error(),
            Error::Reprepare(CommitError::Compile(CompileError::FeedbackTooShort {
                delay,
                max_block,
                ..
            })) if *delay == Samples::new(DELAY) && *max_block == Samples::new(DELAY + 1)
        ),
        "{err}"
    );
    assert!(old.is_open() && !new.is_open(), "the old device plays on");
    assert_eq!(s.device().spec().sample_rate, SampleRate::of(OLD));
    assert!(play(&mut s, &old, 441, 10).iter().any(|&x| x != 0.0));

    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(
        spec_at(NEW),
        driver,
        Some(MaxBlock::of(Samples::new(DELAY))),
        None,
    )
    .expect("at the delay itself");
    assert!(new.is_open());
}

/// **A restart onto a wider device widens the main output, as the build does; onto a
/// narrower one it keeps it.** Stereo at 44.1 kHz, then a 5.1 device at
/// 48 kHz: the main output stays stereo, the device reports its six, and the
/// audio side renders six device channels from the two. A host that wants the
/// surround channels declares a six-wide main output, and the compensation
/// table, which the committed graph's figures fill, then has an entry per
/// main output channel. Then back onto a stereo device: the main output keeps its six
/// and the engine folds.
#[test]
fn a_restart_onto_a_wider_device_leaves_the_main_output_as_declared() {
    let (mut s, _old, _, _) = engine();
    let _ = s.update();
    assert_eq!(s.graph_ref().outputs(), 2);

    let (driver, surround) = ManualStreamDriver::new();
    s.restart_on(spec_with(NEW, 6), driver, None, None)
        .expect("restarts");
    assert_eq!(
        s.graph_ref().outputs(),
        2,
        "the restart leaves the main output as it was"
    );
    assert_eq!(s.device().spec().channels, ChannelLayout::from(6u16));
    for _ in 0..4 {
        let block = surround
            .render_block(Samples::new(480))
            .expect("the stream is open");
        assert_eq!(block.len(), 480 * 6);
        let _ = s.update();
    }
    assert_eq!(s.compensation().to_vec().len(), 2);

    s.declare_main_output_topology(tutti_buffers::Bed::Surround51.topology())
        .expect("six places on the six-wide device")
        .unfaded();
    for _ in 0..4 {
        surround
            .render_block(Samples::new(480))
            .expect("the stream is open");
        let _ = s.update();
    }
    assert_eq!(
        s.compensation().to_vec().len(),
        6,
        "the committed main output is six wide"
    );

    let (driver, stereo) = ManualStreamDriver::new();
    s.restart_on(spec_at(NEW), driver, None, None)
        .expect("restarts");
    assert_eq!(s.graph_ref().outputs(), 6);
    assert_eq!(s.device().spec().channels, ChannelLayout::STEREO);
    let out = play(&mut s, &stereo, 480, 20);
    assert!(
        (period(&out[4_800..]) - 48.0).abs() < 0.01,
        "the six fold to the stereo device, the sine on the left"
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
    let out = play(&mut s, &back, 441, 20);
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

/// **A crossfade asked for right after a restart lands at once, at the new
/// rate**: the restart's re-prepare finished inside the hook, so the graph is
/// not between its halves and nothing waits. The incoming 2 kHz sine plays at
/// the new rate: 24 frames a cycle.
///
/// The waiting case (a crossfade while a graph re-prepares) is pinned by
/// `graph.rs`'s `a_replace_during_a_re_prepare_lands_on_a_later_update`.
#[test]
fn a_replace_after_the_restart_lands_at_once() {
    use tutti_session::{Mention, NodeDecl, SessionEvent, WireStart as _};
    let (driver, _stream) = ManualStreamDriver::new();
    let mut s = Session::builder()
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(OLD), driver)
        .expect("builds with no device");
    s.patch((
        NodeDecl::new("osc", ForkByClone(Osc::sine(Hz::new(1_000.0)))),
        Mention::new("osc").connect(MainOutput).unfaded(),
    ))
    .expect("patches");
    let _ = s.update();
    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(spec_at(NEW), driver, None, None)
        .expect("restarts");
    let patched = s
        .patch((
            NodeDecl::new("osc", ForkByClone(Osc::sine(Hz::new(2_000.0)))),
            Mention::new("osc").connect(MainOutput).unfaded(),
        ))
        .expect("the replace is accepted");
    assert_eq!(patched.rebuilt, ["osc"]);
    let mut events = s.update();
    let mut out = Vec::new();
    for _ in 0..50 {
        let block = new
            .render_block(Samples::new(480))
            .expect("the stream is open");
        out.extend(block.iter().step_by(2));
        events.extend(s.update());
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionEvent::Replaced { .. })),
        "the replace swapped at once: no deferred swap was reported, {events:?}"
    );
    assert!(
        (period(&out[4_800..]) - 24.0).abs() < 0.01,
        "2 kHz at 48 kHz, measured {}",
        period(&out[4_800..])
    );
}
