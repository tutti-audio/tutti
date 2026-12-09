//! Takes, rendered with no device: a session on a
//! `ManualStreamDriver`, its input fed by the test's own capture in lockstep
//! with the blocks it renders, so the sample the graph plays at frame `F` is
//! the one the test pushed at index `F`.

use std::any::Any;
use std::error::Error as _;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use tutti_platform::Instant;
use tutti_rt::Mutex;
use tutti_session::Target;
use tutti_tempo::{TempoMap, TempoPoint};

use tutti_buffers::{ChannelLayout, ChannelSet, FloatWidth};
use tutti_buffers::{Interleaved, Sink, SinkFailed};
use tutti_codec::{Encoding, Format, IntDepth, IntPcm, Pcm, Resample, ToFile};
use tutti_cpal::MicConfig;
use tutti_engine::{ManualStream, ManualStreamDriver, OutputSpec};
use tutti_fixtures::WavePlanes;
use tutti_graph::{InletNode, InletRing, TapWriter};
use tutti_nodes::MetronomeMode;
use tutti_session::{
    Armed, Click, CountIn, Destination, Graph, InletDecl, Input, InputConfig, InputDecl,
    InputFollowConfig, InputKind, InputOpener, IntoPatch, LiveSession, MainOutput, Mention,
    OpenedInput, PluginDecl, Punch, Record, Recorded, Rerate, Rolling, Session, Start, Take,
    TakeEnd, TakeError, ToMemory, ToSink, Trim, Wires,
};
use tutti_units::{
    Amplitude, At, Beat, Bpm, CountInBeats, CountInSeconds, Frame, SampleRate, Samples, Seconds,
};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;

/// The capture's writer, shared with the opener that made it.
#[derive(Default)]
struct Capture {
    writer: Option<TapWriter>,
    /// What the opener declares as the ring's lead.
    lead: Samples,
    /// The cell the capture callback would report its delay into.
    latency: Option<Arc<tutti_engine::StreamLatency>>,
    /// The device is gone: an open fails and no producer writes.
    gone: bool,
}

#[derive(Debug)]
struct Opener(Arc<Mutex<Capture>>);

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Capture")
    }
}

impl InputOpener for Opener {
    fn open(&mut self, config: &MicConfig, rate: SampleRate) -> tutti_cpal::Result<OpenedInput> {
        let mut capture = self.0.lock();
        if capture.gone {
            capture.writer = None;
            return Err(tutti_cpal::DeviceError::InvalidConfig(
                "the device is gone".into(),
            ));
        }
        let (ring, writer) = InletRing::pair(ChannelLayout::STEREO, Samples::new(1 << 16), rate);
        capture.writer = Some(writer);
        capture.latency = config.latency.clone();
        Ok(OpenedInput {
            ring,
            keep: Box::new(()) as Box<dyn Any + Send>,
            lead: capture.lead,
        })
    }
}

/// The test's opener captures at one width and refuses the other, as a capture device
/// refuses a format it cannot give.
impl InputOpener<f64> for Opener {
    fn open(&mut self, _: &MicConfig, _: SampleRate) -> tutti_cpal::Result<OpenedInput<f64>> {
        Err(tutti_cpal::DeviceError::InvalidConfig(
            "this capture serves one sample width only".into(),
        ))
    }
}

struct Rig<N = InletNode> {
    session: LiveSession,
    stream: ManualStream,
    capture: Arc<Mutex<Capture>>,
    input: Input<f32, N>,
    /// Frames pushed so far: the next sample's index, and, in lockstep, the
    /// graph frame it is played at.
    pushed: usize,
    /// The playback delay each rendered block reports; `None`: none.
    delay: Option<Duration>,
    /// The value of frame `i` on both channels, to push instead of the ramp.
    signal: Option<fn(usize) -> f32>,
}

fn rig<Cfg: InputKind<f32>>(config: Cfg, lead: Samples) -> Rig<Cfg::Node> {
    rig_with(config, lead, |_| None::<InletDecl<&'static str>>)
}

/// [`rig`] with `extra`, the parts of the one patch that declares the input
/// beside it: a patch declares a capture once, so what else the session holds
/// is declared with it.
fn rig_with<Cfg: InputKind<f32>, P: IntoPatch<&'static str, Graph>>(
    config: Cfg,
    lead: Samples,
    extra: impl FnOnce(&mut LiveSession) -> P,
) -> Rig<Cfg::Node> {
    let capture = Arc::new(Mutex::new(Capture {
        writer: None,
        lead,
        latency: None,
        gone: false,
    }));
    let (driver, stream) = ManualStreamDriver::new();
    let spec = OutputSpec::new(
        SampleRate::of(RATE),
        ChannelLayout::STEREO,
        tutti_buffers::SampleFormat::F32,
    );
    let live = Session::builder()
        .input_opener(Opener(Arc::clone(&capture)))
        .device(tutti_cpal::DeviceSelector::Default)
        .build_device_on(spec, driver)
        .expect("builds with no device");
    let mut session = live;
    let opened = session.open_input(config).expect("opens");
    let extra = extra(&mut session);
    session
        .patch((InputDecl::new("in", opened), extra))
        .expect("declares");
    let input = session.input(&"in").expect("declared");
    Rig {
        session,
        stream,
        capture,
        input,
        pushed: 0,
        delay: None,
        signal: None,
    }
}

