//! Sound that is read from its file while it plays.

use std::error::Error;
use std::fmt;
use std::pin::pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_buffers::{InterleavedMut, SignalSpec};
use tutti_graph::{Frame, SampleRate, Samples};
use tutti_nodes_clip::tutti_rt_notify::{Listener, Notifiers, Tick};
use tutti_nodes_clip::{ClipFeeder, Fault, FeedError, Filled};
use tutti_nodes_stream::ClipSource;
use tutti_rt_lock::Mutex;
use tutti_rt_panic::catch;

use crate::completion::IS_WEB_PAGE;
use crate::transport::SessionTransport;
use crate::waitable::Waitable;

/// How long a clip that has all it needs is left alone. It is a quarter of the lookahead, which is
/// one second.
const READY_INTERVAL: Duration = Duration::from_millis(250);

/// How long a web page reads before it goes on with its other work. It is a quarter of the time
/// between two of its pictures.
const TIME_IN_PAGE: Duration = Duration::from_millis(4);

/// How long to wait for the audio thread to give memory back, which it does in its next block.
const WAITING_INTERVAL: Duration = Duration::from_millis(10);

/// Why a sound cannot be read while it plays.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum StreamError {
    /// The source could not be opened.
    #[error("the sound could not be opened")]
    Open(#[source] SourceError),
    /// The source could not be read.
    #[error("the sound could not be read")]
    Read(#[source] SourceError),
    /// The source ended before the length that it said.
    #[error("the sound ended too early")]
    EndedEarly,
    /// The sound has another sample rate than the session.
    /// [`Session::load`](crate::Session::load) converts it.
    #[error("the sound has {sound} frames a second, and the session {session}")]
    Rate {
        /// The rate of the sound.
        sound: SampleRate,
        /// The rate of the session.
        session: SampleRate,
    },
    /// The source is not the same as when it was opened first: it has another length, other
    /// channels or another sample rate.
    #[error("the sound has changed since it was opened first")]
    Changed,
    /// The code of the source panicked, with this message. In a web page, a panic ends the program
    /// instead.
    #[error("the source panicked: {0}")]
    Panicked(String),
    /// The system gave the session no thread to read with.
    #[error("the session could not start a thread")]
    NoThread,
}

/// An error of what the app opens or reads, such as an `io::Error`.
///
/// A clone is the same error. Two are equal if they are clones of one.
#[derive(Clone)]
pub struct SourceError(Arc<dyn Error + Send + Sync>);

impl SourceError {
    fn new(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self(Arc::from(error.into()))
    }

    /// Returns the error itself, for example to `downcast_ref` it.
    #[must_use]
    pub fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
        &*self.0
    }
}

impl PartialEq for SourceError {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SourceError {}

impl fmt::Debug for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl Error for SourceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}

/// A source of the app, of any type.
type AnySource = Box<dyn ClipSource<f32, Error = SourceError> + Send>;

/// Gives the errors of a source of the app one type.
struct AppSource<S>(S);

impl<S: ClipSource<f32, Error: Send + Sync>> ClipSource<f32> for AppSource<S> {
    type Error = SourceError;

    fn spec(&self) -> SignalSpec {
        self.0.spec()
    }

    fn frames(&self) -> Samples {
        self.0.frames()
    }

    fn position(&self) -> Frame {
        self.0.position()
    }

    fn seek(&mut self, frame: Frame) -> Result<(), SourceError> {
        self.0.seek(frame).map_err(SourceError::new)
    }

    fn read(&mut self, out: InterleavedMut<'_, f32>) -> Result<Samples, SourceError> {
        self.0.read(out).map_err(SourceError::new)
    }
}

/// Sound that every clip of it opens for itself.
pub(crate) struct StreamedSound {
    open: Box<dyn Fn() -> Result<AnySource, SourceError> + Send + Sync>,
    spec: SignalSpec,
    frames: Samples,
}

