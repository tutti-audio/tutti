//! Recording what a node is played or puts out as events, from one beat to another.

use std::fmt;
use std::future::Future;
use std::ops::{Bound, Range};
use std::pin::Pin;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use tutti_audio_device::OutputClock;
use tutti_audio_device::web_time::Instant;
use tutti_graph::{Frame, SampleRate, Samples};
use tutti_nodes_midi::tutti_midi_effects::{
    ClipRecorder, ClipTimeline, InputId, InputState, MidiClipConfig,
};
use tutti_nodes_tap::{EventTap, EventTapReader, Pull, TapEvent, TapItem};
use tutti_rt_lock::Mutex;
use tutti_timeline::Transport;
use tutti_timeline::tutti_units::{Beat, Losses, Seconds};
use tutti_ump::Ump;

use crate::recording::FollowedRecording;
use crate::sample::SessionSample;
use crate::transport::SessionTransport;
use crate::waitable::Waitable;

/// The most events of a node that can wait in the graph for the session to take them.
const TAP_CAPACITY: usize = 4096;
/// How long a message can take to get from a device to the session. A recording on a sound card
/// is this far behind what is heard.
const DELIVERY_TIME: Seconds = Seconds::new(0.01);

/// The beats of a recording.
pub(crate) type BeatBounds = (Bound<Beat>, Bound<Beat>);

/// The notes and other messages of a node from one beat to another, from
/// [`Session::record_events`](crate::Session::record_events).
///
/// It gives each message with its beat, in order, while the song plays. The beat of a key that is
/// pressed is the one that [`position`](crate::TransportControls::position) shows at that moment:
/// what was heard as it was played. The same messages make a clip, for [`midi_clip`] or a file.
/// The clip differs in one case, [a key struck just before a loop starts again](Self::every_lap).
///
/// A recording begins with what the node holds then: the keys that are down are struck on its
/// first beat, and the controllers, pedals, pitch bend and program are set there. A key still
/// down at the end is let go there.
///
/// # What is recorded
///
/// * For [`notes`](crate::notes) and [`midi_input`](crate#crate-features), what is sent or
///   played, from all ports together.
/// * For any other node, such as a clip or an arpeggiator, the events that it puts out, on the
///   beats on which they are heard. It begins with nothing held, whatever the node plays then.
///
/// # Reading the messages
///
/// * [`try_next`](Self::try_next) does not wait.
/// * [`wait_next`](Self::wait_next) blocks a thread until there is a message, and
///   [`wait_next_timeout`](Self::wait_next_timeout) not for longer than you say.
/// * In async code, this is a [`Stream`].
///
/// An async app that draws the notes as they come and then wants the clip reads the stream to its
/// end, and calls [`to_midi_clip`](Self::to_midi_clip).
///
/// Or wait for the whole clip, with [`into_midi_clip`](Self::into_midi_clip), or take what there is
/// so far, with [`to_midi_clip`](Self::to_midi_clip). Nothing is lost while the app does not read.
///
/// # When it ends
///
/// It ends at the end beat, or earlier when the song stops or goes on somewhere else: at a seek,
/// or at the end of a loop. Before the song has reached the start beat, a stop or a seek ends
/// nothing: the recording waits. [`every_lap`](Self::every_lap) records on around the loop. It also
/// ends with the session, with what was recorded by then: keys and pedals still down are let go
/// where it had got to. Dropping it stops the recording.
///
/// On a sound card it is about 10 ms behind what is heard, which is the time a message can take to
/// arrive.
///
/// # Examples
///
/// See [`Session::record_events`](crate::Session::record_events).
///
/// [`midi_clip`]: crate::midi_clip()
#[must_use = "the recording stops when this is dropped"]
pub struct EventRecording {
    active: Arc<ActiveEventRecording>,
}

impl EventRecording {
    pub(crate) const fn new(active: Arc<ActiveEventRecording>) -> Self {
        Self { active }
    }

