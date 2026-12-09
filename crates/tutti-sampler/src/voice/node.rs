//! [`VoiceNode`] — a single [`Voice`] as its own graph node.
//!
//! Zero inputs, N outputs, and typed controls ([`VoiceNodeControls`], what its
//! `IntoNode` hands back): its gain, a scalar cell the node reads once per
//! block, and its steering, window, loop, direction and speed, published
//! values it lends once per block. For
//! resynth, preview and a single timeline clip, where a whole pool would be
//! ceremony. It shares `PlaybackSlot` with
//! [`VoicePool`](super::pool::VoicePool), so the per-voice read is the same
//! code in both — a fix in one is a fix in both.

use std::sync::Arc;

use crate::lanes::{BlockScratch, UNPREPARED_FRAMES, silenced_slices};
use crate::streamer::{ControlCell, StreamHandle};

use super::clock::{BlockClock, Clock};
use super::command::GainError;
use super::disk_voice::{DiskVoice, VoiceHealth};
use super::home::Seat;
use super::loop_span::Loop;
use super::memory_source::VoiceWindow;
use super::node_config::{Free, VoiceDrive, Windowed};
use super::node_controls::{Cells, FreeRunning, Steering, StreamHold, VoiceNodeControls};
use super::slot::{PlaybackSlot, stretch_wanted};
use super::stretched;
use super::types::{PlayDirection, Reach, SlotId, Voice, VoiceSource};
use crate::{PlaceError, SamplerFloat};
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, ForkCause, ForkSource, Forked, HasPublished, Initials, IntoNode, Io, Node, NodeParts,
    ParamSet, Prepare, PublishedKind, RenderMode, Shape, Status,
};
use tutti_rt::{AtomicCell, Mutex, Param, Publisher, Reader};
use tutti_units::{Amplitude, PlaybackRate, SampleRate, Tail, UnitParam};

/// Why a [`VoiceNode`] cannot be built over a voice.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum VoiceNodeError {
    /// The voice's [`Playback`](super::types::Playback) has a gain that is not finite.
    #[error(transparent)]
    Gain(#[from] GainError),
    /// The node's width is none, or past what the sampler reads.
    #[error(transparent)]
    Width(#[from] PlaceError),
    /// A free config was given a source placed on the transport.
    #[error("a free voice's source has a window: place the voice instead")]
    Placed,
    /// A placed config was given a source with no window.
    #[error("a placed voice's source has no window: free the voice instead")]
    Free,
}

/// A cell the node lends once per block, and the value last applied, so a
/// block applies a change once, when it happens. The audio-side half of a
/// drive's [`Head`](super::node_config::VoiceDrive).
#[derive(Debug)]
pub struct Lent<V: Copy + PartialEq> {
    reader: Reader<V>,
    applied: V,
}

impl<V: Copy + PartialEq + Send + Sync + 'static> Lent<V> {
    /// A reader of a cell nothing publishes to: a node driven by hand keeps
    /// what it was built with. The publisher drops here, so the node's reader
    /// is the cell's last owner and the cell dies with the node, which the
    /// control side drops (`NodeBox`'s `ControlDrop`).
    pub(crate) fn detached(value: V) -> Self {
        Self::publishing(value).1
    }

    /// A new cell at `value` and the node's reader of it.
    pub(crate) fn publishing(value: V) -> (Publisher<V>, Self) {
        let cell = Publisher::new(value);
        let reads = Self {
            reader: cell.reader(),
            applied: value,
        };
        (cell, reads)
    }

    /// The value last applied.
    pub(crate) fn applied(&self) -> V {
        self.applied
    }

    /// Lends the cell and, when its value differs from the one last applied,
    /// takes it as applied and returns the old value and the new one.
    #[inline]
    pub(crate) fn changed(&mut self) -> Option<(V, V)> {
        let now = *self.reader.lend();
        (now != self.applied).then(|| (std::mem::replace(&mut self.applied, now), now))
    }
}

/// What a drive is made of, which `Steering` and the crate-private cells keep
/// unnameable.
pub(super) mod sealed {
    use super::{DiskVoice, Initials, NodeParts, Steering, Voice, VoiceWindow};
    use crate::SamplerFloat;

    /// How a [`VoiceNodeConfig`](super::VoiceNodeConfig) drives its voice, fixed by the
    /// type: [`Free`](super::Free), [`Placed`](super::Placed) or [`Streamed`](super::Streamed).
    pub trait VoiceDrive: Clone + std::fmt::Debug + Send + Sync + 'static {
        /// The control side of the drive: the cell a host writes that says how
        /// the voice is driven, and which the fork source and the node's
        /// published entries share.
        type Head: Clone + std::fmt::Debug + Send + Sync + 'static;
        /// The audio side: the reader of the head and the value last applied.
        type Reads: Send + 'static;