impl StreamedSound {
    /// Opens the source once, to look at it.
    pub(crate) fn new<S>(
        open: impl Fn() -> Result<S, Box<dyn Error + Send + Sync>> + Send + Sync + 'static,
    ) -> Result<Self, StreamError>
    where
        S: ClipSource<f32, Error: Send + Sync> + Send + 'static,
    {
        let open = move || match open() {
            Ok(source) => Ok(Box::new(AppSource(source)) as AnySource),
            Err(error) => Err(SourceError::new(error)),
        };
        let source = open().map_err(StreamError::Open)?;
        Ok(Self {
            spec: source.spec(),
            frames: source.frames(),
            open: Box::new(open),
        })
    }

    pub(crate) const fn spec(&self) -> SignalSpec {
        self.spec
    }

    pub(crate) const fn frames(&self) -> Samples {
        self.frames
    }
}

/// The source of one clip. It is opened when the first frames are read, and again after an error,
/// so that a patch opens no file and a [retry](crate::ClipControls::retry) can succeed.
pub(crate) struct ReopeningSource {
    sound: Arc<StreamedSound>,
    source: Option<AnySource>,
    position: Frame,
}

impl ReopeningSource {
    pub(crate) const fn new(sound: Arc<StreamedSound>) -> Self {
        Self {
            sound,
            source: None,
            position: Frame::ZERO,
        }
    }

    /// Calls `body` with the source at the position. After an error the source is closed.
    fn with_source<R>(
        &mut self,
        body: impl FnOnce(&mut AnySource) -> Result<R, SourceError>,
    ) -> Result<R, StreamError> {
        // The code of the source is the app's.
        let result = catch(|| {
            let source = match &mut self.source {
                Some(source) => source,
                None => {
                    let source = (self.sound.open)().map_err(StreamError::Open)?;
                    if (source.spec(), source.frames()) != (self.sound.spec, self.sound.frames) {
                        return Err(StreamError::Changed);
                    }
                    let source = self.source.insert(source);
                    source.seek(self.position).map_err(StreamError::Read)?;
                    source
                }
            };
            let result = body(source);
            self.position = source.position();
            result.map_err(StreamError::Read)
        });
        let result =
            result.unwrap_or_else(|panic| Err(StreamError::Panicked(panic.message().to_owned())));
        if result.is_err() {
            self.close();
        }
        result
    }

    /// Closes the source, so that the next read opens it again.
    fn close(&mut self) {
        let source = self.source.take();
        let _ = catch(|| drop(source));
    }
}

impl ClipSource<f32> for ReopeningSource {
    type Error = StreamError;

    fn spec(&self) -> SignalSpec {
        self.sound.spec
    }

    fn frames(&self) -> Samples {
        self.sound.frames
    }

    fn position(&self) -> Frame {
        self.position
    }

    fn seek(&mut self, frame: Frame) -> Result<(), StreamError> {
        self.with_source(|source| source.seek(frame))
    }

    fn read(&mut self, out: InterleavedMut<'_, f32>) -> Result<Samples, StreamError> {
        let wanted_count = out.frames();
        let count = self.with_source(|source| source.read(out))?;
        if count < wanted_count {
            // It ended too early. The file may be complete at the next try.
            self.close();
        }
        Ok(count)
    }
}

/// How reading for one clip goes. Its controls share it with what reads.
#[derive(Default)]
pub(crate) struct StreamStatus {
    pub(crate) error: Option<StreamError>,
    pub(crate) must_retry: bool,
}

/// What reads the sound of one clip.
pub(crate) struct ClipReader {
    feeder: ClipFeeder<f32, ReopeningSource>,
    /// It has the queue, which has the clips.
    transport: Weak<SessionTransport>,
    status: Arc<Mutex<StreamStatus>>,
    /// Tells the app that the clip failed.
    report: Box<dyn Fn(StreamError) + Send>,
    /// When to look at the clip again.
    next_read: Instant,
    /// When the clip was last read, if it was.
    last_read: Option<Instant>,
    has_failed: bool,
    /// When the clip will have played all that is read.
    runs_out: Instant,
    /// Says that the node left frames silent, because they were not read yet or its source failed.
    /// Set once the clip is added to what reads it.
    missed: Option<Listener>,
}