    /// Records each time round the loop, until the song stops or leaves it.
    ///
    /// Each time round is a take of its own in [`to_takes`](Self::to_takes), and
    /// [`to_midi_clip`](Self::to_midi_clip) has them over one another. Call it right after
    /// [`record_events`](crate::Session::record_events): called later, it makes a recording that
    /// has not ended yet go on round the loop, and leaves one that has ended as it is.
    ///
    /// A key that stays down over the end of the loop is let go there, and struck again where the
    /// next time round begins. But one struck less than 50 ms before the end is taken for the
    /// downbeat of the next time round, played early: the clip and the takes have it only there,
    /// on the first beat. [`try_next`](Self::try_next) gives it where it was struck too, since it
    /// may have done so before the song wrapped, with its Note Off at the end of the loop, so no
    /// key stays down in what an app draws from it. Where the recording ends there, there is no
    /// next time round, and such a note stays where it was struck, short.
    ///
    /// # Examples
    ///
    /// A key that is struck in each of two times round a loop of two beats:
    ///
    /// ```
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::{At, LoopRegion};
    /// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
    /// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
    /// use tutti_session::tutti_ump::Message;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let bar = LoopRegion::new(Beat::ZERO, Beat::new(2.0)).ok_or("no loop")?;
    /// session.transport().set_loop(Some(bar), At::NextBlock)?;
    /// let mut recording = session.record_events(KEYS, ..)?.every_lap();
    /// session.transport().play(At::NextBlock)?;
    ///
    /// let keys = session.controls(KEYS)?;
    /// let note = NoteNumber::new(60).ok_or("no such note")?;
    /// for _ in 0..2 {
    ///     let pressed = ChannelVoice::note_on(note, Velocity::MAX);
    ///     keys.now().send(Message::midi2(MidiChannel::MIN, pressed))?;
    ///     offline.render(Samples::new(12_000), |_| {});
    ///     let released = ChannelVoice::note_off(note, Velocity::MAX);
    ///     keys.now().send(Message::midi2(MidiChannel::MIN, released))?;
    ///     // The rest of the two beats.
    ///     offline.render(Samples::new(36_000), |_| {});
    /// }
    ///
    /// let (takes, _) = recording.to_takes();
    /// assert!(takes.iter().take(2).all(|take| take.packets().len() == 2));
    /// # assert!(recording.try_next().is_some());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn every_lap(self) -> Self {
        let mut state = self.active.0.lock();
        state.recorder = state.recorder.clone().every_lap();
        drop(state);
        self
    }

    /// Returns the next message and its beat, if there is one now.
    #[must_use]
    pub fn try_next(&mut self) -> Option<(Beat, Ump)> {
        match self.active.0.lock().read() {
            Poll::Ready(message) => message,
            Poll::Pending => None,
        }
    }

    /// Waits for the next message. Returns `None` when the recording has ended.
    ///
    /// It waits for ever if the song never plays the start beat. It must not be called on the
    /// thread that runs the [`Driver`](crate::Driver) or an [`Offline`](crate::Offline), which the
    /// messages come from.
    ///
    /// # Panics
    ///
    /// Panics if it has to wait inside the function that finds the devices, or in a web page, which
    /// cannot wait. Read it as a stream there.
    #[must_use]
    pub fn wait_next(&mut self) -> Option<(Beat, Ump)> {
        self.active.0.wait(EventRecordingState::read)
    }

    /// Waits for the next message, for no longer than `timeout`.
    ///
    /// # Errors
    ///
    /// [`Timeout`](RecvTimeoutError::Timeout) if none came in that time, and
    /// [`Disconnected`](RecvTimeoutError::Disconnected) if the recording has ended.
    ///
    /// # Panics
    ///
    /// As [`wait_next`](Self::wait_next). With a `timeout` of zero it never blocks.
    pub fn wait_next_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<(Beat, Ump), RecvTimeoutError> {
        self.active
            .0
            .wait_next_timeout(timeout, EventRecordingState::read)
    }

    /// Returns whether it has ended and all of its messages are read.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        let mut state = self.active.0.lock();
        state.peek().is_none() && state.has_ended()
    }

    /// Returns how many messages were lost or came late.
    ///
    /// Those that are [lost](Losses::lost) are not in the recording: the ones that a device lost
    /// on the way, those that the node put out faster than the session took them, and those past
    /// the
    /// [most that a recording keeps](tutti_nodes_midi::tutti_midi_effects::ClipRecorder::CAPACITY).
    /// One that is [late](Losses::late) reached the session after the recording had gone past its
    /// frame: it is taken as played later than it was.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.active.losses()
    }

    /// Returns the clip of what is recorded so far, and how to play it on the beats it was
    /// recorded on. The config is as
    /// [`ClipRecorder::to_clip`](tutti_nodes_midi::tutti_midi_effects::ClipRecorder::to_clip)
    /// gives it.
    ///
    /// Keys that are still down end where the recording is now. It takes longer the more is
    /// recorded, so call it for a picture of the recording now and then rather than for each
    /// frame.
    ///
    /// To hear the take, add [`midi_clip`](crate::midi_clip()) with it to your patch, wired to the
    /// instrument, and keep the rest of the patch. It plays on the beats it was recorded on, so if
    /// the song is past them, stop or seek back first.
    #[must_use]
    pub fn to_midi_clip(&self) -> (ClipTimeline, MidiClipConfig) {
        self.active.recorder().to_clip()
    }

    /// Returns a clip for each time round the loop so far, the first one first, and how to play
    /// them. There is one if it does not record [each lap](Self::every_lap).
    ///
    /// A *take* is one time through, as in a studio: `to_takes` is for choosing the best one, and
    /// [`to_midi_clip`](Self::to_midi_clip) for building up in layers, as with drums. A take is
    /// heard as [`to_midi_clip`](Self::to_midi_clip) says.
    #[must_use]
    pub fn to_takes(&self) -> (Vec<ClipTimeline>, MidiClipConfig) {
        self.active.recorder().to_takes()
    }

    /// Returns a task that ends with the recording, and gives its clip as
    /// [`to_midi_clip`](Self::to_midi_clip) does.
    ///
    /// Await it, or block a thread on it with [`wait`](MidiClipTask::wait). A recording with no end
    /// beat ends when the song stops. The clip is heard as [`to_midi_clip`](Self::to_midi_clip)
    /// says.
    ///
    /// # Examples
    ///
    /// ```
    /// use futures_lite::future::block_on;
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let task = session.record_events(KEYS, Beat::ZERO..Beat::new(1.0))?.into_midi_clip();
    /// session.transport().play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    ///
    /// let (clip, config) = block_on(task);
    /// assert!(clip.packets().is_empty());
    /// assert_eq!(config.start, Beat::ZERO);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn into_midi_clip(self) -> MidiClipTask {
        MidiClipTask(self)
    }
}

