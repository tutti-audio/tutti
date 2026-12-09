//! A following input: its node holds a target fill in the ring against a producer whose
//! clock is not the graph's, the ring it needs is refused when shallow, and a restart
//! reopens it as a following input. Device-free, over a test's own capture.

use std::any::Any;
use std::sync::Arc;

use tutti_buffers::{ChannelLayout, Interleaved, MaxBlock};
use tutti_cpal::MicConfig;
use tutti_dsp::LoopBandwidth;
use tutti_engine::{ManualStream, ManualStreamDriver, OutputSpec};
use tutti_graph::{InletNode, InletRing, ReaderGone, TapWriter};
use tutti_nodes::{InletFollowConfig, InletFollowNode};
use tutti_rt::Mutex;
use tutti_session::{
    DeviceEvent, Error, InletError, InputConfig, InputDecl, InputFollowConfig, InputOpener,
    KeyError, LIVE_MAX_BLOCK, LiveSession, MainOutput, Mention, OpenedInput, PatchError, Phase,
    PhaseCx, Rerate, Session, SessionEvent, Wires,
};
use tutti_units::{Losses, SampleRate, Samples, Seconds};

const BLOCK: usize = 64;
/// 10 ms at 48 kHz.
const TARGET: Seconds = Seconds::new(0.01);
const TARGET_FRAMES: usize = 480;

/// The depth of every ring the capture opens, and the writer of each.
struct Capture {
    capacity: Samples,
    writers: Vec<TapWriter>,
}

#[derive(Clone)]
struct Opener(Arc<Mutex<Capture>>);

impl std::fmt::Debug for Opener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opener")
    }
}

impl InputOpener for Opener {
    fn open(&mut self, _: &MicConfig, rate: SampleRate) -> tutti_cpal::Result<OpenedInput> {
        let mut capture = self.0.lock();
        let (ring, writer) = InletRing::pair(ChannelLayout::STEREO, capture.capacity, rate);
        capture.writers.push(writer);
        Ok(OpenedInput {
            ring,
            keep: Box::new(()) as Box<dyn Any + Send>,
            lead: Samples::ZERO,
        })
    }
}

impl InputOpener<f64> for Opener {
    fn open(&mut self, _: &MicConfig, _: SampleRate) -> tutti_cpal::Result<OpenedInput<f64>> {
        Err(tutti_cpal::DeviceError::InvalidConfig(
            "this capture serves one sample width only".into(),
        ))
    }
}

fn spec_at(rate: f64) -> OutputSpec {
    OutputSpec::new(
        SampleRate::of(rate),
        ChannelLayout::STEREO,
        tutti_buffers::SampleFormat::F32,
    )
}

fn live(capacity: Samples) -> (LiveSession, ManualStream, Arc<Mutex<Capture>>) {
    let capture = Arc::new(Mutex::new(Capture {
        capacity,
        writers: Vec::new(),
    }));
    let (driver, stream) = ManualStreamDriver::new();
    let session = Session::builder()
        .input_opener(Opener(Arc::clone(&capture)))
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(48_000.0), driver)
        .expect("builds with no device");
    (session, stream, capture)
}

/// The frames a following input holds at `target` and a ring needs for it at the graph's
/// largest block: the figure the refusal names.
fn need() -> Samples {
    InletFollowConfig::<f32>::ring_need(
        ChannelLayout::STEREO,
        Samples::new(TARGET_FRAMES),
        LIVE_MAX_BLOCK,
    )
}

fn follow() -> InputFollowConfig {
    InputFollowConfig::new(InputConfig::default(), TARGET)
}

/// Declares a following input under "in", its node wired to the main output.
fn declare(session: &mut LiveSession, config: InputFollowConfig) {
    let capture = session.open_input(config).expect("opens");
    session
        .patch((
            InputDecl::new("in", capture),
            Mention::new("in").connect(MainOutput).unfaded(),
        ))
        .expect("declares");
}

fn push(capture: &Mutex<Capture>, writer: usize, frames: usize) {
    let silence = vec![0.0f32; frames * 2];
    let _ = capture.lock().writers[writer]
        .push_interleaved(Interleaved::new(&silence, ChannelLayout::STEREO).unwrap());
}

fn block(session: &mut LiveSession, stream: &ManualStream) -> Vec<f32> {
    let _ = session.update();
    stream
        .render_block(Samples::new(BLOCK))
        .expect("the stream is open")
}

fn poll(session: &mut LiveSession) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    session.run_phase(
        Phase::Poll,
        PhaseCx::at(tutti_platform::Instant::now()),
        &mut out,
    );
    out
}

/// **The fill settles at the target against a producer 1000 ppm fast or slow, and the
/// ring never runs dry.** The loop settles within `8 / w` of its start (61 000 frames at
/// the widest bandwidth, a thousand blocks of 64) and holds the fill within 8 frames of
/// the target (`FillController`'s model) over the thousand blocks after.
#[test]
fn a_following_input_holds_its_fill_against_a_drifting_producer() {
    for ppm in [1000.0, -1000.0] {
        let (mut session, stream, capture) = live(Samples::new(8192));
        declare(&mut session, follow().bandwidth(LoopBandwidth::MAX));
        let produced = |k: usize| ((k * BLOCK) as f64 * (1.0 + ppm * 1e-6)).floor() as usize;
        push(&capture, 0, TARGET_FRAMES - BLOCK);
        let (settle, window) = (1500, 1000);
        let mut underruns = Losses::NONE;
        let mut widest = 0;
        for k in 0..settle + window {
            push(&capture, 0, produced(k + 1) - produced(k));
            block(&mut session, &stream);
            let controls = session.input_follow(&"in").expect("a following input");
            if k == settle {
                underruns = controls.underruns();
            }
            if k >= settle {
                widest = widest.max(controls.fill().get().abs_diff(TARGET_FRAMES));
            }
        }
        assert!(widest <= 8, "{ppm} ppm: the fill strays {widest} frames");
        let after = session.input_follow(&"in").unwrap().underruns();
        assert_eq!(
            after, underruns,
            "{ppm} ppm: the ring ran dry after settling"
        );
    }
}

