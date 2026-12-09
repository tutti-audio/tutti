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

use super::clock::{BlockClock, Clock};
use super::command::GainError;
use super::disk_voice::{DiskVoice, VoiceHealth};
use super::home::Seat;
use super::loop_span::Loop;
use super::memory_source::VoiceWindow;
use super::node_config::{DriveValues, Free, VoiceDrive, VoiceNodeCells};
use super::node_controls::{DriveCells, FreeRunning, Steering, StreamHold, VoiceNodeControls};
use super::slot::{PlaybackSlot, stretch_wanted};
use super::stretched;
use super::types::{PlayDirection, Reach, SlotId, Voice, VoiceSource};
use crate::{PlaceError, SamplerFloat};
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, ForkCause, ForkSource, Forked, HasPublished, Initials, Io, Node, NodeControls, NodeParts,
    ParamSet, Prepare, PublishedGroup, PublishedKind, RenderMode, Shape, Status,
};
use tutti_rt::{AtomicCell, Mutex, Publisher, Reader};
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
/// block applies a change once, when it happens. The audio-side half of every
/// published value a node reads: its drive's, loop, direction and speed.
#[derive(Debug)]
pub(crate) struct Lent<V: Copy + PartialEq> {
    reader: Reader<V>,
    applied: V,
}

impl<V: Copy + PartialEq + Send + Sync + 'static> Lent<V> {
    /// The node's `reader` of a cell that holds `applied`: the cells' own, or a
    /// stream's, which the streamer reads and adopts.
    pub(crate) fn reading(reader: Reader<V>, applied: V) -> Self {
        Self { reader, applied }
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

/// What a drive is made of, which no downstream crate can name or implement.
pub(super) mod sealed {
    use super::{DiskVoice, Initials, Lent, NodeParts, Steering, Voice, VoiceWindow};
    use crate::SamplerFloat;
    use tutti_rt::Publisher;

    /// How a `VoiceNodeConfig` drives its voice, fixed by the type: `Free`,
    /// `Placed` or `Streamed`.
    pub(crate) trait Drive: Clone + std::fmt::Debug + Send + Sync + 'static {
        /// The one value the drive publishes: the node lends it once per block
        /// and applies a change.
        type Value: Copy + Default + PartialEq + Send + Sync + 'static;
        /// The control side of the drive: the cell a host writes, which the fork
        /// source and the node's published entries share.
        type Head: Clone + std::fmt::Debug + Send + Sync + 'static;

        /// The window and the steering `value` asks of a voice: a free voice's
        /// steering and no window, a windowed voice's window and no steering.
        fn asks(value: Self::Value) -> (Option<VoiceWindow>, Steering);
        /// The head over a new `cell`.
        fn head(cell: Publisher<Self::Value>) -> Self::Head;
        /// The node's reader of the head's cell, at the value the head holds.
        fn lent(head: &Self::Head) -> Lent<Self::Value>;
        /// The value the head holds, read on the control side.
        fn current(head: &Self::Head) -> Self::Value;
        /// Applies `now` to `voice`, which had `was` applied.
        fn apply<F: SamplerFloat>(voice: &mut Voice<F>, was: Self::Value, now: Self::Value);
        /// Whether the voice is stopped by hand.
        fn stopped(value: Self::Value) -> bool;
        /// Gives a streamed voice, which just took its reader, the `value` in force.
        fn seat<F: SamplerFloat>(value: Self::Value, disk: &mut DiskVoice<F>);
        /// Registers the head as one of the node's published entries.
        fn declare<F: SamplerFloat, C>(
            head: &Self::Head,
            parts: NodeParts<C, F>,
        ) -> NodeParts<C, F>;
        /// `initials` with the drive's published `value`.
        fn initial(value: Self::Value, initials: Initials) -> Initials;
    }

    /// A drive that places the voice on the transport at a window.
    pub(crate) trait Windowed: Clone + std::fmt::Debug + Send + Sync + 'static {}
}

impl sealed::Drive for Free {
    type Value = Steering;
    type Head = FreeRunning;

