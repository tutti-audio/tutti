//! Clips whose sound is read while it plays.

use crate::TestSample;
use crate::support::session_builder;
use crate::support::{mono_sound, to_f32};
use std::error::Error;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_buffers::{AudioBuf, BufferError, InterleavedMut, SignalSpec};
use tutti_session::tutti_graph::{Frame, SampleRate, Samples};
use tutti_session::tutti_nodes_clip::ClipError;
use tutti_session::tutti_nodes_clip::SampleLayout;
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::{
    ClipConfig, ClipControls, ClipLosses, ClipPitch, ClipSound, ClipSourceError, Driver, Event,
    Events, Key, NoControls, NodeControls, Offline, Patch, PatchError, ReadyError, Session,
    Speakers, StreamCapacity, StreamError, TryWaitError, Uncompared, VocoderSettings, WorkError,
    clip, node, wire,
};
use tutti_stream::{AudioSource, MemorySource};
use tutti_units::{Amplitude, Beat, Gain, Hz};

use crate::support::{Delay, Salted};

const CLIP: Key<ClipControls<TestSample>> = Key::new(1);

/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

/// The length of the sound. One of up to about five seconds has room in the memory of a clip.
const FRAMES: usize = 16 * BEAT;

/// How long a slow source takes for a read.
const SLOW_READ: Duration = Duration::from_millis(100);

/// Longer than anything here takes, even on a busy machine.
const TIMEOUT: Duration = Duration::from_secs(20);

fn ramp() -> AudioBuf<TestSample> {
    ramp_of(FRAMES)
}

fn ramp_of(frames: usize) -> AudioBuf<TestSample> {
    let values: Vec<f32> = (0..frames).map(ramp_value).collect();
    mono_sound(SampleRate::HZ_48000, &values)
}

/// The value of each frame, which is not 0 and exact in an `f32`.
fn ramp_value(frame: usize) -> f32 {
    (frame + 1) as f32 / 524_288.0
}

/// A file with the ramp in it. A test says how it is read from now on.
#[derive(Clone)]
struct TestFile(Arc<TestFileState>);

struct TestFileState {
    audio: AudioBuf<TestSample>,
    behavior: tutti_rt_lock::Mutex<Behavior>,
    open_count: AtomicUsize,
    close_count: AtomicUsize,
    /// The frame after the last one that was read, of all reads.
    read_up_to: AtomicUsize,
}

#[derive(Clone, Copy, PartialEq)]
enum Behavior {
    Works,
    CannotOpen,
    CannotRead,
    EndsEarly,
    /// It has a part of what is asked for.
    EndsEarlyWithSound,
    PanicsInRead,
    PanicsInDrop,
    /// Its error panics when it is dropped.
    HasPanickingError,
    CannotReadAndPanicsInDrop,
    /// It has another length when it is opened.
    IsShorter,
    /// Each read takes this long.
    ReadsSlowly,
}

impl TestFile {
    fn new() -> Self {
        Self::with_audio(ramp())
    }

    /// A file with `audio` in it.
    fn with_audio(audio: AudioBuf<TestSample>) -> Self {
        Self(Arc::new(TestFileState {
            audio,
            behavior: tutti_rt_lock::Mutex::new(Behavior::Works),
            open_count: AtomicUsize::new(0),
            close_count: AtomicUsize::new(0),
            read_up_to: AtomicUsize::new(0),
        }))
    }

    fn set_behavior(&self, behavior: Behavior) {
        *self.0.behavior.lock() = behavior;
    }

    fn behavior(&self) -> Behavior {
        *self.0.behavior.lock()
    }

    fn open(&self) -> Result<TestSource, DiskError> {
        self.0.open_count.fetch_add(1, Ordering::SeqCst);
        if self.behavior() == Behavior::CannotOpen {
            return Err(DiskError::Gone);
        }
        let is_shorter = self.behavior() == Behavior::IsShorter;
        let frames = self.0.audio.frames().get();
        Ok(TestSource {
            file: self.clone(),
            frames: Samples::new(frames - usize::from(is_shorter)),
            memory: MemorySource::new(self.0.audio.clone()),
        })
    }

    fn read_up_to(&self) -> usize {
        self.0.read_up_to.load(Ordering::SeqCst)
    }

    fn open_count(&self) -> usize {
        self.0.open_count.load(Ordering::SeqCst)
    }

    fn close_count(&self) -> usize {
        self.0.close_count.load(Ordering::SeqCst)
    }

