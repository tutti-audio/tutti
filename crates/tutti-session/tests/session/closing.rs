//! What closing a session does with its threads and with the sources of its sounds.

use crate::TestSample;
use crate::support::session_builder;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use tutti_rt_lock::{Condvar, Mutex};
use tutti_session::tutti_audio_device::SilentDevice;
use tutti_session::tutti_buffers::{AudioBuf, BufferError, InterleavedMut, SignalSpec};
use tutti_session::tutti_graph::{Frame, SampleRate, Samples};
use tutti_session::tutti_nodes_stream::{ClipSource, MemorySource};
use tutti_session::web_time::Instant;
use tutti_session::{ClipConfig, ClipControls, Driver, Key, Session, Speakers, clip, wire};
use tutti_units::Beat;

/// Longer than anything here takes, even on a busy machine.
const TIMEOUT: Duration = Duration::from_secs(20);

const CLIPS: [Key<ClipControls<TestSample>>; 2] = [Key::new(1), Key::new(2)];

/// Where the reads of two sources wait, and what tells of them and of their threads.
struct Gate {
    is_open: Mutex<bool>,
    opened: Condvar,
    reading: Sender<()>,
    thread_ended: Sender<String>,
    source_dropped: Sender<String>,
}

/// The other ends of the channels of a [`Gate`].
struct Reports {
    reading: Receiver<()>,
    thread_ended: Receiver<String>,
    source_dropped: Receiver<String>,
}

impl Gate {
    fn new() -> (Arc<Self>, Reports) {
        let (reading_sender, reading) = channel();
        let (ended_sender, thread_ended) = channel();
        let (dropped_sender, source_dropped) = channel();
        let gate = Arc::new(Self {
            is_open: Mutex::new(false),
            opened: Condvar::new(),
            reading: reading_sender,
            thread_ended: ended_sender,
            source_dropped: dropped_sender,
        });
        let reports = Reports {
            reading,
            thread_ended,
            source_dropped,
        };
        (gate, reports)
    }

    fn open(&self) {
        *self.is_open.lock() = true;
        self.opened.notify_all();
    }

    fn wait(&self) {
        let is_open = self.is_open.lock();
        let wait = self
            .opened
            .wait_timeout_while(is_open, TIMEOUT, |is_open| !*is_open);
        assert!(*wait.0, "nothing opened the gate in {TIMEOUT:?}");
    }
}

/// Tells that its thread has ended: it is dropped with what the thread keeps for itself.
struct ThreadEnd(Sender<String>);

impl Drop for ThreadEnd {
    fn drop(&mut self) {
        let _ = self.0.send(thread_name());
    }
}

thread_local! {
    static THREAD_END: RefCell<Option<ThreadEnd>> = const { RefCell::new(None) };
}

fn thread_name() -> String {
    thread::current().name().unwrap_or_default().to_owned()
}

/// A source whose reads wait at a [`Gate`].
struct GatedSource {
    memory: MemorySource<TestSample>,
    gate: Arc<Gate>,
}

impl ClipSource<TestSample> for GatedSource {
    type Error = BufferError;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.memory.frames()
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), BufferError> {
        self.memory.seek(frame)
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> Result<Samples, BufferError> {
        THREAD_END.with_borrow_mut(|end| {
            end.get_or_insert_with(|| ThreadEnd(self.gate.thread_ended.clone()));
        });
        let _ = self.gate.reading.send(());
        self.gate.wait();
        self.memory.read(out)
    }
}

impl Drop for GatedSource {
    fn drop(&mut self) {
        let _ = self.gate.source_dropped.send(thread_name());
    }
}

/// A session on a device that plays nothing, with two streamed clips that are both being read: one
/// on each thread that reads.
fn reading_session() -> (
    Session<u32, TestSample>,
    Driver<u32, TestSample>,
    Arc<Gate>,
    Reports,
) {
    let builder = session_builder().output_devices(|| [SilentDevice]);
    let (session, mut driver) = builder.build().unwrap();
    let (gate, reports) = Gate::new();
    let patch = CLIPS.map(|key| {
        let gate = Arc::clone(&gate);
        let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[0.5; 4_800]);
        let open = move || {
            Ok::<_, BufferError>(GatedSource {
                memory: MemorySource::new(audio.clone()),
                gate: Arc::clone(&gate),
            })
        };
        let sound = session.stream(open).wait().unwrap();
        (
            clip(key, ClipConfig::new(sound, Beat::ZERO)),
            wire(key, Speakers),
        )
    });
    session.patch(patch).unwrap();
    // Until both reads have started, which takes the patch to be on its way to the graph.
    let mut reading_count = 0;
    let end = Instant::now() + TIMEOUT;
    while reading_count < CLIPS.len() {
        driver.poll(Instant::now());
        reading_count += reports.reading.try_iter().count();
        assert!(
            Instant::now() < end,
            "the clips were not read in {TIMEOUT:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
    (session, driver, gate, reports)
}

/// Returns the next two of `names`.
#[track_caller]
fn two_of(names: &Receiver<String>) -> [String; 2] {
    [0, 1].map(|_| names.recv_timeout(TIMEOUT).expect("it happens"))
}

/// The session's own thread ends at once, and the threads that read end when their reads return.
#[test]
fn dropping_a_session_does_not_wait_for_a_read() {
    let (session, driver, gate, reports) = reading_session();
    let thread = thread::spawn(move || driver.run());
    drop(session);
    thread.join().unwrap();
    // Both reads still wait, and their sources with them.
    assert!(reports.source_dropped.try_recv().is_err());
    assert!(reports.thread_ended.try_recv().is_err());

    gate.open();
    let reading_threads = ["tutti-node-work"; 2];
    assert_eq!(two_of(&reports.thread_ended), reading_threads);
    assert_eq!(two_of(&reports.source_dropped), reading_threads);
}

/// The handle of the session is still there: it is the driver that closes.
#[test]
fn a_closed_session_ends_its_threads() {
    let (session, driver, gate, reports) = reading_session();
    gate.open();
    drop(driver);
    assert_eq!(two_of(&reports.thread_ended), ["tutti-node-work"; 2]);
    two_of(&reports.source_dropped);
    drop(session);
}