impl Stream for EventRecording {
    type Item = (Beat, Ump);

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<(Beat, Ump)>> {
        self.active.0.poll(cx, EventRecordingState::read)
    }
}

impl Drop for EventRecording {
    fn drop(&mut self) {
        self.active.0.lock().is_dropped = true;
        self.active.0.drop_waker();
    }
}

impl fmt::Debug for EventRecording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventRecording")
            .field("is_finished", &self.is_finished())
            .field("losses", &self.losses())
            .finish()
    }
}

/// The clip of a recording once it has ended, from
/// [`EventRecording::into_midi_clip`](EventRecording::into_midi_clip).
///
/// It is a [`Future`], and [`wait`](Self::wait) blocks a thread on it; [`try_wait`](Self::try_wait)
/// does not block. It cannot fail: a session that ends first ends the recording, and the clip has
/// what was recorded by then. Once the recording has ended, each of them gives the clip, as often
/// as asked. Dropping it stops the recording.
///
/// # Examples
///
/// ```
/// use tutti_session::{MidiClipTask, ClipTimeline, MidiClipConfig};
///
/// async fn finish(task: MidiClipTask) -> (ClipTimeline, MidiClipConfig) {
///     task.await
/// }
/// ```
#[derive(Debug)]
#[must_use = "the recording stops when this is dropped"]
pub struct MidiClipTask(EventRecording);