    /// Whether the session has let go of the file, and of what opens it.
    fn is_unused(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    fn stream(&self, session: &Session<u32, TestSample>) -> ClipSound<TestSample> {
        let file = self.clone();
        session.stream(move || file.open()).wait().unwrap()
    }
}

struct TestSource {
    file: TestFile,
    frames: Samples,
    memory: MemorySource<TestSample>,
}

#[derive(Debug, PartialEq, thiserror::Error)]
enum DiskError {
    #[error("the disk is gone")]
    Gone,
    #[error("the disk is gone")]
    Panicking(PanickingDrop),
    #[error(transparent)]
    Memory(#[from] BufferError),
}

#[derive(Debug, PartialEq)]
struct PanickingDrop;

impl Drop for PanickingDrop {
    fn drop(&mut self) {
        panic!("a bug in the drop of the error");
    }
}

impl Drop for TestSource {
    fn drop(&mut self) {
        self.file.0.close_count.fetch_add(1, Ordering::SeqCst);
        if matches!(
            self.file.behavior(),
            Behavior::PanicsInDrop | Behavior::CannotReadAndPanicsInDrop
        ) {
            panic!("a bug in the drop of the source");
        }
    }
}

impl AudioSource<TestSample> for TestSource {
    type Error = DiskError;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.frames
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), DiskError> {
        Ok(self.memory.seek(frame)?)
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> Result<Samples, DiskError> {
        match self.file.behavior() {
            Behavior::CannotRead | Behavior::CannotReadAndPanicsInDrop => Err(DiskError::Gone),
            Behavior::HasPanickingError => Err(DiskError::Panicking(PanickingDrop)),
            Behavior::EndsEarly => Ok(Samples::ZERO),
            Behavior::EndsEarlyWithSound => {
                let mut out = out;
                Ok(self.memory.read(out.slice_mut(..100))?)
            }
            Behavior::PanicsInRead => panic!("a bug in the source"),
            Behavior::ReadsSlowly => {
                thread::sleep(SLOW_READ);
                Ok(self.memory.read(out)?)
            }
            _ => {
                let frames = self.memory.read(out)?;
                let end = self.memory.position().get() as usize;
                self.file.0.read_up_to.fetch_max(end, Ordering::SeqCst);
                Ok(frames)
            }
        }
    }
}

fn song(sound: &ClipSound<TestSample>, config: ClipConfig) -> Patch<u32, TestSample> {
    let mut patch = clip(CLIP, sound.clone(), config);
    patch.extend([wire(CLIP, Speakers)]);
    patch
}

fn offline_session() -> (Session<u32, TestSample>, Offline<u32, TestSample>) {
    session_builder().offline().unwrap()
}

/// Returns the next `frames` frames of the left speaker.
fn render(offline: &mut Offline<u32, TestSample>, frames: usize) -> Vec<f32> {
    let mut left = Vec::new();
    offline.render(Samples::new(frames), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    left
}

#[track_caller]
fn wait_until(mut is_done: impl FnMut() -> bool) {
    let end = Instant::now() + TIMEOUT;
    while !is_done() {
        assert!(Instant::now() < end, "it did not happen in {TIMEOUT:?}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Whether the clip can go on: it has not failed, and has what it plays next.
fn is_playable(clip: &NodeControls<ClipControls<TestSample>>) -> bool {
    let clip = clip.now();
    clip.fault().is_none() && clip.is_ready()
}

/// Returns the error of the disk that `error` is, if it is one.
fn disk_error(error: &WorkError) -> Option<&DiskError> {
    error.get_ref().downcast_ref()
}

/// Returns what the clip found wrong with its source, if that is what `error` is.
fn source_error(error: &WorkError) -> Option<&ClipSourceError> {
    error.get_ref().downcast_ref()
}

fn ended_early(error: &WorkError) -> bool {
    matches!(
        source_error(error),
        Some(ClipSourceError::EndedEarly { .. })
    )
}

/// Whether the two are one error.
fn is_same_error(a: &WorkError, b: &WorkError) -> bool {
    std::ptr::addr_eq(a.get_ref(), b.get_ref())
}

/// Returns the error of the next event, which says that the clip failed.
#[track_caller]
fn next_failure(events: &mut Events<Event>) -> WorkError {
    match events.try_next() {
        Some(Event::NodeFailed {
            id: Some(1), error, ..
        }) => error,
        other => panic!("{other:?}"),
    }
}

/// A session that plays on a device in the hands of the test.
struct Playing {
    session: Session<u32, TestSample>,
    driver: Driver<u32, TestSample>,
    device: TestDevice,
    clip: NodeControls<ClipControls<TestSample>>,
}

impl Playing {
    /// Hands `file` over at beat 0, and does not start the song.
    fn new(file: &TestFile) -> Self {
        Self::with_sound(file).0
    }

    /// As [`new`](Self::new), and returns the sound, for a patch that leaves the clip as it is.
    fn with_sound(file: &TestFile) -> (Self, ClipSound<TestSample>) {
        Self::reading(file, Behavior::Works)
    }

    /// As [`with_sound`](Self::with_sound), for a file that behaves so from when it is looked at.
    fn reading(file: &TestFile, behavior: Behavior) -> (Self, ClipSound<TestSample>) {
        let device = TestDevice::new("speakers");
        let output = device.clone();
        let builder = session_builder().output_devices(move || [output.clone()]);
        let (session, mut driver) = builder.build().unwrap();
        for _ in 0..3 {
            driver.poll(Instant::now());
        }
        let sound = file.stream(&session);
        file.set_behavior(behavior);
        session
            .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
            .unwrap();
        let playing = Self {
            clip: session.controls(CLIP).unwrap(),
            session,
            driver,
            device,
        };
        (playing, sound)
    }

    /// Plays a block. Returns its last value.
    fn render(&mut self) -> f32 {
        self.driver.poll(Instant::now());
        let frames = self.device.render(64).unwrap();
        frames[frames.len() - 2]
    }

    #[track_caller]
    fn wait_until_ready(&mut self) {
        wait_until(|| {
            self.render();
            is_playable(&self.clip)
        });
    }
}

/// With a sound card, the threads of the session read, and tell of a clip that fails.
#[test]
fn a_clip_that_fails_on_a_thread_is_told_of() {
    let mut playing = Playing::new(&TestFile::new());
    let mut events = playing.session.events();
    while events.try_next().is_some() {}
    let file = TestFile::new();
    let sound = file.stream(&playing.session);
    file.set_behavior(Behavior::CannotRead);
    playing
        .session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    let mut told = None;
    wait_until(|| {
        playing.render();
        told = events.try_next();
        told.is_some()
    });
    let Some(Event::NodeFailed {
        id: Some(1), error, ..
    }) = told
    else {
        panic!("{told:?}");
    };
    let fault = playing.clip.now().fault().expect("it has failed");
    assert!(is_same_error(&error, &fault), "{error} and {fault}");
}

#[test]
fn offline_a_streamed_clip_sounds_as_a_loaded_one() {
    let render_all = |to_sound: &dyn Fn(&Session<u32, TestSample>) -> ClipSound<TestSample>| {
        let (session, mut offline) = offline_session();
        let sound = to_sound(&session);
        let at = |beat| ClipConfig::new(Beat::new(beat));
        let transport = session.transport();
        let mut heard = Vec::new();
        session.patch(song(&sound, at(1.0))).unwrap();
        transport.play(At::NextBlock).unwrap();
        heard.extend(render(&mut offline, 3 * BEAT));
        // To a place that is not in memory.
        transport.seek(Beat::new(7.5), At::NextBlock).unwrap();
        heard.extend(render(&mut offline, BEAT));
        // The clip moves under the song.
        session
            .patch(song(&sound, at(6.0).with_gain(Gain::new(0.5))))
            .unwrap();
        heard.extend(render(&mut offline, BEAT));
        let region = LoopRegion::new(Beat::new(7.0), Beat::new(7.25)).unwrap();
        transport.set_loop(Some(region), At::NextBlock).unwrap();
        transport.seek(Beat::new(7.0), At::NextBlock).unwrap();
        heard.extend(render(&mut offline, BEAT));
        transport.set_loop(None, At::NextBlock).unwrap();
        // Far away, and from there to the place that plays.
        session.patch(song(&sound, at(1_000.0))).unwrap();
        heard.extend(render(&mut offline, 3 * BEAT));
        session.patch(song(&sound, at(8.0))).unwrap();
        heard.extend(render(&mut offline, BEAT));
        // A new clip under the song.
        session.patch(Patch::new()).unwrap();
        heard.extend(render(&mut offline, 1_000));
        session.patch(song(&sound, at(6.0))).unwrap();
        heard.extend(render(&mut offline, BEAT));
        transport.stop(StopMode::Pause, At::NextBlock).unwrap();
        heard.extend(render(&mut offline, 1_000));
        let losses = session.controls(CLIP).unwrap().now().losses();
        assert_eq!(losses, ClipLosses::default());
        heard
    };
    let loaded = render_all(&|_| ClipSound::from(ramp()));
    let streamed = render_all(&|session| TestFile::new().stream(session));
    assert_eq!(loaded[BEAT + 500], ramp_value(500));
    let first_other = loaded.iter().zip(&streamed).position(|(a, b)| a != b);
    assert_eq!(first_other, None);
}

#[test]
fn a_patch_opens_no_file_and_each_clip_opens_it_once() {
    const OTHER: Key<ClipControls<TestSample>> = Key::new(2);
    let (session, mut offline) = offline_session();
    let file = TestFile::new();
    let sound = file.stream(&session);
    // The source that it was looked at with waits for the first clip.
    assert_eq!((file.open_count(), file.close_count()), (1, 0));
    assert_eq!(sound.frames(), Samples::new(FRAMES));
    assert!(sound.is_streamed());
    let song = |beat| {
        let config = ClipConfig::new(Beat::new(beat));
        let later = ClipConfig::new(Beat::new(beat + 0.5));
        (
            clip(CLIP, sound.clone(), config),
            clip(OTHER, sound.clone(), later),
        )
    };
    session.patch(song(0.0)).unwrap();
    assert_eq!(file.open_count(), 1);
    render(&mut offline, BEAT);
    assert_eq!(file.open_count(), 2);
    // The clips are moved, not made again.
    session.patch(song(1.0)).unwrap();
    render(&mut offline, BEAT);
    assert_eq!(file.open_count(), 2);
    // They close it when they are gone.
    session.patch(Patch::new()).unwrap();
    render(&mut offline, 1_000);
    render(&mut offline, 1_000);
    assert_eq!(file.close_count(), 2);
}

#[test]
fn another_sound_takes_the_place_of_a_streamed_one() {
    let (session, mut offline) = offline_session();
    let other = mono_sound(SampleRate::HZ_48000, &[0.75; FRAMES]);
    let open_other = move || Ok::<_, BufferError>(MemorySource::new(other.clone()));
    let sounds = [
        TestFile::new().stream(&session),
        session.stream(open_other).wait().unwrap(),
        ClipSound::from(ramp()),
    ];
    session.transport().play(At::NextBlock).unwrap();
    let heard = sounds.map(|sound| {
        let config = ClipConfig::new(Beat::ZERO);
        session.patch(song(&sound, config)).unwrap();
        render(&mut offline, 1_000)[999]
    });
    assert_eq!(heard, [ramp_value(999), 0.75, ramp_value(2_999)]);
}

#[test]
fn a_refused_patch_leaves_a_streamed_clip_as_it_is() {
    let (session, mut offline) = offline_session();
    let file = TestFile::new();
    let sound = file.stream(&session);
    let config = ClipConfig::new(Beat::ZERO);
    session.patch(song(&sound, config.clone())).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 1_000);
    let mut patch = song(&sound, config.clone().with_gain(Gain::new(0.1)));
    patch.extend([wire(CLIP.output(1), Speakers)]);
    let refused = session.patch(patch).unwrap_err();
    assert!(matches!(refused, PatchError::MissingOutput { .. }));
    assert_eq!(render(&mut offline, 1_000)[999], ramp_value(1_999));
    // A sound of two frames is too short for the layout of the other one.
    let layout = SampleLayout::new(Samples::new(2)).unwrap();
    let refused = session
        .patch(song(&sound, config.with_layout(layout)))
        .unwrap_err();
    assert!(matches!(refused, PatchError::Clip { id: 1, .. }));
    assert_eq!(render(&mut offline, 1_000)[999], ramp_value(2_999));
}

/// An app with more than one kind of error boxes them, and tells them apart by their type.
#[test]
fn opening_a_stream_can_fail_with_a_boxed_error() {
    let (session, _offline) = offline_session();
    let open = || -> Result<MemorySource<TestSample>, Box<dyn Error + Send + Sync>> {
        Err(Box::new(io::Error::other("the file is gone")))
    };
    let Err(StreamError::Open(error)) = session.stream(open).wait() else {
        panic!("it cannot be opened");
    };
    assert!(error.get_ref().is::<io::Error>(), "{error:?}");
}

/// The threads that the session opens sounds on. It runs four at most.
const WORKER_THREADS: usize = 4;

#[test]
fn a_sound_is_opened_on_a_thread_of_the_session() {
    let (session, _offline) = offline_session();
    let (opened_on, opened) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let may_go_on = Mutex::new(may_go_on);
    let task = session.stream(move || {
        opened_on.send(thread::current().id()).unwrap();
        may_go_on.lock().recv_timeout(TIMEOUT).unwrap();
        Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)))
    });
    // The call has returned, while the file is not open yet.
    assert!(!task.is_finished());
    assert_ne!(
        opened.recv_timeout(TIMEOUT).unwrap(),
        thread::current().id()
    );
    go_on.send(()).unwrap();
    assert_eq!(task.wait().unwrap().frames(), Samples::new(10));
}

#[test]
fn a_source_that_panics_ends_the_task() {
    let (session, _offline) = offline_session();
    let open = || -> Result<MemorySource<TestSample>, BufferError> { panic!("no such drive") };
    let Err(StreamError::Panicked(message)) = session.stream(open).wait() else {
        panic!("the panic is not told");
    };
    assert_eq!(message, "no such drive");
    // The thread goes on to the next one.
    let open = || Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)));
    session.stream(open).wait().unwrap();
}

