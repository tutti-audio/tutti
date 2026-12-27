//! Recording what a node puts out, from one beat to another.

use std::fmt;
use std::ops::{Bound, Range, RangeBounds};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use tutti_audio_device::OutputClock;
use tutti_buffers::{ChannelCount, InterleavedBuf, PlanesBuf, SignalSpec};
use tutti_graph::{Frame, SampleRate, Samples};
use tutti_nodes_tap::{AudioTap, AudioTapReader, Pull};
use tutti_timeline::tutti_units::{Beat, Losses, Seconds};
use tutti_timeline::{Playback, Transport};

use crate::input::InputControls;
use crate::waitable::Waitable;

/// The most frames that a recording gives at once.
const BLOCK_LENGTH: Samples = Samples::new(1024);
/// How long the app can take to read before sound is lost.
const QUEUE_LENGTH: Seconds = Seconds::new(4.0);

/// How long the devices can take to say when they played and recorded.
const DELAY_TIMEOUT: Seconds = Seconds::new(1.0);
/// How far apart the moments are at which the delay is looked for.
const DELAY_SEARCH_STEP: Seconds = Seconds::new(0.01);

/// The sound of a node from one beat to another, from [`Session::record`](crate::Session::record).
///
/// It gives the sound in blocks, in order and without holes, while it is played. The first frame of
/// the first block is the one that was played at the start beat. What the app does with them is up
/// to it, such as writing them to a file.
///
/// # Reading the blocks
///
/// * [`try_next`](Self::try_next) does not wait.
/// * [`wait`](Self::wait) blocks a thread until there is a block.
/// * In async code, this is a [`Stream`]. The crate `futures-lite`, `futures-util` or
///   `tokio-stream` has the methods for it, in a trait `StreamExt`. No block is lost when the
///   future of its `next` is dropped. Like `wait`, it panics if it has to wait inside the function
///   that finds the devices.
///
/// # Lost sound
///
/// The recording keeps 4 seconds of sound for the app. What it reads later than that is lost: there
/// is silence instead, so that the rest stays in its place, and [`losses`](Self::losses) counts it.
///
/// The same goes for sound that no node has rendered for it:
///
/// * The start, if the song reaches it before the session has connected the recording. That takes
///   until the next poll of the [`Driver`](crate::Driver), and as long as the latency of the graph.
///   With `..` the recording starts that much later instead, or with the next play if the song has
///   stopped by then.
/// * As many frames as a patch adds to the latency between the node and the speakers while the song
///   plays.
///
/// # Recording an input
///
/// A recording of an [`input`](crate::input) has what was played into the microphone while the
/// start beat was heard. The devices say how much later it comes, and the recording is moved back
/// by that [delay](Self::input_delay). A node behind the input, such as an effect, is recorded when
/// it reaches the speakers, and stays late. So record the input itself, and put the effect behind
/// the recording.
///
/// The frames that the device did not bring are silence, and count as lost. What comes after them
/// can be a few milliseconds out of its place, as the delay is measured only once. For the same
/// reason, do not change the device or the settings of the input while it is recorded.
///
/// # When it ends
///
/// It ends at the end beat, or earlier when the song stops there or goes on somewhere else: at a
/// seek or at the end of a loop. It also ends with the session. Dropping it stops the recording.
///
/// Read it until there is no more block, or drop it. Until then the session goes on to copy the
/// sound of the node.
///
/// # Examples
///
/// See [`Session::record`](crate::Session::record).
#[must_use = "the recording stops when this is dropped"]
pub struct Recording {
    active: Arc<ActiveRecording>,
    spec: SignalSpec,
}

impl Recording {
    pub(crate) const fn new(active: Arc<ActiveRecording>, spec: SignalSpec) -> Self {
        Self { active, spec }
    }

    /// Returns the channels and the sample rate of the blocks, which a file is created with.
    #[must_use]
    pub const fn spec(&self) -> SignalSpec {
        self.spec
    }

    /// Returns the next block if there is one now.
    #[must_use]
    pub fn try_next(&mut self) -> Option<InterleavedBuf> {
        match self.active.0.lock().read() {
            Poll::Ready(block) => block,
            Poll::Pending => None,
        }
    }

    /// Waits for the next block. Returns `None` when the recording has ended.
    ///
    /// It waits for ever if the song never plays the start beat. It must not be called on the
    /// thread that runs the [`Driver`](crate::Driver) or an [`Offline`](crate::Offline), which the
    /// blocks come from.
    ///
    /// # Panics
    ///
    /// Panics if it has to wait inside the function that finds the devices, or in a web page, which
    /// cannot wait. Read it as a stream there.
    #[must_use]
    pub fn wait(&mut self) -> Option<InterleavedBuf> {
        self.active.0.wait(RecordingState::read)
    }