impl<N: 'static> Rig<N> {
    /// Pushes `frames` frames of the ramp (the sample at index `i` is `i`,
    /// the right channel its negative), renders them as one block and
    /// updates. Returns the block the session rendered.
    fn step(&mut self, frames: usize) -> Vec<f32> {
        let ramp: Vec<f32> = (self.pushed..self.pushed + frames)
            .flat_map(|i| match self.signal {
                Some(signal) => [signal(i); 2],
                None => [i as f32, -(i as f32)],
            })
            .collect();
        // A removed input's ring has no reader, as for a real capture callback.
        if let Some(writer) = self.capture.lock().writer.as_mut() {
            let _ =
                writer.push_interleaved(Interleaved::new(&ramp, ChannelLayout::STEREO).unwrap());
        }
        self.pushed += frames;
        let _ = self.session.update();
        // A callback's timestamp reports the playback delay each block.
        let rendered = match self.delay {
            Some(delay) => self
                .stream
                .render_block_delayed(Samples::new(frames), delay),
            None => self.stream.render_block(Samples::new(frames)),
        }
        .expect("the stream is open");
        let _ = self.session.update();
        rendered
    }

    /// Steps blocks until `end` is answered, giving the pump thread its time, and returns
    /// what it answered. The hang guard is generous: the pump's task is woken by the bells'
    /// tick thread, which no count of updates orders against.
    fn resolve<T, D>(&mut self, end: T) -> Result<Recorded<D>, TakeError>
    where
        T: IntoFuture<Output = Result<Recorded<D>, TakeError>>,
        D: Destination<f32>,
    {
        let mut end = Box::pin(end.into_future());
        let mut cx = Context::from_waker(Waker::noop());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Poll::Ready(answer) = Pin::new(&mut end).poll(&mut cx) {
                return answer;
            }
            assert!(Instant::now() < deadline, "the take never ended");
            self.step(BLOCK);
            std::thread::yield_now();
        }
    }

    /// Steps blocks until `take`'s first frame has arrived.
    fn rolling<D: Destination<f32>>(&mut self, mut take: Take<Armed, D>) -> Take<Rolling, D> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match take.rolling() {
                Ok(rolling) => return rolling,
                Err(armed) => take = armed,
            }
            assert!(Instant::now() < deadline, "the take never rolled");
            self.step(BLOCK);
            std::thread::yield_now();
        }
    }
}

/// A WAV of 32-bit float at `path`, as wide as the input.
fn to_wav(path: std::path::PathBuf) -> ToFile {
    ToFile::new(path).encoding(Encoding::new(Format::Wav(Pcm::Float(FloatWidth::F32))))
}

fn wav(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    dir.path().join(name)
}

fn read(path: &std::path::Path) -> Vec<[f32; 2]> {
    let mut reader = hound::WavReader::open(path).expect("a readable wav");
    assert_eq!(reader.spec().channels, 2);
    let header_frames = reader.duration() as usize;
    let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    assert_eq!(
        samples.len() / 2,
        header_frames,
        "the header's data length matches the frames in the file"
    );
    samples.chunks(2).map(|f| [f[0], f[1]]).collect()
}

/// Rolls the transport and renders a couple of blocks, so the playhead is
/// rolling.
fn roll<N: 'static>(rig: &mut Rig<N>) {
    rig.session.play().expect("queued");
    rig.step(64);
    rig.step(64);
    assert!(rig.session.playhead().playing());
}

/// **A punch from beat a to beat b records exactly the frames of
/// [F(a), F(b)), and the file's first sample is the graph's sample at F(a).**
/// At 120 bpm and 48 kHz half a beat is 12 000 frames: beats 0.5 to 1.0 are
/// the span [12 000, 24 000) of the transport's frames. The sample the graph
/// plays at frame F is the one the test pushed at index F, so the file starts
/// at the ramp's value for the punch-in frame and counts up by one.
#[test]
fn a_beat_punch_records_exactly_the_frames_between_its_beats() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    roll(&mut rig);
    let punch = Punch::new(Beat::new(0.5)).until(Beat::new(1.0)).unwrap();
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(wav(&dir, "a.wav"))).punch(punch))
        .expect("armed");
    let window = take.window();
    let end = window.end.expect("a punch-out");
    assert_eq!(end.since(window.start), Some(Samples::new(12_000)));

    let done = rig.resolve(take).expect("recorded");
    let first = done.placement().first_frame();
    assert_eq!(first, window.start, "the punch-in was in the future");
    assert_eq!(done.frames(), Samples::new(12_000));
    assert_eq!(done.lost(), Samples::new(0));
    let samples = read(&done.output().path);
    assert_eq!(samples.len(), 12_000, "exactly the frames of [F(a), F(b))");
    assert_eq!(
        samples[0][0],
        first.get() as f32,
        "the graph's sample at F(a)"
    );
    assert_eq!(samples[0][1], -(first.get() as f32));
    assert_eq!(
        samples[11_999][0],
        (end.get() - 1) as f32,
        "up to F(b), not past"
    );
}

/// A rig whose click, routed to the main output at full volume in `mode`, is
/// rolling, with the left channel of its first two blocks.
fn click_rig(mode: MetronomeMode) -> (Rig, Vec<f32>) {
    let mut rig = rig_with(InputConfig::default(), Samples::new(0), |_| {
        Click.connect(MainOutput).unfaded()
    });
    rig.session
        .set((
            rig.session.click().mode().to(mode),
            rig.session.click().volume().to(Amplitude::new(1.0)),
        ))
        .unwrap();
    rig.session.play().expect("queued");
    let mut left = Vec::new();
    for _ in 0..2 {
        left.extend(rig.step(64).chunks(2).map(|frame| frame[0]));
    }
    (rig, left)
}

/// Steps blocks until `left` holds five beats (120 000 frames) of the click's left channel.
fn hear(rig: &mut Rig, left: &mut Vec<f32>) {
    while left.len() < 5 * 24_000 {
        left.extend(rig.step(BLOCK).chunks(2).map(|frame| frame[0]));
    }
}

/// **A recording-only click sounds from the take's punch-in to its punch-out
/// and is silent outside.** At 120 bpm and 48 kHz a beat is 24 000 frames: a
/// punch over beats 1 to 3 is the frames [24 000, 72 000). The click, routed to
/// the main output, clicks on the beats the transport recording flag covers:
/// beats 1 and 2, each heard from the frame after its beat (its first sample is
/// `sin(0)`). Beat 0 is before the punch-in and beat 3 is the punch-out's own
/// frame, so the output is exactly zero outside [24 001, 72 000).
#[test]
fn a_recording_only_click_sounds_from_punch_in_to_punch_out() {
    let dir = tempfile::tempdir().unwrap();
    let (mut rig, mut left) = click_rig(MetronomeMode::RecordingOnly);
    let punch = Punch::new(Beat::new(1.0)).until(Beat::new(3.0)).unwrap();
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(wav(&dir, "click.wav"))).punch(punch))
        .expect("armed");
    let window = take.window();
    assert_eq!(window.start, Frame::new(24_000));
    assert_eq!(window.end, Some(Frame::new(72_000)));
    hear(&mut rig, &mut left);

    let sounding: Vec<usize> = (0..left.len()).filter(|&f| left[f] != 0.0).collect();
    assert!(
        sounding.iter().all(|f| (24_001..72_000).contains(f)),
        "silent outside the punch: first {:?}, last {:?}",
        sounding.first(),
        sounding.last()
    );
    for beat in [1usize, 2] {
        let from = beat * 24_000;
        assert!(
            left[from..from + 1_440].iter().any(|&x| x != 0.0),
            "beat {beat} clicks inside the punch"
        );
    }
    for beat in [0usize, 3, 4] {
        let from = beat * 24_000;
        assert!(
            left[from..from + 1_440].iter().all(|&x| x == 0.0),
            "beat {beat} is outside the punch"
        );
    }
    drop(take);
}