    fn asks(value: Steering) -> (Option<VoiceWindow>, Steering) {
        (None, value)
    }

    fn head(cell: Publisher<Steering>) -> FreeRunning {
        FreeRunning::new(cell)
    }

    fn lent(head: &FreeRunning) -> Lent<Steering> {
        Lent::reading(head.reader(), head.current())
    }

    fn current(head: &FreeRunning) -> Steering {
        head.current()
    }

    fn apply<F: SamplerFloat>(voice: &mut Voice<F>, was: Steering, now: Steering) {
        apply_steering(voice, &was, &now);
    }

    fn stopped(value: Steering) -> bool {
        value.stopped
    }

    fn seat<F: SamplerFloat>(_: Steering, _: &mut DiskVoice<F>) {}

    fn declare<F: SamplerFloat, C>(head: &FreeRunning, parts: NodeParts<C, F>) -> NodeParts<C, F> {
        parts.published::<VoiceNode<F, Self>, SteeringKind>(Arc::new(head.cell().clone()))
    }

    fn initial(value: Steering, initials: Initials) -> Initials {
        initials.published::<SteeringKind>(value)
    }
}

/// A window-driven voice's drive: the window the controls publish. The window
/// is the source's alone: `Playback` has no window field (two copies kept in
/// sync by hand is how a fork reaches the wrong one), so there is exactly one
/// write.
impl<D: sealed::Windowed> sealed::Drive for D {
    type Value = VoiceWindow;
    type Head = Publisher<VoiceWindow>;

    fn asks(value: VoiceWindow) -> (Option<VoiceWindow>, Steering) {
        (Some(value), Steering::default())
    }

    fn head(cell: Publisher<VoiceWindow>) -> Publisher<VoiceWindow> {
        cell
    }

    fn lent(head: &Publisher<VoiceWindow>) -> Lent<VoiceWindow> {
        Lent::reading(head.reader(), *head.current())
    }

    fn current(head: &Publisher<VoiceWindow>) -> VoiceWindow {
        *head.current()
    }

    fn apply<F: SamplerFloat>(voice: &mut Voice<F>, _: VoiceWindow, now: VoiceWindow) {
        voice.source.apply_window(now);
    }

    fn stopped(_: VoiceWindow) -> bool {
        false
    }

    fn seat<F: SamplerFloat>(value: VoiceWindow, disk: &mut DiskVoice<F>) {
        disk.set_window(value);
    }

    fn declare<F: SamplerFloat, C>(
        head: &Publisher<VoiceWindow>,
        parts: NodeParts<C, F>,
    ) -> NodeParts<C, F> {
        parts.published::<VoiceNode<F, D>, WindowKind>(Arc::new(head.clone()))
    }