#[test]
fn a_dropped_stream_task_opens_nothing() {
    let (session, _offline) = offline_session();
    // Takes every thread, so that what comes after them waits.
    let mut release_senders = Vec::new();
    let blocked_tasks: Vec<_> = (0..WORKER_THREADS)
        .map(|_| {
            let (opening, is_opening) = mpsc::channel();
            let (release, is_released) = mpsc::channel::<()>();
            let is_released = Mutex::new(is_released);
            let task = session.stream(move || {
                opening.send(()).unwrap();
                // It goes on once the sender is dropped.
                let _ = is_released.lock().recv_timeout(TIMEOUT);
                Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)))
            });
            is_opening.recv_timeout(TIMEOUT).unwrap();
            release_senders.push(release);
            task
        })
        .collect();
    let open_count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&open_count);
    let dropped_task = session.stream(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)))
    });
    drop(dropped_task);
    let open = || Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)));
    let later_task = session.stream(open);
    // One thread is free, and takes the two in the order of the calls.
    release_senders.pop();
    later_task.wait().unwrap();
    assert_eq!(open_count.load(Ordering::SeqCst), 0);
    drop(release_senders);
    for task in blocked_tasks {
        task.wait().unwrap();
    }
}

#[test]
fn a_stream_of_a_closed_session_ends() {
    let (session, offline) = offline_session();
    drop(offline);
    let open = || Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)));
    assert!(matches!(
        session.stream(open).wait(),
        Err(StreamError::Closed)
    ));
}