/// **A beat lead resolves to the frame its beats before the start fall on, and
/// follows the tempo like the punch.** At 120 bpm and 48 kHz one beat is 24 000
/// frames, so a one-beat lead before beat 2 (frame 48 000) begins at frame
/// 24 000; at 60 bpm the beat is 48 000 frames, so it begins at 48 000 of the
/// start 96 000.
#[test]
fn a_beat_lead_resolves_before_the_start_and_follows_the_tempo() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    roll(&mut rig);
    let lead = |rig: &mut Rig, name: &str, lead: f64| {
        let punch = Punch::from(CountIn::Beat {
            start: Beat::new(2.0),
            lead: CountInBeats::of(lead),
        });
        rig.session
            .record(Record::new(&rig.input, to_wav(wav(&dir, name))).punch(punch))
            .expect("armed")
            .window()
    };
    let window = lead(&mut rig, "a.wav", 1.0);
    assert_eq!(window.start, Frame::new(48_000));
    assert_eq!(window.count_in, Some(Frame::new(24_000)));

    let past = lead(&mut rig, "b.wav", 8.0);
    assert_eq!(
        past.count_in.map(|frame| frame.get() < 256),
        Some(true),
        "a lead past the playhead counts in from it"
    );

    let none = lead(&mut rig, "c.wav", 0.0);
    assert_eq!(none.count_in, None, "a zero lead has no count-in");

    let tempo = rig.session.transport_handle().tempo();
    let map = TempoMap::new([
        TempoPoint::step(Beat::new(0.0), Bpm::of(120.0)),
        TempoPoint::step(Beat::new(1.5), Bpm::of(60.0)),
    ])
    .unwrap();
    rig.session.set(tempo.to(map)).unwrap();
    rig.step(64);
    let slow = lead(&mut rig, "d.wav", 1.0);
    assert_eq!(
        slow.start,
        Frame::new(60_000),
        "36 000 frames to beat 1.5, 24 000 more"
    );
    assert_eq!(
        slow.count_in,
        Some(Frame::new(24_000)),
        "beat 1 is still at 120 bpm"
    );
}

/// **A seconds lead before a frame start resolves on a stopped transport.**
/// Half a second at 48 kHz is 24 000 frames before the start; a punch with no
/// lead, or no start frame, has no count-in.
#[test]
fn a_seconds_lead_resolves_on_a_stopped_transport() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(64);
    assert!(!rig.session.playhead().playing());
    let mut window = |punch: Punch, name: &str| {
        rig.session
            .record(Record::new(&rig.input, to_wav(wav(&dir, name))).punch(punch))
            .expect("armed")
            .window()
    };
    let led = window(
        Punch::from(CountIn::Frame {
            start: Frame::new(48_000),
            lead: CountInSeconds::of(0.5),
        }),
        "a.wav",
    );
    assert_eq!(led.start, Frame::new(48_000));
    assert_eq!(led.count_in, Some(Frame::new(24_000)));
    assert_eq!(
        window(Punch::new(Frame::new(48_000)), "b.wav").count_in,
        None
    );
    assert_eq!(window(Punch::default(), "c.wav").count_in, None);
}

/// **A preroll-only click sounds exactly in a take's count-in, and a take
/// stopped before its punch leaves none.** At 120 bpm and 48 kHz a two-beat lead
/// before beat 3 counts in over [24 000, 72 000): beats 1 and 2 click, beats 0
/// and 3 do not. A take dropped before the count-in's frame never counts in.
#[test]
fn a_preroll_only_click_sounds_in_the_count_in_and_a_stopped_take_has_none() {
    for stopped in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut left) = click_rig(MetronomeMode::PrerollOnly);
        let punch = Punch::from(CountIn::Beat {
            start: Beat::new(3.0),
            lead: CountInBeats::of(2.0),
        });
        let take = rig
            .session
            .record(Record::new(&rig.input, to_wav(wav(&dir, "count.wav"))).punch(punch))
            .expect("armed");
        assert_eq!(take.window().count_in, Some(Frame::new(24_000)));
        if stopped {
            drop(take);
            hear(&mut rig, &mut left);
            assert!(left.iter().all(|&x| x == 0.0), "no count-in, no click");
            continue;
        }
        hear(&mut rig, &mut left);
        let sounding: Vec<usize> = (0..left.len()).filter(|&f| left[f] != 0.0).collect();
        assert!(
            sounding.iter().all(|f| (24_001..72_000).contains(f)),
            "silent outside the count-in: first {:?}, last {:?}",
            sounding.first(),
            sounding.last()
        );
        for beat in [1usize, 2] {
            let from = beat * 24_000;
            assert!(
                left[from..from + 1_440].iter().any(|&x| x != 0.0),
                "beat {beat}"
            );
        }
        drop(take);
    }
}