        /// The reads of a node built over `voice`, of a cell nothing publishes
        /// to until [`controlled`](Self::controlled).
        fn detached<F: SamplerFloat>(voice: &Voice<F>, steering: Steering) -> Self::Reads;
        /// A new head at what `reads` last applied, and the node's reads of it.
        fn controlled(reads: &Self::Reads) -> (Self::Head, Self::Reads);
        /// Applies what the head published since the block before.
        fn drain<F: SamplerFloat>(reads: &mut Self::Reads, voice: &mut Voice<F>);
        /// Whether the voice is stopped by hand.
        fn stopped(reads: &Self::Reads) -> bool;
        /// Gives a streamed voice, which just took its reader, the window in force.
        fn seat<F: SamplerFloat>(reads: &Self::Reads, disk: &mut DiskVoice<F>);
        /// Applies the head's current value to a fork's `voice`.
        fn apply<F: SamplerFloat>(head: &Self::Head, voice: &mut Voice<F>);
        /// Registers the head as one of the node's published entries.
        fn declare<F: SamplerFloat, C>(
            head: &Self::Head,
            parts: NodeParts<C, F>,
        ) -> NodeParts<C, F>;
        /// `initials` with the drive's published value: a free voice's `steering`,
        /// a windowed voice's `window`.
        fn initial(steering: Steering, window: VoiceWindow, initials: Initials) -> Initials;
    }

    /// A drive that places the voice on the transport at a window:
    /// [`Placed`](super::Placed) or [`Streamed`](super::Streamed).
    pub trait Windowed: Clone + std::fmt::Debug + Send + Sync + 'static {}
}

impl sealed::VoiceDrive for Free {
    type Head = FreeRunning;
    type Reads = Lent<Steering>;

    fn detached<F: SamplerFloat>(_: &Voice<F>, steering: Steering) -> Lent<Steering> {
        Lent::detached(steering)
    }

    fn controlled(reads: &Lent<Steering>) -> (FreeRunning, Lent<Steering>) {
        let (cell, reads) = Lent::publishing(reads.applied());
        (FreeRunning::new(cell), reads)
    }

    fn drain<F: SamplerFloat>(reads: &mut Lent<Steering>, voice: &mut Voice<F>) {
        if let Some((was, now)) = reads.changed() {
            apply_steering(voice, &was, &now);
        }
    }

    fn stopped(reads: &Lent<Steering>) -> bool {
        reads.applied().stopped
    }

    fn seat<F: SamplerFloat>(_: &Lent<Steering>, _: &mut DiskVoice<F>) {}

    fn apply<F: SamplerFloat>(head: &FreeRunning, voice: &mut Voice<F>) {
        apply_steering(voice, &Steering::default(), &head.current());
    }

    fn declare<F: SamplerFloat, C>(head: &FreeRunning, parts: NodeParts<C, F>) -> NodeParts<C, F> {
        parts.published::<VoiceNode<F, Self>, SteeringKind>(Arc::new(head.cell().clone()))
    }

    fn initial(steering: Steering, _: VoiceWindow, initials: Initials) -> Initials {
        initials.published::<SteeringKind>(steering)
    }
}

/// A window-driven voice's drive: the window the controls publish, lent once
/// per block.
impl<D: sealed::Windowed> sealed::VoiceDrive for D {
    type Head = Publisher<VoiceWindow>;
    type Reads = Lent<VoiceWindow>;

    fn detached<F: SamplerFloat>(voice: &Voice<F>, _: Steering) -> Lent<VoiceWindow> {
        // A placed or streamed voice's source has a window: `placed` refuses
        // one without, and a disk voice always has one.
        Lent::detached(voice.source.window().unwrap_or_default())
    }

    fn controlled(reads: &Lent<VoiceWindow>) -> (Publisher<VoiceWindow>, Lent<VoiceWindow>) {
        Lent::publishing(reads.applied())
    }

    fn drain<F: SamplerFloat>(reads: &mut Lent<VoiceWindow>, voice: &mut Voice<F>) {
        if let Some((_, now)) = reads.changed() {
            voice.source.apply_window(now);
        }
    }

    fn stopped(_: &Lent<VoiceWindow>) -> bool {
        false
    }

    fn seat<F: SamplerFloat>(reads: &Lent<VoiceWindow>, disk: &mut DiskVoice<F>) {
        disk.set_window(reads.applied());
    }

    fn apply<F: SamplerFloat>(head: &Publisher<VoiceWindow>, voice: &mut Voice<F>) {
        // The window is the source's alone: `Playback` has no window field
        // (two copies kept in sync by hand is how a fork reaches the wrong
        // one), so there is exactly one write.
        voice.source.apply_window(*head.current());
    }

    fn declare<F: SamplerFloat, C>(
        head: &Publisher<VoiceWindow>,
        parts: NodeParts<C, F>,
    ) -> NodeParts<C, F> {
        parts.published::<VoiceNode<F, D>, WindowKind>(Arc::new(head.clone()))
    }

