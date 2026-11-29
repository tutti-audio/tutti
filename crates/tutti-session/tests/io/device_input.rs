//! The inputs a session declares, and what a restart does to them: reopened at
//! the new rate into the same node, with a failure reported typed. Device-free:
//! the session's inputs open through a test's own capture
//! (`SessionBuilder::input_opener`) and its output on a `ManualStreamDriver`.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;
use tutti_buffers::{Interleaved, InterleavedMut};
use tutti_rt::Mutex;

use tutti_buffers::ChannelLayout;
use tutti_cpal::MicConfig;
use tutti_engine::{ManualStream, ManualStreamDriver, OutputSpec, StreamLatency};
use tutti_graph::{InletRing, TapAlign, TapOptions, TapWriter};
use tutti_session::{
    DeviceEvent, Error, Input, InputConfig, InputDecl, InputOpener, KeyError, LiveSession,
    MainOutput, Mention, OpenedInput, PatchError, Phase, PhaseCx, Session, SessionEvent, WireStart,
};
use tutti_units::{SampleRate, Samples};

fn spec_at(rate: f64) -> OutputSpec {
    OutputSpec::new(
        SampleRate::of(rate),
        ChannelLayout::STEREO,
        tutti_buffers::SampleFormat::F32,
    )
}

/// What the test's capture did, in order, and the handles it gave out.
#[derive(Default)]
struct Record {
    /// `open(rate)`, `closed` (a stream's owner dropped), in order.
    log: Vec<String>,
    /// The writer of each ring opened: the "capture callback" of each.
    writers: Vec<TapWriter>,
    /// The configs the opens were asked for.
    configs: Vec<MicConfig>,
    /// The latency cell the opens were handed.
    latency: Option<Arc<StreamLatency>>,
    /// Opens from this one on fail (`None`: none does).
    fail_from: Option<usize>,
}

/// Dropping it is the capture stream closing.
struct Stream(Arc<Mutex<Record>>);

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.lock().log.push("closed".into());
    }
}

#[derive(Debug)]
struct Capture(Arc<Mutex<Record>>);

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Record")
    }
}

impl InputOpener for Capture {
    fn open(&mut self, config: &MicConfig, rate: SampleRate) -> tutti_cpal::Result<OpenedInput> {
        let mut rec = self.0.lock();
        let n = rec.writers.len();
        rec.log.push(format!("open {}", rate.get()));
        if rec.fail_from.is_some_and(|from| n >= from) {
            return Err(tutti_cpal::DeviceError::InvalidDevice("unplugged".into()));
        }
        let (ring, writer) = InletRing::pair(ChannelLayout::STEREO, Samples::new(256), rate);
        rec.writers.push(writer);
        rec.configs.push(config.clone());
        rec.latency = config.latency.clone();
        Ok(OpenedInput {
            ring,
            keep: Box::new(Stream(Arc::clone(&self.0))) as Box<dyn Any + Send>,
            lead: Samples::new(0),
        })
    }
}

/// The test's capture captures at one width and refuses the other, as a capture device
/// refuses a format it cannot give.
impl InputOpener<f64> for Capture {
    fn open(&mut self, _: &MicConfig, _: SampleRate) -> tutti_cpal::Result<OpenedInput<f64>> {
        Err(tutti_cpal::DeviceError::InvalidConfig(
            "this capture serves one sample width only".into(),
        ))
    }
}

/// A live session at 48 kHz whose inputs open through the test's capture.
fn live(record: &Arc<Mutex<Record>>) -> (LiveSession, ManualStream) {
    let (driver, stream) = ManualStreamDriver::new();
    let live = Session::builder()
        .input_opener(Capture(Arc::clone(record)))
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec_at(48_000.0), driver)
        .expect("builds with no device");
    (live, stream)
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