/// **A plugin is told the host records from a take's punch-in to its
/// punch-out, and not outside.** The shared plugin logs each transport the host
/// sends it, before it reads anything from it, with the beat it holds at its
/// frame: the host sends one with every block and another at a frame where the
/// recording flag changes. A take punched over beats 0.25 to 0.5 (frames 6 000
/// to 12 000 at 120 bpm and 48 kHz) is recording exactly at the transports whose
/// beat is in [0.25, 0.5), and the log (its first 16 transports) holds the
/// punch-in and the punch-out.
#[cfg(feature = "clap")]
#[test]
fn a_plugin_is_told_the_host_records_during_a_take() {
    use crate::loading::{OpenPlugin, Spec};
    use tutti_shared_plugin::transcript::{Transcript, find_blob};

    tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    let dir = tempfile::tempdir().unwrap();
    let plugin = tutti_plugin_types::PluginRef::file(tutti_fixtures::publish_with_extension(
        &tutti_fixtures::cdylib("tutti_shared_plugin", "tutti-shared-plugin"),
        "clap",
    ));
    let notes = {
        let core = tutti_shared_plugin::core::Core::new();
        core.set_param(tutti_shared_plugin::core::MODE, 3.0 / 4.0);
        core.save()
    };
    let spec =
        Spec::new(plugin.clone()).restoring(tutti_session::PeerState::of_plugin(plugin, notes));
    let mut rig = rig_with(InputConfig::default(), Samples::new(0), |session| {
        let loaded = session
            .open_plugin(tutti_fixtures::main_thread(), spec)
            .expect("the plugin loads");
        (
            PluginDecl::new("plugin", loaded),
            Mention::new("plugin").connect(MainOutput),
        )
    });
    let node = rig.session.plugin_key(&"plugin").expect("declared");

    rig.session.play().expect("queued");
    rig.step(64);
    rig.step(64);
    let punch = Punch::new(Beat::new(0.25)).until(Beat::new(0.5)).unwrap();
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(wav(&dir, "told.wav"))).punch(punch))
        .expect("armed");
    while rig.pushed < 24_000 {
        rig.step(BLOCK);
    }
    let state = tutti_fixtures::block_on(
        rig.session
            .plugin_view(node)
            .expect("the plugin is hosted")
            .handle()
            .save_state(tutti_plugin_types::StateUse::Project),
    )
    .expect("answered")
    .expect("the plugin saves its state");
    let told = Transcript::parse(&find_blob(&state.bytes)).transports;
    assert!(
        told.iter()
            .all(|t| t.recording == (0.25..0.5).contains(&t.beat)),
        "recording exactly while the beat is in [0.25, 0.5): {told:?}"
    );
    let mut flags: Vec<bool> = told.iter().map(|t| t.recording).collect();
    flags.dedup();
    assert_eq!(flags, [false, true, false], "{told:?}");
    assert!(told.iter().all(|t| t.playing), "{told:?}");
    drop(take);
}

/// **A punch in the past starts at once and reports the real F.** The frame
/// punched in at went by before the take was armed, so the first frame the
/// take holds is the first the tap saw, which `placement` states and the file
/// begins with.
#[test]
fn a_punch_in_the_past_starts_at_once_and_reports_the_real_frame() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(1024);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "past.wav")))
                .punch(Punch::new(Frame::new(10)).until(Frame::new(5_000)).unwrap()),
        )
        .expect("armed");
    let done = rig.resolve(take).expect("recorded");
    let first = done.placement().first_frame();
    assert!(first.get() >= 1024, "not frame 10: {first}");
    let samples = read(&done.output().path);
    assert_eq!(samples[0][0], first.get() as f32);
    assert_eq!(
        done.frames().get(),
        5_000 - first.get() as usize,
        "up to the punch-out"
    );
}

/// **Placement is the formula, term by term.** With the capture reporting 5 ms
/// (240 frames), the playback 10 ms (480), the ring a lead of 7 and a trim of 3
/// frames earlier, a take whose first frame is F = 10 000 starts at
/// F - (240 + 480 + 7) - 3 = 9 270, and says each term.
#[test]
fn placement_is_the_formula_with_each_term_stated() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(
        InputConfig::default().offset(Trim::Earlier(Samples::new(3))),
        Samples::new(7),
    );
    // The streams report: the playback through a callback, the capture
    // through the cell its callback records into.
    rig.delay = Some(Duration::from_millis(10));
    rig.capture
        .lock()
        .latency
        .as_ref()
        .expect("handed a cell")
        .record(Some(Duration::from_millis(5)));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "p.wav"))).punch(
                Punch::new(Frame::new(10_000))
                    .until(Frame::new(10_100))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let done = rig.resolve(take).expect("recorded");
    let latency = *done.latency();
    assert_eq!(latency.input, Some(Samples::new(240)));
    assert_eq!(latency.output, Some(Samples::new(480)));
    assert_eq!(latency.lead, Samples::new(7));
    assert_eq!(latency.offset, Trim::Earlier(Samples::new(3)));
    assert!(latency.is_complete());
    assert_eq!(done.placement().first_frame(), Frame::new(10_000));
    assert_eq!(done.start(), Start::At(Frame::new(10_000 - 727 - 3)));
}

/// **A following input's lead is the ring's, the target and the resampler's latency.**
/// An opener lead of 7 frames, a target of 10 ms (480 frames at 48 kHz) and the
/// resampler's 32 frames put the take's start at F - 519 with no stream reporting.
#[test]
fn a_following_inputs_take_is_placed_by_its_nodes_extra_lead() {
    let dir = tempfile::tempdir().unwrap();
    let follow = InputFollowConfig::new(InputConfig::default(), Seconds::new(0.01));
    let mut rig = rig(follow, Samples::new(7));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "f.wav"))).punch(
                Punch::new(Frame::new(10_000))
                    .until(Frame::new(10_100))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let done = rig.resolve(take).expect("recorded");
    assert_eq!(done.latency().lead, Samples::new(7 + 480 + 32));
    assert_eq!(done.start(), Start::At(Frame::new(10_000 - 519)));
}

/// **A latency the device has not reported is unknown in the take, not zero.**
/// No callback has reported either direction: both terms are `None`, the take
/// says it is incomplete, and the start is placed by the terms that are known.
#[test]
fn an_unreported_latency_is_stated_unknown_not_zero() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(7));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "u.wav"))).punch(
                Punch::new(Frame::new(2_000))
                    .until(Frame::new(2_050))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let done = rig.resolve(take).expect("recorded");
    let latency = *done.latency();
    assert_eq!((latency.input, latency.output), (None, None));
    assert!(!latency.is_complete());
    assert_eq!(
        done.start(),
        Start::At(Frame::new(2_000 - 7)),
        "only the lead is known"
    );
}

