//! Recording what a node puts out, from one beat to another.

use std::fmt;
use std::ops::{Bound, Range, RangeBounds};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use tutti_audio_device::OutputClock;
use tutti_buffers::{ChannelCount, InterleavedBuf, PlanesBuf, SignalSpec};
use tutti_graph::{Frame, SampleRate, Samples};
use tutti_nodes_tap::{AudioTap, AudioTapReader, Pull};
use tutti_timeline::tutti_units::{Beat, Losses};
use tutti_timeline::{Playback, Transport};

use crate::completion::{assert_can_block, assert_can_wait};
use crate::input::InputControls;
use crate::output::lock;

/// The most frames that a recording gives at once.
const BLOCK_LENGTH: Samples = Samples::new(1024);
/// How long the app can take to read before sound is lost.
const QUEUE_SECONDS: usize = 4;

/// How long the devices can take to say when they played and recorded.
const DELAY_TIMEOUT_SECONDS: usize = 1;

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
        match lock(&self.active.state).read() {
            ReadResult::Block(block) => Some(block),
            ReadResult::Waiting | ReadResult::Ended => None,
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
        let mut state = lock(&self.active.state);
        loop {
            match state.read() {
                ReadResult::Block(block) => return Some(block),
                ReadResult::Ended => return None,
                ReadResult::Waiting => assert_can_block(),
            }
            let woken = self.active.changed.wait(state);
            state = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Returns whether it has ended and all of its blocks are read.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(lock(&self.active.state).prepare_next(), NextSound::Ended)
    }

    /// Returns how many frames of the blocks so far are silence because the sound was lost.
    ///
    /// For an input these are also the frames that the device did not bring while it was recorded,
    /// give or take a few blocks at the start and the end. They are counted before their block is
    /// read.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let state = lock(&self.active.state);
        Losses::lost(state.lost + state.input_lost)
    }

    /// Returns by how much a recording of an [`input`](crate::input) was moved back.
    ///
    /// It is `None` until the first block, for another node, and if the devices did not say when
    /// they played and recorded, or no device recorded in the first second. Then the recording is
    /// not moved, and comes late.
    #[must_use]
    pub fn input_delay(&self) -> Option<Samples> {
        lock(&self.active.state).input_delay
    }
}