#[test]
fn a_session_that_closes_while_a_file_opens_ends_the_task_as_closed() {
    let (session, offline) = offline_session();
    let (opening, is_opening) = mpsc::channel();
    let (release, is_released) = mpsc::channel::<()>();
    let is_released = Mutex::new(is_released);
    let task = session.stream(move || {
        opening.send(()).unwrap();
        // It goes on once the sender is dropped.
        let _ = is_released.lock().recv_timeout(TIMEOUT);
        Ok::<_, BufferError>(MemorySource::new(short_silence(SampleRate::HZ_48000)))
    });
    is_opening.recv_timeout(TIMEOUT).unwrap();
    drop(offline);
    drop(release);
    let result = task.wait();
    assert!(matches!(result, Err(StreamError::Closed)), "{result:?}");
}

/// Ten frames of silence at `rate`.
fn short_silence(rate: SampleRate) -> AudioBuf<TestSample> {
    mono_sound(rate, &[0.0; 10])
}

#[test]
fn a_sound_that_cannot_be_streamed_says_why() {
    let (session, _offline) = offline_session();
    let file = TestFile::new();
    file.set_behavior(Behavior::CannotOpen);
    let error = session.stream(move || file.open()).wait().unwrap_err();
    let StreamError::Open(source) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(disk_error(source), Some(&DiskError::Gone));
    assert_eq!(source.to_string(), "the disk is gone");

    let slow = mono_sound(SampleRate::HZ_44100, &[0.0; 10]);
    let open = move || Ok::<_, BufferError>(MemorySource::new(slow.clone()));
    let refused = session.stream(open).wait().unwrap_err();
    assert!(matches!(
        refused,
        StreamError::Rate {
            sound: SampleRate::HZ_44100,
            session: SampleRate::HZ_48000,
        }
    ));
}

/// Returns the sound of `file` once a clip of another session has played it. The sound keeps the
/// source that it was looked at with for the first clip, so the clips after that one open the
/// file themselves.
fn stream_and_play_once(
    file: &TestFile,
    session: &Session<u32, TestSample>,
) -> ClipSound<TestSample> {
    let sound = file.stream(session);
    let (other, mut offline) = offline_session();
    other
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    other.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 64);
    sound
}

/// A clip that starts to play while the file behaves in one way.
struct FailedClip {
    offline: Offline<u32, TestSample>,
    events: Events<Event>,
    file: TestFile,
    controls: NodeControls<ClipControls<TestSample>>,
    session: Session<u32, TestSample>,
}

/// Plays such a clip, and checks that it says why it is silent, once.
#[track_caller]
fn assert_fails(behavior: Behavior, is_expected: &dyn Fn(&WorkError) -> bool) -> FailedClip {
    let (session, mut offline) = offline_session();
    let mut events = session.events();
    let file = TestFile::new();
    let sound = stream_and_play_once(&file, &session);
    file.set_behavior(behavior);
    session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let controls = session.controls(CLIP).unwrap();

    assert_eq!(render(&mut offline, 1_000), [0.0; 1_000]);
    let error = next_failure(&mut events);
    assert!(is_expected(&error), "{error:?}");
    let fault = controls.now().fault().expect("it has failed");
    assert!(is_same_error(&fault, &error));
    assert_ne!(controls.now().losses(), ClipLosses::default());
    // It is said once.
    render(&mut offline, 1_000);
    assert!(events.try_next().is_none());
    FailedClip {
        offline,
        events,
        file,
        controls,
        session,
    }
}

/// Tries the clip of [`assert_fails`] again, while the file behaves as before and then well.
#[track_caller]
fn assert_recovers(mut failed: FailedClip, is_expected: &dyn Fn(&WorkError) -> bool) {
    // It fails again.
    failed.controls.now().retry();
    render(&mut failed.offline, 1_000);
    assert!(is_expected(&next_failure(&mut failed.events)));

    failed.file.set_behavior(Behavior::Works);
    failed.controls.now().retry();
    let heard = render(&mut failed.offline, 1_000);
    assert_eq!(heard[999], ramp_value(3_999));
    // Once to look at it. What cannot be read is closed, and opened again.
    assert_eq!(failed.file.open_count(), 4);
    assert!(is_playable(&failed.controls));
    assert!(failed.events.try_next().is_none());
    drop(failed.session);
}

/// Whether an error is the one of a way to fail.
type IsItsError = fn(&WorkError) -> bool;

/// Returns each way a file can fail, and whether an error is the one of that way.
fn ways_to_fail() -> [(Behavior, IsItsError); 6] {
    let is_gone: IsItsError = |error| disk_error(error) == Some(&DiskError::Gone);
    [
        (Behavior::CannotOpen, is_gone),
        (Behavior::CannotRead, is_gone),
        (Behavior::CannotReadAndPanicsInDrop, is_gone),
        (Behavior::EndsEarly, ended_early),
        (Behavior::IsShorter, |error| {
            matches!(source_error(error), Some(ClipSourceError::Changed { .. }))
        }),
        (Behavior::PanicsInRead, |error| {
            let message = "a bug in the source".to_owned();
            source_error(error) == Some(&ClipSourceError::Panicked(message))
        }),
    ]
}

#[test]
fn a_clip_that_fails_says_why() {
    for (behavior, is_expected) in ways_to_fail() {
        assert_fails(behavior, &is_expected);
    }
}