/// **`rolling()` turns before the future resolves, and the placement it shows is the one
/// the take holds.** A take that ends by its punch-out: once its first frame has arrived the
/// handle is `Rolling` with the placement, and its future resolves to a take that was placed
/// there.
#[test]
fn rolling_turns_before_the_future_resolves_with_the_same_placement() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "e.wav"))).punch(
                Punch::new(Frame::new(3_000))
                    .until(Frame::new(3_500))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let rolling = rig.rolling(take);
    let placed = *rolling.placement();
    let done = rig.resolve(rolling).expect("recorded");
    assert_eq!(*done.placement(), placed);
    assert_eq!(done.end(), TakeEnd::Completed);
}

/// An open-ended take is finished by its handle: it stops at once and
/// returns without waiting, and its future answers with what the take holds.
#[test]
fn an_open_ended_take_is_finished_by_its_handle() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(wav(&dir, "o.wav"))))
        .expect("armed");
    let rolling = rig.rolling(take);
    let first = rolling.placement().first_frame();
    let done = rig.resolve(rolling.finish()).expect("recorded");
    assert_eq!(done.placement().first_frame(), first);
    assert!(done.frames().get() > 0);
}

/// **A take ends when its input is removed**, instead of recording silence to
/// the end: its future resolves once with what the input played before the
/// removal and nothing after (the file holds no frame of the silence a removed
/// node's tap reads).
#[test]
fn a_take_ends_when_its_input_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let path = wav(&dir, "r.wav");
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(path.clone())))
        .expect("armed");
    let rolling = rig.rolling(take);
    rig.step(BLOCK);
    rig.session
        .patch(Vec::<InputDecl<&'static str>>::new())
        .expect("a patch without the input removes it");
    let done = rig.resolve(rolling).expect("recorded");
    assert_eq!(done.end(), TakeEnd::InputRemoved);
    let frames = read(&path);
    assert_eq!(frames.len(), done.frames().get());
    assert!(!frames.is_empty());
    // The ramp's frame i is [i, -i]: silence would be [0, 0] past frame 0.
    assert!(
        frames.iter().all(|f| f[0] == -f[1]) && frames.iter().skip(1).all(|f| f[0] != 0.0),
        "no silence recorded after the removal"
    );
}

/// A sink that takes `ok` writes and then refuses, closing with a disk-full
/// error.
struct Failing {
    ok: usize,
}

impl Sink for Failing {
    type Sample = f32;
    type Error = std::io::Error;

    fn layout(&self) -> ChannelLayout {
        ChannelLayout::STEREO
    }

    fn write(&mut self, _: Interleaved<'_>) -> Result<(), SinkFailed> {
        if self.ok == 0 {
            return Err(SinkFailed);
        }
        self.ok -= 1;
        Ok(())
    }

    fn finalize(self) -> Result<(), Self::Error> {
        Err(std::io::Error::other("disk full"))
    }
}

/// **A sink that fails mid-take answers the future with the sink's error as the
/// source**, and no `Recorded`.
#[test]
fn a_sink_that_fails_mid_take_fails_the_future_with_its_error() {
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(Record::new(&rig.input, ToSink::new(Failing { ok: 2 })))
        .expect("armed");
    let Err(error) = rig.resolve(take) else {
        panic!("the sink failed, yet the take recorded");
    };
    assert!(
        matches!(
            error,
            TakeError::Sink {
                unfinished: None,
                ..
            }
        ),
        "{error:?}"
    );
    // `TakeError` is `Clone`, so the sink's error is shared behind an `Arc`,
    // whose `Error` impl hides the concrete type from a downcast.
    assert_eq!(
        error.source().expect("the sink's error").to_string(),
        "disk full"
    );
    assert_eq!(error.to_string(), "the take's sink failed");
}

/// Refusals are where they are made: a punch ending before it starts, a beat
/// with the transport stopped, a sink of another width, a node that is not an
/// input.
#[test]
fn what_cannot_be_armed_is_refused_where_it_is_made() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        Punch::new(Beat::new(4.0)).until(Beat::new(4.0)).is_err(),
        "a punch of no length"
    );
    assert!(Punch::new(Frame::new(9)).until(Frame::new(3)).is_err());
    assert!(Punch::new(Beat::new(4.0)).until(At::NextBlock).is_err());

    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(64);
    let stopped = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "s.wav"))).punch(Punch::new(Beat::new(2.0))),
        )
        .unwrap_err();
    assert!(
        matches!(stopped, TakeError::TransportStopped(b) if b == Beat::new(2.0)),
        "{stopped:?}"
    );
    // A beat against a frame, compared once the beat is a frame.
    roll(&mut rig);
    let backwards = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "b.wav"))).punch(
                Punch::new(Frame::new(500_000))
                    .until(Beat::new(1.0))
                    .unwrap(),
            ),
        )
        .unwrap_err();
    assert!(matches!(backwards, TakeError::Punch(_)), "{backwards:?}");

    struct Mono;
    impl Sink for Mono {
        type Sample = f32;
        type Error = core::convert::Infallible;

        fn layout(&self) -> ChannelLayout {
            ChannelLayout::MONO
        }
        fn write(&mut self, _: Interleaved<'_>) -> Result<(), SinkFailed> {
            Ok(())
        }
        fn finalize(self) -> Result<(), Self::Error> {
            Ok(())
        }
    }
    let wide = rig
        .session
        .record(Record::new(&rig.input, ToSink::new(Mono)))
        .unwrap_err();
    assert!(matches!(wide, TakeError::Width { .. }), "{wide:?}");
}

/// A take written to a file makes a placed voice from it. A take into memory or a sink has no file
/// to make one from: `Recorded::voice` is not there (the doctests of `Recorded`).
#[cfg(feature = "sampler")]
#[test]
fn a_file_take_makes_a_voice() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "c.wav"))).punch(
                Punch::new(Frame::new(1_000))
                    .until(Frame::new(1_200))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let from_file = rig.resolve(take).expect("recorded").voice::<f32>();
    assert!(from_file.is_ok(), "{:?}", from_file.err());
}