    fn initial(_: Steering, window: VoiceWindow, initials: Initials) -> Initials {
        initials.published::<WindowKind>(window)
    }
}

/// One [`Voice`] as a graph node in its own right: zero inputs, `channels`
/// outputs.
///
/// Where [`VoicePool`](super::pool::VoicePool) holds a *list* of voices and sums
/// them, this holds exactly ONE and plays it — a degenerate single-voice
/// mixdown. Its block read is the same per-voice read the pool does for one
/// slot, shared through the slot itself, so there is no duplication and no
/// per-sample dynamic dispatch.
///
/// # Controls
///
/// Inserted into a graph (`IntoNode`), it hands back a [`VoiceNodeControls`]:
///
/// - gain — a `Param<Amplitude>` cell, also addressable as
///   [`UnitParam::Volume`] through the controls' [`ParamSet`]. The node reads
///   it once per block into the voice's `Playback` record and its source.
/// - steering and window: a voice is free-running (steering, on its own
///   cursor) or placed (a window on the transport) for the node's life, which
///   its source says when it is built; the controls hold the one cell that
///   fits ([`VoiceNodeControls::steering`], [`VoiceNodeControls::window_cell`]).
/// - loop, direction and speed: not scalars, so the controls publish them to a
///   cell the node reads once per block, latest wins, allocation-free. A disk
///   voice's loop and direction are its [`StreamHandle`]'s, which the controls
///   own (a streamed [`VoiceNodeConfig`](super::node_config::VoiceNodeConfig)).
///
/// # Forks
///
/// The node's fork source keeps a copy of the voice as it was inserted, and a
/// fork is that copy made to share nothing with the live node
/// (`Voice::fork_copy`: its own gain cell; a disk voice reading its file
/// itself), moved to the window, loop and speed the controls last published and
/// set to the gain last set, with a vocoder of its own. It reads its render's
/// transport from its block's `Env`. A disk voice's node
/// forks only for an offline render.
///
/// A stretching voice's seat (a seek, play from a position the transport has not stood
/// at for 2 049 frames; a loop wrap is primed for, by a second vocoder the voice carries) primes the vocoder over blocks and is silent for
/// 4 097 frames (85 ms at 48 kHz) before it sounds on the timeline; a clip placed ahead
/// of the playhead, or at a position the transport has stood at, primes before it
/// plays and is not silent.
pub struct VoiceNode<F: SamplerFloat, D: VoiceDrive> {
    /// The single voice plus its resident vocoder and the per-sample
    /// read, shared with the pool's slots.
    pub(crate) slot: PlaybackSlot<F>,
    /// Output width — the node's audio outputs, fixed at construction.
    /// Declared rather than inferred from the voice, so an edge wired against
    /// it cannot be re-arityed under a live graph.
    pub(crate) channels: ChannelLayout,
    /// How the voice is driven, fixed for the node's life.
    reads: D::Reads,
    /// A reader of the loop the controls publish, lent once per block.
    looping: Reader<Option<Loop>>,
    /// The loop last applied.
    applied_loop: Option<Loop>,
    /// A reader of the direction the controls publish, lent once per block.
    direction: Reader<PlayDirection>,
    /// The direction last applied.
    applied_direction: PlayDirection,
    /// A reader of the speed the controls publish, lent once per block.
    speed: Reader<PlaybackRate>,
    /// The speed last applied.
    applied_speed: PlaybackRate,
    /// The disk stream of a streaming node, until [`controlled`](Self::controlled)
    /// hands it to the controls: a stream is control-thread only (its drop
    /// sends on a bounded queue), so the node never keeps one it plays with.
    pub(crate) stream: Option<Arc<Mutex<StreamHandle<F>>>>,
    /// How a streamed node holds its voice, and where its reader returns when it
    /// drops.
    pub(crate) seat: Seat<F>,
    /// Whether a streamed node holds its stream's reader yet: what the controls
    /// read. The audio end writes it when it takes the reader.
    pub(crate) hold: Option<Arc<AtomicCell<StreamHold>>>,
    /// The rate and mode `prepare` gave, which a reader taken later is given.
    render: Option<(SampleRate, RenderMode)>,
    /// The gain the controls write; read once per block.
    gain: Param<Amplitude>,
    /// The transport as the voice reads it, kept across blocks so a jump is
    /// flushed where it happens.
    clock: Clock,
    /// The block read's lanes (`PlaybackSlot::render_into`), built here and
    /// sized from `Prepare::max_block` in `prepare`, on the control thread.
    scratch: BlockScratch<F>,
    /// Whether controls still reach the node; a fork's is frozen. It
    /// decides how exactly the node states its ring-out
    /// ([`ring_out`](Self::ring_out)).
    reach: Reach,
}