/// The first clip of a sound reads the source that [`Session::stream`] looked at, so a failure of
/// that one is told like any other. It cannot be one of opening, which `stream` refuses, or of
/// another length than it was opened with.
#[test]
fn the_first_source_of_a_sound_can_fail() {
    let pitches = [
        ClipPitch::default(),
        ClipPitch::Kept(VocoderSettings::new()),
    ];
    let ways = ways_to_fail();
    let short_read: (Behavior, IsItsError) = (Behavior::EndsEarlyWithSound, ended_early);
    let ways = ways
        .into_iter()
        .filter(|(behavior, _)| !matches!(behavior, Behavior::CannotOpen | Behavior::IsShorter));
    for (behavior, is_expected) in ways.chain([short_read]) {
        for pitch in pitches {
            let (session, mut offline) = offline_session();
            let mut events = session.events();
            let file = TestFile::new();
            let sound = file.stream(&session);
            file.set_behavior(behavior);
            let config = ClipConfig::new(Beat::ZERO).with_pitch(pitch);
            session.patch(song(&sound, config)).unwrap();
            session.transport().play(At::NextBlock).unwrap();
            assert_eq!(render(&mut offline, 1_000)[999], 0.0);
            let error = next_failure(&mut events);
            assert!(is_expected(&error), "{error:?}");
            let controls = session.controls(CLIP).unwrap();
            let fault = controls.now().fault().expect("it has failed");
            assert!(is_same_error(&fault, &error));
            // No other source was opened in place of the first.
            assert_eq!(file.open_count(), 1);
        }
    }
}

#[test]
fn a_clip_that_fails_can_be_tried_again() {
    for (behavior, is_expected) in ways_to_fail() {
        assert_recovers(assert_fails(behavior, &is_expected), &is_expected);
    }
}

/// Its node is not called any more, so the frames that stay silent are not counted one by one.
#[test]
fn a_clip_that_failed_before_it_loaded_anything_counts_no_further_losses() {
    for behavior in [
        Behavior::CannotOpen,
        Behavior::CannotRead,
        Behavior::EndsEarly,
    ] {
        let mut failed = assert_fails(behavior, &|_| true);
        let lost = failed.controls.now().losses();
        assert_eq!(lost.not_loaded, Samples::new(1_000));
        assert_eq!(render(&mut failed.offline, 4_000), [0.0; 4_000]);
        assert_eq!(failed.controls.now().losses(), lost);
    }
}

/// A cue is a beat that the song may jump to, so what a clip plays there is kept in memory. It is
/// what the app set through the controls, and stays when a patch builds the node anew.
#[test]
fn cues_stay_when_a_patch_makes_a_new_node() {
    // Far into a sound that is much longer than a clip keeps in memory.
    const CUE: usize = 100 * BEAT;
    let capacity = StreamCapacity {
        cues: 1,
        ..StreamCapacity::default()
    };
    for is_new_node in [false, true] {
        let (session, mut offline) = offline_session();
        let long = || TestFile::with_audio(ramp_of(120 * BEAT));
        let (first, second) = (long(), long());
        let sound = first.stream(&session).with_capacity(capacity);
        session
            .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
            .unwrap();
        let cue = Beat::new((CUE / BEAT) as f64);
        let controls = session.controls(CLIP).unwrap();
        controls.now().set_cues(&[cue]).unwrap();
        wait_until(|| {
            render(&mut offline, 1_000);
            first.read_up_to() >= CUE + 1_000
        });
        // Another streamed sound takes a new node.
        let (sound, file) = if is_new_node {
            (second.stream(&session).with_capacity(capacity), &second)
        } else {
            (sound, &first)
        };
        session
            .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
            .unwrap();
        // Offline it reads a part before each block.
        wait_until(|| {
            render(&mut offline, 1_000);
            file.read_up_to() >= CUE + 1_000
        });
        // From here on, only what is in memory can be heard.
        file.set_behavior(Behavior::CannotRead);
        // So that the seek and the play do not wait for the graph of the patch.
        render(&mut offline, 3 * 512);
        session.transport().seek(cue, At::NextBlock).unwrap();
        session.transport().play(At::NextBlock).unwrap();
        let heard = render(&mut offline, 1_000);
        assert_eq!(heard[999], ramp_value(CUE + 999), "new node: {is_new_node}");
    }
}

#[test]
fn a_sound_without_room_for_the_cues_is_refused() {
    let (session, _offline) = offline_session();
    let file = TestFile::new();
    let capacity = StreamCapacity {
        cues: 1,
        ..StreamCapacity::default()
    };
    let sound = file.stream(&session).with_capacity(capacity);
    session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    let controls = session.controls(CLIP).unwrap();
    controls.now().set_cues(&[Beat::new(1.0)]).unwrap();
    let without_room = song(&file.stream(&session), ClipConfig::new(Beat::ZERO));
    let refused = session.patch(without_room).unwrap_err();
    assert!(matches!(
        refused,
        PatchError::Clip {
            id: 1,
            error: ClipError::Cues { cues: 1, most: 0 },
        }
    ));
}

/// Such as one that is still being copied.
#[test]
fn a_file_that_is_whole_at_the_next_try_is_read() {
    let file = TestFile::new();
    let (session, mut offline) = session_builder().offline().unwrap();
    let sound = stream_and_play_once(&file, &session);
    file.set_behavior(Behavior::EndsEarlyWithSound);
    session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline, 1_000)[999], 0.0);
    let controls = session.controls(CLIP).unwrap();
    let fault = controls.now().fault().expect("it has failed");
    assert!(ended_early(&fault), "{fault:?}");
    file.set_behavior(Behavior::Works);
    controls.now().retry();
    assert_eq!(render(&mut offline, 1_000)[999], ramp_value(1_999));
    // To look at it, which the play before this one then read, and for each of the two tries.
    assert_eq!(file.open_count(), 3);
}

#[test]
fn a_failed_clip_that_is_removed_leaves_nothing() {
    for behavior in [Behavior::CannotRead, Behavior::EndsEarly] {
        let file = TestFile::new();
        let mut playing = Playing::reading(&file, behavior).0;
        wait_until(|| {
            playing.render();
            playing.clip.now().fault().is_some()
        });
        assert_eq!(file.open_count(), file.close_count());
        playing.session.patch(Patch::new()).unwrap();
        // The controls of a clip have its sound, so the app lets go of them.
        let Playing {
            session: _session,
            mut driver,
            device,
            clip,
        } = playing;
        drop(clip);
        wait_until(|| {
            driver.poll(Instant::now());
            device.render(64).unwrap();
            file.is_unused()
        });
    }
}