/// **A take records and finishes, and the file holds the frames the input played; it is at its
/// path while it rolls.** The
/// pump runs on tutti's thread, woken by the tap's bell: the ramp the test pushed (frame `i` is `[i, -i]`) comes back frame for frame from the
/// first frame the take kept.
#[test]
fn a_take_records_and_its_file_holds_the_frames_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let path = wav(&dir, "ramp.wav");
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(path.clone())))
        .expect("armed");
    let take = rig.rolling(take);
    assert!(
        path.exists(),
        "the take is written at its path while it rolls"
    );
    assert_eq!(names(&dir), [std::ffi::OsString::from("ramp.wav")]);
    for _ in 0..16 {
        rig.step(BLOCK);
    }
    let done = rig.resolve(take.finish()).expect("recorded");
    let first = done.placement().first_frame().get();
    let frames = read(&path);
    assert_eq!(frames.len(), done.frames().get());
    // A stop ends the pump at its next wake, so how much of the tail it drained first
    // depends on when the tick task woke it: the frames it kept are what is pinned.
    assert!(!frames.is_empty(), "the take kept no frame");
    for (k, frame) in frames.iter().enumerate() {
        let want = (first as usize + k) as f32;
        assert_eq!(*frame, [want, -want], "file frame {k}");
    }
}

/// **A take that has nothing to record never stalls `update`.** Its
/// punch-in is far ahead, so the pump has no frame to keep: it awaits its bell instead
/// of waiting on the tap. A hundred updates return with it armed, and stopping it before
/// its punch-in answers its future with the failure.
#[test]
fn an_idle_take_never_stalls_update() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, to_wav(wav(&dir, "idle.wav")))
                .punch(Punch::new(At::Frame(Frame::new(1 << 30)))),
        )
        .expect("armed");
    for _ in 0..100 {
        rig.step(BLOCK);
    }
    let Err(take) = take.rolling() else {
        panic!("nothing was punched in");
    };
    let ended = rig.resolve(take.finish());
    assert!(matches!(ended, Err(TakeError::NeverStarted)), "{ended:?}");
}

/// **Dropping a session commits every take before it returns.** The pump awaits its
/// tap's bell; the graph's drop drops the tap's writer, which rings that bell, and the
/// session's drop closes the landings, rings each pump's bell and joins the pump, which
/// closes its sink: the take's file, at its path from the start, is complete, holding the
/// ramp's frames, when the drop returns.
#[test]
fn dropping_a_session_commits_every_take_before_it_returns() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "dropped.wav");
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(path.clone())))
        .expect("armed");
    let take = rig.rolling(take);
    for _ in 0..16 {
        rig.step(BLOCK);
    }

    drop(rig);
    // The drop closes the take's file before it returns.
    let frames = read(&path);
    assert!(!frames.is_empty(), "the closed file holds the take");
    let first = frames[0][0];
    for (k, frame) in frames.iter().enumerate() {
        let want = first + k as f32;
        assert_eq!(*frame, [want, -want], "frame {k}");
    }
    drop(take);
}

/// **A session dropped on a thread that drives an executor returns, leaving its take's
/// pump detached**: a join there would stop the tasks the thread runs, so the drop does
/// not wait. The future that drops the session ends.
#[test]
fn dropping_a_session_on_a_driving_thread_returns_without_joining() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "detached.wav");
    let executor = tutti_platform::Executor::new();
    // A session is not `Send`: the future builds it, arms the take and drops it, with no
    // await between, on the thread that drives it.
    let dropper = executor
        .spawn_dedicated("drops-a-session", None, {
            let path = path.clone();
            async move {
                let mut rig = rig(InputConfig::default(), Samples::new(0));
                rig.step(256);
                let take = rig
                    .session
                    .record(Record::new(&rig.input, to_wav(path)))
                    .expect("armed");
                let take = rig.rolling(take);
                drop(rig);
                drop(take);
            }
        })
        .expect("a dedicated thread");
    assert_eq!(
        tutti_platform::join(dropper),
        Some(()),
        "the future that dropped the session ended without panicking"
    );
}

/// The names in `dir`, sorted.
fn names(dir: &tempfile::TempDir) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

/// **A `create_new` take onto an existing file is refused when it is armed, with `Exists`: the
/// path keeps its old bytes and nothing is left beside it.**
#[test]
fn a_take_onto_an_existing_file_is_refused_at_arming() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "taken.wav");
    std::fs::write(&path, b"old bytes").unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let Err(error) = rig
        .session
        .record(Record::new(&rig.input, to_wav(path.clone()).create_new()))
    else {
        panic!("the path exists");
    };
    assert!(
        matches!(&error, TakeError::Open(e)
            if matches!(**e, tutti_codec::EncodeError::Exists { .. })),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"old bytes");
    assert_eq!(names(&dir), [std::ffi::OsString::from("taken.wav")]);
}

/// **A default take truncates what is at its path when armed, writes in place and leaves
/// nothing beside it.**
#[test]
fn a_default_take_replaces_an_existing_file_and_leaves_nothing_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "taken.wav");
    std::fs::write(&path, b"old bytes").unwrap();
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(Record::new(&rig.input, to_wav(path.clone())))
        .expect("armed");
    let at_arming = std::fs::read(&path).unwrap();
    assert!(
        !at_arming.starts_with(b"old"),
        "the old bytes are gone once armed, before a frame is stepped"
    );
    assert_eq!(names(&dir), [std::ffi::OsString::from("taken.wav")]);
    let take = rig.rolling(take);
    for _ in 0..16 {
        rig.step(BLOCK);
    }
    let done = rig.resolve(take.finish()).expect("recorded");
    assert_eq!(read(&path).len(), done.frames().get());
    assert_eq!(names(&dir), [std::ffi::OsString::from("taken.wav")]);
}