impl<F: SamplerFloat, D: VoiceDrive> VoiceNode<F, D> {
    /// A `channels`-wide node over `voice`, of either tier, with no stream, and
    /// with `steering` if the voice is free-running: what the config's `From`
    /// and a fork build on.
    ///
    /// Builds the vocoder here when `voice.play` asks for one. This
    /// is a control-thread constructor, so the allocation is free; the
    /// audio-thread drain in [`VoicePool`](super::pool::VoicePool) cannot do the
    /// same and takes a pre-built vocoder from the sender instead.
    ///
    /// Skipping that step is how a standalone stretched voice reads DRY forever
    /// — no stretch, no pitch shift, and no error — because
    /// `PlaybackSlot::new` always leaves the field `None` and nothing
    /// else on this path fills it in.
    pub(crate) fn of_voice(voice: Voice<F>, channels: ChannelLayout, steering: Steering) -> Self {
        let stretch = stretch_wanted(&voice.play).then(|| stretched::vocoder::<F>(channels, true));
        let gain = Param::new(voice.play.gain);
        let reads = D::detached(&voice, steering);
        let play = voice.play;
        let mut slot = PlaybackSlot::new(SlotId(0), Box::new(voice));
        slot.stretch = stretch;
        Self {
            slot,
            channels,
            reads,
            looping: ControlCell::new(play.loop_).reader(),
            applied_loop: play.loop_,
            direction: ControlCell::new(play.direction).reader(),
            applied_direction: play.direction,
            // As `reads`: a cell of this node's alone, until `controlled`.
            speed: Publisher::new(play.speed).reader(),
            applied_speed: play.speed,
            stream: None,
            seat: Seat::Detached,
            hold: None,
            render: None,
            gain,
            clock: Clock::new(),
            scratch: BlockScratch::new(UNPREPARED_FRAMES, channels.count() as usize),
            reach: Reach::Live,
        }
    }

    /// This node with fresh cells, and the controls that drive them: what
    /// [`into_parts`](IntoNode::into_parts) hands the graph and the caller.
    /// The cells start at what the voice was built with; a free voice gets a
    /// steering and no window, a placed one a window and no steering (its drive
    /// says which). A streaming node's stream moves into the controls.
    pub(crate) fn controlled(mut self) -> (Self, VoiceNodeControls<F, D>) {
        let (drive, reads) = D::controlled(&self.reads);
        self.reads = reads;
        // A streamed voice's loop and direction are its stream's cells, which
        // the streamer reads; a memory voice's are the node's alone.
        let play = self.slot.voice.play;
        let (looping, direction) = match &self.stream {
            Some(stream) => {
                let stream = stream.lock();
                (
                    stream.looping_cell().clone(),
                    stream.direction_cell().clone(),
                )
            }
            None => (
                ControlCell::new(play.loop_),
                ControlCell::new(play.direction),
            ),
        };
        self.looping = looping.reader();
        self.applied_loop = *looping.current();
        self.direction = direction.reader();
        self.applied_direction = *direction.current();
        let speed = Publisher::new(play.speed);
        self.speed = speed.reader();
        self.applied_speed = play.speed;
        let cells = Cells {
            drive,
            looping,
            direction,
        };
        let params = self.param_set();
        let controls = VoiceNodeControls::new(
            cells,
            speed,
            self.gain.handle(),
            params,
            self.stream.take(),
            self.hold.clone(),
        );
        (self, controls)
    }

    /// The node's params by address: its gain, as [`UnitParam::Volume`].
    /// The cells the node reads, so a set taken before the node is inserted
    /// addresses the inserted node (it is the set the controls carry).
    pub fn param_set(&self) -> ParamSet {
        self.declared_set()
    }

    /// Apply the published steering, and the gain. Runs at the top of each
    /// block.
    ///
    /// Allocation- and free-free by construction: one `Publisher` read (a
    /// borrow that cannot free, dropped before the block's read), a `Copy`
    /// value, and a field write when one changed. The pool's drain has to be
    /// more careful because its commands carry owned payloads (a `Voice`, a
    /// wave, a vocoder), which is why it retires what it lets go of.
    /// A node takes no such payload: there is nothing for it to drop.
    ///
    /// `driven` is the block's gain from the node's param port when a lane
    /// drives it (its last frame); `None` reads the cell.
    #[inline]
    fn drain_commands(&mut self, driven: Option<f64>) {
        D::drain(&mut self.reads, &mut self.slot.voice);
        let looping = *self.looping.lend();
        if looping != self.applied_loop {
            apply_loop(&mut self.slot.voice, looping);
            self.applied_loop = looping;
        }
        let direction = *self.direction.lend();
        if direction != self.applied_direction {
            self.slot.voice.play.direction = direction;
            self.applied_direction = direction;
        }
        let speed = *self.speed.lend();
        if speed != self.applied_speed {
            apply_speed(&mut self.slot.voice, speed);
            self.applied_speed = speed;
        }
        // Both halves of the gain: `Playback` is what the memory tier's read
        // scales by, the source's own cell what the disk tier's does.
        // A cell holding a NaN or an infinity (a host can write anything into
        // it) is the gain the voice already has.
        let gain = driven.map_or_else(|| self.gain.load(), |v| Amplitude::new(v.max(0.0)));
        let gain = if gain.get().is_finite() {
            gain
        } else {
            self.slot.voice.play.gain
        };
        if gain != self.slot.voice.play.gain {
            self.slot.voice.play.gain = gain;
            self.slot.voice.source.apply_gain(gain);
        }
    }

