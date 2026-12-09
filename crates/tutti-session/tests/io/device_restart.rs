//! A restart of the output device, at whatever rate it now runs, through a
//! session on `ManualStreamDriver`s standing for the devices: the graph and
//! the transport are re-rated and every scheduled command keeps its wall-clock
//! time, a refused restart keeps playing, a wider device widens the main output,
//! and a crossfade asked for right after a restart lands at once.
//!
//! The plugin half is `plugin_latency.rs`'s, the MIDI clock's is
//! `device_midi_clock.rs`'s.

use crate::declared::to_main;
use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_engine::{ManualStream, ManualStreamDriver};
use tutti_graph_node::ForkByClone;
use tutti_nodes::testing::Osc;
use tutti_session::{
    Error, FeedbackWires, LiveSession, MainOutput, Rerate, Session, Target as _, Wires,
};
use tutti_units::{Hz, SampleRate, Samples};

#[path = "../support/device_rig.rs"]
mod device_rig;
use device_rig::{period, play, spec_at, spec_with};
#[path = "../support/echo_node.rs"]
mod echo_node;

const OLD: f64 = 44_100.0;
const NEW: f64 = 48_000.0;

/// A session built at 44.1 kHz on a manual stream, a 1 kHz sine on the main output.
fn engine() -> (LiveSession, ManualStream) {
    let (driver, stream) = ManualStreamDriver::new();
    let mut s = Session::builder()
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(OLD), driver)
        .expect("builds with no device");
    to_main(&mut s, "osc", Osc::sine(Hz::new(1_000.0)));
    let _ = s.update();
    (s, stream)
}

/// **A block past the engine's capacity is refused before the stream stops**:
/// the old device plays on, at the old configuration, and the host gets the
/// graph's reason. The capacity is the engine's (`DEFAULT_BLOCK_CAPACITY`,
/// 8 192 frames). Within it, the same restart goes through.
#[test]
fn a_restart_past_the_block_capacity_is_refused_and_keeps_playing() {
    let (mut s, old) = engine();
    let (driver, new) = ManualStreamDriver::new();
    let err = s
        .restart_on(
            spec_at(NEW),
            driver,
            Rerate::new().max_block(MaxBlock::of(Samples::new(16_384))),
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
    assert!(play(|| s.update(), &old, 441, 10).iter().any(|&x| x != 0.0));

    // Within it, the same restart goes through (the widening onto the 5.1
    // device it picks is `a_restart_onto_a_wider_device_widens_the_main_output`'s).
    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(
        spec_with(NEW, 6),
        driver,
        Rerate::new().max_block(MaxBlock::of(Samples::new(2_048))),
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
    use tutti_session::{Mention, NodeDecl};

    const DELAY: usize = 2_048;
    let (mut s, old) = engine();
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
            Rerate::new().max_block(MaxBlock::of(Samples::new(DELAY + 1))),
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
    assert!(play(|| s.update(), &old, 441, 10).iter().any(|&x| x != 0.0));

    let (driver, new) = ManualStreamDriver::new();
    s.restart_on(
        spec_at(NEW),
        driver,
        Rerate::new().max_block(MaxBlock::of(Samples::new(DELAY))),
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
    let (mut s, _old) = engine();
    let _ = s.update();
    assert_eq!(s.main_output_topology().width(), ChannelLayout::STEREO);

    let (driver, surround) = ManualStreamDriver::new();
    s.restart_on(spec_with(NEW, 6), driver, Rerate::new())
        .expect("restarts");
    assert_eq!(
        s.main_output_topology().width(),
        ChannelLayout::STEREO,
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
    s.restart_on(spec_at(NEW), driver, Rerate::new())
        .expect("restarts");
    assert_eq!(s.main_output_topology().width(), ChannelLayout::from(6u16));
    assert_eq!(s.device().spec().channels, ChannelLayout::STEREO);
    let out = play(|| s.update(), &stereo, 480, 20);
    assert!(
        (period(&out[4_800..]) - 48.0).abs() < 0.01,
        "the six fold to the stereo device, the sine on the left"
    );
}

/// **A strip's cell past a narrower device keeps its value**: the write past
/// the device is refused at the call, the cell is not read there, and the wider
/// device the session goes back to reads what the cell kept.
#[test]
fn a_strip_past_a_narrower_device_keeps_its_value() {
    let (mut s, _old) = engine();
    let four = tutti_buffers::ChannelIndex::of(4);
    s.set(s.output(four).mute().to(true)).unwrap_err();
    let (driver, _six) = ManualStreamDriver::new();
    s.restart_on(spec_with(NEW, 6), driver, Rerate::new())
        .expect("restarts");
    s.set(s.output(four).mute().to(true)).unwrap();
    let (driver, _stereo) = ManualStreamDriver::new();
    s.restart_on(spec_at(NEW), driver, Rerate::new())
        .expect("restarts");
    assert!(
        s.set(s.output(four).mute().to(false)).is_err(),
        "refused past the stereo device"
    );
    assert!(s.get(s.output(four).mute()).unwrap(), "the cell kept it");
    let (driver, _six) = ManualStreamDriver::new();
    s.restart_on(spec_with(NEW, 6), driver, Rerate::new())
        .expect("restarts");
    assert!(s.get(s.output(four).mute()).unwrap());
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
    use tutti_session::{Mention, NodeDecl, SessionEvent};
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
    s.restart_on(spec_at(NEW), driver, Rerate::new())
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