/// **A take whose file states no encoding and whose extension names no format is refused when
/// it is armed, with `UnknownExtension`, and nothing is created.**
#[test]
fn a_take_with_an_unknown_extension_is_refused_at_arming() {
    let dir = tempfile::tempdir().unwrap();
    for (name, extension) in [("taken.xyz", "xyz"), ("taken", "(none)")] {
        let mut rig = rig(InputConfig::default(), Samples::new(0));
        rig.step(256);
        let Err(error) = rig
            .session
            .record(Record::new(&rig.input, ToFile::new(wav(&dir, name))))
        else {
            panic!("no format names {name}");
        };
        assert!(
            matches!(&error, TakeError::Open(e)
                if matches!(&**e, tutti_codec::EncodeError::UnknownExtension { extension: x } if x == extension)),
            "{error:?}"
        );
        assert!(names(&dir).is_empty(), "{name}");
    }
}

/// 1000.25 steps of 16 bit, exact in `f32`: a quarter of a step off a code.
const LEVEL: f32 = 1_000.25 / 32_768.0;

fn constant(_: usize) -> f32 {
    LEVEL
}

/// A sine of 0.25 at 997 Hz.
fn tone(i: usize) -> f32 {
    (0.25 * (2.0 * std::f64::consts::PI * 997.0 * i as f64 / RATE).sin()) as f32
}

/// The 16-bit samples of a take of `signal` into `target`, and the graph frame the
/// first of them is.
fn signal_take(
    signal: fn(usize) -> f32,
    target: impl FnOnce(std::path::PathBuf) -> ToFile,
) -> (Vec<i32>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "signal.wav");
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.signal = Some(signal);
    rig.step(256);
    let take = rig
        .session
        .record(Record::new(&rig.input, target(path.clone())))
        .expect("armed");
    let take = rig.rolling(take);
    for _ in 0..16 {
        rig.step(BLOCK);
    }
    let first = rig
        .resolve(take.finish())
        .expect("recorded")
        .placement()
        .first_frame()
        .get() as usize;
    let samples = hound::WavReader::open(&path)
        .unwrap()
        .into_samples::<i32>()
        .map(Result::unwrap)
        .collect();
    (samples, first)
}

/// A take into a WAV of the integer type `pcm`.
fn int_take(path: std::path::PathBuf, pcm: IntPcm) -> ToFile {
    ToFile::new(path).encoding(Encoding::new(Format::Wav(Pcm::Int(pcm))))
}

fn int16(path: std::path::PathBuf) -> ToFile {
    int_take(path, IntPcm::new(IntDepth::Int16))
}

/// **A take to an integer file is dithered by default, and the dither is triangular:** the
/// samples of a constant a quarter step off a code scatter, and their mean squared distance
/// from the level is 1/4 step^2 (1/6 for the dither's variance, 1/12 for the rounding,
/// whatever the level), which neither plain rounding (1/16 here) nor a constant has.
#[test]
fn a_take_to_an_integer_file_is_triangular_dithered_by_default() {
    let (samples, _) = signal_take(constant, int16);
    // How much of the tail the pump drained before the stop is not pinned: the figure's
    // bound follows the count. The squared error of a triangular dither has a standard
    // deviation under 0.3, and the bound is seven of the mean's.
    let n = samples.len() as f64;
    assert!(n > 200.0, "{n}");
    assert!(samples.iter().any(|&s| s != samples[0]), "a flat file");
    let exact = f64::from(LEVEL) * 32_768.0;
    let power = samples
        .iter()
        .map(|&s| (f64::from(s) - exact).powi(2))
        .sum::<f64>()
        / samples.len() as f64;
    assert!((power - 0.25).abs() < 2.1 / n.sqrt(), "{power} over {n}");
}

/// **Takes armed together draw their own dither noise.** They are summed later, and one noise
/// sequence would add coherently. Two takes of one constant, armed in one update, start at one
/// frame, so equal noise would give equal files.
#[test]
fn takes_armed_together_do_not_share_dither_noise() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (wav(&dir, "a.wav"), wav(&dir, "b.wav"));
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.signal = Some(constant);
    rig.step(256);
    let first = rig
        .session
        .record(Record::new(&rig.input, int16(a.clone())))
        .expect("armed");
    let second = rig
        .session
        .record(Record::new(&rig.input, int16(b.clone())))
        .expect("armed");
    // Both pumps place their first frame before either is finished: one rolling is not the
    // other, whose pump the tick thread wakes on its own.
    let first = rig.rolling(first);
    let second = rig.rolling(second);
    for _ in 0..16 {
        rig.step(BLOCK);
    }
    let (first, second) = (first.finish(), second.finish());
    let (first, second) = (
        rig.resolve(first).expect("recorded"),
        rig.resolve(second).expect("recorded"),
    );
    assert_eq!(
        first.placement().first_frame(),
        second.placement().first_frame(),
        "the takes start together"
    );
    let read16 = |path: &std::path::Path| -> Vec<i16> {
        hound::WavReader::open(path)
            .unwrap()
            .into_samples::<i16>()
            .map(Result::unwrap)
            .collect()
    };
    let (a, b) = (read16(&a), read16(&b));
    let n = a.len().min(b.len());
    assert!(n > 200, "{n}");
    assert_ne!(a[..n], b[..n], "two takes shared one noise sequence");
}

/// **`no_dither` writes the plain rounding, exactly:** every sample is the quantization of
/// the level.
#[test]
fn a_take_with_no_dither_writes_the_rounded_value_exactly() {
    let (samples, _) = signal_take(constant, |path| {
        int_take(path, IntPcm::new(IntDepth::Int16).no_dither())
    });
    let plain = tutti_codec::IntDepth::Int16.quantize(LEVEL);
    assert!(!samples.is_empty());
    assert!(samples.iter().all(|&s| s == plain), "{:?}", &samples[..8]);
}

/// **`noise_shaping` reaches the take's encoder:** with no dither a sine is written as
/// its plain rounding; fed back through the filter a good part of the samples round the
/// other way, and each stays within the feedback bound
/// `(1 + sum |c|) / 2` steps of the sine.
#[test]
fn a_take_with_noise_shaping_feeds_the_rounding_error_back() {
    let (shaped, first) = signal_take(tone, |path| {
        int_take(
            path,
            IntPcm::new(IntDepth::Int16).no_dither().noise_shaping(),
        )
    });
    let bound = 0.5
        * (1.0
            + tutti_dsp::NoiseShaping::new(SampleRate::of(RATE))
                .feedback_gain()
                .get());
    let mut moved = 0;
    for (n, &s) in shaped.iter().enumerate() {
        let exact = f64::from(tone(first + n / 2)) * 32_768.0;
        assert!((f64::from(s) - exact).abs() <= bound + 1e-9, "sample {n}");
        moved += usize::from(f64::from(s) != exact.round());
    }
    assert!(moved * 10 > shaped.len(), "{moved} of {}", shaped.len());
}