    /// A streamed node that waited for its reader takes it between blocks, and the
    /// voice it takes is given what the template had been: the render rate, the
    /// gain and speed, the window.
    #[inline]
    fn receive_reader(&mut self) {
        let VoiceSource::Disk(disk) = &mut self.slot.voice.source else {
            return;
        };
        if !self.seat.receive(disk) {
            return;
        }
        if let Some((rate, mode)) = self.render {
            disk.set_render(rate, mode);
        }
        disk.store_gain(self.slot.voice.play.gain);
        disk.set_speed(self.slot.voice.play.speed);
        D::seat(&self.reads, disk);
        if let Some(hold) = &self.hold {
            hold.store(StreamHold::Holding);
        }
    }

    /// Output width — the node's audio outputs.
    pub fn channels(&self) -> ChannelLayout {
        self.channels
    }

    /// The wrapped voice (immutable view).
    pub fn voice(&self) -> &Voice<F> {
        &self.slot.voice
    }

    /// A block longer than the scratch, in pieces as long as it: only a
    /// node driven by hand without a `prepare` (its `UNPREPARED_FRAMES`) or
    /// past the `max_block` it was prepared for reaches this.
    #[cold]
    #[inline(never)]
    fn render_in_pieces(
        &mut self,
        clock: &BlockClock<'_>,
        frames: usize,
        n: usize,
        out: &mut [&mut [F]],
    ) {
        let piece = self.scratch.frames();
        let mut from = 0;
        while from < frames {
            let to = (from + piece).min(frames);
            self.slot
                .render_into(clock, from..to, n, &mut self.scratch, out);
            from = to;
        }
    }

    /// The ring-out the node declares ([`Shape::tail`]): its voice's
    /// ([`Voice::ring_out`]), promised as a ceiling while controls can still
    /// steer the node and exactly in a fork, which none reaches.
    fn ring_out(&self) -> Tail {
        self.slot.voice.ring_out(self.reach)
    }

    /// What the node declares to the cost model: `Moderate` for a plain
    /// read, `Heavy` with a vocoder. A node's vocoder is built with it or
    /// never, so every read of the shape gives the same class.
    fn cost(&self) -> tutti_graph_node::Cost {
        if self.slot.stretch.is_some() {
            tutti_graph_node::Cost::Heavy
        } else {
            tutti_graph_node::Cost::Moderate
        }
    }

    /// Its scratch's frames and width.
    #[cfg(test)]
    pub(crate) fn scratch_size(&self) -> (usize, usize) {
        (self.scratch.frames(), self.scratch.width())
    }
}

/// A node returns its stream's reader to the config it was built from. A node is
/// dropped on the control side (the editor's collect, or a refused plan's built
/// node), where the blocking `Mutex` is allowed.
impl<F: SamplerFloat, D: VoiceDrive> Drop for VoiceNode<F, D> {
    fn drop(&mut self) {
        let seat = std::mem::replace(&mut self.seat, Seat::Detached);
        if let VoiceSource::Disk(disk) = &mut self.slot.voice.source {
            seat.release(disk);
        }
    }
}

// Hand-rolled: wraps a non-`Debug` `PlaybackSlot`. Print the wrapped `Voice`
// (which is `Debug`) and leave the resident stretch DSP out.
impl<F: SamplerFloat, D: VoiceDrive> std::fmt::Debug for VoiceNode<F, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceNode")
            .field("voice", &self.slot.voice)
            .finish_non_exhaustive()
    }
}

// The param a `VoiceNode` lets the graph modulate: its gain, as
// `UnitParam::Volume`. Block-rate in the voice (read once per block, as its
// cell is), so a driven port is read the same way: its value on the block's
// last frame.
tutti_graph_node::declare_params!([F: SamplerFloat, D: VoiceDrive] VoiceNode<F, D>, n {
    Volume => Amplitude = &n.gain,
});

impl<F: SamplerFloat, D: VoiceDrive> Node<F> for VoiceNode<F, D> {
    /// No inputs, [`channels`](Self::channels) outputs; a source, never
    /// skipped, with the ring-out of `ring_out`.
    fn shape(&self) -> Shape {
        Shape::source_unassigned(self.channels)
            .tail(self.ring_out())
            .cost(self.cost())
            .param_ports(self.declared_ports())
    }

