//! Loading sound into memory.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use futures_lite::future::block_on;
use tutti_nodes_stream::{ClipSource, MemorySource};
use tutti_session::tutti_buffers::{AudioBuf, ChannelMap, InterleavedMut, SignalSpec};
use tutti_session::tutti_graph::{Frame, SampleRate, Samples};
use tutti_session::{LoadError, Offline, Session, Sound, Task};

/// Longer than anything here takes, even on a busy machine.
const TIMEOUT: Duration = Duration::from_secs(20);

fn offline_session() -> (Session<u32>, Offline<u32>) {
    Session::builder().offline().unwrap()
}

fn ramp(frames: u16, sample_rate: SampleRate) -> AudioBuf<f32> {
    let values: Vec<f32> = (0..frames)
        .map(|frame| f32::from(frame) / 65_536.0)
        .collect();
    AudioBuf::from_mono(sample_rate, &values)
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
    /// Set when the source is dropped.
    is_dropped: Arc<AtomicBool>,
}

impl TestSource {
    fn new(on_read: OnRead) -> Self {
        Self {
            frames: 100,
            on_read,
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

impl ClipSource<f32> for TestSource {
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

    fn read(&mut self, out: InterleavedMut<'_, f32>) -> Result<Samples, DiskError> {
        match &self.on_read {
            OnRead::Fail => Err(DiskError),
            OnRead::End => Ok(Samples::ZERO),
            OnRead::Panic => panic!("a bug in the source"),
            OnRead::WaitFor(is_read, waits_for) => {
                let _ = is_read.send(());
                let _ = waits_for.recv();
                Ok(out.frames())
            }
        }
    }
}

fn wait_until(mut is_done: impl FnMut() -> bool) {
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
        sound.as_audio().as_planes().plane(0),
        audio.as_planes().plane(0)
    );
    assert_eq!(sound.spec(), audio.spec());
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
    let level = AudioBuf::from_mono(SampleRate::HZ_44100, &[0.5; 44_100]);
    let sound = session.load(MemorySource::new(level)).wait().unwrap();
    assert_eq!(sound.spec().sample_rate, SampleRate::HZ_48000);
    assert_eq!(sound.frames(), Samples::new(48_000));
    let middle = sound.as_audio().as_planes().plane(0)[24_000];
    assert!((middle - 0.5).abs() < 1e-3, "{middle}");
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
    source.frames = usize::MAX / 1_000;
    let is_dropped = Arc::clone(&source.is_dropped);
    let task = session.load(source);
    is_read.recv_timeout(TIMEOUT).unwrap();
    drop(task);
    drop(go_on);
    wait_until(|| is_dropped.load(Ordering::SeqCst));
}

#[test]
fn a_task_ends_with_the_session() {
    let (session, offline) = offline_session();
    let mut waiting = Vec::new();
    let mut tasks: Vec<Task<Sound, LoadError>> = Vec::new();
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
fn a_source_that_panics_in_its_drop_stops_no_thread() {
    struct PanicsInDrop(MemorySource<f32>, Arc<AtomicUsize>);

    impl Drop for PanicsInDrop {
        fn drop(&mut self) {
            self.1.fetch_add(1, Ordering::SeqCst);
            panic!("a bug in the drop");
        }
    }

    impl ClipSource<f32> for PanicsInDrop {
        type Error = <MemorySource<f32> as ClipSource<f32>>::Error;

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

        fn read(&mut self, out: InterleavedMut<'_, f32>) -> Result<Samples, Self::Error> {
            self.0.read(out)
        }
    }

    let (session, _offline) = offline_session();
    let drops = Arc::default();
    // More than there are threads, and some whose task is gone.
    for is_kept in [true, false].repeat(6) {
        let source = MemorySource::new(ramp(10, SampleRate::HZ_48000));
        let task = session.load(PanicsInDrop(source, Arc::clone(&drops)));
        if is_kept {
            assert!(matches!(task.wait(), Err(LoadError::Panicked(_))));
        }
    }
    wait_until(|| drops.load(Ordering::SeqCst) == 12);
    let source = MemorySource::new(ramp(10, SampleRate::HZ_48000));
    assert!(session.load(source).wait().is_ok());
}