/// **A file take is written through its encoding: at its width and its rate.** A stereo input
/// taken to a mono file resampled to half the rate reads back with one channel at 24 kHz, and
/// the frames it holds are the resample's stated length of the frames recorded.
#[test]
fn a_file_take_reads_back_at_its_encodings_width_and_rate() {
    let dir = tempfile::tempdir().unwrap();
    let path = wav(&dir, "narrow.wav");
    let half = SampleRate::of(RATE / 2.0);
    let encoding = Encoding::new(Format::Wav(Pcm::Float(FloatWidth::F32)))
        .width(ChannelLayout::MONO)
        .resample(Resample::to(half));
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let take = rig
        .session
        .record(
            Record::new(&rig.input, ToFile::new(path.clone()).encoding(encoding)).punch(
                Punch::new(Frame::new(3_000))
                    .until(Frame::new(5_000))
                    .unwrap(),
            ),
        )
        .expect("armed");
    let done = rig.resolve(take).expect("recorded");
    assert_eq!(done.frames(), Samples::new(2_000));
    let reader = hound::WavReader::open(&path).expect("a readable wav");
    assert_eq!(reader.spec().channels, 1);
    assert_eq!(f64::from(reader.spec().sample_rate), half.get());
    let held = tutti_dsp::resampled_frames(SampleRate::of(RATE), half, done.frames());
    assert_eq!(done.output().frames, held);
    assert_eq!(reader.duration() as usize, held.get());
}

/// **A take into memory holds the input's frames, and folds onto the channels it is
/// given.** Two takes over the same frames of the ramp (frame `i` is `[i, -i]`): one
/// holds both planes bit for bit; the other, to mono, holds the stereo fold `(L + R) / 2`,
/// which cancels the ramp to exactly zero at every frame.
#[test]
fn a_take_into_memory_holds_the_frames_and_folds_onto_its_channels() {
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    let punch = Punch::new(Frame::new(3_000))
        .until(Frame::new(3_300))
        .unwrap();
    let mono = ToMemory::new().channels(ChannelSet::default_for(ChannelLayout::MONO));
    let whole = rig
        .session
        .record(Record::new(&rig.input, ToMemory::new()).punch(punch))
        .expect("armed");
    let folded = rig
        .session
        .record(Record::new(&rig.input, mono).punch(punch))
        .expect("armed");
    let whole = rig.resolve(whole).expect("recorded");
    let folded = rig.resolve(folded).expect("recorded");

    let planes = whole.output();
    assert_eq!(planes.sample_rate(), SampleRate::of(RATE));
    assert_eq!(planes.len(), Samples::new(300));
    let ramp: Vec<f32> = (3_000..3_300).map(|i| i as f32).collect();
    let negated: Vec<f32> = ramp.iter().map(|x| -x).collect();
    assert_eq!(planes.to_planes(), [ramp, negated]);

    let planes = folded.output();
    assert_eq!(planes.channels(), 1);
    assert_eq!(planes.to_planes(), [vec![0.0f32; 300]]);
}

/// **A take on an input whose reopen failed holds silence.** After a restart the device
/// is gone: the input is reported and left silent, its node still reads the old ring,
/// which no stream fills, so the take's frames are all zero though frames of the ramp
/// were pushed before.
#[test]
fn a_take_on_an_input_whose_reopen_failed_records_silence() {
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.step(256);
    rig.capture.lock().gone = true;
    let (driver, stream) = ManualStreamDriver::new();
    let spec = OutputSpec::new(
        SampleRate::of(RATE),
        ChannelLayout::STEREO,
        tutti_buffers::SampleFormat::F32,
    );
    rig.session
        .restart_on(spec, driver, Rerate::new())
        .expect("restarts");
    rig.stream = stream;
    let punch = Punch::new(Frame::new(1_000))
        .until(Frame::new(1_300))
        .unwrap();
    let take = rig
        .session
        .record(Record::new(&rig.input, ToMemory::new()).punch(punch))
        .expect("armed");
    let recorded = rig.resolve(take).expect("recorded");
    let planes = recorded.output().to_planes();
    assert_eq!(planes.len(), 2);
    assert!(planes.iter().flatten().all(|&x| x == 0.0));
    assert!(!planes[0].is_empty());
}

/// **A dither seed an encoding states is used as given.** Two takes of one input over the same
/// frames, each stating the one seed, write equal files; a take that states none draws its
/// own noise from its id (`takes_armed_together_do_not_share_dither_noise`).
#[test]
fn a_stated_dither_seed_is_used_as_given() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (wav(&dir, "a.wav"), wav(&dir, "b.wav"));
    let seeded = |path| {
        ToFile::new(path).encoding(
            Encoding::new(Format::Wav(Pcm::Int(IntPcm::new(IntDepth::Int16)))).dither_seed(9),
        )
    };
    let mut rig = rig(InputConfig::default(), Samples::new(0));
    rig.signal = Some(constant);
    rig.step(256);
    let punch = Punch::new(Frame::new(3_000))
        .until(Frame::new(3_500))
        .unwrap();
    let first = rig
        .session
        .record(Record::new(&rig.input, seeded(a.clone())).punch(punch))
        .expect("armed");
    let second = rig
        .session
        .record(Record::new(&rig.input, seeded(b.clone())).punch(punch))
        .expect("armed");
    rig.resolve(first).expect("recorded");
    rig.resolve(second).expect("recorded");
    let read16 = |path: &std::path::Path| -> Vec<i16> {
        hound::WavReader::open(path)
            .unwrap()
            .into_samples::<i16>()
            .map(Result::unwrap)
            .collect()
    };
    let (a, b) = (read16(&a), read16(&b));
    assert_eq!(a.len(), 1_000);
    assert!(a.iter().any(|&s| s != a[0]), "a flat file proves nothing");
    assert_eq!(a, b);
}