#[test]
fn an_error_that_panics_in_its_drop_does_not_stop_the_reader() {
    let file = TestFile::new();
    let mut playing = Playing::reading(&file, Behavior::HasPanickingError).0;
    // Nobody reads the events, so no event has a clone of the error.
    drop(playing.session.events());
    let clip = playing.clip.clone();
    wait_until(|| {
        playing.render();
        clip.now().fault().is_some()
    });
    file.set_behavior(Behavior::Works);
    let open_count = file.open_count();
    clip.now().retry();
    // The state has a clone of the error. If this looked at it now, the last one could end here.
    wait_until(|| file.open_count() > open_count);
    playing.wait_until_ready();
}

#[test]
fn a_new_clip_in_a_refused_patch_is_not_read() {
    const SLOW: Key<OscillatorControls> = Key::new(2);
    let playing = Playing::new(&TestFile::new());
    let file = TestFile::new();
    let sound = file.stream(&playing.session);
    let slow_node = node(SLOW, Uncompared(file.clone()), |file| {
        // Time for the thread to open the file.
        let end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < end && file.0.open_count() == 1 {
            thread::sleep(Duration::from_millis(1));
        }
        let amplitude = Amplitude::new(0.0).unwrap();
        Oscillator::new(OscillatorWave::Sine, Hz::new(440.0), amplitude)
    });
    let config = ClipConfig::new(Beat::ZERO);
    let patch = (
        song(&sound, config),
        slow_node,
        wire(CLIP.output(1), Speakers),
    );
    assert!(playing.session.patch(patch).is_err());
    assert_eq!(file.open_count(), 1);
    drop(sound);
    assert!(file.is_unused());
}

#[test]
fn a_clip_goes_on_where_it_failed() {
    let (session, mut offline) = offline_session();
    let file = TestFile::new();
    let sound = file.stream(&session);
    session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 1_000);
    file.set_behavior(Behavior::CannotRead);
    let controls = session.controls(CLIP).unwrap();
    // What was read before still plays.
    assert_eq!(render(&mut offline, 1_000)[999], ramp_value(1_999));
    render(&mut offline, 4 * BEAT);
    assert!(controls.now().fault().is_some());
    file.set_behavior(Behavior::Works);
    controls.now().retry();
    let heard = render(&mut offline, 1_000);
    assert_eq!(heard[999], ramp_value(4 * BEAT + 2_999));
}

#[test]
fn a_clip_is_read_while_the_device_plays() {
    let mut playing = Playing::new(&TestFile::new());
    playing.wait_until_ready();
    // Past three blocks of the session, so that the play does not wait for the graph of the patch.
    for _ in 0..4 * 512 / 64 {
        playing.render();
    }
    playing.session.transport().play(At::NextBlock).unwrap();
    // Longer than what is read before it starts, no faster than a device plays.
    for block in 0..2_250 {
        let value = playing.render();
        assert!(block < 2 || value > 0.0, "block {block} is silent");
        thread::sleep(Duration::from_secs_f64(64.0 / 48_000.0));
    }
    assert_eq!(playing.clip.now().losses(), ClipLosses::default());
}

/// One thread reads for all clips. A clip whose source is slow is behind, and says so in every
/// block. That does not make it more urgent than a clip that has read ahead.
#[test]
fn a_clip_beside_a_slow_source_is_not_starved() {
    const SLOW: Key<ClipControls<TestSample>> = Key::new(2);
    let slow_file = TestFile::new();
    let (mut playing, sound) = Playing::with_sound(&TestFile::new());
    let slow = slow_file.stream(&playing.session);
    slow_file.set_behavior(Behavior::ReadsSlowly);
    playing.wait_until_ready();
    playing.session.transport().play(At::NextBlock).unwrap();
    for _ in 0..3 {
        playing.render();
    }
    // It comes in while the song plays, so it is behind from its first block on.
    let patch = (
        song(&sound, ClipConfig::new(Beat::ZERO)),
        clip(SLOW, slow, ClipConfig::new(Beat::ZERO)),
        wire(SLOW, Speakers),
    );
    playing.session.patch(patch).unwrap();
    let slow = playing.session.controls(SLOW).unwrap();
    // Two seconds and a half, no faster than a sound card would ask for them.
    for _ in 0..250 {
        playing.driver.poll(Instant::now());
        playing.device.render(480).unwrap();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        slow.now().losses().not_loaded > Samples::ZERO,
        "the slow one was behind"
    );
    // A read for the slow one can be in the way of one for this: a few blocks, not a part of the
    // song.
    let lost = playing.clip.now().losses().not_loaded;
    assert!(lost < Samples::new(6_000), "{lost:?} frames lost");
}

#[test]
fn a_seek_makes_the_thread_read_at_once() {
    let mut playing = Playing::new(&TestFile::new());
    playing.wait_until_ready();
    let mut times = Vec::new();
    for seek in 0..24 {
        let beat = Beat::new(f64::from(seek % 2) * 5.0);
        let transport = playing.session.transport();
        transport.seek(beat, At::NextBlock).unwrap();
        assert!(!playing.clip.now().is_ready());
        let start = Instant::now();
        playing.wait_until_ready();
        times.push(start.elapsed());
    }
    // Without that, about half of them would take an eighth of a second or more. The three slowest
    // do not count: the machine can have halted the test in them.
    times.sort();
    assert!(times[20] < Duration::from_millis(80), "{times:?}");
}

/// A clip that has all it needs is looked at again a quarter of a second later. A node that runs
/// out before that says so.
#[test]
fn a_clip_that_ran_out_is_read_at_once() {
    let mut playing = Playing::new(&TestFile::new());
    playing.wait_until_ready();
    playing.session.transport().play(At::NextBlock).unwrap();
    let mut waited = Duration::ZERO;
    for _ in 0..5 {
        playing.render();
        // So that the thread has read what it wants to, and waits.
        thread::sleep(Duration::from_millis(30));
        // 1.1 seconds at once, more than is read ahead. The driver is not polled, which would
        // wake the thread for other reasons.
        for _ in 0..11 {
            playing.device.render(4_800).unwrap();
        }
        let start = Instant::now();
        wait_until(|| {
            let frames = playing.device.render(64).unwrap();
            frames[frames.len() - 2] > 0.0
        });
        waited += start.elapsed();
    }
    // Without that, most would take a fifth of a second.
    assert!(waited < Duration::from_millis(400), "{waited:?}");
}