/// Opens an input and declares it under `key`, its node wired to the main
/// output when `monitored`.
fn declare(
    session: &mut LiveSession,
    config: InputConfig,
    key: &'static str,
    monitored: bool,
) -> Input {
    let capture = session.open_input(config).expect("opens");
    let wire = monitored.then(|| Mention::new(key).connect(MainOutput).unfaded());
    session
        .patch((InputDecl::new(key, capture), wire))
        .expect("declares");
    session.input(&key).expect("declared")
}

/// One block rendered, its first stereo frame.
fn first_frame(session: &mut LiveSession, stream: &ManualStream) -> [f32; 2] {
    let _ = session.update();
    let block = stream
        .render_block(Samples::new(16))
        .expect("the stream is open");
    [block[0], block[1]]
}

/// **A restart onto another rate reopens a declared input at that rate into the
/// same node.** The input is monitored (wired to the main output); after a restart from
/// 48 kHz to 44.1 kHz the capture was closed first, opened again at 44.1 kHz,
/// and what its new callback pushes is heard through the node the host holds,
/// which was never rewired. The old ring is no longer read.
#[test]
fn a_restart_reopens_a_declared_input_into_the_same_node() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, stream) = live(&record);
    let mut session = live;

    let input = declare(
        &mut session,
        InputConfig::default().channels(&[0, 1]),
        "in",
        true,
    );
    // The wire as the host declared it; the render below needs it in force.
    let wired = session.graph_ref().sources(MainOutput::channel(0)).unwrap();
    assert_eq!(wired.len(), 1, "monitored");

    let block = [0.25, -0.25].repeat(16);
    let mut rec = record.lock();
    let view = Interleaved::new(&block, ChannelLayout::STEREO).unwrap();
    rec.writers[0]
        .push_interleaved(view)
        .expect("the reader is held");
    drop(rec);
    assert_eq!(first_frame(&mut session, &stream), [0.25, -0.25]);

    let (driver, new) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, None, None)
        .expect("restarts");
    assert_eq!(
        record.lock().log,
        ["open 48000", "closed", "open 44100"],
        "the old capture closed before the new one opened, at the new rate"
    );
    assert_eq!(
        record.lock().configs[1].inputs,
        Some(vec![0, 1]),
        "the same config"
    );

    // The same node, the same wire: nothing was done to the graph but the swap.
    assert_eq!(
        session.graph_ref().sources(MainOutput::channel(0)).unwrap(),
        wired
    );
    {
        let mut rec = record.lock();
        rec.writers[0]
            .push_interleaved(
                Interleaved::new(&[0.9, 0.9].repeat(16), ChannelLayout::STEREO).unwrap(),
            )
            .expect("the reader is held");
        rec.writers[1]
            .push_interleaved(
                Interleaved::new(&[0.5, -0.5].repeat(16), ChannelLayout::STEREO).unwrap(),
            )
            .expect("the reader is held");
    }
    // The swap crossfades in over 10 ms; give it its blocks.
    let mut last = [0.0; 2];
    for _ in 0..64 {
        last = first_frame(&mut session, &new);
        let block = [0.5, -0.5].repeat(16);
        let mut rec = record.lock();
        let view = Interleaved::new(&block, ChannelLayout::STEREO).unwrap();
        rec.writers[1]
            .push_interleaved(view)
            .expect("the reader is held");
    }
    assert_eq!(
        last,
        [0.5, -0.5],
        "the new capture is heard, the old is not"
    );
    let _ = input;
}