impl MidiClipTask {
    /// Returns whether the recording has ended. [`try_wait`](Self::try_wait) gives the clip.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.0.active.0.lock().has_ended()
    }

    /// Waits for the recording to end, and returns its clip.
    ///
    /// It waits for ever if the recording does not end: see
    /// [When it ends](EventRecording#when-it-ends). It must not be called on the thread that runs
    /// the [`Driver`](crate::Driver) or an [`Offline`](crate::Offline).
    ///
    /// # Panics
    ///
    /// Panics if it has to wait inside the function that finds the devices, or in a web page, which
    /// cannot wait. Await it there.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let task = session.record_events(KEYS, Beat::ZERO..Beat::new(1.0))?.into_midi_clip();
    /// session.transport().play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    ///
    /// // The rendering is on this thread, so the recording has ended, and this does not wait.
    /// assert!(task.is_finished());
    /// let (clip, _) = task.wait();
    /// assert!(clip.packets().is_empty());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn wait(self) -> (ClipTimeline, MidiClipConfig) {
        self.0.active.0.wait(EventRecordingState::poll_end);
        self.0.to_midi_clip()
    }

    /// Returns the clip, if the recording has ended. It never blocks.
    ///
    /// Each call makes the clip anew, so take it once and stop asking.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let mut task = session.record_events(KEYS, Beat::ZERO..Beat::new(1.0))?.into_midi_clip();
    /// assert!(task.try_wait().is_none());
    /// session.transport().play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    /// assert!(task.try_wait().is_some());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn try_wait(&mut self) -> Option<(ClipTimeline, MidiClipConfig)> {
        self.is_finished().then(|| self.0.to_midi_clip())
    }

    /// Waits for the recording to end, for no longer than `timeout`, and returns its clip.
    /// Returns `None` if it has not ended in time: the recording goes on.
    ///
    /// # Panics
    ///
    /// If it has to block where [`wait`](Self::wait) panics. With a `timeout` of zero it never
    /// blocks.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let mut task = session.record_events(KEYS, Beat::ZERO..Beat::new(1.0))?.into_midi_clip();
    /// let soon = Duration::from_millis(1);
    /// assert!(task.wait_timeout(soon).is_none());
    /// session.transport().play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    /// assert!(task.wait_timeout(soon).is_some());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn wait_timeout(&mut self, timeout: Duration) -> Option<(ClipTimeline, MidiClipConfig)> {
        let ended = self
            .0
            .active
            .0
            .wait_timeout(timeout, EventRecordingState::poll_end);
        ended.map(|()| self.0.to_midi_clip())
    }

    /// Waits for the recording to end, until `deadline` at most, and returns its clip. Returns
    /// `None` if it has not ended by then.
    ///
    /// A `deadline` that has passed gives the clip of a recording that has ended, and never blocks.
    ///
    /// # Panics
    ///
    /// As [`wait_timeout`](Self::wait_timeout).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use tutti_session::web_time::Instant;
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::tutti_timeline::tutti_units::Beat;
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{Key, NotesControls, Session, notes};
    ///
    /// const KEYS: Key<NotesControls> = Key::new(1);
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch(notes(KEYS))?;
    /// let mut task = session.record_events(KEYS, Beat::ZERO..Beat::new(1.0))?.into_midi_clip();
    /// session.transport().play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    /// let deadline = Instant::now() + Duration::from_secs(1);
    /// assert!(task.wait_deadline(deadline).is_some());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn wait_deadline(&mut self, deadline: Instant) -> Option<(ClipTimeline, MidiClipConfig)> {
        let ended = self
            .0
            .active
            .0
            .wait_until(Some(deadline), EventRecordingState::poll_end);
        ended.map(|()| self.0.to_midi_clip())
    }
}

impl Future for MidiClipTask {
    type Output = (ClipTimeline, MidiClipConfig);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let recording = &self.0;
        let ended = recording.active.0.poll(cx, EventRecordingState::poll_end);
        ended.map(|()| recording.to_midi_clip())
    }
}

/// What a node that is played from outside the graph holds, and who records it.
pub(crate) struct EventCapture(Mutex<CaptureState>);

#[derive(Default)]
struct CaptureState {
    input_state: InputState,
    /// The inputs that play now.
    inputs: Vec<InputId>,
    recordings: Vec<Weak<ActiveEventRecording>>,
    losses: Losses,
}

impl EventCapture {
    pub(crate) fn new(inputs: &[InputId]) -> Self {
        let state = CaptureState {
            inputs: inputs.to_vec(),
            ..CaptureState::default()
        };
        Self(Mutex::new(state))
    }