#[test]
fn a_closed_session_closes_the_files() {
    let file = TestFile::new();
    let mut playing = Playing::new(&file);
    playing.wait_until_ready();
    assert_eq!((file.open_count(), file.close_count()), (1, 0));
    file.set_behavior(Behavior::PanicsInDrop);
    let mut events = playing.session.events();
    drop(playing);
    wait_until(|| file.close_count() == 1);
    while events.try_next().is_some() {}
    assert!(events.is_closed());
}

#[test]
fn a_removed_clip_closes_its_file() {
    let file = TestFile::new();
    let mut playing = Playing::new(&file);
    playing.wait_until_ready();
    playing.session.patch(Patch::new()).unwrap();
    wait_until(|| {
        playing.render();
        file.close_count() == 1
    });
}

/// Settings of the app that panic when they are dropped.
#[derive(PartialEq)]
struct PanickingSettings;

impl Drop for PanickingSettings {
    fn drop(&mut self) {
        panic!("a bug in the app");
    }
}

#[test]
fn a_panic_in_the_drop_of_a_removed_node_does_not_stop_a_new_clip() {
    const TONE: Key<OscillatorControls> = Key::new(2);
    let (session, mut offline) = session_builder().offline().unwrap();
    let sound = TestFile::new().stream(&session);
    let tone = node(TONE, PanickingSettings, |_| {
        let amplitude = Amplitude::new(0.0).unwrap();
        Oscillator::new(OscillatorWave::Sine, Hz::new(440.0), amplitude)
    });
    session.patch(tone).unwrap();
    let new_clip = song(&sound, ClipConfig::new(Beat::ZERO));
    let patched = catch_unwind(AssertUnwindSafe(|| session.patch(new_clip).map(|_| ())));
    assert!(patched.is_err());
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline, 1_000)[999], ramp_value(999));
}

/// The clip is found by the number it was added under, so its failures are still told after a
/// patch that names it with an equal id of another hash.
#[test]
fn a_clip_that_is_kept_under_another_hash_still_says_that_it_failed() {
    let device = TestDevice::new("speakers");
    let output = device.clone();
    let builder = session_builder().output_devices(move || [output.clone()]);
    let (session, mut driver): (Session<Salted, TestSample>, Driver<Salted, TestSample>) =
        builder.build().unwrap();
    for _ in 0..3 {
        driver.poll(Instant::now());
    }
    let file = TestFile::new();
    let opened = file.clone();
    let sound: ClipSound<TestSample> = session.stream(move || opened.open()).wait().unwrap();
    let song = |salt| {
        let key: Key<ClipControls<TestSample>, Salted> = Key::new(Salted { name: 1, salt });
        let config = ClipConfig::new(Beat::ZERO);
        (
            clip(key.clone(), sound.clone(), config),
            wire(key, Speakers),
        )
    };
    file.set_behavior(Behavior::CannotRead);
    let mut events = session.events();
    session.patch(song(10)).unwrap();
    session.patch(song(20)).unwrap();
    // The threads of the session tell of it by the number of the node.
    let mut told = None;
    wait_until(|| {
        driver.poll(Instant::now());
        device.render(64).unwrap();
        told = events
            .try_next()
            .filter(|e| matches!(e, Event::NodeFailed { .. }));
        told.is_some()
    });
    assert!(
        matches!(&told, Some(Event::NodeFailed { id: Some(id), .. }) if id.name == 1),
        "{told:?}"
    );
}

/// A source whose first read waits until the test lets it fail.
struct LateSource {
    memory: MemorySource<TestSample>,
    state: Arc<LateState>,
}

#[derive(Default)]
struct LateState {
    is_reading: AtomicBool,
    may_fail: AtomicBool,
    is_dropped: AtomicBool,
}

impl Drop for LateSource {
    fn drop(&mut self) {
        self.state.is_dropped.store(true, Ordering::SeqCst);
    }
}

impl AudioSource<TestSample> for LateSource {
    type Error = DiskError;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.memory.frames()
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), DiskError> {
        Ok(self.memory.seek(frame)?)
    }

    fn read(&mut self, _: InterleavedMut<'_, TestSample>) -> Result<Samples, DiskError> {
        self.state.is_reading.store(true, Ordering::SeqCst);
        wait_until(|| self.state.may_fail.load(Ordering::SeqCst));
        Err(DiskError::Gone)
    }
}