/// **A tap on a monitored input's node reads exactly the frames the capture
/// pushed**, in order and at the capture's width: recording a monitored input
/// is a raw tap on [`Input::node`](tutti_session::Input::node), beside the wire
/// that monitors it. Frames the capture had not yet pushed read as silence.
#[test]
fn a_tap_on_a_monitored_input_reads_the_captured_frames() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (mut session, stream) = live(&record);
    let input = declare(&mut session, InputConfig::default(), "in", true);
    let ports = [input.node().output(0), input.node().output(1)];
    let mut tap = session
        .graph()
        .taps()
        .open_ports(
            &ports,
            TapOptions::new(Samples::new(256)).align(TapAlign::Raw),
        )
        .expect("the input's node exists");

    // Ten distinct stereo frames, pushed in two pieces.
    let pushed: Vec<f32> = (0..10)
        .flat_map(|f| [f as f32 + 1.0, -(f as f32) - 1.0])
        .collect();
    {
        let mut rec = record.lock();
        for piece in pushed.chunks(2 * 5) {
            rec.writers[0]
                .push_interleaved(Interleaved::new(piece, ChannelLayout::STEREO).unwrap())
                .expect("the reader is held");
        }
    }
    let _ = session.update();
    stream
        .render_block(Samples::new(16))
        .expect("the stream is open");

    let mut got = vec![f32::NAN; 16 * 2];
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, tap.layout()).unwrap())
            .unwrap(),
        Samples::new(16)
    );
    assert_eq!(got[..20], pushed[..], "the ten pushed frames, in order");
    assert!(
        got[20..].iter().all(|&v| v == 0.0),
        "the six frames the capture had not pushed are silence"
    );
}

/// **An input the restart cannot reopen is reported, typed, and the restart
/// still succeeds.** The device is gone at the second open: the next update
/// carries `DeviceEvent::InputReopenFailed` with the capture's own error.
#[test]
fn an_input_that_cannot_be_reopened_is_reported_with_its_error() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, _stream) = live(&record);
    let mut session = live;
    let input = declare(&mut session, InputConfig::default(), "in", false);
    record.lock().fail_from = Some(1);

    let (driver, _new) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, None, None)
        .expect("the output restarts whatever the input does");

    let events = poll(&mut session);
    let failed = events
        .iter()
        .find_map(|e| match e {
            SessionEvent::Device(DeviceEvent::InputReopenFailed { input, error }) => {
                Some((input, error))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no InputReopenFailed in {events:?}"));
    assert_eq!(*failed.0, input.node().erase());
    assert!(
        matches!(failed.1, Error::Device(tutti_cpal::DeviceError::InvalidDevice(why)) if why == "unplugged"),
        "{:?}",
        failed.1
    );
}

/// **A restart that fails reaches `update()` as a device event whose source is
/// the typed error**, not a string: here the graph refuses a block past the
/// engine's capacity, and the event's error chain ends at that `CommitError`.
#[test]
fn a_failed_restart_is_a_device_event_with_the_typed_error_as_its_source() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, _stream) = live(&record);
    let mut session = live;
    let (driver, _new) = ManualStreamDriver::new();
    let refused = session.restart_on(
        spec_at(96_000.0),
        driver,
        Some(tutti_buffers::MaxBlock::of(Samples::new(16_384))),
        None,
    );
    assert!(refused.is_err());

    let events = poll(&mut session);
    let Some(SessionEvent::Device(DeviceEvent::RestartFailed(e))) = events
        .iter()
        .find(|e| matches!(e, SessionEvent::Device(DeviceEvent::RestartFailed(_))))
    else {
        panic!("no RestartFailed in {events:?}");
    };
    let source = std::error::Error::source(e).expect("the event has a source");
    let session_error = source
        .downcast_ref::<Error>()
        .expect("the source is the session's Error");
    assert!(
        matches!(
            session_error,
            Error::Reprepare(tutti_graph::CommitError::BlockTooLong { .. })
        ),
        "{session_error:?}"
    );
}