    /// The rate the voice's source runs at, and the
    /// block scratch sized from `max_block` (a re-prepare at another size
    /// resizes it).
    fn prepare(&mut self, p: &Prepare) {
        self.scratch
            .resize(p.max_block().get(), self.channels.count() as usize);
        let sample_rate = p.sample_rate();
        self.render = Some((sample_rate, p.render_mode()));
        self.slot
            .voice
            .source
            .set_render(sample_rate, p.render_mode());
    }

    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        self.receive_reader();
        self.drain_commands(
            self.declared_param::<{ UnitParam::Volume as u16 }, _>(&io)
                .last_frame(),
        );
        let clock = self.clock.observe_with(cx.env, cx.project.tempo);
        let frames = io.frames();
        let (_, mut outs) = io.split();
        let (mut refs, n) = silenced_slices(&mut outs, self.channels.count() as usize);
        if D::stopped(&self.reads) {
            // Silent, and nothing read. A disk voice's ring read by position
            // is dropped, so the block it resumes in reads from the playhead
            // as a jump does; a free-running memory voice keeps its cursor.
            if let VoiceSource::Disk(disk) = &mut self.slot.voice.source {
                disk.flush();
            }
            return Status::Modified;
        }
        // One piece: in a graph, `prepare` sized the scratch for every block.
        if frames <= self.scratch.frames() {
            self.slot
                .render_into(&clock, 0..frames, n, &mut self.scratch, &mut refs[..n]);
        } else {
            self.render_in_pieces(&clock, frames, n, &mut refs[..n]);
        }
        Status::Modified
    }

    /// The voice's buffered audio flushed (one definition shared with a
    /// jump's flush, so a jump can never flush less than a reset does), the
    /// transport forgotten.
    fn reset(&mut self) {
        self.slot.flush_playhead_state();
        self.clock.reset();
    }

    fn param_base(&self, k: usize) -> Option<f64> {
        self.declared_base(k)
    }
}

/// Applies a loop: a memory voice takes it, and a disk voice's is its stream's,
/// which the streamer applies to the ring (the voice's record follows it).
pub(crate) fn apply_loop<F: SamplerFloat>(voice: &mut Voice<F>, setting: Option<Loop>) {
    if let VoiceSource::Memory(source) = &mut voice.source {
        source.set_loop(setting);
    }
    voice.play.loop_ = setting;
}

/// Applies what `now` publishes over what `was` already had applied, a field
/// at a time and only the ones that changed (a loop set again would restart
/// the free-running cursor's lap). A disk voice's loop is its stream's, so
/// only a memory voice takes one here.
pub(crate) fn apply_steering<F: SamplerFloat>(
    voice: &mut Voice<F>,
    was: &Steering,
    now: &Steering,
) {
    if now.plays != was.plays
        && let VoiceSource::Memory(source) = &voice.source
    {
        source.play();
    }
}

/// Applies a speed: the source's, and the record the voice keeps of it.
pub(crate) fn apply_speed<F: SamplerFloat>(voice: &mut Voice<F>, speed: PlaybackRate) {
    voice.source.apply_speed(speed);
    voice.play.speed = speed;
}

/// A voice node's fork source: see "Forks" on [`VoiceNode`].
struct VoiceNodeFork<F: SamplerFloat, D: VoiceDrive> {
    /// The voice as inserted. Shares with the live node what a `Voice`
    /// clone shares (a memory voice's gain cell, a disk voice's stream
    /// record and control cell, never its ring reader); a fork copies it
    /// with `Voice::fork_copy`, which shares nothing.
    template: Voice<F>,
    channels: ChannelLayout,
    /// The live node's cells, read with `current` when a fork is taken (an
    /// owning read on the control side, never a lend).
    cells: Cells<D::Head>,
    /// The live node's varispeed cell, read as the cells are.
    speed: Publisher<PlaybackRate>,
    /// The node's params: a fork starts from the gain cell, which holds the
    /// gain last set (a modulation lane sends its composite to the
    /// port and never writes the cell).
    params: ParamSet,
}

impl<F: SamplerFloat, D: VoiceDrive> ForkSource<F> for VoiceNodeFork<F, D> {
    fn fork(&self, mode: RenderMode) -> Result<Forked<F>, ForkCause> {
        let mut voice = self.template.fork_copy(mode)?;
        D::apply(&self.cells.drive, &mut voice);
        apply_loop(&mut voice, *self.cells.looping.current());
        voice.play.direction = *self.cells.direction.current();
        apply_speed(&mut voice, *self.speed.current());
        let gain = self
            .params
            .get(UnitParam::Volume)
            .map_or(voice.play.gain, Amplitude::new);
        voice.play.gain = gain;
        voice.source.apply_gain(gain);
        let health = voice.fault().map(VoiceHealth);
        // A driven gain that is not finite refuses the fork.
        GainError::check(voice.play.gain).map_err(ForkCause::new)?;
        let mut node = VoiceNode::<F, D>::of_voice(voice, self.channels, Steering::default());
        node.reach = Reach::Frozen;
        let forked = Forked::new(Box::new(node));
        Ok(match health {
            Some(h) => forked.health(Arc::new(h)),
            None => forked,
        })
    }
}