    fn initial(value: VoiceWindow, initials: Initials) -> Initials {
        initials.published::<WindowKind>(value)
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
///   voice's loop and direction are its [`StreamHandle`](crate::StreamHandle)'s, which the controls
///   own (a streamed [`VoiceNodeConfig`](super::node_config::VoiceNodeConfig)).
///
/// # Forks
///
/// The node's fork source keeps a copy of the voice as it was inserted, and a
/// fork is that copy made to share nothing with the live node
/// (`Voice::fork_copy`: its own gain cell; a disk voice reading its file
/// itself), moved to the window, loop, direction and speed the node's cells
/// hold now and set to the gain last set, with a
/// vocoder of its own. It reads its render's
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
    /// The cells the node's lends below read, waiting for the controls to take
    /// them ([`take_cells`](Self::take_cells)), stream included: the node holds
    /// none after. **The audio thread never locks or touches this slot**: only
    /// the controls' construction (the take) and the node's control-side drop
    /// do. A node dropped uncontrolled drops its cells and stream there (the
    /// graph's `ControlDrop` path), never on the audio thread.
    unclaimed: Mutex<Option<DriveCells<F, D>>>,
    /// How the voice is driven, fixed for the node's life.
    reads: Lent<D::Value>,
    /// The loop the controls publish.
    looping: Lent<Option<Loop>>,
    /// The direction the controls publish.
    direction: Lent<PlayDirection>,
    /// The speed the controls publish.
    speed: Lent<PlaybackRate>,
    /// How a streamed node holds its voice, and where its reader returns when it
    /// drops.
    pub(crate) seat: Seat<F>,
    /// Whether a streamed node holds its stream's reader yet: what the controls
    /// read. The audio end writes it when it takes the reader.
    pub(crate) hold: Option<Arc<AtomicCell<StreamHold>>>,
    /// The rate and mode `prepare` gave, which a reader taken later is given.
    render: Option<(SampleRate, RenderMode)>,
    /// The node's scalar cells (its gain, which the controls write and the node reads once per
    /// block): the derived cells of its config. Nothing the node owns beyond scalars.
    pub(crate) cells: VoiceNodeCells<F, D>,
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
    /// A `channels`-wide node over `voice`, of either tier, with scalar cells `scalars` and
    /// reading `cells`: what the config's `From` and a fork build on.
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
    pub(crate) fn of_voice(
        voice: Voice<F>,
        channels: ChannelLayout,
        scalars: VoiceNodeCells<F, D>,
        cells: DriveCells<F, D>,
    ) -> Self {
        let stretch = stretch_wanted(&voice.play).then(|| stretched::vocoder::<F>(channels, true));
        let mut slot = PlaybackSlot::new(SlotId(0), Box::new(voice));
        slot.stretch = stretch;
        Self {
            slot,
            channels,
            reads: D::lent(&cells.head),
            looping: Lent::reading(cells.looping.reader(), *cells.looping.current()),
            direction: Lent::reading(cells.direction.reader(), *cells.direction.current()),
            speed: Lent::reading(cells.speed.reader(), *cells.speed.current()),
            unclaimed: Mutex::new(Some(cells)),
            seat: Seat::Detached,
            hold: None,
            render: None,
            cells: scalars,
            clock: Clock::new(),
            scratch: BlockScratch::new(UNPREPARED_FRAMES, channels.count() as usize),
            reach: Reach::Live,
        }
    }

    /// The cells the node reads, the first time they are asked for; `None`
    /// after. Control thread: the controls' construction.
    fn take_cells(&self) -> Option<DriveCells<F, D>> {
        self.unclaimed.lock().take()
    }

    /// The fork source of this node: a template of its voice and copies of its cells (see
    /// "Forks" on [`VoiceNode`]), made before the controls take the node's cells.
    pub(crate) fn fork_source(&self) -> Option<Box<dyn ForkSource<F>>> {
        let cells = self
            .unclaimed
            .lock()
            .as_ref()
            .map(DriveCells::unstreamed)
            .expect("a node is unclaimed until its controls are built");
        Some(Box::new(VoiceNodeFork::<F, D> {
            template: self.slot.voice.as_ref().clone(),
            channels: self.channels,
            scalars: self.cells.clone(),
            cells,
        }))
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
        if let Some((was, now)) = self.reads.changed() {
            D::apply(&mut self.slot.voice, was, now);
        }
        if let Some((_, now)) = self.looping.changed() {
            apply_loop(&mut self.slot.voice, now);
        }
        if let Some((_, now)) = self.direction.changed() {
            self.slot.voice.play.direction = now;
        }
        if let Some((_, now)) = self.speed.changed() {
            apply_speed(&mut self.slot.voice, now);
        }
        // Both halves of the gain: `Playback` is what the memory tier's read
        // scales by, the source's own cell what the disk tier's does.
        // A cell holding a NaN or an infinity (a host can write anything into
        // it) is the gain the voice already has.
        let gain = driven.map_or_else(|| self.cells.gain.load(), |v| Amplitude::new(v.max(0.0)));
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
        D::seat(self.reads.applied(), disk);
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
        if D::stopped(self.reads.applied()) {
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
    /// The live node's cells, read when a fork is taken ([`DriveCells::detached`]).
    cells: DriveCells<F, D>,
    /// The live node's scalar cells: a fork starts from the gain cell, which holds the
    /// gain last set (a modulation lane sends its composite to the
    /// port and never writes the cell).
    scalars: VoiceNodeCells<F, D>,
}

impl<F: SamplerFloat, D: VoiceDrive> ForkSource<F> for VoiceNodeFork<F, D> {
    fn fork(&self, mode: RenderMode) -> Result<Forked<F>, ForkCause> {
        let mut voice = self.template.fork_copy(mode)?;
        let cells = self.cells.detached();
        // A fresh copy has applied nothing, so a free voice's plays count.
        D::apply(&mut voice, D::Value::default(), D::current(&cells.head));
        apply_loop(&mut voice, *cells.looping.current());
        voice.play.direction = *cells.direction.current();
        apply_speed(&mut voice, *cells.speed.current());
        let scalars = self.scalars.detached();
        let gain = scalars.gain.load();
        voice.play.gain = gain;
        voice.source.apply_gain(gain);
        let health = voice.fault().map(VoiceHealth);
        // A driven gain that is not finite refuses the fork.
        GainError::check(voice.play.gain).map_err(ForkCause::new)?;
        let mut node = VoiceNode::<F, D>::of_voice(voice, self.channels, scalars, cells);
        node.reach = Reach::Frozen;
        let forked = Forked::new(Box::new(node));
        Ok(match health {
            Some(h) => forked.health(Arc::new(h)),
            None => forked,
        })
    }
}

/// The values of a node's drive, as the published cells the node lends: their initial
/// values, and each cell declared once as an entry of the node, over the controls that hold
/// them (the node's own are adopted with it, a stream's by the streamer).
impl<F: SamplerFloat, D: VoiceDrive> PublishedGroup<F> for DriveValues<D> {
    type Controls = VoiceNodeControls<F, D>;

    fn initials(&self, initials: Initials) -> Initials {
        let initials = initials
            .published::<LoopingKind>(self.looping)
            .published::<DirectionKind>(self.direction)
            .published::<SpeedKind>(self.speed);
        D::initial(self.value, initials)
    }

    fn declare(
        parts: NodeParts<VoiceNodeControls<F, D>, F>,
    ) -> NodeParts<VoiceNodeControls<F, D>, F> {
        let cells = parts.controls.cells.clone();
        let parts = D::declare(&cells.head, parts);
        let parts = cells
            .looping
            .declared_in::<VoiceNode<F, D>, LoopingKind, _, _>(parts);
        let parts = cells
            .direction
            .declared_in::<VoiceNode<F, D>, DirectionKind, _, _>(parts);
        parts.published::<VoiceNode<F, D>, SpeedKind>(Arc::new(cells.speed))
    }
}

/// The controls of a node: they take its cells, stream included, once.
///
/// # Panics
///
/// On a second call over one node: the cells are the controls' alone.
impl<F: SamplerFloat, D: VoiceDrive> NodeControls<VoiceNode<F, D>> for VoiceNodeControls<F, D> {
    fn from_node(params: ParamSet, node: &VoiceNode<F, D>) -> Self {
        let cells = node.take_cells().expect("a node's controls are built once");
        Self::over(params, cells, node.cells.gain.handle(), node.hold.clone())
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
impl<F: SamplerFloat, D: sealed::Windowed> HasPublished<WindowKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<LoopingKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<DirectionKind> for VoiceNode<F, D> {}
impl<F: SamplerFloat, D: VoiceDrive> HasPublished<SpeedKind> for VoiceNode<F, D> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VoiceNodeConfig;
    use crate::testing::{
        controlled, free_config, free_voice_node, placed_config, placed_voice_node,
    };
    use crate::{Playback, VoiceWindow};
    use tutti_buffers::Mono;
    use tutti_graph_node::IntoNode;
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
        let (mut node, controls) = controlled(placed_voice_node(source, Playback::default()));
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
            controlled(free_voice_node(free_config(wave), Playback::default()));
        let speed = controls.speed_cell();
        let mut collector = tutti_rt::Collector::new();
        tutti_rt::Adopt::adopt(speed, &mut collector);
        {
            // A block in progress across the move.
            let _held = node.speed.reader.lend();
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

    /// A streamed config over a tone's stream, its streamer (stepped by hand), the
    /// stream's served cell, and the directory the tone lives in.
    fn streamed_config() -> (
        tempfile::TempDir,
        crate::DiskStreamer<crate::Manual<f32>, f32>,
        Arc<crate::streamer::StatusCell>,
        VoiceNodeConfig<f32, crate::Streamed>,
    ) {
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
        let config = VoiceNodeConfig::streaming(
            voice,
            stream,
            Amplitude::new(1.0),
            tutti_units::StretchFactor::UNITY,
            tutti_units::Cents::new(0.0),
        )
        .expect("a finite gain and a nonempty width");
        (dir, streamer, served, config)
    }

    /// **A streaming node's controls own its stream.** With every other holder
    /// gone (the caller moved the stream into the node; nothing keeps it
    /// apart), the stream stays served for as long as the controls live, and
    /// ends with the last clone of it.
    #[test]
    fn a_streaming_nodes_controls_own_its_stream() {
        let (_dir, mut streamer, served, config) = streamed_config();
        let (node, controls) = controlled(VoiceNode::from(config));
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

    /// **The node alone does not keep the stream**: with its controls alive,
    /// dropping the node leaves the stream served, and it ends with the controls.
    #[test]
    fn dropping_the_node_alone_leaves_the_stream_served() {
        let (_dir, mut streamer, served, config) = streamed_config();
        let (node, controls) = controlled(VoiceNode::from(config));
        drop(node);
        let _ = streamer.step_until_idle(1_000);
        assert!(!served.closed(), "the controls keep the stream");
        drop(controls);
        let _ = streamer.step_until_idle(1_000);
        assert!(served.closed(), "the controls' drop ended the stream");
    }

    /// **The controls take the node's cells once**, stream included: the node
    /// holds none after, a second take yields nothing, and the cells of a fork
    /// never hold a stream.
    #[test]
    fn the_controls_take_the_cells_once() {
        let (_dir, _streamer, _served, config) = streamed_config();
        let node = VoiceNode::from(config);
        let controls = VoiceNodeControls::from_node(node.declared_set(), &node);
        assert!(controls.status().is_some(), "the controls took the stream");
        assert!(node.take_cells().is_none(), "a second take yields nothing");
        assert!(controls.cells.detached().stream.is_none());
    }

    /// **A streamed node's loop and direction cells are its stream's** (the
    /// streamer reads them and adopts them), and a resident node's are its own:
    /// a write to the stream's is read through the node's, and a resident node's
    /// share with no other node over the same config.
    #[test]
    fn a_streamed_nodes_loop_and_direction_are_the_streams_and_a_resident_nodes_its_own() {
        let (_dir, _streamer, _served, config) = streamed_config();
        let node = VoiceNode::from(config);
        let cells = node.take_cells().expect("the node holds its cells");
        let stream = cells
            .stream
            .clone()
            .expect("a streamed node's cells hold its stream");
        stream
            .lock()
            .looping_cell()
            .publish(Some(crate::testing::loop_frames(1, 3, 0)));
        stream
            .lock()
            .direction_cell()
            .publish(PlayDirection::Reverse);
        assert_eq!(
            *cells.looping.current(),
            Some(crate::testing::loop_frames(1, 3, 0))
        );
        assert_eq!(*cells.direction.current(), PlayDirection::Reverse);

        let wave = Arc::new(tutti_buffers::Wave::from_mono(
            SampleRate::SR_48K,
            Mono::new(&[0.0; 64]),
        ));
        let config = VoiceNodeConfig::free(free_config(wave)).expect("a free source");
        let (one, other) = (VoiceNode::from(config.clone()), VoiceNode::from(config));
        let (one, other) = (
            one.take_cells().expect("the node holds its cells"),
            other.take_cells().expect("the node holds its cells"),
        );
        one.direction.publish(PlayDirection::Reverse);
        assert_eq!(*one.direction.current(), PlayDirection::Reverse);
        assert_eq!(*other.direction.current(), PlayDirection::Forward);
        assert!(one.stream.is_none());
    }
}