/// **`Device::latency` is the stream's own timestamps in frames at the graph's
/// rate**: output 10 ms at 48 kHz is 480 frames and input 5 ms is 240, each
/// `None` before its stream has reported (not zero), and after a restart to
/// 44.1 kHz both are `None` again until the new streams report, 10 ms then
/// being 441 frames.
#[test]
fn device_latency_is_the_reported_delay_in_frames_and_none_before_a_report() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, stream) = live(&record);
    let mut session = live;
    let _input = declare(&mut session, InputConfig::default(), "in", false);

    let none = session.device().latency();
    assert_eq!((none.input, none.output), (None, None), "nothing reported");

    stream
        .render_block_delayed(Samples::new(64), Duration::from_millis(10))
        .expect("open");
    let cell = record.lock().latency.clone().expect("handed a cell");
    cell.record(Some(Duration::from_millis(5)));
    let l = session.device().latency();
    assert_eq!(l.output, Some(Samples::new(480)));
    assert_eq!(l.input, Some(Samples::new(240)));

    let (driver, new) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, None, None)
        .expect("restarts");
    let after = session.device().latency();
    assert_eq!(
        (after.input, after.output),
        (None, None),
        "the new streams have reported nothing"
    );
    new.render_block_delayed(Samples::new(64), Duration::from_millis(10))
        .expect("open");
    assert_eq!(session.device().latency().output, Some(Samples::new(441)));
}

/// **Removing an input's node closes its capture and forgets it**: the
/// stream's owner is dropped, and a restart does not reopen it.
#[test]
fn removing_an_inputs_node_closes_the_capture_and_a_restart_does_not_reopen_it() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, _stream) = live(&record);
    let mut session = live;
    declare(&mut session, InputConfig::default(), "in", false);
    session
        .patch(Vec::<InputDecl<&'static str>>::new())
        .expect("a patch without the input removes it");
    for _ in 0..4 {
        let _ = session.update();
    }
    let log = record.lock().log.clone();
    assert_eq!(log, ["open 48000", "closed"], "the capture closed");

    let (driver, _new) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, None, None)
        .expect("restarts");
    let log = record.lock().log.clone();
    assert_eq!(
        log,
        ["open 48000", "closed"],
        "a restart does not reopen a removed input"
    );
}

/// **A switch to the timer ends the captures**: each input the session held is
/// closed (the capture stream drops) and reported once as
/// `DeviceEvent::InputClosed`; the input's node stays in the graph.
#[test]
fn a_switch_to_the_timer_ends_every_capture_and_reports_each_once() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (live, _stream) = live(&record);
    let mut session = live;
    let first = session
        .open_input(InputConfig::default().channels(&[0, 1]))
        .expect("opens");
    let second = session.open_input(InputConfig::default()).expect("opens");
    session
        .patch((
            InputDecl::new("first", first),
            InputDecl::new("second", second),
        ))
        .expect("declares");
    let first = session.input(&"first").expect("declared");
    let second = session.input(&"second").expect("declared");
    let mut system = session
        .into_system_clock()
        .unwrap_or_else(|e| panic!("switches: {}", e.error()));
    assert_eq!(
        record.lock().log,
        ["open 48000", "open 48000", "closed", "closed"],
        "both capture streams dropped"
    );
    let events = system.update();
    let closed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Device(DeviceEvent::InputClosed { input }) => Some(*input),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        [first.node().erase(), second.node().erase()],
        "{events:?}"
    );
    let again = system.update();
    assert!(
        !again
            .iter()
            .any(|e| matches!(e, SessionEvent::Device(DeviceEvent::InputClosed { .. }))),
        "reported once"
    );
    assert!(system.graph_ref().contains(first.node()), "the node stays");
}

/// **A capture that serves one width refuses a session of the other at the call
/// that opens the input.** An `f32` capture on an `f64` device session: the
/// build succeeds and `open_input` returns the capture's own refusal, with no
/// writer handed out.
#[test]
fn a_capture_refusing_the_sessions_width_fails_the_open_input_call() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (driver, _stream): (_, ManualStream<f64>) = ManualStreamDriver::<f64>::new();
    let spec = OutputSpec::new(
        SampleRate::SR_48K,
        ChannelLayout::STEREO,
        tutti_buffers::SampleFormat::F64,
    );
    let mut session = Session::builder()
        .float::<f64>()
        .input_opener(Capture(Arc::clone(&record)))
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec, driver)
        .expect("builds with no device");

    let refused = session.open_input(InputConfig::default());

    assert!(
        matches!(
            refused,
            Err(Error::Device(tutti_cpal::DeviceError::InvalidConfig(_)))
        ),
        "{refused:?}"
    );
    assert!(record.lock().writers.is_empty());
}