    /// Adds an input that plays from now on.
    #[cfg(feature = "midi")]
    pub(crate) fn open(&self, input: InputId) {
        self.0.lock().inputs.push(input);
    }

    /// Takes a message of `input`, played at `at`.
    pub(crate) fn receive(
        &self,
        input: InputId,
        message: Ump,
        transport: &SessionTransport,
        at: Instant,
    ) {
        let mut state = self.0.lock();
        state.input_state.receive(input, message);
        let recordings = state.open_recordings();
        if recordings.is_empty() {
            return;
        }
        let frame = transport.frame_shown_at(at);
        for recording in recordings {
            recording.receive(input, frame, message);
        }
    }

    /// Lets go of all that `input` holds, as of now.
    #[cfg(feature = "midi")]
    pub(crate) fn release_all(&self, input: InputId, transport: &SessionTransport) {
        let mut state = self.0.lock();
        state.input_state.release_all(input);
        let recordings = state.open_recordings();
        if recordings.is_empty() {
            return;
        }
        let frame = transport.frame_shown_at(Instant::now());
        for recording in recordings {
            recording.release_all(input, frame);
        }
    }

    /// Lets go of all that `input` holds, which plays no more.
    #[cfg(feature = "midi")]
    pub(crate) fn close(&self, input: InputId, transport: &SessionTransport) {
        self.release_all(input, transport);
        self.0.lock().inputs.retain(|open| *open != input);
    }

    /// Counts messages that did not arrive.
    #[cfg(feature = "midi")]
    pub(crate) fn add_losses(&self, losses: Losses) {
        self.0.lock().losses += losses;
    }

    fn losses(&self) -> Losses {
        self.0.lock().losses
    }

    /// Starts a recording of `beats`, with what is held now.
    pub(crate) fn record(
        self: &Arc<Self>,
        beats: BeatBounds,
        sample_rate: SampleRate,
    ) -> Arc<ActiveEventRecording> {
        let mut state = self.0.lock();
        let source = MessageSource::Node {
            capture: Some(Arc::clone(self)),
            losses_before: state.losses,
            newest_message: Frame::ZERO,
        };
        let recording = ActiveEventRecording::new(beats, &state.input_state, sample_rate, source);
        let recording = Arc::new(recording);
        state.recordings.push(Arc::downgrade(&recording));
        recording
    }

    /// Takes `recording` off, and returns the inputs that it was told about.
    fn remove_recording(&self, recording: &ActiveEventRecording) -> Vec<InputId> {
        let mut state = self.0.lock();
        state
            .recordings
            .retain(|other| !std::ptr::eq(other.as_ptr(), recording));
        state.inputs.clone()
    }
}

impl CaptureState {
    fn open_recordings(&mut self) -> Vec<Arc<ActiveEventRecording>> {
        self.recordings
            .retain(|recording| recording.strong_count() > 0);
        let recordings = self.recordings.iter().filter_map(Weak::upgrade);
        recordings.collect()
    }
}

/// A tap of an event output, and what reads it.
pub(crate) fn new_tap<F: SessionSample>() -> (EventTap<F>, EventTapReader) {
    EventTap::new(TAP_CAPACITY)
}

/// A tap whose node has left the patch.
struct RetiredTap {
    reader: EventTapReader,
    input: InputId,
}

/// What the [`EventRecording`] of the app and the session share.
pub(crate) struct ActiveEventRecording(Waitable<EventRecordingState>);

struct EventRecordingState {
    recorder: ClipRecorder,
    /// The message that the app gets next, read ahead of it.
    next_message: Option<(Beat, Ump)>,
    source: MessageSource,
    /// The recorder knows the beats of the frames before this one.
    followed_to: Frame,
    /// Losses of sources that the recording has left.
    losses: Losses,
    sample_rate: SampleRate,
    is_closed: bool,
    is_dropped: bool,
    /// Whether it has ended and the app was woken for it.
    is_over: bool,
}

/// Where the messages of a recording come from.
enum MessageSource {
    /// A node that tells the session what it is played.
    Node {
        /// `None` while the patch has no such node.
        capture: Option<Arc<EventCapture>>,
        losses_before: Losses,
        /// The latest frame of a message that the node was played, which may be ahead of what is
        /// followed: what it holds down is let go no earlier.
        newest_message: Frame,
    },
    /// A tap behind an event output.
    Tap {
        reader: EventTapReader,
        /// Whether the node was replaced, so that what it held is let go.
        /// The input of the recorder that stands for the node of the tap.
        input: InputId,
        /// The taps of the nodes that were here before, until the graph is done with them.
        retired: Vec<RetiredTap>,
    },
}

