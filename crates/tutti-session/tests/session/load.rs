//! Loading sound into memory.

use crate::TestSample;
use crate::support::mono_sound;
use crate::support::session_builder;
use std::error::Error as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::task::{Context, Wake, Waker};
use std::thread;
use std::time::Duration;

use crate::support::loaded;
use futures_lite::future::block_on;
use tutti_nodes_stream::{ClipSource, MemorySource};
use tutti_session::tutti_buffers::{AudioBuf, ChannelMap, InterleavedMut, SignalSpec};
use tutti_session::tutti_graph::{Frame, SampleRate, Samples};
use tutti_session::web_time::Instant;
use tutti_session::{ClipSound, LoadError, Offline, Session, Task, TryWaitError, WaitTimeoutError};

/// Longer than anything here takes, even on a busy machine.
const TIMEOUT: Duration = Duration::from_secs(20);

fn offline_session() -> (Session<u32, TestSample>, Offline<u32, TestSample>) {
    session_builder().offline().unwrap()
}

fn ramp(frames: u16, sample_rate: SampleRate) -> AudioBuf<TestSample> {
    let values: Vec<f32> = (0..frames)
        .map(|frame| f32::from(frame) / 65_536.0)
        .collect();
    mono_sound(sample_rate, &values)
}

/// What a [`TestSource`] does when it is read.
enum OnRead {
    Fail,
    End,
    Panic,
    /// Says that it is read, and waits until the test drops the sender.
    WaitFor(Sender<()>, Receiver<()>),
}

/// Silence of `frames` at 48 kHz.
struct TestSource {
    frames: usize,
    on_read: OnRead,
    read_frames: Arc<AtomicUsize>,
    /// Set when the source is dropped.
    is_dropped: Arc<AtomicBool>,
}

impl TestSource {
    fn new(on_read: OnRead) -> Self {
        Self {
            frames: 100,
            on_read,
            read_frames: Arc::default(),
            is_dropped: Arc::default(),
        }
    }

    /// Returns a source that waits when it is read, what tells that it is read, and what it waits
    /// for the drop of.
    fn waiting() -> (Self, Receiver<()>, Sender<()>) {
        let (read_sender, is_read) = channel();
        let (go_on, waits_for) = channel();
        let source = Self::new(OnRead::WaitFor(read_sender, waits_for));
        (source, is_read, go_on)
    }
}