    /// Returns whether it has ended and all of its blocks are read.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(self.active.0.lock().prepare_next(), NextSound::Ended)
    }

    /// Returns how many frames of the blocks so far are silence because the sound was lost.
    ///
    /// For an input these are also the frames that the device did not bring while it was recorded,
    /// give or take a few blocks at the start and the end. They are counted before their block is
    /// read.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let state = self.active.0.lock();
        state.losses + state.input_losses
    }

    /// Returns by how much a recording of an [`input`](crate::input) was moved back.
    ///
    /// It is `None` until the first block, for another node, and if the devices did not say when
    /// they played and recorded, or no device recorded in the first second. Then the recording is
    /// not moved, and comes late.
    #[must_use]
    pub fn input_delay(&self) -> Option<Samples> {
        self.active.0.lock().input_delay
    }
}

impl Stream for Recording {
    type Item = InterleavedBuf;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<InterleavedBuf>> {
        self.active.0.poll(cx, RecordingState::read)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.active.0.lock().is_finished = true;
        self.active.0.drop_waker();
    }
}

impl fmt::Debug for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recording")
            .field("spec", &self.spec)
            .field("is_finished", &self.is_finished())
            .field("losses", &self.losses())
            .finish()
    }
}

/// Why [`Session::record`](crate::Session::record) refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum RecordError<Id: fmt::Debug> {
    /// The session has no such node.
    #[error("the session has no node {0:?}")]
    UnknownNode(Id),
    /// The key has another type of controls than the node.
    #[error("the key of {0:?} is for other controls")]
    WrongControls(Id),
    /// The node does not have this audio output.
    #[error("{id:?} has no audio output {index}")]
    MissingOutput {
        /// The node.
        id: Id,
        /// The output.
        index: usize,
    },
    /// The output is for events, and only sound can be recorded.
    #[error("the output of {0:?} is for events, and only sound can be recorded")]
    Events(Id),
    /// The end beat is not after the start beat, or one of them is infinite or not a number.
    #[error("the end beat is not after the start beat, or one of them is not finite")]
    EmptyRange,
}

/// The beats to record. Without a start it starts as soon as the song plays before the end, and
/// without an end it ends when the song does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BeatRange {
    start: Option<Beat>,
    end: Option<Beat>,
}

impl BeatRange {
    /// Returns `None` if there is nothing in `beats`.
    pub(crate) fn new(beats: &impl RangeBounds<Beat>) -> Option<Self> {
        let to_beat = |bound: Bound<&Beat>| match bound {
            // A beat is a moment, so it makes no difference whether it is part of the range.
            Bound::Included(beat) | Bound::Excluded(beat) => Some(*beat),
            Bound::Unbounded => None,
        };
        let (start, end) = (to_beat(beats.start_bound()), to_beat(beats.end_bound()));
        let is_finite = [start, end]
            .into_iter()
            .flatten()
            .all(|beat| beat.get().is_finite());
        let is_empty = start.zip(end).is_some_and(|(start, end)| start >= end);
        (is_finite && !is_empty).then_some(Self { start, end })
    }
}

/// What the [`Recording`] of the app and the session share.
pub(crate) struct ActiveRecording(Waitable<RecordingState>);

impl ActiveRecording {
    /// Creates the recording of `beats`, and the tap that has to be connected to the node.
    ///
    /// `input` is that node if it is an input.
    pub(crate) fn new(
        beats: BeatRange,
        spec: SignalSpec,
        input: Option<InputControls>,
    ) -> (Self, AudioTap<f32>) {
        let capacity = QUEUE_LENGTH.to_samples_ceil(spec.sample_rate);
        let (tap, reader) = AudioTap::new(spec.channels, capacity);
        let state = RecordingState {
            beats,
            start: None,
            start_after_span: None,
            end: None,
            followed: Frame::ZERO,
            moved_by: input.is_none().then_some(Samples::ZERO),
            input_delay: None,
            input_losses_before: input.as_ref().map_or(Losses::ZERO, InputControls::losses),
            losses_counted_to: Frame::ZERO,
            input_losses: Losses::ZERO,
            is_input: input.is_some(),
            input,
            tap: reader,
            lost_before_pulled: Samples::ZERO,
            lost_when_empty: Samples::ZERO,
            pulled: PulledSound::new(spec.channels.channels()),
            next: None,
            losses: Losses::ZERO,
            is_closed: false,
            is_finished: false,
            sample_rate: spec.sample_rate,
        };
        (Self(Waitable::new(state)), tap)
    }