impl ActiveEventRecording {
    fn new(
        beats: BeatBounds,
        input_state: &InputState,
        sample_rate: SampleRate,
        source: MessageSource,
    ) -> Self {
        let recorder = ClipRecorder::new(beats, input_state).expect("the range was checked");
        Self(Waitable::new(EventRecordingState {
            recorder,
            next_message: None,
            source,
            followed_to: Frame::ZERO,
            losses: Losses::ZERO,
            sample_rate,
            is_closed: false,
            is_dropped: false,
            is_over: false,
        }))
    }

    /// Creates a recording of an event output, and the tap that has to be connected to it.
    pub(crate) fn tapped<F: SessionSample>(
        beats: BeatBounds,
        sample_rate: SampleRate,
        input: InputId,
    ) -> (Self, EventTap<F>) {
        let (tap, reader) = new_tap();
        let source = MessageSource::Tap {
            reader,
            input,
            retired: Vec::new(),
        };
        let recording = Self::new(beats, &InputState::new(), sample_rate, source);
        (recording, tap)
    }

    fn receive(&self, input: InputId, at: Frame, message: Ump) {
        let mut state = self.0.lock();
        state.note_message(at);
        state.recorder.receive(input, at, message);
    }

    #[cfg(feature = "midi")]
    fn release_all(&self, input: InputId, at: Frame) {
        let mut state = self.0.lock();
        state.note_message(at);
        state.recorder.release_all(input, at);
    }

    /// Records from a new tap, which `new_reader` reads, as the input `id`. The node of the one
    /// before is no longer in the patch.
    pub(crate) fn replace_tap(&self, new_reader: EventTapReader, id: InputId) {
        let mut state = self.0.lock();
        state.take_tapped();
        let state = &mut *state;
        if let MessageSource::Tap {
            reader,
            input,
            retired,
        } = &mut state.source
        {
            let end = reader.end_frame().unwrap_or(Frame::ZERO);
            let from = state.followed_to.max(end);
            // What the old node holds is let go now. Until the graph drops it, it can still send,
            // so it is let go once more then.
            state.recorder.release_all(*input, from);
            retired.push(RetiredTap {
                reader: std::mem::replace(reader, new_reader),
                input: std::mem::replace(input, id),
            });
        }
    }

    /// Records from `node`, which is what the patch has now where it recorded before.
    pub(crate) fn capture_from(self: &Arc<Self>, node: Option<Arc<EventCapture>>) {
        let old = {
            let state = self.0.lock();
            let MessageSource::Node { capture, .. } = &state.source else {
                return;
            };
            if capture.as_ref().map(Arc::as_ptr) == node.as_ref().map(Arc::as_ptr) {
                return;
            }
            capture.clone()
        };
        // No lock of the recording is held while one of a node is taken, which is the other order
        // than for a message.
        let released = old
            .as_ref()
            .map(|old| (old.remove_recording(self), old.losses()));
        let losses_before = node.as_ref().map_or(Losses::ZERO, |node| node.losses());
        let mut state = self.0.lock();
        let newest_message = match state.source {
            MessageSource::Node { newest_message, .. } => newest_message,
            MessageSource::Tap { .. } => Frame::ZERO,
        };
        if let Some((inputs, losses)) = released {
            let frame = state.followed_to.max(newest_message);
            for input in inputs {
                state.recorder.release_all(input, frame);
            }
            if let MessageSource::Node { losses_before, .. } = state.source {
                state.losses += losses.saturating_sub(losses_before);
            }
        }
        state.source = MessageSource::Node {
            capture: node.clone(),
            losses_before,
            newest_message,
        };
        drop(state);
        if let Some(node) = node {
            node.0.lock().recordings.push(Arc::downgrade(self));
        }
    }