/// **One capture declared under two keys in one patch is refused, naming the
/// second key, and nothing changes**: the ring goes to one node only.
#[test]
fn a_capture_declared_under_two_keys_is_refused_and_changes_nothing() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (mut session, _stream) = live(&record);
    let capture = session.open_input(InputConfig::default()).expect("opens");
    let refused = session.patch((
        InputDecl::new("a", capture.clone()),
        InputDecl::new("b", capture),
    ));
    assert_eq!(refused.map(drop), Err(PatchError::SpentCapture("b")));
    assert!(matches!(
        session.input(&"a"),
        Err(KeyError::Undeclared("a"))
    ));
    assert!(matches!(
        session.input(&"b"),
        Err(KeyError::Undeclared("b"))
    ));
}

/// **A capture a key keeps across patches is accepted each time and stays
/// live**: the second patch declares the same capture under the same key, takes
/// nothing, and the input still renders what its ring is fed.
#[test]
fn a_capture_kept_under_its_key_is_accepted_again_and_stays_live() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (mut session, stream) = live(&record);
    let capture = session.open_input(InputConfig::default()).expect("opens");
    let declare = |session: &mut LiveSession| {
        let wire = Mention::new("in").connect(MainOutput).unfaded();
        session
            .patch((InputDecl::new("in", capture.clone()), wire))
            .expect("declares")
    };
    declare(&mut session);
    let patched = declare(&mut session);
    assert!(
        patched.rebuilt.is_empty() && patched.readded.is_empty(),
        "{patched:?}"
    );
    let block = [0.25, -0.25].repeat(16);
    record.lock().writers[0]
        .push_interleaved(Interleaved::new(&block, ChannelLayout::STEREO).unwrap())
        .expect("the reader is held");
    assert_eq!(first_frame(&mut session, &stream), [0.25, -0.25]);
}

/// **A capture whose key a patch removed is spent**: declaring it again under
/// that key is refused, and it is opened again to be declared again.
#[test]
fn a_capture_whose_key_was_removed_cannot_be_declared_again() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (mut session, _stream) = live(&record);
    let capture = session.open_input(InputConfig::default()).expect("opens");
    session
        .patch(InputDecl::new("in", capture.clone()))
        .expect("declares");
    session
        .patch(Vec::<InputDecl<&'static str>>::new())
        .expect("a patch without the input removes it");
    let again = session.patch(InputDecl::new("in", capture));
    assert_eq!(again.map(drop), Err(PatchError::SpentCapture("in")));
    let fresh = session.open_input(InputConfig::default()).expect("opens");
    session
        .patch(InputDecl::new("in", fresh))
        .expect("a capture opened again declares");
}

/// **A capture opened before a restart onto another rate, and declared after
/// it, is refused, naming its key**: a restart reopens only the
/// declared inputs, so its ring is still filled at the old rate, and an inlet
/// never resamples. Nothing changes, and the capture opened again declares.
#[test]
fn a_capture_opened_before_a_restart_to_another_rate_is_refused() {
    let record = Arc::new(Mutex::new(Record::default()));
    let (mut session, _stream) = live(&record);
    let capture = session.open_input(InputConfig::default()).expect("opens");
    let (driver, _new) = ManualStreamDriver::new();
    session
        .restart_on(spec_at(44_100.0), driver, None, None)
        .expect("restarts");
    let refused = session.patch(InputDecl::new("in", capture));
    assert_eq!(refused.map(drop), Err(PatchError::CaptureRate("in")));
    assert!(matches!(
        session.input(&"in"),
        Err(KeyError::Undeclared("in"))
    ));
    let fresh = session.open_input(InputConfig::default()).expect("opens");
    session
        .patch(InputDecl::new("in", fresh))
        .expect("a capture opened at the new rate declares");
}