    /// Returns whether nobody reads it any more.
    pub(crate) fn is_finished(&self) -> bool {
        self.0.lock().is_finished
    }

    /// Looks for the start and the end in `frames`, which `transport` played.
    pub(crate) fn follow(&self, transport: &Transport, frames: Range<Frame>) {
        let mut state = self.0.lock();
        for (frames, transport) in transport.spans(frames) {
            state.follow_span(transport, &frames);
            state.followed = frames.end;
        }
    }

    /// Counts what the input lost, and finds its delay. `output_clock` is `None` without a device.
    pub(crate) fn follow_input(&self, output_clock: Option<&OutputClock>) {
        let mut state = self.0.lock();
        if state.is_input {
            state.follow_input(output_clock);
        }
    }

    /// Goes on with the controls of a node that was built again.
    pub(crate) fn set_input(&self, input: Option<InputControls>) {
        let mut state = self.0.lock();
        if state.is_input {
            state.count_input_losses();
            state.input = input;
            state.input_losses_before = state.current_input_losses();
        }
    }

    /// Wakes the app if there is something to read.
    pub(crate) fn wake_if_ready(&self) {
        self.0
            .update(|state| !matches!(state.prepare_next(), NextSound::Nothing));
    }

    /// Ends it, as no more sound comes.
    pub(crate) fn close(&self) {
        let mut state = self.0.lock();
        state.is_closed = true;
        state.moved_by.get_or_insert(Samples::ZERO);
        drop(state);
        self.wake_if_ready();
    }
}

struct RecordingState {
    beats: BeatRange,
    /// The frame where the start beat was played.
    start: Option<Frame>,
    /// The first frame after what was followed, if the start beat comes there.
    start_after_span: Option<Frame>,
    /// The frame after the last one to record.
    end: Option<Frame>,
    /// What was played before this frame is known.
    followed: Frame,
    /// Whether the node was an input when the recording was made.
    is_input: bool,
    /// The recorded node if it is an input now.
    input: Option<InputControls>,
    /// How much later than the beats the sound to record comes, once that is known.
    moved_by: Option<Samples>,
    input_delay: Option<Samples>,
    /// The losses of the input when they were counted last.
    input_losses_before: Losses,
    /// How far the song was then.
    losses_counted_to: Frame,
    input_losses: Losses,
    tap: AudioTapReader<f32>,
    /// How many frames the tap has lost before the pulled sound.
    lost_before_pulled: Samples,
    /// How many it had lost when it was found empty.
    lost_when_empty: Samples,
    pulled: PulledSound,
    /// The frame that the app gets next, once it is known where to start.
    next: Option<Frame>,
    losses: Losses,
    is_closed: bool,
    is_finished: bool,
    sample_rate: SampleRate,
}

/// The sound that was taken out of the tap last, and not read yet.
struct PulledSound {
    buffer: PlanesBuf<f32>,
    /// The frame at the front of the buffer.
    buffer_start: Frame,
    unread: Range<usize>,
}

impl PulledSound {
    fn new(channels: ChannelCount) -> Self {
        Self {
            buffer: PlanesBuf::zero(channels, BLOCK_LENGTH),
            buffer_start: Frame::ZERO,
            unread: 0..0,
        }
    }

    fn start(&self) -> Frame {
        self.buffer_start + Samples::new(self.unread.start)
    }

    fn unread_length(&self) -> Samples {
        Samples::new(self.unread.len())
    }

    /// Drops what is before `frame`.
    fn skip_to(&mut self, frame: Frame) {
        let skipped = frame.saturating_samples_since(self.start()).get();
        self.unread.start = self
            .unread
            .start
            .saturating_add(skipped)
            .min(self.unread.end);
    }

    /// Copies the first unread `frames`, which stay unread.
    fn copy(&self, frames: Samples) -> InterleavedBuf {
        let channels = self.buffer.channels();
        let planes = self.buffer.as_planes();
        let frames = self.unread.start..self.unread.start + frames.get();
        let samples = frames
            .flat_map(|frame| {
                (0..channels.count()).map(move |channel| planes.plane(channel)[frame])
            })
            .collect();
        InterleavedBuf::from_vec(samples, channels).expect("whole frames")
    }
}