    fn losses(&self) -> Losses {
        let state = self.0.lock();
        let mut losses = state.losses + state.recorder.losses();
        let (capture, losses_before) = match &state.source {
            MessageSource::Node {
                capture,
                losses_before,
                ..
            } => (capture.clone(), *losses_before),
            MessageSource::Tap {
                reader, retired, ..
            } => {
                losses += reader.losses();
                for tap in retired {
                    losses += tap.reader.losses();
                }
                (None, Losses::ZERO)
            }
        };
        drop(state);
        if let Some(capture) = capture {
            losses += capture.losses().saturating_sub(losses_before);
        }
        losses
    }

    /// Returns a copy of the recorder, to make a clip of while messages go on to come.
    fn recorder(&self) -> ClipRecorder {
        self.0.lock().recorder.clone()
    }
}

impl FollowedRecording for ActiveEventRecording {
    fn is_finished(&self) -> bool {
        let state = self.0.lock();
        state.is_dropped || state.is_over
    }

    fn follow(&self, transport: &Transport, frames: Range<Frame>) {
        let mut state = self.0.lock();
        state.followed_to = state.followed_to.max(frames.end);
        state.recorder.follow(transport, frames);
    }

    fn catch_up(&self, output_clock: Option<&OutputClock>) {
        let mut state = self.0.lock();
        state.take_tapped();
        // What a device plays is told a little after it was played.
        let to = output_clock.map_or(state.followed_to, |clock| {
            let delivery: Samples = DELIVERY_TIME.to_samples_ceil(state.sample_rate);
            let heard = clock.heard().get().saturating_sub(delivery.get() as u64);
            state.followed_to.min(Frame::new(heard))
        });
        state.recorder.advance(to);
    }

    fn wake_if_ready(&self) {
        self.0.update(|state| {
            state.is_over = state.has_ended();
            state.peek().is_some() || state.is_over
        });
    }

    fn close(&self) {
        let mut state = self.0.lock();
        state.take_tapped();
        let followed_to = state.followed_to;
        state.recorder.advance(followed_to);
        // Lets go what is still down, in what `try_next` gives as in the clip.
        state.recorder.finish();
        state.is_closed = true;
        drop(state);
        self.wake_if_ready();
    }

    fn begins_with_what_is_heard(&self) -> bool {
        true
    }
}

impl EventRecordingState {
    /// Keeps the frame of a message of a node, which what it holds is let go no earlier than.
    fn note_message(&mut self, at: Frame) {
        if let MessageSource::Node { newest_message, .. } = &mut self.source {
            *newest_message = (*newest_message).max(at);
        }
    }

    /// Gives the recorder what the taps have.
    fn take_tapped(&mut self) {
        let MessageSource::Tap {
            reader,
            input,
            retired,
        } = &mut self.source
        else {
            return;
        };
        let recorder = &mut self.recorder;
        let mut take = |input, item| match item {
            TapItem::Event(TapEvent { frame, event }) => recorder.receive(input, frame, event),
            // The end of a note can be among the lost ones.
            TapItem::Lost { from } => recorder.release_all(input, from),
        };
        // The inputs whose taps the graph is done with, each with where its node stopped.
        let mut ended = Vec::new();
        retired.retain_mut(|tap| {
            loop {
                match tap.reader.pull() {
                    Pull::Ready(item) => take(tap.input, item),
                    Pull::Ended => break,
                    _ => return true,
                }
            }
            ended.push((tap.input, tap.reader.end_frame().unwrap_or(Frame::ZERO)));
            self.losses += tap.reader.losses();
            false
        });
        while let Pull::Ready(item) = reader.pull() {
            take(*input, item);
        }
        for (input, end) in ended {
            recorder.release_all(input, end);
        }
    }

    fn peek(&mut self) -> Option<(Beat, Ump)> {
        if self.next_message.is_none() {
            self.next_message = self.recorder.try_next();
        }
        self.next_message
    }

    fn has_ended(&self) -> bool {
        self.is_closed || self.recorder.is_finished()
    }

    /// Returns the next message, or `None` if no more come. It is pending while one may come.
    fn read(&mut self) -> Poll<Option<(Beat, Ump)>> {
        if self.peek().is_some() {
            return Poll::Ready(self.next_message.take());
        }
        if self.has_ended() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }

    fn poll_end(&mut self) -> Poll<()> {
        if self.has_ended() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}