impl<F: SamplerFloat, D: VoiceDrive> IntoNode<F> for VoiceNode<F, D> {
    type Controls = VoiceNodeControls<F, D>;

    fn into_parts(self) -> NodeParts<VoiceNodeControls<F, D>, F> {
        let (node, controls) = self.controlled();
        let fork = VoiceNodeFork::<F, D> {
            template: node.slot.voice.as_ref().clone(),
            channels: node.channels,
            cells: controls.cells.clone(),
            speed: controls.speed.clone(),
            params: controls.params.clone(),
        };
        let params = controls.params.clone();
        let Cells {
            drive,
            looping,
            direction,
        } = controls.cells.clone();
        let speed = controls.speed.clone();
        let parts =
            NodeParts::new(Box::new(node), controls, Some(Box::new(fork)), None).params(params);
        // Every cell is a published entry: the node's own are adopted with it,
        // a stream's by the streamer.
        let parts = D::declare(&drive, parts);
        let parts = looping.declared_in::<Self, LoopingKind, _, _>(parts);
        let parts = direction.declared_in::<Self, DirectionKind, _, _>(parts);
        parts.published::<Self, SpeedKind>(Arc::new(speed))
    }
}

/// The kind of a free-running voice's steering. A session does not address it:
/// [`FreeRunning`] is its one writer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SteeringKind {}

impl PublishedKind for SteeringKind {
    type Value = Steering;
}

/// The kind of a placed voice's window on the transport: `sampler.window()`. A
/// free-running voice publishes none.
#[derive(Clone, Copy, Debug)]
pub enum WindowKind {}

impl PublishedKind for WindowKind {
    type Value = VoiceWindow;
}

/// The kind of a voice's loop: `sampler.looping()`.
#[derive(Clone, Copy, Debug)]
pub enum LoopingKind {}

impl PublishedKind for LoopingKind {
    type Value = Option<Loop>;
}

/// The kind of a voice's direction: `sampler.direction()`.
#[derive(Clone, Copy, Debug)]
pub enum DirectionKind {}

impl PublishedKind for DirectionKind {
    type Value = PlayDirection;
}

/// The kind of a voice's varispeed: `sampler.speed()`.
#[derive(Clone, Copy, Debug)]
pub enum SpeedKind {}

impl PublishedKind for SpeedKind {
    type Value = PlaybackRate;
}