/// What the app gets next.
enum NextSound {
    /// So many frames of the pulled sound.
    Pulled(Samples),
    /// So many frames that were lost.
    Lost(Samples),
    Nothing,
    Ended,
}

impl RecordingState {
    /// Looks for the start and the end in `frames`, in which `transport` has no change.
    fn follow_span(&mut self, transport: &Transport, frames: &Range<Frame>) {
        if self.end.is_some() {
            return;
        }
        let start_after_span = self.start_after_span.take();
        let Playback::Playing { since, .. } = transport.playback() else {
            if self.start.is_some() {
                self.end = Some(frames.start);
            }
            return;
        };
        // A change on the frame of a beat ends the span there. The next one can begin a little
        // after the beat, so only this one finds it.
        let find_beat = |beat, from| {
            let frame = transport.next_frame_at(beat, from);
            frame.filter(|frame| *frame <= frames.end)
        };
        let was_started = self.start.is_some();
        if !was_started {
            let has_jumped = !transport
                .jumps_between(frames.start, frames.start + Samples::new(1))
                .frames()
                .is_empty();
            let found = match self.beats.start {
                Some(beat) => start_after_span
                    .filter(|frame| *frame == frames.start && !has_jumped)
                    .or_else(|| find_beat(beat, frames.start)),
                None => self.find_open_start(transport, since.max(frames.start), frames.end),
            };
            if found == Some(frames.end) {
                self.start_after_span = found;
            } else {
                self.start = found;
            }
        }
        let Some(start) = self.start else {
            return;
        };
        // The jump that led to the start is not one away from it.
        let first_inside = if was_started {
            frames.start
        } else {
            start + Samples::new(1)
        };
        let jumped = transport.jumps_between(first_inside, frames.end);
        let jump = jumped.frames().first().copied();
        let end_beat = self
            .beats
            .end
            .and_then(|beat| find_beat(beat, start.max(frames.start)));
        self.end = match (end_beat, jump) {
            (Some(end), Some(jump)) => Some(end.min(jump)),
            (end, jump) => end.or(jump),
        };
    }

    /// Returns the first of `from..end` that is before the end beat.
    fn find_open_start(&self, transport: &Transport, from: Frame, end: Frame) -> Option<Frame> {
        // Past the end beat, only a jump leads to a place before it.
        let jumped = transport.jumps_between(from + Samples::new(1), end);
        let mut candidates = std::iter::once(from).chain(jumped.frames().iter().copied());
        candidates.find(|frame| {
            let beat = transport.position_at(*frame).beat;
            *frame < end && self.beats.end.is_none_or(|end| beat < end)
        })
    }

    /// Counts what the input lost, and finds its delay. `output_clock` is `None` without a device.
    fn follow_input(&mut self, output_clock: Option<&OutputClock>) {
        self.count_input_losses();
        let (None, Some(start)) = (self.moved_by, self.start) else {
            return;
        };
        self.input_delay = output_clock.and_then(|clock| self.measure_input_delay(clock));
        let timeout = DELAY_TIMEOUT.to_samples_ceil(self.sample_rate);
        let is_too_late = output_clock.is_none() || self.followed >= start + timeout;
        let unmoved = is_too_late.then_some(Samples::ZERO);
        self.moved_by = self.input_delay.or(unmoved);
    }

    /// Measures how much later the input plays a moment than the speakers do.
    ///
    /// The devices know it only for a moment that the input has played by now, and since when it
    /// played without a gap. So this looks for the latest one.
    fn measure_input_delay(&self, output_clock: &OutputClock) -> Option<Samples> {
        let input_clock = self.input.as_ref()?.clock()?;
        let step = DELAY_SEARCH_STEP.to_samples(self.sample_rate);
        (0..100).find_map(|steps| {
            let heard = Frame::new(
                self.followed
                    .get()
                    .checked_sub((step * steps).get() as u64)?,
            );
            let recorded = input_clock.graph_frame_at(output_clock.heard_at(heard)?)?;
            // A frame that is not played yet is a guess.
            let is_played = recorded < self.followed;
            is_played.then(|| recorded.checked_samples_since(heard))?
        })
    }

    /// Adds what the input lost since the last call, if it was recorded then.
    fn count_input_losses(&mut self) {
        let input_losses = self.current_input_losses();
        let new_losses = input_losses.saturating_sub(self.input_losses_before);
        self.input_losses_before = input_losses;
        let end = self.end.zip(self.moved_by);
        let is_over = end.is_some_and(|(end, moved_by)| end + moved_by <= self.losses_counted_to);
        if self.start.is_some() && !is_over {
            self.input_losses += new_losses;
        }
        self.losses_counted_to = self.followed;
    }