/// An error of a clip that a patch has replaced is not told as one of the new clip, which has the
/// same key.
#[test]
fn a_late_error_of_a_replaced_clip_is_not_told() {
    let good = TestFile::new();
    let (mut playing, good_sound) = Playing::with_sound(&good);
    playing.wait_until_ready();
    let state = Arc::new(LateState::default());
    let shared = Arc::clone(&state);
    let audio = ramp();
    let late = playing
        .session
        .stream(move || {
            Ok::<_, DiskError>(LateSource {
                memory: MemorySource::new(audio.clone()),
                state: Arc::clone(&shared),
            })
        })
        .wait()
        .unwrap();
    let mut events = playing.session.events();
    while events.try_next().is_some() {}
    playing
        .session
        .patch(song(&late, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    wait_until(|| {
        playing.render();
        state.is_reading.load(Ordering::SeqCst)
    });
    playing
        .session
        .patch(song(&good_sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    state.may_fail.store(true, Ordering::SeqCst);
    // The thread lets go of the source after it has told of the error.
    wait_until(|| {
        playing.render();
        state.is_dropped.load(Ordering::SeqCst)
    });
    let told = events.try_next();
    assert!(told.is_none(), "{told:?}");
}

/// A source that ends early the first time it is read, and asks its clip to try again as the clip
/// closes it.
struct EndsOnce {
    memory: MemorySource<TestSample>,
    state: Arc<EndsOnceState>,
    has_ended: bool,
}

#[derive(Default)]
struct EndsOnceState {
    clip: tutti_rt_lock::Mutex<Option<ClipControls<TestSample>>>,
    was_read: AtomicBool,
    /// Whether the clip was trying again when its source had been closed.
    was_retrying: AtomicBool,
}

impl AudioSource<TestSample> for EndsOnce {
    type Error = DiskError;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.memory.frames()
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), DiskError> {
        Ok(self.memory.seek(frame)?)
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> Result<Samples, DiskError> {
        if self.state.was_read.swap(true, Ordering::SeqCst) {
            return Ok(self.memory.read(out)?);
        }
        wait_until(|| self.state.clip.lock().is_some());
        self.has_ended = true;
        Ok(Samples::ZERO)
    }
}

impl Drop for EndsOnce {
    fn drop(&mut self) {
        if !self.has_ended {
            return;
        }
        if let Some(clip) = self.state.clip.lock().take() {
            clip.retry();
            let was_retrying = clip.fault().is_none();
            self.state
                .was_retrying
                .store(was_retrying, Ordering::SeqCst);
        }
    }
}

/// A clip can be asked to try again before the session has told of its failure. It is told all the
/// same. Here the source asks as it is closed, which is before the clip's work returns its error.
#[test]
fn a_clip_that_is_retrying_still_says_that_it_failed() {
    let mut playing = Playing::new(&TestFile::new());
    let state = Arc::new(EndsOnceState::default());
    let shared = Arc::clone(&state);
    let audio = ramp();
    let sound = playing
        .session
        .stream(move || {
            Ok::<_, DiskError>(EndsOnce {
                memory: MemorySource::new(audio.clone()),
                state: Arc::clone(&shared),
                has_ended: false,
            })
        })
        .wait()
        .unwrap();
    let mut events = playing.session.events();
    while events.try_next().is_some() {}
    playing
        .session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    let controls = playing.session.controls(CLIP).unwrap().now().clone();
    *state.clip.lock() = Some(controls);
    let mut told = None;
    wait_until(|| {
        playing.render();
        told = events.try_next();
        told.is_some()
    });
    assert!(state.was_retrying.load(Ordering::SeqCst));
    assert!(
        matches!(&told, Some(Event::NodeFailed { id: Some(1), error, .. }) if ended_early(error)),
        "{told:?}"
    );
}

/// A source whose read waits to be released, and then fails.
struct FailsWhenReleased {
    memory: MemorySource<TestSample>,
    is_reading: Arc<AtomicBool>,
    is_released: Arc<AtomicBool>,
}

impl AudioSource<TestSample> for FailsWhenReleased {
    type Error = DiskError;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.memory.frames()
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), DiskError> {
        Ok(self.memory.seek(frame)?)
    }

    fn read(&mut self, _: InterleavedMut<'_, TestSample>) -> Result<Samples, DiskError> {
        self.is_reading.store(true, Ordering::SeqCst);
        wait_until(|| self.is_released.load(Ordering::SeqCst));
        Err(DiskError::Gone)
    }
}

/// The error waits for the patch that replaces its node, and the new node is not blamed for it.
#[test]
fn a_failure_of_a_node_that_a_patch_replaces_meanwhile_is_not_told() {
    let file = TestFile::new();
    let (mut playing, good) = Playing::with_sound(&file);
    playing.wait_until_ready();
    let is_reading = Arc::new(AtomicBool::new(false));
    let is_released = Arc::new(AtomicBool::new(false));
    let (reading, released) = (Arc::clone(&is_reading), Arc::clone(&is_released));
    let audio = ramp();
    let failing = playing
        .session
        .stream(move || {
            Ok::<_, DiskError>(FailsWhenReleased {
                memory: MemorySource::new(audio.clone()),
                is_reading: Arc::clone(&reading),
                is_released: Arc::clone(&released),
            })
        })
        .wait()
        .unwrap();
    let clip = song(&failing, ClipConfig::new(Beat::ZERO));
    playing.session.patch(clip).unwrap();
    wait_until(|| {
        playing.render();
        is_reading.load(Ordering::SeqCst)
    });
    let mut events = playing.session.events();
    while events.try_next().is_some() {}
    // The read fails while this patch builds a node, and holds what the report needs.
    const OTHER: Key<NoControls> = Key::new(2);
    let slow = node(OTHER, Uncompared(is_released), |is_released| {
        is_released.0.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(300));
        (Delay(0), NoControls)
    });
    let clip = song(&good, ClipConfig::new(Beat::ZERO));
    playing.session.patch((clip, slow)).unwrap();
    for _ in 0..300 {
        playing.render();
        while let Some(event) = events.try_next() {
            let is_failure = matches!(event, Event::NodeFailed { .. });
            assert!(!is_failure, "{event:?}");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_wait_for_readiness_ends_once_the_clip_has_read() {
    let mut playing = Playing::new(&TestFile::new());
    playing.wait_until_ready();
    let transport = playing.session.transport().clone();
    transport.seek(Beat::new(4.0), At::NextBlock).unwrap();
    let mut ready = playing.session.ready();
    playing.driver.poll(Instant::now());
    // Nothing has been rendered since the seek.
    assert!(matches!(ready.try_wait(), Err(TryWaitError::Pending)));
    wait_until(|| {
        playing.render();
        !matches!(ready.try_wait(), Err(TryWaitError::Pending))
    });
    assert!(playing.clip.now().is_ready());
}

#[test]
fn a_wait_for_readiness_ends_where_nothing_is_rendered() {
    let mut playing = Playing::new(&TestFile::new());
    playing.wait_until_ready();
    let transport = playing.session.transport().clone();
    playing.device.unplug();
    for _ in 0..4 {
        playing.driver.poll(Instant::now() + Duration::from_secs(1));
    }
    transport.seek(Beat::new(8.0), At::NextBlock).unwrap();
    let ready = playing.session.ready();
    playing.driver.poll(Instant::now() + Duration::from_secs(2));
    assert!(ready.is_finished());
    assert_eq!(ready.wait(), Err(ReadyError::NotRendered));
}

#[test]
fn offline_readiness_is_answered_at_once() {
    let (session, mut offline) = offline_session();
    let file = TestFile::new();
    let sound = file.stream(&session);
    session
        .patch(song(&sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    let not_yet = session.ready();
    assert!(not_yet.is_finished());
    assert_eq!(not_yet.wait(), Err(ReadyError::NotRendered));
    wait_until(|| {
        render(&mut offline, 64);
        session.ready().wait().is_ok()
    });
}

#[test]
fn a_closed_session_says_so_to_a_wait_for_readiness() {
    let (session, offline) = offline_session();
    drop(offline);
    let ready = session.ready();
    assert!(ready.is_finished());
    assert_eq!(ready.wait(), Err(ReadyError::Closed));
}