impl ClipReader {
    pub(crate) fn new(
        feeder: ClipFeeder<f32, ReopeningSource>,
        transport: Weak<SessionTransport>,
        status: Arc<Mutex<StreamStatus>>,
        report: impl Fn(StreamError) + Send + 'static,
    ) -> Self {
        let now = Instant::now();
        Self {
            feeder,
            transport,
            status,
            report: Box::new(report),
            next_read: now,
            last_read: None,
            has_failed: false,
            runs_out: now,
            missed: None,
        }
    }

    /// Makes the node of the clip tell `notifiers` of frames that it had to leave silent.
    fn listen(mut self, notifiers: &Notifiers) -> Self {
        let (notifier, listener) = notifiers.notifier();
        self.feeder = self.feeder.with_notify(notifier);
        self.missed = Some(listener);
        self
    }

    /// Makes the next [`read`](Self::read) come early if the node has missed frames since the
    /// last call: at `now`, or [`WAITING_INTERVAL`] after the last read if that is later. After
    /// this, the next miss wakes the tick of the thread that reads.
    ///
    /// Does nothing for a clip that has failed. Its node is silent in every block, and a retry
    /// is what gets it read again.
    fn take_missed(&mut self, now: Instant) {
        let Some(missed) = &mut self.missed else {
            return;
        };
        if self.has_failed {
            return;
        }
        // A notification unparks the thread of the tick only while the listener holds a waker, so
        // poll until a poll returns `Pending`, which stores one. No task has to be woken.
        let mut cx = Context::from_waker(Waker::noop());
        while pin!(missed.notified()).poll(&mut cx).is_ready() {
            let soonest = self
                .last_read
                .map_or(now, |last| now.max(last + WAITING_INTERVAL));
            self.next_read = self.next_read.min(soonest);
        }
    }

    /// Forgets that there was no thread, now that there is one.
    fn start(&mut self) {
        if std::mem::take(&mut self.has_failed) {
            self.status.lock().error = None;
        }
    }

    /// Makes the next [`read`](Self::read) happen now, after the app changed something.
    fn look_again(&mut self, now: Instant) {
        self.next_read = now;
        let mut status = self.status.lock();
        let must_retry = std::mem::take(&mut status.must_retry) && self.has_failed;
        if !must_retry {
            return;
        }
        let error = status.error.take();
        drop(status);
        self.has_failed = false;
        // The drop of an error is code of the app, so it comes after the lock. The source contains
        // its own panics, after which a retry would be refused.
        let _ = catch(|| self.feeder.retry());
        let _ = catch(|| drop(error));
    }

    /// Reads at most one page. Returns whether to call it again at once, or `None` if the node of
    /// the clip is gone.
    fn read(&mut self, now: Instant) -> Option<bool> {
        if let Some(transport) = self.transport.upgrade() {
            // A clip that is new or was silent has not said how far the song is.
            self.feeder.advance_to(transport.rendered());
        }
        self.last_read = Some(now);
        let (within, next_read) = match self.feeder.fill() {
            Ok(Filled::Read { within }) => (within, now),
            Ok(Filled::Waiting { within }) => (within, now + WAITING_INTERVAL),
            Ok(Filled::Ready { within, .. }) => (within, now + READY_INTERVAL),
            Err(FeedError::Detached) => return None,
            Err(FeedError::Faulted) => {
                // A clip that has failed is looked at only to see whether its node is gone.
                self.next_read = now + READY_INTERVAL;
                if self.has_failed {
                    return Some(false);
                }
                let error = match self.feeder.fault() {
                    Some(Fault::Source(error)) => error.clone(),
                    Some(Fault::Panicked(message)) => StreamError::Panicked(message.to_string()),
                    _ => StreamError::EndedEarly,
                };
                self.fail(error);
                return Some(false);
            }
        };
        self.next_read = next_read;
        let within = Duration::try_from_secs_f64(within.get());
        self.runs_out = now + within.unwrap_or_default();
        Some(next_read == now)
    }

    fn fail(&mut self, error: StreamError) {
        self.has_failed = true;
        self.status.lock().error = Some(error.clone());
        // It wakes who waits for the events, which is code of the app.
        let _ = catch(|| (self.report)(error));
    }
}