impl<F: SamplerFloat> HasPublished<SteeringKind> for VoiceNode<F, Free> {}
impl<F: SamplerFloat, D: Windowed> HasPublished<WindowKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<LoopingKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<DirectionKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<SpeedKind> for VoiceNode<F, D> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VoiceNodeConfig;
    use crate::testing::{free_config, free_voice_node, placed_config, placed_voice_node};
    use crate::{Playback, VoiceWindow};
    use tutti_buffers::Mono;
    use tutti_units::{Beat, SampleRate};

    /// A window the node held across the next publish is freed by the
    /// collector's next tick, with no further publish.
    #[test]
    fn a_tick_frees_a_window_a_block_held_across_the_next() {
        let wave = Arc::new(tutti_buffers::Wave::from_mono(
            SampleRate::SR_48K,
            Mono::new(&[0.0; 64]),
        ));
        let source = placed_config(wave, VoiceWindow::from(Beat::new(0.0)));
        let (mut node, controls) = placed_voice_node(source, Playback::default()).controlled();
        let window = controls.window_cell();
        let mut collector = tutti_rt::Collector::new();
        tutti_rt::Adopt::adopt(window, &mut collector);
        {
            // A block in progress across the move.
            let _held = node.reads.reader.lend();
            window.publish(VoiceWindow::from(Beat::new(1.0)));
        }
        assert_eq!(window.retired_len(), 1, "pinned until a scan");
        let _ = collector.tick();
        assert_eq!(window.retired_len(), 0, "freed by the tick");
    }

    /// A speed the node held across the next publish is freed by the
    /// collector's next tick, with no further publish.
    #[test]
    fn a_tick_frees_a_speed_a_block_held_across_the_next() {
        let wave = Arc::new(tutti_buffers::Wave::from_mono(
            SampleRate::SR_48K,
            Mono::new(&[0.0; 64]),
        ));
        let (mut node, controls) =
            free_voice_node(free_config(wave), Playback::default()).controlled();
        let speed = controls.speed_cell();
        let mut collector = tutti_rt::Collector::new();
        tutti_rt::Adopt::adopt(speed, &mut collector);
        {
            // A block in progress across the move.
            let _held = node.speed.lend();
            speed.publish(PlaybackRate::of(2.0));
        }
        assert_eq!(speed.retired_len(), 1, "pinned until a scan");
        let _ = collector.tick();
        assert_eq!(speed.retired_len(), 0, "freed by the tick");
    }

    /// **A node's ring-out follows what can still steer it.** A placed voice
    /// is the programme and has none, whoever steers it; a free-running voice
    /// that controls can loop, slow or stretch promises no ceiling; and its
    /// fork, which nothing steers, declares its wave's length at the rate it
    /// reads, at the stretch it plays.
    #[test]
    fn a_nodes_ring_out_is_the_ceiling_its_steering_allows() {
        let wave = Arc::new(tutti_buffers::Wave::from_mono(
            SampleRate::SR_48K,
            Mono::new(&[0.0; 4_800]),
        ));
        let prepare = Prepare::new(
            SampleRate::SR_48K,
            tutti_buffers::MaxBlock::of(tutti_units::Samples::new(64)),
        );
        let free = |play: Playback| {
            let NodeParts {
                node: mut live,
                fork,
                ..
            } = free_voice_node(free_config(Arc::clone(&wave)), play).into_parts();
            live.prepare(&prepare);
            let mut fork = fork
                .expect("forks")
                .fork(RenderMode::Offline)
                .expect("forks")
                .node;
            fork.prepare(&prepare);
            (live.shape().tail, fork.shape().tail)
        };
        let (live, fork) = free(Playback::default());
        assert_eq!(live, Tail::Unbounded);
        assert_eq!(fork, Tail::Finite(tutti_units::Samples::new(4_800)));

        let stretched = Playback {
            stretch: tutti_units::StretchFactor::new(2.0),
            ..Playback::default()
        };
        assert_eq!(
            free(stretched).1,
            Tail::Finite(tutti_units::Samples::new(9_600)),
            "a stretch of two plays twice as long"
        );

        let placed = placed_config(Arc::clone(&wave), VoiceWindow::from(Beat::new(0.0)));
        assert_eq!(
            placed_voice_node(placed, Playback::default()).shape().tail,
            Tail::None
        );
    }

    /// A standalone disk voice declares no latency, stretching or not: it reads its history
    /// from the ring before its seat, so it sounds on time.
    #[test]
    fn a_standalone_disk_voice_declares_no_latency() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("tone.wav");
        tutti_fixtures::signal::write_wav_f32(&path, SampleRate::SR_48K, 1, &vec![0.25f32; 4_800]);
        let mut streamer =
            crate::DiskStreamer::<_, f32>::manual(SampleRate::SR_48K, Default::default())
                .expect("streamer builds");
        let mut latency = |stretch: tutti_units::StretchFactor| {
            let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
            let (stream, reader) =
                crate::testing::wait_for_open(&mut streamer, opening).expect("opens");
            let voice = crate::DiskVoice::from_reader(reader, crate::VoiceWindow::default());
            VoiceNode::from(
                VoiceNodeConfig::streaming(
                    voice,
                    stream,
                    Amplitude::new(1.0),
                    stretch,
                    tutti_units::Cents::new(0.0),
                )
                .expect("a finite gain and a nonempty width"),
            )
            .shape()
            .latency
        };
        for stretch in [
            tutti_units::StretchFactor::new(1.5),
            tutti_units::StretchFactor::UNITY,
        ] {
            assert_eq!(latency(stretch).samples(), tutti_units::Samples::new(0));
        }
    }

    /// **A streaming node's controls own its stream.** With every other holder
    /// gone (the caller moved the stream into the node; nothing keeps it
    /// apart), the stream stays served for as long as the controls live, and
    /// ends with the last clone of it.
    #[test]
    fn a_streaming_nodes_controls_own_its_stream() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("tone.wav");
        let samples = vec![0.25f32; 4_800];
        tutti_fixtures::signal::write_wav_f32(&path, SampleRate::SR_48K, 1, &samples);
        let mut streamer =
            crate::DiskStreamer::<_, f32>::manual(SampleRate::SR_48K, Default::default())
                .expect("streamer builds");
        let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
        let (stream, reader) =
            crate::testing::wait_for_open(&mut streamer, opening).expect("opens");
        let served = Arc::clone(&reader.status);
        let voice = crate::DiskVoice::from_reader(reader, crate::VoiceWindow::default());

        let (node, controls) = VoiceNode::from(
            VoiceNodeConfig::streaming(
                voice,
                stream,
                Amplitude::new(1.0),
                tutti_units::StretchFactor::UNITY,
                tutti_units::Cents::new(0.0),
            )
            .expect("a finite gain and a nonempty width"),
        )
        .controlled();
        let second = controls.clone();
        let _ = streamer.step_until_idle(1_000);
        assert!(!served.closed(), "the controls hold the stream");

        drop(controls);
        let _ = streamer.step_until_idle(1_000);
        assert!(!served.closed(), "a clone of the controls still holds it");
        assert!(
            second.status().is_some(),
            "streaming controls report their stream"
        );

        drop(second);
        let _ = streamer.step_until_idle(1_000);
        assert!(served.closed(), "the last clone's drop ended the stream");
        drop(node);
    }
}
