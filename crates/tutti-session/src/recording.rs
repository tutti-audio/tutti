//! Recording what a node puts out, from one beat to another.

use std::fmt;
use std::ops::{Bound, Range, RangeBounds};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use tutti_audio_device::OutputClock;
use tutti_buffers::{InterleavedBuf, PlanesBuf, SignalSpec};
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
            buffer: PlanesBuf::zero(spec.channels.channels(), BLOCK_LENGTH),
            ready: None,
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
    buffer: PlanesBuf<f32>,
    /// The block that the app gets next, read ahead of it.
    ready: Option<Block>,
    /// The frame that the app gets next, once it is known where to start.
    next: Option<Frame>,
    losses: Losses,
    is_closed: bool,
    is_finished: bool,
    sample_rate: SampleRate,
}

/// A block of sound, and how many of its frames were lost.
struct Block {
    sound: InterleavedBuf,
    lost: Samples,
}

/// What the app gets next.
#[derive(Clone, Copy)]
enum NextSound {
    /// The block that is read ahead.
    Block,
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
        let input_clock = self.input.as_ref().and_then(InputControls::clock);
        self.input_delay = input_clock
            .zip(output_clock)
            .and_then(|(input, output)| input.delay_behind(output));
        let timeout = DELAY_TIMEOUT.to_samples_ceil(self.sample_rate);
        let is_too_late = output_clock.is_none() || self.followed >= start + timeout;
        let unmoved = is_too_late.then_some(Samples::ZERO);
        self.moved_by = self.input_delay.or(unmoved);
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

    /// Reads the next block out of the tap if the app may have it, and says what it gets next.
    fn prepare_next(&mut self) -> NextSound {
        if self.is_finished {
            return NextSound::Ended;
        }
        if self.next.is_none() {
            // Nothing before a frame that is followed can become the start any more.
            self.discard_before(self.start.unwrap_or(self.followed));
            let first = match self.beats.start {
                Some(_) => self.start,
                None => self.find_first_sound(),
            };
            // An input waits here until its delay is known, and keeps its sound meanwhile.
            let moved = first.zip(self.moved_by);
            self.next = moved.map(|(first, moved_by)| first + moved_by);
        }
        let nothing = if self.is_closed {
            NextSound::Ended
        } else {
            NextSound::Nothing
        };
        let (Some(next), Some(moved_by)) = (self.next, self.moved_by) else {
            return nothing;
        };
        if self.ready.is_some() {
            return NextSound::Block;
        }
        let end = self.end.map(|end| end + moved_by);
        if end.is_some_and(|end| end <= next) {
            return NextSound::Ended;
        }
        // The song may have stopped at the first frame that is not known yet.
        let readable = end
            .unwrap_or(self.followed + moved_by)
            .saturating_samples_since(next);
        self.ready = self.read_tap(next, readable.min(BLOCK_LENGTH));
        match self.ready {
            Some(_) => NextSound::Block,
            None => nothing,
        }
    }

    /// Reads at most `length` frames from frame `from` on, with silence where they were lost.
    /// Returns `None` if nothing is known about `from` yet.
    fn read_tap(&mut self, from: Frame, length: Samples) -> Option<Block> {
        let mut into = self.buffer.as_planes_mut();
        let Pull::Ready(read) = self.tap.read_from(from, into.slice_mut(..length.get())) else {
            return None;
        };
        let channels = self.buffer.channels();
        let planes = self.buffer.as_planes();
        let samples = (0..read.frames.get())
            .flat_map(|frame| {
                (0..channels.count()).map(move |channel| planes.plane(channel)[frame])
            })
            .collect();
        Some(Block {
            sound: InterleavedBuf::from_vec(samples, channels).expect("whole frames"),
            lost: read.lost,
        })
    }

    /// Takes out of the tap what was recorded before `frame`, so that its queue does not fill.
    fn discard_before(&mut self, frame: Frame) {
        // Reading one frame drops everything that is before it.
        if let Some(before) = frame.get().checked_sub(1) {
            let _ = self.read_tap(Frame::new(before), Samples::new(1));
        }
    }

    /// Returns the first frame that the tap has, for a recording that starts with the song. If the
    /// song plays already, the tap comes a little later than the recording.
    fn find_first_sound(&mut self) -> Option<Frame> {
        self.start?;
        let first = self.tap.first_frame()?;
        if self.end.is_some_and(|end| end <= first) {
            // The song stopped or jumped before there was a tap, so it starts with what comes then.
            (self.start, self.end) = (None, None);
            return None;
        }
        Some(first)
    }

    /// Returns the next block, or `None` if no more come. It is pending while one may come.
    fn read(&mut self) -> Poll<Option<InterleavedBuf>> {
        match self.prepare_next() {
            NextSound::Block => {}
            NextSound::Nothing => return Poll::Pending,
            NextSound::Ended => {
                self.is_finished = true;
                return Poll::Ready(None);
            }
        }
        let block = self.ready.take().expect("a block was read");
        self.losses += Losses::lost(block.lost.get() as u64);
        let frames = Samples::new(block.sound.as_interleaved().frames().get());
        self.next = self.next.map(|next| next + frames);
        Poll::Ready(Some(block.sound))
    }
}