/// Hands clips to what reads them, and tells it to look at them again.
pub(crate) struct StreamQueue {
    changes: Waitable<StreamChanges>,
    /// Whether a thread reads. If not, the driver or the offline renderer does.
    has_thread: bool,
    /// The notifiers by which the nodes of clips tell the reader of missed frames.
    notifiers: Notifiers,
    /// Wakes the thread that reads, which takes it. `None` where no thread can start.
    tick: Mutex<Option<Tick>>,
}

#[derive(Default)]
struct StreamChanges {
    new_clips: Vec<ClipReader>,
    /// Whether the song or a clip has changed.
    is_changed: bool,
    is_thread_running: bool,
    is_closed: bool,
}

impl StreamQueue {
    pub(crate) fn new(has_thread: bool) -> Self {
        let (notifiers, tick) = Notifiers::new();
        Self {
            changes: Waitable::new(StreamChanges::default()),
            has_thread,
            notifiers,
            tick: Mutex::new(tick),
        }
    }

    /// Reads for `clip` until its node is gone.
    pub(crate) fn add(self: &Arc<Self>, clip: ClipReader) {
        // Offline, all is read before each block, and no node misses a frame.
        let mut clip = Some(if self.has_thread || IS_WEB_PAGE {
            clip.listen(&self.notifiers)
        } else {
            clip
        });
        let mut must_start_thread = false;
        self.changes.update(|changes| {
            if changes.is_closed {
                return false;
            }
            changes.new_clips.extend(clip.take());
            must_start_thread = self.must_start_thread(changes);
            true
        });
        if must_start_thread {
            self.start_thread();
        }
    }

    fn must_start_thread(&self, changes: &mut StreamChanges) -> bool {
        let is_missing = self.has_thread && !changes.is_thread_running;
        let must_start = is_missing && !changes.new_clips.is_empty();
        changes.is_thread_running |= must_start;
        must_start
    }

    fn start_thread(self: &Arc<Self>) {
        let mut reader = StreamReader::new(Arc::clone(self));
        let thread = thread::Builder::new().name("tutti-streaming".to_owned());
        if thread.spawn(move || reader.run()).is_ok() {
            return;
        }
        let mut clips = Vec::new();
        self.changes.update(|changes| {
            changes.is_thread_running = false;
            clips = std::mem::take(&mut changes.new_clips);
            false
        });
        // This can run code of the app, so it comes after the lock.
        for clip in clips.iter_mut().filter(|clip| !clip.has_failed) {
            clip.fail(StreamError::NoThread);
        }
        // They wait for the next try.
        self.changes.update(|changes| {
            changes.new_clips.append(&mut clips);
            false
        });
    }

    /// Makes the reader look at all clips, because the song, a clip or the wish of the app has
    /// changed.
    pub(crate) fn wake(self: &Arc<Self>) {
        let mut must_start_thread = false;
        self.changes.update(|changes| {
            changes.is_changed = true;
            // The system may have a thread by now.
            must_start_thread = !changes.is_closed && self.must_start_thread(changes);
            true
        });
        if must_start_thread {
            self.start_thread();
        }
    }

    pub(crate) fn close(&self) {
        let mut clips = Vec::new();
        self.changes.update(|changes| {
            changes.is_closed = true;
            clips = std::mem::take(&mut changes.new_clips);
            true
        });
        drop_clips(clips);
    }
}

/// Drops `clips`, each for itself: they hold what the app gave, whose drop may panic.
fn drop_clips(clips: impl IntoIterator<Item = ClipReader>) {
    for clip in clips {
        let _ = catch(|| drop(clip));
    }
}

/// Ends the wait of the thread that reads.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Reads the sound of all clips, always for the one that runs out first.
pub(crate) struct StreamReader {
    queue: Arc<StreamQueue>,
    clips: Vec<ClipReader>,
}

impl StreamReader {
    pub(crate) const fn new(queue: Arc<StreamQueue>) -> Self {
        Self {
            queue,
            clips: Vec::new(),
        }
    }