impl Drop for TestSource {
    fn drop(&mut self) {
        self.is_dropped.store(true, Ordering::SeqCst);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the disk is gone")]
struct DiskError;

impl ClipSource<TestSample> for TestSource {
    type Error = DiskError;

    fn spec(&self) -> SignalSpec {
        SignalSpec::new(ChannelMap::MONO, SampleRate::HZ_48000)
    }

    fn frames(&self) -> Samples {
        Samples::new(self.frames)
    }

    fn position(&self) -> Frame {
        Frame::new(0)
    }

    fn seek(&mut self, _: Frame) -> Result<(), DiskError> {
        Ok(())
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> Result<Samples, DiskError> {
        match &self.on_read {
            OnRead::Fail => Err(DiskError),
            OnRead::End => Ok(Samples::ZERO),
            OnRead::Panic => panic!("a bug in the source"),
            OnRead::WaitFor(is_read, waits_for) => {
                let _ = is_read.send(());
                let _ = waits_for.recv();
                let frames = out.frames();
                self.read_frames.fetch_add(frames.get(), Ordering::SeqCst);
                Ok(frames)
            }
        }
    }
}

pub(crate) fn wait_until(mut is_done: impl FnMut() -> bool) {
    let steps = TIMEOUT.as_millis();
    for _ in 0..steps {
        if is_done() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("it did not happen in {TIMEOUT:?}");
}

#[test]
fn a_loaded_sound_has_the_frames_of_the_source() {
    let (session, _offline) = offline_session();
    let audio = ramp(60_000, SampleRate::HZ_48000);
    let task = session.load(MemorySource::new(audio.clone()));
    wait_until(|| task.is_finished());
    assert_eq!(task.progress(), 1.0);
    let sound = task.wait().unwrap();
    assert_eq!(
        loaded(&sound).as_planes().plane(0),
        audio.as_planes().plane(0)
    );
    assert_eq!(sound.channels(), audio.spec().channels);
    assert_eq!(sound.sample_rate(), audio.spec().sample_rate);
}

#[test]
fn a_task_can_be_awaited() {
    let (session, _offline) = offline_session();
    let task = session.load(MemorySource::new(ramp(10, SampleRate::HZ_48000)));
    assert_eq!(block_on(task).unwrap().frames(), Samples::new(10));
}

#[test]
fn a_sound_is_converted_to_the_rate_of_the_session() {
    let (session, _offline) = offline_session();
    let level = mono_sound(SampleRate::HZ_44100, &[0.5; 44_100]);
    let sound = session.load(MemorySource::new(level)).wait().unwrap();
    assert_eq!(sound.sample_rate(), SampleRate::HZ_48000);
    assert_eq!(sound.frames(), Samples::new(48_000));
    let middle = loaded(&sound).as_planes().plane(0)[24_000];
    assert!((middle - 0.5).abs() < 1e-3, "{middle}");
}

/// A damaged file can hold any bits.
#[test]
fn a_sample_that_is_no_number_does_not_keep_a_sound_from_loading() {
    let (session, _offline) = offline_session();
    let mut samples = vec![0.5; 44_100];
    samples[1_000] = f32::NAN;
    let source = MemorySource::new(mono_sound(SampleRate::HZ_44100, &samples));
    let sound = session.load(source).wait().unwrap();
    assert_eq!(sound.frames(), Samples::new(48_000));
    let late = loaded(&sound).as_planes().plane(0)[40_000];
    assert!((late - 0.5).abs() < 1e-3, "{late}");
}

#[test]
fn progress_goes_up_while_a_sound_is_read() {
    let (session, _offline) = offline_session();
    let (mut source, is_read, go_on) = TestSource::waiting();
    // Several steps, and a wait in each read.
    source.frames = 1_000_000;
    let task = session.load(source);
    is_read.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(task.progress(), 0.0);
    assert!(!task.is_finished());
    let mut last_progress = 0.0;
    while last_progress == 0.0 {
        go_on.send(()).unwrap();
        is_read.recv_timeout(TIMEOUT).unwrap();
        last_progress = task.progress();
    }
    assert!(last_progress < 1.0, "{last_progress}");
    drop(go_on);
    assert_eq!(task.wait().unwrap().frames(), Samples::new(1_000_000));
}

#[test]
fn a_task_that_has_not_ended_can_be_waited_for_again() {
    let (session, _offline) = offline_session();
    let (source, is_read, go_on) = TestSource::waiting();
    let mut task = session.load(source);
    is_read.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(task.try_wait(), Err(TryWaitError::Pending)));
    for timeout in [Duration::ZERO, Duration::from_millis(5)] {
        let none = task.wait_timeout(timeout);
        assert!(matches!(none, Err(WaitTimeoutError::Timeout)), "{none:?}");
    }
    let passed = task.wait_deadline(Instant::now());
    assert!(
        matches!(passed, Err(WaitTimeoutError::Timeout)),
        "{passed:?}"
    );
    // It ends while it is waited for.
    let releasing = thread::spawn(move || {
        // So that the wait has most likely begun. What is asserted holds either way.
        thread::sleep(Duration::from_millis(20));
        drop(go_on);
    });
    let sound = task.wait_timeout(TIMEOUT).unwrap();
    assert_eq!(sound.frames(), Samples::new(100));
    releasing.join().unwrap();
    assert!(task.is_finished());
    assert!(matches!(task.try_wait(), Err(TryWaitError::Taken)));
    let again = task.wait_timeout(TIMEOUT);
    assert!(matches!(again, Err(WaitTimeoutError::Taken)), "{again:?}");
    let again = task.wait_deadline(Instant::now());
    assert!(matches!(again, Err(WaitTimeoutError::Taken)), "{again:?}");
}

#[test]
fn each_wait_says_why_a_task_failed() {
    let (session, _offline) = offline_session();
    let load = || session.load(TestSource::new(OnRead::Fail));
    let (mut tried, mut timed, mut dated) = (load(), load(), load());
    wait_until(|| tried.is_finished() && dated.is_finished());
    assert!(matches!(
        tried.try_wait(),
        Err(TryWaitError::Failed(LoadError::Read(_)))
    ));
    assert!(matches!(
        timed.wait_timeout(TIMEOUT),
        Err(WaitTimeoutError::Failed(LoadError::Read(_)))
    ));
    assert!(matches!(
        dated.wait_deadline(Instant::now()),
        Err(WaitTimeoutError::Failed(LoadError::Read(_)))
    ));
}

/// The errors of the waits say what the error of the work says, and have its source.
#[test]
fn a_wait_error_shows_the_error_of_the_work() {
    let (session, _offline) = offline_session();
    let error = session.load(TestSource::new(OnRead::Fail)).wait();
    let error = error.unwrap_err();
    let (shown, cause) = (error.to_string(), error.source().unwrap().to_string());
    let failed = TryWaitError::Failed(error);
    assert_eq!(failed.to_string(), shown);
    assert_eq!(failed.source().unwrap().to_string(), cause);
    let TryWaitError::Failed(error) = failed else {
        unreachable!();
    };
    let failed = WaitTimeoutError::Failed(error);
    assert_eq!(failed.to_string(), shown);
    assert_eq!(failed.source().unwrap().to_string(), cause);
}

#[test]
fn a_source_that_fails_ends_the_task() {
    let (session, _offline) = offline_session();
    let load = |on_read| session.load(TestSource::new(on_read)).wait().unwrap_err();
    let LoadError::Read(error) = load(OnRead::Fail) else {
        panic!("not a read error");
    };
    assert!(error.is::<DiskError>());
    assert!(matches!(load(OnRead::End), LoadError::EndedEarly));
    let LoadError::Panicked(message) = load(OnRead::Panic) else {
        panic!("not a panic");
    };
    assert_eq!(message, "a bug in the source");
    // The threads go on.
    let source = MemorySource::new(ramp(10, SampleRate::HZ_48000));
    assert!(session.load(source).wait().is_ok());
}

#[test]
fn a_rate_that_cannot_be_converted_is_an_error() {
    let (session, _offline) = offline_session();
    let odd_rate = SampleRate::new(44_100.5).unwrap();
    let error = session.load(MemorySource::new(ramp(10, odd_rate))).wait();
    assert!(matches!(error, Err(LoadError::Convert(_))), "{error:?}");
}

#[test]
fn sounds_are_loaded_four_at_a_time() {
    let (session, _offline) = offline_session();
    let mut started = Vec::new();
    let mut go_on = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..5 {
        let (source, is_read, source_go_on) = TestSource::waiting();
        tasks.push(session.load(source));
        started.push(is_read);
        go_on.push(source_go_on);
    }
    for is_read in &started[..4] {
        is_read.recv_timeout(TIMEOUT).unwrap();
    }
    assert!(started[4].recv_timeout(Duration::from_millis(50)).is_err());
    // The first one makes room for the last.
    go_on.remove(0);
    started[4].recv_timeout(TIMEOUT).unwrap();
    drop(go_on);
    for task in tasks {
        assert!(task.wait().is_ok());
    }
}

#[test]
fn dropping_a_task_stops_the_work() {
    let (session, _offline) = offline_session();
    let (mut source, is_read, go_on) = TestSource::waiting();
    source.frames = 10_000_000;
    let is_dropped = Arc::clone(&source.is_dropped);
    let read_frames = Arc::clone(&source.read_frames);
    let task = session.load(source);
    is_read.recv_timeout(TIMEOUT).unwrap();
    drop(task);
    drop(go_on);
    wait_until(|| is_dropped.load(Ordering::SeqCst));
    assert!(read_frames.load(Ordering::SeqCst) < 1_000_000);
}

#[test]
fn a_task_ends_with_the_session() {
    let (session, offline) = offline_session();
    let mut waiting = Vec::new();
    let mut tasks: Vec<Task<ClipSound<TestSample>, LoadError>> = Vec::new();
    // Four that are read, and one that waits for them.
    for _ in 0..5 {
        let (mut source, is_read, go_on) = TestSource::waiting();
        source.frames = 1_000_000;
        tasks.push(session.load(source));
        waiting.push((is_read, go_on));
    }
    for (is_read, _) in &waiting[..4] {
        is_read.recv_timeout(TIMEOUT).unwrap();
    }
    drop(offline);
    drop(waiting);
    for task in tasks {
        assert!(matches!(task.wait(), Err(LoadError::Closed)));
    }
    let late = session.load(MemorySource::new(ramp(10, SampleRate::HZ_48000)));
    assert!(matches!(late.wait(), Err(LoadError::Closed)));
}

#[test]
fn a_sound_that_does_not_fit_into_memory_is_an_error() {
    let (session, _offline) = offline_session();
    let mut source = TestSource::new(OnRead::End);
    source.frames = usize::MAX / 1_000;
    let error = session.load(source).wait();
    assert!(matches!(error, Err(LoadError::OutOfMemory(_))), "{error:?}");
}

#[test]
fn a_waker_that_panics_stops_no_thread() {
    struct PanickingWaker;

    impl Wake for PanickingWaker {
        fn wake(self: Arc<Self>) {
            panic!("a bug in the executor");
        }
    }

    let (session, _offline) = offline_session();
    let waker = Waker::from(Arc::new(PanickingWaker));
    // One for each thread.
    for _ in 0..4 {
        let (source, is_read, go_on) = TestSource::waiting();
        let mut task = session.load(source);
        is_read.recv_timeout(TIMEOUT).unwrap();
        assert!(
            Pin::new(&mut task)
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        drop(go_on);
        wait_until(|| task.is_finished());
    }
    let last = session.load(MemorySource::new(ramp(10, SampleRate::HZ_48000)));
    wait_until(|| last.is_finished());
    assert!(last.wait().is_ok());
}

/// Counts its drops, and panics in each.
struct PanicsInDrop(MemorySource<TestSample>, Arc<AtomicUsize>);

impl PanicsInDrop {
    fn new(drops: &Arc<AtomicUsize>) -> Self {
        let source = MemorySource::new(ramp(10, SampleRate::HZ_48000));
        Self(source, Arc::clone(drops))
    }
}

impl Drop for PanicsInDrop {
    fn drop(&mut self) {
        self.1.fetch_add(1, Ordering::SeqCst);
        panic!("a bug in the drop");
    }
}

impl ClipSource<TestSample> for PanicsInDrop {
    type Error = <MemorySource<TestSample> as ClipSource<TestSample>>::Error;

    fn spec(&self) -> SignalSpec {
        self.0.spec()
    }

    fn frames(&self) -> Samples {
        self.0.frames()
    }

    fn position(&self) -> Frame {
        self.0.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), Self::Error> {
        self.0.seek(frame)
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> Result<Samples, Self::Error> {
        self.0.read(out)
    }
}

#[test]
fn a_source_that_panics_in_its_drop_stops_no_thread() {
    let (session, _offline) = offline_session();
    let drops = Arc::default();
    // More than there are threads, and some whose task is gone.
    for is_kept in [true, false].repeat(6) {
        let task = session.load(PanicsInDrop::new(&drops));
        if is_kept {
            assert!(matches!(task.wait(), Err(LoadError::Panicked(_))));
        }
    }
    wait_until(|| drops.load(Ordering::SeqCst) == 12);
    let source = MemorySource::new(ramp(10, SampleRate::HZ_48000));
    assert!(session.load(source).wait().is_ok());
}

#[test]
fn a_source_that_panics_in_its_drop_does_not_keep_the_session_open() {
    let (session, offline) = offline_session();
    let mut events = session.events();
    let mut waiting = Vec::new();
    let mut busy_tasks = Vec::new();
    for _ in 0..4 {
        let (source, is_read, go_on) = TestSource::waiting();
        busy_tasks.push(session.load(source));
        is_read.recv_timeout(TIMEOUT).unwrap();
        waiting.push(go_on);
    }
    let drops = Arc::default();
    let queued_tasks = [(); 2].map(|()| session.load(PanicsInDrop::new(&drops)));
    drop(offline);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
    for task in queued_tasks {
        assert!(matches!(task.wait(), Err(LoadError::Closed)));
    }
    assert!(events.wait_next().is_none());

    let late = session.load(PanicsInDrop::new(&drops));
    assert_eq!(drops.load(Ordering::SeqCst), 3);
    assert!(matches!(late.wait(), Err(LoadError::Closed)));
}