    fn current_input_losses(&self) -> Losses {
        let input = self.input.as_ref();
        input.map_or(Losses::ZERO, InputControls::losses)
    }

    /// Takes sound out of the tap that the app may read, and says what it gets next.
    fn prepare_next(&mut self) -> NextSound {
        if self.is_finished {
            return NextSound::Ended;
        }
        // Nothing before a frame that is followed can become the start any more.
        let first_needed = self.next.or(self.start);
        self.skip_to(first_needed.unwrap_or(self.followed));
        if self.next.is_none() {
            self.next = match self.beats.start {
                Some(_) => self.start,
                None => self.find_first_sound(),
            };
            // An input waits here until its delay is known, and keeps its sound meanwhile.
            let moved = self.next.zip(self.moved_by);
            self.next = moved.map(|(next, moved_by)| next + moved_by);
            if let Some(next) = self.next {
                self.skip_to(next);
            }
        }
        let nothing = if self.is_closed {
            NextSound::Ended
        } else {
            NextSound::Nothing
        };
        let (Some(next), Some(moved_by)) = (self.next, self.moved_by) else {
            return nothing;
        };
        let end = self.end.map(|end| end + moved_by);
        if end.is_some_and(|end| end <= next) {
            return NextSound::Ended;
        }
        // The song may have stopped at the first frame that is not known yet.
        let readable = end
            .unwrap_or(self.followed + moved_by)
            .saturating_samples_since(next);
        let next_sound = if self.pulled.unread.is_empty() {
            // The tap has lost so much since the last sound. If it has lost nothing, the sound is
            // still to come.
            let lost = self.lost_when_empty.saturating_sub(self.lost_before_pulled);
            self.pulled.start() + lost
        } else {
            self.pulled.start()
        };
        let missing = next_sound.saturating_samples_since(next);
        if missing.is_zero() && self.pulled.unread.is_empty() {
            return nothing;
        }
        match (readable, missing) {
            (Samples::ZERO, _) => nothing,
            (_, Samples::ZERO) => NextSound::Pulled(readable.min(self.pulled.unread_length())),
            _ => NextSound::Lost(readable.min(missing).min(BLOCK_LENGTH)),
        }
    }

    /// Returns the first frame that the tap has, for a recording that starts with the song. If the
    /// song plays already, the tap comes a little later than the recording.
    fn find_first_sound(&mut self) -> Option<Frame> {
        self.start?;
        if self.pulled.unread.is_empty() {
            return None;
        }
        let first = self.pulled.start();
        if self.end.is_some_and(|end| end <= first) {
            // The song stopped or jumped before there was a tap, so it starts with what comes then.
            (self.start, self.end) = (None, None);
            return None;
        }
        Some(first)
    }

    fn lost_by_tap(&self) -> Samples {
        Samples::saturating_from(self.tap.losses().lost)
    }

    /// Drops the sound before `frame`, and pulls what comes then.
    fn skip_to(&mut self, frame: Frame) {
        loop {
            self.pulled.skip_to(frame);
            if !self.pulled.unread.is_empty() {
                return;
            }
            // Read first: what is lost from here on can come after new sound.
            let lost = self.lost_by_tap();
            let span = match self.tap.pull(self.pulled.buffer.as_planes_mut()) {
                Pull::Ready(span) => span,
                Pull::Starved => {
                    self.lost_when_empty = lost;
                    return;
                }
                Pull::Ended => {
                    // No sound comes any more, so all losses count.
                    self.lost_when_empty = self.lost_by_tap();
                    return;
                }
            };
            self.lost_before_pulled += span.lost;
            self.pulled.buffer_start = span.start;
            self.pulled.unread = 0..span.frames.get();
        }
    }

    /// Returns the next block, or `None` if no more come. It is pending while one may come.
    fn read(&mut self) -> Poll<Option<InterleavedBuf>> {
        let (block, frames) = match self.prepare_next() {
            NextSound::Pulled(frames) => (self.pulled.copy(frames), frames),
            NextSound::Lost(frames) => {
                self.losses += Losses::lost(frames.get() as u64);
                let channels = self.pulled.buffer.channels();
                (InterleavedBuf::zero(channels, frames), frames)
            }
            NextSound::Nothing => return Poll::Pending,
            NextSound::Ended => {
                self.is_finished = true;
                return Poll::Ready(None);
            }
        };
        self.next = self.next.map(|next| next + frames);
        Poll::Ready(Some(block))
    }
}