    fn run(&mut self) {
        let mut tick = self.queue.tick.lock().take();
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let cx = Context::from_waker(&waker);
        loop {
            let next_poll = self.poll(Instant::now());
            let has_changed = |changes: &mut StreamChanges| {
                if changes.is_changed || changes.is_closed || !changes.new_clips.is_empty() {
                    return Poll::Ready(changes.is_closed);
                }
                Poll::Pending
            };
            // It stores the waker, so that a change from now on ends the wait below.
            match self.queue.changes.poll(&cx, has_changed) {
                Poll::Ready(true) => return,
                Poll::Ready(false) => continue,
                Poll::Pending => {}
            }
            let timeout = next_poll.map_or(Duration::MAX, |next_poll| {
                next_poll.saturating_duration_since(Instant::now())
            });
            match &mut tick {
                // It returns `false` only once the queue is gone, and this has a part of it.
                Some(tick) => {
                    let _ = tick.run_once(timeout);
                }
                None => thread::park_timeout(timeout),
            }
        }
    }

    /// Reads one page for the clip that needs it most. Returns when to call it again, if not only
    /// after a change.
    pub(crate) fn poll(&mut self, now: Instant) -> Option<Instant> {
        self.take_changes(now);
        // In a web page no thread runs a tick, and this forgets the notifiers of clips that are
        // gone. Elsewhere it does nothing.
        self.queue.notifiers.tick();
        for clip in &mut self.clips {
            clip.take_missed(now);
        }
        let clips = self.clips.iter().enumerate();
        let most_urgent = clips
            .filter(|(_, clip)| clip.next_read <= now)
            .min_by_key(|(_, clip)| clip.runs_out);
        if let Some((index, _)) = most_urgent
            && self.clips[index].read(now).is_none()
        {
            let removed = self.clips.swap_remove(index);
            drop_clips([removed]);
        }
        self.clips.iter().map(|clip| clip.next_read).min()
    }

    /// Reads as [`poll`](Self::poll) does, and goes on for as long as a web page has time.
    pub(crate) fn poll_in_page(&mut self) -> Option<Instant> {
        let start = Instant::now();
        let mut now = start;
        loop {
            let next_poll = self.poll(now)?;
            now = Instant::now();
            if next_poll > now || now.saturating_duration_since(start) >= TIME_IN_PAGE {
                return Some(next_poll);
            }
        }
    }

    /// Reads all that the next block needs.
    pub(crate) fn read_all(&mut self) {
        let now = Instant::now();
        self.take_changes(now);
        let removed = self.clips.extract_if(.., |clip| {
            loop {
                match clip.read(now) {
                    Some(true) => {}
                    Some(false) => return false,
                    None => return true,
                }
            }
        });
        drop_clips(removed);
    }

    fn take_changes(&mut self, now: Instant) {
        let mut is_changed = false;
        let old_count = self.clips.len();
        self.queue.changes.update(|changes| {
            is_changed = std::mem::take(&mut changes.is_changed);
            self.clips.append(&mut changes.new_clips);
            false
        });
        for clip in &mut self.clips[old_count..] {
            clip.start();
        }
        if is_changed {
            for clip in &mut self.clips {
                clip.look_again(now);
            }
        }
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        drop_clips(self.clips.drain(..));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tutti_audio_device::SilentDevice;
    use tutti_buffers::{AudioBuf, BufferError, ChannelCount};
    use tutti_graph::RenderConfig;
    use tutti_nodes_clip::tutti_rt_notify::Notifier;
    use tutti_nodes_clip::{
        ClipValue, SampleLayout, StreamCapacity, StreamedClip, TransportPublisher,
    };
    use tutti_nodes_stream::MemorySource;
    use tutti_timeline::tutti_music::MeterMap;
    use tutti_timeline::tutti_tempo::TempoMap;
    use tutti_timeline::tutti_units::Beat;
    use tutti_timeline::tutti_units::Bpm;
    use tutti_timeline::{Playback, Transport};

    use super::*;
    use crate::{ClipConfig, Key, Session, Sound, clip};

    const FRAMES: Samples = Samples::new(1_000);

    /// Counts how often it is read, and fails the second time.
    struct TestSource(MemorySource<f32>, Arc<AtomicUsize>);

    impl ClipSource<f32> for TestSource {
        type Error = BufferError;

        fn spec(&self) -> SignalSpec {
            self.0.spec()
        }

        fn frames(&self) -> Samples {
            self.0.frames()
        }

        fn position(&self) -> Frame {
            self.0.position()
        }

        fn seek(&mut self, frame: Frame) -> Result<(), BufferError> {
            self.0.seek(frame)
        }

        fn read(&mut self, out: InterleavedMut<'_, f32>) -> Result<Samples, BufferError> {
            if self.1.fetch_add(1, Ordering::SeqCst) == 1 {
                let mut too_wide = [0.0; 2];
                let too_wide = InterleavedMut::new(&mut too_wide, ChannelCount::STEREO);
                return self.0.read(too_wide.expect("one frame"));
            }
            self.0.read(out)
        }
    }

    fn sound() -> (StreamedSound, Arc<AtomicUsize>) {
        let read_count = Arc::new(AtomicUsize::new(0));
        let values: Vec<f32> = (0..1_000_u16).map(f32::from).collect();
        let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &values);
        let count = Arc::clone(&read_count);
        let open = move || {
            let memory = MemorySource::new(audio.clone());
            Ok(TestSource(memory, Arc::clone(&count)))
        };
        let sound = StreamedSound::new(open).expect("it opens");
        (sound, read_count)
    }