impl Stream for Recording {
    type Item = InterleavedBuf;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<InterleavedBuf>> {
        let mut state = lock(&self.active.state);
        match state.read() {
            ReadResult::Block(block) => Poll::Ready(Some(block)),
            ReadResult::Ended => Poll::Ready(None),
            ReadResult::Waiting => {
                assert_can_wait();
                let old_waker = state.waker.replace(cx.waker().clone());
                // As in `drop`.
                drop(state);
                drop(old_waker);
                Poll::Pending
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let mut state = lock(&self.active.state);
        state.is_finished = true;
        let waker = state.waker.take();
        // Its drop can run code of the app, which may call the session.
        drop(state);
        drop(waker);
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
pub(crate) struct ActiveRecording {
    state: Mutex<RecordingState>,
    changed: Condvar,
}

impl ActiveRecording {
    /// Creates the recording of `beats`, and the tap that has to be connected to the node.
    ///
    /// `input` is that node if it is an input.
    pub(crate) fn new(
        beats: BeatRange,
        spec: SignalSpec,
        input: Option<InputControls>,
    ) -> (Self, AudioTap<f32>) {
        let capacity = Samples::new(QUEUE_SECONDS * spec.sample_rate.get() as usize);
        let (tap, reader) = AudioTap::new(spec.channels, capacity);
        let state = RecordingState {
            beats,
            start: None,
            start_after_span: None,
            end: None,
            followed: Frame::ZERO,
            moved_by: input.is_none().then_some(Samples::ZERO),
            input_delay: None,
            input_lost_before: input.as_ref().map_or(0, |input| input.losses().lost),
            losses_counted_to: Frame::ZERO,
            input_lost: 0,
            is_input: input.is_some(),
            input,
            tap: reader,
            dropped_before: 0,
            dropped_at_drain: None,
            pulled: PulledSound::new(spec.channels.channels()),
            next: None,
            lost: 0,
            is_closed: false,
            is_finished: false,
            waker: None,
            sample_rate: spec.sample_rate,
        };
        let recording = Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
        };
        (recording, tap)
    }

    /// Returns whether nobody reads it any more.
    pub(crate) fn is_finished(&self) -> bool {
        lock(&self.state).is_finished
    }

    /// Looks for the start and the end in `frames`, which `transport` played.
    pub(crate) fn follow(&self, transport: &Transport, frames: Range<Frame>) {
        let mut state = lock(&self.state);
        for (frames, transport) in transport.spans(frames) {
            state.follow_span(transport, &frames);
            state.followed = frames.end;
        }
    }

    /// Counts what the input lost, and finds its delay. `output_clock` is `None` without a device.
    pub(crate) fn follow_input(&self, output_clock: Option<&OutputClock>) {
        let mut state = lock(&self.state);
        if state.is_input {
            state.follow_input(output_clock);
        }
    }

    /// Goes on with the controls of a node that was built again.
    pub(crate) fn set_input(&self, input: Option<InputControls>) {
        let mut state = lock(&self.state);
        if state.is_input {
            state.count_input_losses();
            state.input = input;
            state.input_lost_before = state.input_losses();
        }
    }

    /// Wakes the app if there is something to read.
    pub(crate) fn wake_if_ready(&self) {
        let mut state = lock(&self.state);
        if matches!(state.prepare_next(), NextSound::Nothing) {
            return;
        }
        let waker = state.waker.take();
        // An executor may run the task inside `wake`, so the lock is released first.
        drop(state);
        self.changed.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Ends it, as no more sound comes.
    pub(crate) fn close(&self) {
        let mut state = lock(&self.state);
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
    input_lost_before: u64,
    /// How far the song was then.
    losses_counted_to: Frame,
    input_lost: u64,
    tap: AudioTapReader<f32>,
    /// How many of the frames that the tap has dropped are before the pulled sound.
    dropped_before: u64,
    /// How many it had dropped when it was empty, until it gives sound again.
    dropped_at_drain: Option<u64>,
    pulled: PulledSound,
    /// The frame that the app gets next, once it is known where to start.
    next: Option<Frame>,
    lost: u64,
    is_closed: bool,
    is_finished: bool,
    waker: Option<Waker>,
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

    /// Drops what is before `frame`.
    fn skip_to(&mut self, frame: Frame) {
        let skipped = frame.get().saturating_sub(self.start().get());
        let skipped = usize::try_from(skipped).unwrap_or(usize::MAX);
        self.unread.start = self
            .unread
            .start
            .saturating_add(skipped)
            .min(self.unread.end);
    }

    /// Copies the first unread `frames`, which stay unread.
    fn copy(&self, frames: usize) -> InterleavedBuf {
        let channels = self.buffer.channels();
        let planes = self.buffer.as_planes();
        let frames = self.unread.start..self.unread.start + frames;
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
    Pulled(usize),
    /// So many frames that were lost.
    Lost(usize),
    Nothing,
    Ended,
}

enum ReadResult {
    Block(InterleavedBuf),
    Waiting,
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
        let timeout = Samples::new(DELAY_TIMEOUT_SECONDS * self.sample_rate.get() as usize);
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
        let step = self.sample_rate.get() as u64 / 100;
        (0..100).find_map(|steps| {
            let heard = Frame::new(self.followed.get().checked_sub(steps * step)?);
            let recorded = input_clock.graph_frame_at(output_clock.heard_at(heard)?)?;
            // A frame that is not played yet is a guess.
            let is_played = heard <= recorded && recorded < self.followed;
            let delay = is_played.then(|| recorded.get() - heard.get())?;
            usize::try_from(delay).ok().map(Samples::new)
        })
    }

    /// Adds what the input lost since the last call, if it was recorded then.
    fn count_input_losses(&mut self) {
        let input_losses = self.input_losses();
        let new_losses = input_losses.saturating_sub(self.input_lost_before);
        self.input_lost_before = input_losses;
        let end = self.end.zip(self.moved_by);
        let is_over = end.is_some_and(|(end, moved_by)| end + moved_by <= self.losses_counted_to);
        if self.start.is_some() && !is_over {
            self.input_lost += new_losses;
        }
        self.losses_counted_to = self.followed;
    }

    fn input_losses(&self) -> u64 {
        let input = self.input.as_ref();
        input.map_or(0, |input| input.losses().lost)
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
            .get()
            .saturating_sub(next.get());
        let readable = usize::try_from(readable).unwrap_or(usize::MAX);
        let next_sound = if self.pulled.unread.is_empty() {
            // The tap has dropped so much since the last sound. If it has dropped nothing, the
            // sound is still to come.
            let dropped = self.tap.losses().lost.saturating_sub(self.dropped_before);
            self.pulled.start() + Samples::new(usize::try_from(dropped).unwrap_or(usize::MAX))
        } else {
            self.pulled.start()
        };
        let missing = next_sound.get().saturating_sub(next.get());
        let missing = usize::try_from(missing).unwrap_or(usize::MAX);
        if missing == 0 && self.pulled.unread.is_empty() {
            return nothing;
        }
        match (readable, missing) {
            (0, _) => nothing,
            (_, 0) => NextSound::Pulled(readable.min(self.pulled.unread.len())),
            _ => NextSound::Lost(readable.min(missing).min(BLOCK_LENGTH.get())),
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

    /// Drops the sound before `frame`, and pulls what comes then.
    fn skip_to(&mut self, frame: Frame) {
        loop {
            self.pulled.skip_to(frame);
            if !self.pulled.unread.is_empty() {
                return;
            }
            let Pull::Ready(span) = self.tap.pull(self.pulled.buffer.as_planes_mut()) else {
                self.dropped_at_drain = Some(self.tap.losses().lost);
                return;
            };
            let gap = span.gap.get() as u64;
            let dropped = self.tap.losses().lost.saturating_sub(self.dropped_before);
            // A patch that changes the latency changes the gap, so the count begins again whenever
            // the tap was empty: all that it had dropped by then is before this sound.
            self.dropped_before = match self.dropped_at_drain.take() {
                Some(dropped) => dropped,
                None => self.dropped_before + gap.min(dropped),
            };
            self.pulled.buffer_start = span.start;
            self.pulled.unread = 0..span.frames.get();
        }
    }

    fn read(&mut self) -> ReadResult {
        let (block, frames) = match self.prepare_next() {
            NextSound::Pulled(frames) => (self.pulled.copy(frames), frames),
            NextSound::Lost(frames) => {
                self.lost += frames as u64;
                let channels = self.pulled.buffer.channels();
                (InterleavedBuf::zero(channels, Samples::new(frames)), frames)
            }
            NextSound::Nothing => return ReadResult::Waiting,
            NextSound::Ended => {
                self.is_finished = true;
                return ReadResult::Ended;
            }
        };
        self.next = self.next.map(|next| next + Samples::new(frames));
        ReadResult::Block(block)
    }
}