/// **A ring exactly as deep as the node needs opens; one frame less is refused with the
/// figures.** The need is the fill, a block of 1024 read at the fastest ratio (1.05, so
/// 1075 to 1077 frames) and the resampler's 32.
#[test]
fn a_ring_shallower_than_the_node_needs_is_refused_naming_both_figures() {
    let need = need();
    let read = need.get() - TARGET_FRAMES - 32;
    assert!((1075..=1077).contains(&read), "a block reads {read} frames");

    let (mut session, ..) = live(need);
    session
        .open_input(follow())
        .expect("a ring of the need opens");

    let have = Samples::new(need.get() - 1);
    let (mut session, ..) = live(have);
    let refused = session.open_input(follow()).map(drop);
    assert!(
        matches!(
            refused,
            Err(Error::Inlet(InletError::RingTooShort { need: n, have: h })) if n == need && h == have
        ),
        "{refused:?}"
    );
}

/// **A restart onto another rate reopens a following input as a following input**: the
/// same key, its readings the new node's (a fresh node reads the frames pushed to its
/// ring as its fill).
#[test]
fn a_restart_reopens_a_following_input_as_a_following_input() {
    let (mut session, _stream, capture) = live(Samples::new(8192));
    declare(&mut session, follow());
    let before = session.input::<InletFollowNode<f32>>(&"in").unwrap();

    let (driver, stream) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, Rerate::new())
        .expect("restarts");
    assert_eq!(
        session.input::<InletFollowNode<f32>>(&"in").unwrap(),
        before
    );
    push(&capture, 1, 100);
    block(&mut session, &stream);
    assert_eq!(
        session.input_follow(&"in").unwrap().fill(),
        Samples::new(100)
    );
}

/// **A restart that raises the block past what the ring holds reports the refusal and
/// leaves the input silent**: the new ring is dropped, so a producer pushing into it
/// reaches nothing, and the node still in the graph reads the old ring, which is empty.
#[test]
fn a_restart_raising_the_block_past_the_ring_reports_it_and_leaves_the_input_silent() {
    let (mut session, _stream, capture) = live(need());
    declare(&mut session, follow());
    let (driver, stream) = ManualStreamDriver::new();
    let raised = MaxBlock::of(Samples::new(4096));
    session
        .restart_on(spec_at(48_000.0), driver, Rerate::new().max_block(raised))
        .expect("restarts");
    let events = poll(&mut session);
    let failed = events.iter().find_map(|event| match event {
        SessionEvent::Device(DeviceEvent::InputReopenFailed { input, error }) => {
            Some((input, error))
        }
        _ => None,
    });
    let (input, error) = failed.unwrap_or_else(|| panic!("no InputReopenFailed in {events:?}"));
    assert_eq!(*input, "in");
    // 4096 frames at the fastest ratio read 4300 to 4303, with the fill and the latency.
    let read = match error {
        Error::Inlet(InletError::RingTooShort { need, have }) => {
            assert_eq!(*have, capture.lock().capacity);
            need.get() - TARGET_FRAMES - 32
        }
        other => panic!("{other:?}"),
    };
    assert!((4300..=4303).contains(&read), "a block reads {read} frames");
    // The refused ring is gone: nothing a producer pushes reaches the graph.
    let loud = vec![0.5f32; 100 * 2];
    let pushed = {
        let mut capture = capture.lock();
        let refused = capture
            .writers
            .last_mut()
            .expect("a refused ring was opened");
        refused.push_interleaved(Interleaved::new(&loud, ChannelLayout::STEREO).unwrap())
    };
    assert!(matches!(pushed, Err(ReaderGone)), "{pushed:?}");
    let out = block(&mut session, &stream);
    assert!(out.iter().all(|&sample| sample == 0.0));
}

/// **A following capture opened before a restart that raises the block past its ring is
/// refused when declared, naming its key and both figures**: the ring was deep enough
/// when it opened, and a patch never puts a node over one that is not.
#[test]
fn a_capture_opened_before_a_restart_raising_the_block_is_refused_when_declared() {
    let (mut session, ..) = live(need());
    let capture = session.open_input(follow()).expect("opens");
    let (driver, _stream) = ManualStreamDriver::new();
    let raised = MaxBlock::of(Samples::new(4096));
    session
        .restart_on(spec_at(48_000.0), driver, Rerate::new().max_block(raised))
        .expect("restarts");
    let refused = session.patch(InputDecl::new("in", capture)).map(drop);
    assert!(
        matches!(
            refused,
            Err(PatchError::CaptureRing { key: "in", have, need: n }) if have == need() && n > have
        ),
        "{refused:?}"
    );
}

/// **Asking for the other node than the one declared is refused by name.**
#[test]
fn an_input_of_the_other_kind_is_refused_as_another_kind_of_node() {
    let (mut session, ..) = live(Samples::new(8192));
    declare(&mut session, follow());
    assert!(matches!(
        session.input::<InletNode>(&"in"),
        Err(KeyError::OtherKind("in"))
    ));
    assert!(session.input::<InletFollowNode<f32>>(&"in").is_ok());
}