    #[test]
    fn a_source_goes_on_at_its_position_after_an_error() {
        let mut source = ReopeningSource::new(Arc::new(sound().0));
        let mut values = [0.0; 10];
        let mut read = |source: &mut ReopeningSource| {
            let result = source.read(InterleavedMut::mono(&mut values));
            result.map(|_| values[0])
        };
        assert_eq!(read(&mut source), Ok(0.0));
        assert!(matches!(read(&mut source), Err(StreamError::Read(_))));
        assert_eq!(source.position(), Frame::new(10));
        assert_eq!(read(&mut source), Ok(10.0));
    }

    fn playing_transport() -> TransportPublisher {
        let tempo = TempoMap::constant(Bpm::new(120.0).expect("it is a tempo"));
        let max_block = Samples::new(512);
        let rate = SampleRate::HZ_48000;
        let transport = Transport::new(tempo, MeterMap::default(), rate, max_block)
            .with_playback(Playback::Playing {
                since: Frame::ZERO,
                from: Beat::ZERO,
            })
            .expect("it can play");
        TransportPublisher::new(transport)
    }

    /// Returns the reader of a clip that plays, and what keeps the clip alive.
    fn clip_reader(
        sound: StreamedSound,
        transport: &TransportPublisher,
        status: Arc<Mutex<StreamStatus>>,
    ) -> (impl Sized, ClipReader) {
        let (node, mut handle, feeder) = StreamedClip::new(
            &RenderConfig::default(),
            sound.spec().channels,
            transport,
            ReopeningSource::new(Arc::new(sound)),
            StreamCapacity::default(),
        )
        .expect("it can play");
        let layout = SampleLayout::new(FRAMES).expect("it is not empty");
        let set = handle.set(ClipValue::streamed(layout, Beat::ZERO));
        set.expect("it can play");
        let clip = ClipReader::new(feeder, Weak::new(), status, |_| ());
        ((node, handle), clip)
    }

    #[test]
    fn the_clip_that_runs_out_first_is_read_first() {
        let transport = playing_transport();
        let now = Instant::now();
        let queue = Arc::new(StreamQueue::new(false));
        let mut nodes = Vec::new();
        let mut read_counts = Vec::new();
        for seconds_left in [3, 1, 2] {
            let (sound, read_count) = sound();
            let (node, mut clip) = clip_reader(sound, &transport, Arc::default());
            clip.runs_out = now + Duration::from_secs(seconds_left);
            queue.add(clip);
            nodes.push(node);
            read_counts.push(read_count);
        }
        let mut reader = StreamReader::new(queue);
        reader.poll(Instant::now());
        let read_counts = read_counts.iter().map(|count| count.load(Ordering::SeqCst));
        assert!(read_counts.eq([0, 1, 0]));
    }

    /// The system had no thread for it at first.
    #[test]
    fn a_clip_that_waited_for_a_thread_is_read_and_can_fail_again() {
        let transport = playing_transport();
        let read_after = |read_count: usize| {
            let (sound, count) = sound();
            count.store(read_count, Ordering::SeqCst);
            let status = Arc::new(Mutex::new(StreamStatus::default()));
            let (_node, mut clip) = clip_reader(sound, &transport, Arc::clone(&status));
            clip.fail(StreamError::NoThread);
            let queue = Arc::new(StreamQueue::new(false));
            queue.add(clip);
            StreamReader::new(queue).poll(Instant::now());
            status.lock().error.clone()
        };
        assert_eq!(read_after(0), None);
        // The second read of the source fails.
        assert!(matches!(read_after(1), Some(StreamError::Read(_))));
    }

    /// Returns a clip reader whose node is stood in for by the returned notifier.
    fn listening_clip(
        transport: &TransportPublisher,
        notifiers: &Notifiers,
    ) -> (impl Sized, ClipReader, Notifier) {
        let (node, mut clip) = clip_reader(sound().0, transport, Arc::default());
        let (notifier, listener) = notifiers.notifier();
        clip.missed = Some(listener);
        (node, clip, notifier)
    }

    #[test]
    fn a_miss_is_answered_at_once_and_then_at_most_so_often() {
        let transport = playing_transport();
        let (notifiers, _tick) = Notifiers::new();
        let (_node, mut clip, notifier) = listening_clip(&transport, &notifiers);
        let now = Instant::now();
        clip.next_read = now + READY_INTERVAL;
        clip.last_read = Some(now - READY_INTERVAL);
        notifier.notify();
        clip.take_missed(now);
        assert_eq!(clip.next_read, now);

        clip.next_read = now + READY_INTERVAL;
        clip.last_read = Some(now);
        notifier.notify();
        clip.take_missed(now);
        assert_eq!(clip.next_read, now + WAITING_INTERVAL);
    }

    /// The node of a failed clip is silent in every block, and says so in every block.
    #[test]
    fn a_failed_clip_is_not_read_early_until_it_is_retried() {
        let transport = playing_transport();
        let (notifiers, _tick) = Notifiers::new();
        let (_node, mut clip, notifier) = listening_clip(&transport, &notifiers);
        let now = Instant::now();
        clip.fail(StreamError::NoThread);
        clip.next_read = now + READY_INTERVAL;
        for _ in 0..3 {
            notifier.notify();
            clip.take_missed(now);
        }
        assert_eq!(clip.next_read, now + READY_INTERVAL);

        clip.status.lock().must_retry = true;
        clip.look_again(now);
        assert_eq!(clip.next_read, now);
        clip.next_read = now + READY_INTERVAL;
        notifier.notify();
        clip.take_missed(now);
        assert_eq!(clip.next_read, now);
    }

    /// The thread of the tick waits for the next miss, not only for the first.
    #[test]
    fn a_miss_after_one_that_was_taken_wakes_the_tick() {
        let transport = playing_transport();
        let (notifiers, tick) = Notifiers::new();
        let mut tick = tick.expect("there is a thread");
        let (_node, mut clip, notifier) = listening_clip(&transport, &notifiers);
        // It learns which thread to unpark.
        let _ = tick.run_once(Duration::ZERO);
        notifier.notify();
        clip.take_missed(Instant::now());
        notifier.notify();
        let start = Instant::now();
        let _ = tick.run_once(Duration::from_secs(2));
        assert!(start.elapsed() < Duration::from_secs(1), "nothing woke it");
    }

    #[test]
    fn the_thread_ends_with_the_session() {
        let builder = Session::builder().output_devices(|| [SilentDevice]);
        let (session, driver) = builder.build::<u32>().expect("the graph is built");
        let (sound, _) = sound();
        let config = ClipConfig::new(Sound::from_stream(sound), Beat::ZERO);
        let patched = session.patch(clip(Key::new(1), config));
        patched.expect("the clip can play");
        let queue = Arc::downgrade(&session.stream_reader().queue);
        drop((session, driver));
        let end = Instant::now() + Duration::from_secs(20);
        // The thread has the last one.
        while queue.strong_count() > 0 {
            assert!(Instant::now() < end, "the thread goes on");
            thread::sleep(Duration::from_millis(1));
        }
    }
}
