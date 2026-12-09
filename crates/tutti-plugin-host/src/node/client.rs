//! `InProcessClient`: the graph node (`node.rs`) that drives an in-process
//! plugin of any hosting ([`Loaded`]: an [`InProcess`](tutti_plugin_types::InProcess)
//! format, or an out-of-process plugin, `tutti-plugin-ipc`'s `Ipc`) from the host audio thread.
//!
//! The audio thread renders through the Processor the node's realtime end
//! ([`tutti_rt::Rt`]) holds, and takes no lock. The plugin's control side
//! (`super::instance::Instance`: its `Lifecycle`) is behind an `Arc<Mutex<_>>`
//! that only control threads take: the handle, the node's `shape` and
//! `prepare`, a fork. A block with no Processor in hand renders silence, counted as an
//! unlent block (it was recalled for a rate change, a rebind, or has not yet arrived) or
//! as a restart-silent one (it was recalled for the plugin's own restart); a block the
//! Processor failed renders silence too, counted as a failed one, with its cause logged;
//! an entry the plugin refused within a block that ran is counted too
//! ([`BlockLosses`](crate::BlockLosses), read through
//! [`NodeControls::block_losses`](crate::NodeControls::block_losses)).
//!
//! A block is one [`Processor::process`]: the graph's channel slices as an
//! `InputOutput` (`tutti-buffers`), the block's MIDI, parameter chunk and transport as a
//! [`ProcessContext`], and a [`ProcessOutput`] the client owns and clears each
//! block. A block is allocation-free in steady state (verified by the
//! `assert_no_alloc` test in `tests/`).

use crate::MidiTranslation;
use crate::midi_map::MidiTranslator;
use crate::node_losses::LossCounts;
use std::marker::PhantomData;
use std::sync::Arc;
use tutti_buffers::{Float, MaxBlock};
use tutti_derive::OpaqueDebug;
use tutti_graph_node::{Helpers, UmpAt};
use tutti_plugin_types::{
    Loaded, MainThreadMarker, MainWorkHandle, PluginDescriptor, PluginError, PluginRef,
    ProcessContext, ProcessOutput, Processor, Recall, process_block, sanitize,
};
use tutti_rt::{Generation, Rt};

use arrayvec::ArrayVec;
use tutti_buffers::{ChannelLayout, ChannelTopology};
use tutti_graph_node::{Bus, Buses, Cx, InEvents, Offset, OutEvents, Shape};
use tutti_plugin_types::{Layout, PluginBus, PluginWiring};
use tutti_rt::Mutex;
use tutti_tempo::TempoView;
use tutti_timeline::TempoReader;
use tutti_units::{SampleRate, Samples};

use super::causes::Causes;
use super::control_backend::Reporting;
use super::host_edits::EditPort;
use super::instance::{Instance, Lost, ProcessRequest, Silenced, WakeSlot};
use crate::{BlockTransport, TransportSource, TransportWalk};
use crate::{Figures, ParamDelivery, PluginControls, PluginTimeSignature, SegmentPoints};
use tutti_plugin_types::MidiIntake;
use tutti_plugin_types::{
    Changes, ChordValue, ExpressiveContext, Features, HostGates, MIDI_STACK_CAPACITY, MidiEventVec,
    ParameterChanges, PluginTooWide, ScaleValue, TransportChange, TransportChanges, TransportInfo,
};
use tutti_units::ParamId;

/// A plugin running inside the host process, as a graph node, whatever its
/// format `L`, activated at the width of the graph `F` it joins. The default
/// `F = f32` is the common width and converts nothing; it is staging until
/// every caller names its graph's float.
///
/// Created by [`load_client`](crate::load_client), or by
/// `tutti-plugin`'s `Plugin::open` for a `.vst`/`.dll`/`.so`
/// file when the `vst2` feature is enabled. MIDI arrives on the node's event
/// input and the plugin's MIDI-out leaves on an event output (for a plugin that
/// declares [`Features::MIDI_OUT`]).
///
/// There is no process isolation: a plugin crash takes the host down. The audio thread
/// renders through the Processor it was lent and takes no lock; while it holds none it
/// outputs silence (counted in [`BlockLosses::unlent`](crate::BlockLosses::unlent), or in
/// [`BlockLosses::restart_silent`](crate::BlockLosses::restart_silent) for the plugin's
/// own restart). Steady state processing does not allocate.
///
/// A graph holding this node forks (`Editor::fork`, which an offline export
/// takes) **by state transfer**: a second instance of the plugin, from the same
/// library, restored from this one's saved state. See
/// [`PluginNode::fork_instance`]. The client becomes a graph node by
/// [`bind`](Self::bind)ing it to the project's tempo map.
pub struct InProcessClient<L: Loaded, F: Float = f32> {
    /// The plugin's control side. Control threads only: the audio thread
    /// renders through `rt`.
    pub(super) inner: Arc<Mutex<Instance<L>>>,
    /// The realtime end the plugin's Processor is lent to.
    pub(super) rt: Rt<L::Processor, Recall>,
    /// Whether the plugin is lost, read with no lock ([`Instance::lost_latch`]).
    lost: Arc<Lost>,
    /// Whether the plugin runs at the rate it kept after refusing the graph's:
    /// the node renders silence ([`Instance::silenced`]). The instance holds
    /// the other clone and outlives the node, so the node's drop never frees it.
    pub(super) silenced: Arc<Silenced>,
    /// Where this node binds its wake: the instance's, for the node that
    /// holds the Processor, or the slot of a successor until it does.
    pub(super) wake: Arc<WakeSlot>,
    /// The plugin's request to be processed again ([`Instance::process_request`]):
    /// a block that holds the Processor takes it.
    pub(super) requested: Arc<ProcessRequest>,
    /// The plugin's latency and tail as the control side last read them: what
    /// `shape` declares, with the instance locked or not, and what the node's
    /// controls lend ([`NodeControls::latency`](crate::NodeControls::latency)).
    /// An in-process node's is its instance's ([`Instance::figure_cell`]); a
    /// served node's is its controls' (the bridge's thread writes it).
    pub(super) figures: Arc<Figures>,
    /// Where a pump of the instance delivers what it finds, for a node whose
    /// plugin has a handle to hear it; the successor a [`Rebinder`](super::Rebinder) builds
    /// delivers through the same. An out-of-process plugin's delivers its
    /// settings' answers only ([`report_settings_to`](Self::report_settings_to)):
    /// its own listener reports the rest.
    pub(crate) reporting: Option<Reporting>,
    /// The host's parameter writes (`host_edits`), drained at the head of each
    /// block a Processor renders. `None` for a plugin whose writes do not come
    /// through this node (an out-of-process one's go to its bridge).
    pub(super) edits: Option<EditPort>,
    /// The generation the last drain of `edits` swept: published once the
    /// call that took its writes returns.
    pub(super) drained: Generation,
    pub(super) descriptor: PluginDescriptor,
    /// Where the plugin came from, for an in-process one: what a fork loads
    /// again. `None` for a hosting that reopens another way.
    pub(super) reload: Option<Reload>,
    /// What the Processor adds to the plugin's own latency
    /// ([`Processor::latency`]), as the last `prepare` read it: the out-of-process
    /// pipeline's chunk.
    pub(super) pipeline: Samples,
    /// An out-of-process plugin's host-side controls (`PluginControls`):
    /// `retune` writes the pipeline's chunk and the rate into them, and the
    /// meter, the delivery counters and the chunk counters are the node's own.
    /// `None` for an in-process plugin.
    pub(super) controls: Option<PluginControls>,
    /// The switch of an out-of-process fork's per-chunk wait, which this
    /// node's `prepare` sets from the graph's render mode on every prepare
    /// ([`drive_wait`](Self::drive_wait)). `None` for any node that is not
    /// such a fork: nothing waits.
    pub(super) wait_switch: Option<tutti_plugin_types::WaitSwitch>,
    /// The parameters the delivery has a slot for, and the spare slots it
    /// learns unlisted ones into: what a successor node's delivery is made from.
    pub(super) parameters: Vec<ParamId>,
    pub(super) spares: usize,
    /// The pin counts the plugin declared when the node was built: what `shape`
    /// and `process` size by. Moves are reported through the handle
    /// (`PluginInvalidation`), not here.
    pub(super) declared: Declared,
    /// The controller map's reader: a mapped message of the event input becomes
    /// a point in `params`, lent once per block or piece of one.
    pub(super) midi_map: MidiTranslator,
    /// The event input of the node's shape: MIDI and parameter events.
    pub(super) event_in: InEvents,
    /// The event output of the node's shape, for a plugin that declared MIDI out.
    pub(super) event_out: Option<OutEvents>,
    /// The block's MIDI in: its event input's.
    pub(super) midi: MidiEventVec,
    /// Takes the event input's MIDI into `midi`, carrying across blocks
    /// which SysEx lost a packet to its cap.
    pub(super) intake: MidiIntake,
    /// What the plugin emits in a block: owned here and cleared at the head of
    /// each block, so its storage is the one allocation, made at construction.
    pub(super) out: ProcessOutput,
    /// The causes the blocks' faults and failures give the log.
    pub(super) causes: Causes,
    /// The block's transport, read from the graph's [`Cx`] (live and in a
    /// fork alike), with the project meter installed through
    /// [`NodeControls::set_meter`](crate::NodeControls::set_meter).
    pub(super) transport: TransportFeed,
    /// What the loader reported for this plugin: the capability bits the node
    /// reads for its events and presets.
    pub(super) features: Features,
    /// The feeds sent each block, as the loader set them. Stored rather than
    /// passed in per block so the node's declared feeds and its delivered
    /// behaviour read from one value.
    pub(super) gates: HostGates,
    pub(super) sample_rate: SampleRate,
    /// The events per block the node declares it accepts on its event input
    /// (`Shape::event_input_capacity`): [`note_bound`](Self::note_bound) notes
    /// and [`PARAM_EVENTS_PER_ID`](tutti_graph_node::PARAM_EVENTS_PER_ID)
    /// parameter events a parameter, at the block of the last prepare.
    pub(super) event_input: std::num::NonZeroU32,
    /// The room of the last Processor this node saw (`Processor::event_input`),
    /// kept while the Processor is away (recalled for a restart or lent to the
    /// realtime end), so the declared bound never rises to the intake's alone.
    pub(super) event_room: std::num::NonZeroU32,
    /// The parameter events on the event input, as changes only: a slot per
    /// parameter the plugin declared at load and no spares (`closed`: the
    /// node addresses only its declared parameters), the value last
    /// delivered to the instance in each (`host::node`'s `param_delivery`,
    /// the out-of-process node's own). The block is its chunk.
    ///
    /// The node is not `Clone`: a clone would drive the same instance, so
    /// two of them in one graph write it in an unordered order (the
    /// parallel executor), each with its own record of what it sent, and a
    /// `ForkByClone` of it would render an export through the live
    /// instance. A fork is a second instance (`fork.rs`).
    pub(super) params: ParamDelivery,
    /// The curve segments in flight on the event input, sent as points until
    /// each lands. Slots sized at construction, one per parameter slot.
    pub(super) segments: SegmentPoints,
    /// Frames into the Processor's chunk, from `prepare` and every `reset`: where
    /// a block of a chunked Processor ([`Processor::chunk`]) is cut. Always
    /// zero for one that is not.
    pub(super) phase: Samples,
    /// The last block of a chunked Processor returned `Status::Idle`: the
    /// statuses the next block reads are of chunks shipped before the node
    /// parked, so it cannot say the plugin still sleeps. A woken node runs
    /// until the plugin's answer to what that block shipped has come back.
    pub(super) idled: bool,
    /// The walk of the transport across the chunk being filled, between pieces.
    pub(super) walk: TransportWalk,
    /// The transport at the chunk's first frame (final at the piece that
    /// completes it), and the chunk's changes so far, on chunk frames: what
    /// every piece of a chunked Processor is handed.
    pub(super) chunk_info: TransportInfo,
    pub(super) changes: TransportChanges,
    /// MIDI the chunked Processor holds for the chunk in flight (taken by the
    /// pieces so far), which a reset or a re-prepare drops.
    pub(super) chunk_midi: u64,
    /// Dropped MIDI the next block reports to the executor (`Io::count_lost`):
    /// a reset has no `Io`.
    pub(super) owed_lost: u64,
    /// The chords and scales in the piece being rendered, for a plugin that
    /// takes sequencer context.
    pub(super) chords: Changes<ChordValue>,
    pub(super) scales: Changes<ScaleValue>,
    /// The MIDI-out of the pieces rendered so far in this block, on the
    /// block's frames.
    pub(super) out_events: MidiEventVec,
    /// The sample width the Processor was activated at: `F`, which
    /// [`Widths::negotiate`](tutti_plugin_types::Widths::negotiate) settled
    /// at load.
    width: PhantomData<fn() -> F>,
}

/// A node dropped while its realtime end holds the Processor hands it back
/// as it is: the handoff returns it to the control side, which stops it on the
/// main thread at the instance's next pump. The node never stops and never
/// destroys a Processor, because it may be dropped on a control thread that is
/// not the main one, and a leaked node drops nothing.
///
/// The one exception is a plugin that is lost (its flag, a latch set when its
/// lifecycle poisons): it has no controller left to stop under, so the
/// Processor is destroyed with the node, as the session's retirement of a lost
/// plugin does. It reads no lock: the instance may be held by the control
/// thread that drops the node.
impl<L: Loaded, F: Float> Drop for InProcessClient<L, F> {
    fn drop(&mut self) {
        if self.lost.is_lost() {
            drop(self.rt.take_held());
        }
    }
}

/// Omits `inner`: formatting must not wait on the control side's lock.
impl<L: Loaded, F: Float> std::fmt::Debug for InProcessClient<L, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InProcessClient")
            .field("descriptor", &self.descriptor)
            .field("sample_rate", &self.sample_rate)
            .finish_non_exhaustive()
    }
}

/// What the plugin declared when the node was built.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Declared {
    /// The plugin's channels as the node's ports: its buses as the node's
    /// buses, in bus order, and the channels past them as ports.
    pub(crate) ports: Shape,
}

impl Declared {
    /// The ports with the node's events: one input (MIDI and parameter
    /// events) and an output for a plugin that declared MIDI out.
    pub(super) fn event_shape(self, features: Features) -> Shape {
        self.ports
            .events(1, u16::from(features.contains(Features::MIDI_OUT)))
            .param_events()
    }

    /// What the plugin reported at load.
    ///
    /// # Errors
    ///
    /// [`PluginTooWide`] when the plugin has more channels in a direction than
    /// a block serves.
    pub(crate) fn of(loaded: &PluginWiring) -> Result<Self, PluginTooWide> {
        let mut declared = Self::from_layout(&Layout::from(loaded))?;
        // A plugin with a bypass of its own keeps running in
        // `NodeMode::Bypassed`: the host writes that bypass
        // ([`PluginHandle::set_bypassed`](crate::PluginHandle::set_bypassed)).
        if loaded.own_bypass.is_some() {
            declared.ports = declared.ports.own_bypass();
        }
        Ok(declared)
    }

    /// What the plugin reports now: the ports of the layout the lifecycle last
    /// read ([`State::layout`](tutti_plugin_types::State::layout)). A bypass of the plugin's own is not part of
    /// a layout: the caller keeps it ([`Rebinder`](super::Rebinder) does).
    ///
    /// # Errors
    ///
    /// [`PluginTooWide`] when the layout has more channels in a direction than
    /// a block serves.
    pub(super) fn from_layout(layout: &Layout) -> Result<Self, PluginTooWide> {
        layout.check_width()?;
        Ok(Self {
            ports: Shape::buses(buses_of(&layout.inputs), buses_of(&layout.outputs)).ports(
                ChannelLayout::clamped(layout.total_inputs()),
                ChannelLayout::clamped(layout.total_outputs()),
            ),
        })
    }
}

/// The shape a node over a plugin that reports `wiring` declares: its buses
/// and channels as the node's, one event input (MIDI and parameter events) and
/// an event output for a plugin with MIDI out. What a host checks a wire
/// against before the node is bound; the bound node adds the plugin's latency
/// and tail.
///
/// # Errors
///
/// [`PluginTooWide`] when the plugin has more channels in a direction than a
/// block serves, which no node is built over.
pub fn declared_shape(wiring: &PluginWiring) -> Result<Shape, PluginTooWide> {
    Ok(Declared::of(wiring)?.event_shape(wiring.features))
}

/// The node's buses for a plugin's, in bus order, each with the role the
/// format gave it.
///
/// A bus without a [`placement`](PluginBus::placement) (unknown, or one that
/// does not have its width's channels) is `Unassigned` at that width: a count is
/// not a placement. The list stops at the first bus past
/// [`MAX_BUSES`](tutti_graph_node::MAX_BUSES); the plugin's remaining channels are
/// ports the node still has.
fn buses_of(plugin: &[PluginBus]) -> Buses {
    let mut buses = Buses::NONE;
    for bus in plugin {
        let placed = bus.placement().copied();
        // Never `None` for a width the plugin passed `check_width` with.
        let Some(topology) = placed.or_else(|| ChannelTopology::unassigned(bus.channels)) else {
            break;
        };
        match buses.with(Bus::new(topology, bus.role)) {
            Some(more) => buses = more,
            None => break,
        }
    }
    buses
}

/// The transport a block hands the plugin: what `audioMasterGetTime`
/// answers while the plugin processes it.
///
/// One path for the live node and its fork: the transport the block's input
/// was rendered at ([`Cx::transport_at`] at its first frame, the node's
/// compiled arrival latency earlier), mapped the way the out-of-process
/// plugin node maps it (`TransportSource`), with the project
/// meter for the signature and bar. For an offline fork the `Cx` is the
/// render's. The snapshot is built in `process` before the plugin is
/// entered: the Processor publishes it where the plugin reads it (VST2:
/// the cell `audioMasterGetTime` reads), then calls the plugin.
///
/// A clone shares the meter slot and reads it through a reader of its own
/// (`Publisher::reader` registers one on the same cell), and carries the counter
/// and the last snapshot as they stand. Only a test clones a feed.
#[derive(Clone, Debug)]
pub(super) struct TransportFeed {
    /// The node's meter slot, shared with its controls
    /// ([`InProcessClient::controls`]), so a meter installed through them
    /// reaches the node the audio thread runs; a fork has a slot of its own
    /// ([`forked`](Self::forked)). Control side only: the block reads
    /// through `source`.
    meter: PluginTimeSignature,
    /// The slot's reader and the clocks (`TransportSource`), the out-of-process
    /// node's own.
    source: TransportSource,
    /// The last snapshot handed out: what an empty block (no frame to read
    /// the transport at) repeats. `None` before one.
    last: Option<TransportInfo>,
}

impl TransportFeed {
    /// A handle on the node's meter cell: what its controls install through.
    pub(super) fn meter(&self) -> PluginTimeSignature {
        self.meter.clone()
    }

    /// No meter installed, nothing rendered.
    pub(super) fn new() -> Self {
        Self::over(PluginTimeSignature::default())
    }

    /// A feed reading `meter`'s cell through a reader registered here,
    /// nothing rendered, on the host clock. Control thread:
    /// registering may allocate.
    fn over(meter: PluginTimeSignature) -> Self {
        Self {
            source: TransportSource::new(meter.reader()),
            meter,
            last: None,
        }
    }

    /// A fork's feed: the meter installed now, in a slot of its own (a meter
    /// installed on the live node afterwards does not reach the fork, as for
    /// the out-of-process node's fork), a counter from zero, and, for an
    /// `offline` render, no host clock.
    pub(super) fn forked(&self, offline: bool) -> Self {
        let mut feed = Self::over(PluginTimeSignature::holding(self.meter.installed()));
        if offline {
            feed.source.go_offline();
        }
        feed
    }

    /// No host clock from here on: the render runs at its own speed, so
    /// `nanoSeconds` must not be claimed ([`TransportSource::go_offline`]).
    pub(super) fn go_offline(&mut self) {
        self.source.go_offline();
    }

    /// What one block reads of the transport, for a node that reads it at
    /// several frames ([`TransportSource::block`]); count the block's frames
    /// after it with [`advance`](Self::advance).
    pub(super) fn lend(&mut self, gates: HostGates) -> BlockTransport<'_> {
        self.source.block(gates)
    }

    /// Count `frames` rendered ([`TransportSource::advance`]).
    pub(super) fn advance(&mut self, frames: usize) {
        self.source.advance(frames);
    }

    /// The snapshot for a block of `frames`, then count them, and the
    /// changes inside the block: the block is a chunk of its own length, read
    /// at its first frame and walked as the chunked path walks one
    /// ([`TransportWalk`]). Returns the snapshot and how many changes did not
    /// fit in `changes` (the caller counts them). A plugin whose
    /// [`HostGates::transport`] is off is handed a stopped snapshot at the block's
    /// rate and no changes; an empty block, which has no frame to read the transport
    /// at, repeats the last snapshot (a stopped one before any) and has none.
    /// Audio thread: one wait-free borrow (the node's meter cell), no
    /// allocation and no free.
    pub(super) fn block(
        &mut self,
        cx: &Cx<'_>,
        frames: usize,
        gates: HostGates,
        tempo: &mut TempoView<'_>,
        walk: &mut TransportWalk,
        changes: &mut TransportChanges,
    ) -> (TransportInfo, u64) {
        changes.clear();
        walk.clear();
        if !gates.transport {
            self.source.advance(frames);
            return (TransportInfo::new(cx.env.sample_rate), 0);
        }
        if frames == 0 {
            let last = self
                .last
                .unwrap_or_else(|| TransportInfo::new(cx.env.sample_rate));
            return (last, 0);
        }
        let mut block = self.source.block(gates);
        let mut info = TransportInfo::new(cx.env.sample_rate);
        let over = walk.piece(
            cx, &mut block, tempo, &mut info, changes, frames, 0, frames, 0, frames,
        );
        drop(block);
        self.source.advance(frames);
        self.last = Some(info);
        (info, over)
    }
}

/// An in-process client bound to the project's tempo map
/// ([`InProcessClient::bind`]): the graph node. It owns the reader, lends
/// the map once per block, read through a view at the block's rate. Only this type is a
/// [`Node<F>`](tutti_graph_node::Node) and an [`IntoNode<F>`](tutti_graph_node::IntoNode), for the
/// graph float `F` the plugin was activated at (a plugin that does not process
/// `F` is a [`WidthError`](crate::WidthError) at load, never converted);
/// the loaded client is neither. It derefs to the client for its control
/// surface (`controls`, `set_meter`, ...).
///
/// The default `F = f32` is the common width and converts nothing; it is
/// staging until every caller names its graph's float.
#[derive(OpaqueDebug)]
pub struct PluginNode<L: Loaded, F: Float = f32> {
    pub(super) client: InProcessClient<L, F>,
    pub(super) tempo: TempoReader,
}

impl<L: Loaded, F: Float> std::ops::Deref for PluginNode<L, F> {
    type Target = InProcessClient<L, F>;
    fn deref(&self) -> &InProcessClient<L, F> {
        &self.client
    }
}

impl<L: Loaded, F: Float> std::ops::DerefMut for PluginNode<L, F> {
    fn deref_mut(&mut self) -> &mut InProcessClient<L, F> {
        &mut self.client
    }
}

/// What a fork loads a plugin again from: where it came from, and the collector
/// of its owner, which the new instance hands its close to.
#[derive(Clone)]
pub(crate) struct Reload {
    pub(super) origin: PluginRef,
    pub(super) work: MainWorkHandle,
}

impl<L: Loaded, F: Float> InProcessClient<L, F> {
    /// A client over `inner`, which it locks once for the plugin's lost flag:
    /// a caller must not hold that lock.
    pub(crate) fn new(
        inner: Arc<Mutex<Instance<L>>>,
        rt: Rt<L::Processor, Recall>,
        descriptor: PluginDescriptor,
        reload: Option<Reload>,
        declared: Declared,
        features: Features,
        gates: HostGates,
        sample_rate: SampleRate,
        counters: Option<Arc<crate::DeliveryCounters>>,
        parameters: impl IntoIterator<Item = ParamId>,
        spares: usize,
        controls: Option<PluginControls>,
        pipeline: Option<Samples>,
        event_room: Option<std::num::NonZeroU32>,
    ) -> Self {
        // A slot per declared parameter: every parameter can move in one
        // block. Its point room is sized in `prepare`. `spares` is how many
        // addresses the plugin did not list the delivery may learn (none:
        // the node addresses only its declared parameters).
        let mut rt = rt;
        // The pipeline is the Processor's own figure; a node built over an end
        // the Processor has not reached yet is given the one its predecessor
        // read, and keeps it until a `prepare` that retunes the Processor
        // reads it again.
        let pipeline = pipeline.unwrap_or_else(|| {
            rt.poll(Processor::stop)
                .map_or(Samples::new(0), |processor| processor.latency())
        });
        if let Some(controls) = &controls {
            controls.set_pipeline(pipeline);
        }
        // A served plugin's controls own the counters; an in-process node's are
        // the loader's, or a predecessor's successor's own.
        let counters = controls
            .as_ref()
            .map(PluginControls::delivery_counters)
            .or(counters)
            .unwrap_or_default();
        let parameters: Vec<ParamId> = parameters.into_iter().collect();
        let params = ParamDelivery::with_spares(parameters.iter().copied(), counters, spares);
        let transport = controls
            .as_ref()
            .map_or_else(TransportFeed::new, |c| TransportFeed::over(c.meter()));
        let mut segments = SegmentPoints::default();
        segments.prepare(params.room());
        let (lost, silenced, wake, requested, figures, midi_map) = {
            let instance = inner.lock();
            (
                instance.lost_latch(),
                instance.silenced(),
                instance.wake_slot(),
                instance.process_request(),
                instance.figure_cell(),
                instance.midi_map().translator(),
            )
        };
        // A served plugin's figures are the cell its bridge writes.
        let figures = controls.as_ref().map_or(figures, |c| c.figures());
        // The Processor's room: the one on offer, else the predecessor's, else
        // the node's own intake (a node built before its Processor reached it,
        // with no predecessor).
        let event_room = rt
            .poll(Processor::stop)
            .map(|processor| processor.event_input())
            .or(event_room)
            .unwrap_or(tutti_plugin_types::MIDI_STACK_BOUND);
        let event_input =
            Self::declared_room(event_room, params.room(), MaxBlock::of(Samples::new(1)));
        let shape = declared.event_shape(features);
        let event_in = shape.event_input(0).expect("one event input is declared");
        let event_out = shape.event_output(0);
        Self {
            inner,
            rt,
            lost,
            silenced,
            wake,
            requested,
            figures,
            reporting: None,
            edits: None,
            drained: Generation::new(0),
            midi_map,
            descriptor,
            reload,
            pipeline,
            declared,
            event_in,
            event_out,
            midi: MidiEventVec::new(),
            intake: MidiIntake::default(),
            out: ProcessOutput::default(),
            causes: Causes::new(),
            transport,
            controls,
            wait_switch: None,
            parameters,
            spares,
            features,
            gates,
            sample_rate,
            event_input,
            event_room,
            params,
            segments,
            phase: Samples::new(0),
            walk: TransportWalk::default(),
            chunk_info: TransportInfo::new(sample_rate),
            changes: TransportChanges::default(),
            chunk_midi: 0,
            owed_lost: 0,
            idled: false,
            chords: Changes::default(),
            scales: Changes::default(),
            out_events: MidiEventVec::new(),
            width: PhantomData,
        }
    }

    /// Makes this node's controls the ones that count the rates and render
    /// modes the plugin refused: the node the plugin starts with, as
    /// [`Pending::commit`](crate::Pending::commit) does for a successor.
    pub(crate) fn count_refused(&self) {
        self.inner
            .lock()
            .count_refused_into(&self.params.counters());
    }

    /// Binds the client to the reader of the project's tempo map it tells the
    /// plugin the tempo from, lent once per
    /// block: the step from a loaded client to a graph node, as
    /// `PluginClient::bind` (`tutti-plugin`'s) is for
    /// the out-of-process one. `Session` hands every plugin it inserts a
    /// reader of its own; a host with no session builds one over a fixed map
    /// ([`TempoReader::fixed`]). A fork clones the reader. Control thread.
    #[must_use]
    pub fn bind(self, tempo: TempoReader) -> PluginNode<L, F> {
        PluginNode {
            client: self,
            tempo,
        }
    }

    /// Where the node's pump delivers what it finds of a rate or a render
    /// mode, for an out-of-process plugin: the refusal its activation or a
    /// tell met, a rate's restoring, which no listener of the bridge reports.
    pub fn report_settings_to(&mut self, invalidate: crate::InvalidateSink) {
        self.reporting = Some(Reporting {
            invalidate,
            transport: tutti_plugin_types::BellSlot::default(),
            settings_only: true,
        });
    }

    /// What a fork reads of this plugin's lifecycle, keeping nothing alive.
    #[must_use]
    pub fn live_view(&self) -> LiveView<L> {
        LiveView(Arc::downgrade(&self.inner))
    }

    /// The control side of this node's controller map: what the plugin declares
    /// and the app entered, shared by every node over the instance and carried
    /// by its [`NodeControls`](crate::NodeControls).
    #[must_use]
    pub fn midi_translation(&self) -> MidiTranslation {
        self.inner.lock().midi_map()
    }

    /// Seeds the parameter delivery with what a live node had delivered
    /// ([`PluginControls::delivered`]): a value the live node sent is the
    /// fork's too, so a host value held still is not sent to a fork over the
    /// state it was loaded with.
    pub fn seed_delivery(&mut self, delivered: &[(ParamId, f64)]) {
        self.params.seed(delivered);
    }

    /// Drops the host clock the transport tells the plugin
    /// (`TransportInfo::system_time_ns`): for an offline render, which has none.
    /// A fork of the in-process node does this itself; an out-of-process plugin's fork
    /// (`tutti-plugin`) does it through this.
    pub fn go_offline(&mut self) {
        self.transport.go_offline();
    }
}

/// A view of a plugin's lifecycle that holds no strong reference
/// ([`InProcessClient::live_view`]): once every node and handle on the plugin is
/// gone, it reads nothing.
#[derive(OpaqueDebug)]
pub struct LiveView<L: Loaded>(std::sync::Weak<Mutex<Instance<L>>>);

impl<L: Loaded> Clone for LiveView<L> {
    fn clone(&self) -> Self {
        Self(std::sync::Weak::clone(&self.0))
    }
}

impl<L: Loaded> LiveView<L> {
    /// The render mode the plugin runs in, or is being changed to; `None` once
    /// the plugin is gone.
    #[must_use]
    pub fn render_mode(&self) -> Option<tutti_plugin_types::RenderMode> {
        Some(self.0.upgrade()?.lock().render_mode())
    }

    /// Records that the plugin is to run in `mode` and tells it with `tell`
    /// (the control side's own tell, which needs no main thread), from any
    /// thread: the lifecycle then waits for the answer to that tell, and the
    /// want is not undone by the answer. `false` once the plugin is gone or
    /// lost, or when `tell` queues nothing.
    pub fn announce_render_mode(
        &self,
        mode: tutti_plugin_types::RenderMode,
        tell: impl FnOnce(tutti_plugin_types::RenderMode) -> bool,
    ) -> bool {
        let Some(instance) = self.0.upgrade() else {
            return false;
        };
        instance.lock().announce_mode(mode, tell)
    }
}

/// The plugin's lifecycle, which a handle over a plugin in a plugin server
/// announces a render mode through ([`PluginHandle::out_of_process`](crate::PluginHandle::out_of_process)).
pub trait ModeAnnouncer: Send + Sync {
    /// Records that the plugin is to run in `mode` and tells it with `tell`
    /// (the lifecycle's `LiveView::announce_render_mode` does); `false` once the
    /// plugin is gone or lost, or when `tell` queues nothing.
    fn announce(
        &self,
        mode: tutti_plugin_types::RenderMode,
        tell: &dyn Fn(tutti_plugin_types::RenderMode) -> bool,
    ) -> bool;
}

impl<L: Loaded + 'static> ModeAnnouncer for LiveView<L> {
    fn announce(
        &self,
        mode: tutti_plugin_types::RenderMode,
        tell: &dyn Fn(tutti_plugin_types::RenderMode) -> bool,
    ) -> bool {
        self.announce_render_mode(mode, tell)
    }
}

/// Moves the host's parameter writes since the last call into the block's
/// changes, at frame `at` of a chunk of `chunk` frames (a frame outside it is
/// skipped and counted per write by the delivery): each is sent though the
/// plugin has the value from this node already, since the write says where it
/// stands, and carries the epoch it was drained in. Returns the generation the drain swept (`None`
/// when it took nothing: no port, a refused claim or a load in progress), which
/// is what [`EditPort::publish_applied`] takes once the plugin's call returns.
/// Allocation-free, and takes no lock.
pub(super) fn take_edits(
    edits: Option<&EditPort>,
    params: &mut ParamDelivery,
    at: usize,
    chunk: Samples,
) -> Option<Generation> {
    edits?.drain(|id, value, epoch| {
        if let Some(offset) = params.chunk_offset(at, chunk) {
            params.write(id, offset, value.get(), epoch);
        }
    })
}

/// Drops the host writes a state or preset load made stale since they were
/// drained, before the chunk that holds them is sent.
pub(super) fn void_stale_edits(edits: Option<&EditPort>, params: &mut ParamDelivery) {
    if let Some(edits) = edits {
        params.void_writes_before(edits.epoch());
    }
}

impl<L: Loaded, F: Float> InProcessClient<L, F> {
    /// `n` MIDI events were not delivered: counted dropped, and the rest of
    /// every SysEx open in the intake is skipped. The caller reports the
    /// loss to the graph (`Io::count_lost`).
    pub(super) fn lose_midi(&mut self, n: u64) {
        self.params.count_midi_dropped(n);
        self.intake.lost();
    }

    /// The chunk in flight is dropped (a reset, a re-prepare): the walk of its
    /// transport ends, and the MIDI the Processor held for it is lost, counted
    /// now in the delivery's dropped MIDI and in the executor's at the next
    /// block.
    pub(super) fn drop_chunk(&mut self) {
        self.walk.clear();
        self.idled = false;
        let lost = std::mem::take(&mut self.chunk_midi);
        self.params.count_midi_dropped(lost);
        self.owed_lost += lost;
    }

    /// Offers `p`'s rate, block ceiling and quantum to the Processor
    /// ([`Processor::RETUNE`]) and reads the latency it adds afterwards.
    /// `true` when it took them live: the plugin is told no restart, needs no
    /// main thread, and the instance is not reconciled. `false` when
    /// it has none in hand or does not follow the graph (an in-process one).
    pub(super) fn retune(
        &mut self,
        instance: &mut Instance<L>,
        p: &tutti_graph_node::Prepare,
    ) -> bool {
        let rate = p.sample_rate();
        let max_block = Samples::new(p.max_block().get());
        let Some(retune) = <L::Processor as Processor>::RETUNE else {
            return false;
        };
        let Some(processor) = self.rt.poll(Processor::stop) else {
            return false;
        };
        retune(
            processor,
            rate,
            max_block,
            p.quantum().map(tutti_buffers::MaxBlock::samples),
        );
        self.pipeline = processor.latency();
        instance.retune_asked();
        if let Some(controls) = &self.controls {
            // What a host holding the controls reads as the declared latency
            // and stamps a source with.
            controls.set_pipeline(self.pipeline);
            controls.restamp(rate);
        }
        true
    }

    /// Whether no Processor is held by the realtime end: lent away or not yet
    /// arrived. A test's view of the recall the declared bound survives.
    #[cfg(test)]
    pub(super) fn rt_unlent(&mut self) -> bool {
        self.rt.held().is_none()
    }

    /// The events per block the node declares: its [`note_bound`](Self::note_bound)
    /// notes and [`PARAM_EVENTS_PER_ID`](tutti_graph_node::PARAM_EVENTS_PER_ID)
    /// parameter events a parameter in a block of up to `block` frames. The
    /// room is read from the Processor when it is held here and kept across a
    /// recall.
    pub(super) fn event_bound(&mut self, block: MaxBlock) -> std::num::NonZeroU32 {
        if let Some(processor) = self.rt.held() {
            self.event_room = processor.event_input();
        }
        Self::declared_room(self.event_room, self.params.room(), block)
    }

    /// The notes per block the node delivers: the intake's bound, at most the
    /// room of the Processor's input storage. Note-ons past it are cut by the
    /// node and reported as dropped events (no other event is cut by it);
    /// parameter events use the room above it.
    pub(super) fn note_bound(&self) -> u32 {
        Self::notes_room(self.event_room).get()
    }

    /// The notes the intake takes out of an input list of `event_room`.
    fn notes_room(event_room: std::num::NonZeroU32) -> std::num::NonZeroU32 {
        tutti_plugin_types::MIDI_STACK_BOUND.min(event_room)
    }

    /// The event capacity of one chunk: the notes' room plus every param's
    /// events over `block`. Before `prepare` the block is a 1-frame
    /// placeholder, so the room is the minimum a later prepare widens.
    fn declared_room(
        event_room: std::num::NonZeroU32,
        params: usize,
        block: MaxBlock,
    ) -> std::num::NonZeroU32 {
        let notes = Self::notes_room(event_room);
        let params = params.saturating_mul(tutti_graph_node::PARAM_EVENTS_PER_ID.in_block(block));
        notes.saturating_add(u32::try_from(params).unwrap_or(u32::MAX))
    }

    /// Sets the per-chunk wait of an out-of-process fork from the graph's
    /// render mode: armed for an offline graph, disarmed for any other. What
    /// the node's `prepare` does on every prepare, with no guard and whether
    /// or not the Processor is in hand; it is the only writer of the switch,
    /// and the plugin's own render mode ([`Instance::follow_graph_mode`](super::instance::Instance::follow_graph_mode))
    /// is a separate thing.
    pub(super) fn drive_wait(&self, p: &tutti_graph_node::Prepare) {
        if let Some(switch) = &self.wait_switch {
            switch.arm(p.render_mode().is_offline());
        }
    }

    /// Hands the node the switch of its fork's per-chunk wait: the one writer
    /// ([`WaitSwitch`](tutti_plugin_types::WaitSwitch), moved in and not
    /// cloneable), which its `prepare` then drives. Only a served fork's build calls
    /// this, after the node exists (the node is made by `client_over`, which
    /// takes no switch); a node that is not such a fork never gets one, and
    /// nothing about it waits.
    pub fn adopt_wait_switch(&mut self, switch: tutti_plugin_types::WaitSwitch) {
        self.wait_switch = Some(switch);
    }

    /// What the node's `prepare` asks of the plugin: the graph's rate, block
    /// ceiling and callback size recorded as wanted, the Processor retuned live
    /// when it is in hand and follows the graph, else the plugin activated again
    /// at them (on the main thread, to the end; off it, by the instance's next
    /// pump, the nodes silent until then), and the graph's render mode.
    pub(super) fn follow(&mut self, p: &tutti_graph_node::Prepare) {
        self.sample_rate = p.sample_rate();
        let main = MainThreadMarker::new();
        // One lock throughout: a pump on another thread between the want and
        // the tell would reconcile the new ask as well, and the plugin would
        // hear it twice (and `rate_asked` after that pump would reopen the
        // refusal it had just told).
        let inner = Arc::clone(&self.inner);
        {
            let mut instance = inner.lock();
            instance.want(|w| {
                let wanted = tutti_plugin_types::Prepare::new(p.sample_rate(), p.max_block())
                    .with_format(w.format())
                    .with_mode(w.mode());
                p.quantum().map_or(wanted, |q| wanted.with_quantum(q))
            });
            instance.rate_asked();
            if self.retune(&mut instance, p) {
                // The Processor started its pipeline over: the chunk in flight is
                // dropped by the caller, and the rest of a SysEx open in it is cut,
                // as at a reset. Its far end keeps its reassembler's open message
                // across the retune, so a tail taken now would complete the
                // message with a gap.
                self.intake.lost();
            } else if let Err(reason) = instance.reconcile(main, Some(&mut self.rt)) {
                tracing::error!("a plugin refused its rate: {reason}");
            }
        }
        self.inner
            .lock()
            .follow_graph_mode(main, p.render_mode(), Some(&mut self.rt));
    }
}

/// The per-block context handed to the plugin, carrying this block's MIDI,
/// parameter chunk and transport snapshot.
///
/// `transport` is always attached. The decision of *what* to attach happens one
/// level up, in [`TransportFeed::block`], which yields a default snapshot for a
/// plugin whose [`HostGates::transport`] is off — so there is no second
/// format check here. The parameter chunk is always attached too: it carries
/// the changes only, and a Processor that takes parameters through a coarse
/// write (VST2) reads it as well as one that takes curves.
///
/// Named rather than inlined so the shape of the context the node builds is
/// observable without a plugin binary on disk: whether `ctx.transport` is
/// populated at all is precisely what decides if the plugin has a transport
/// to read.
pub(super) fn block_context<'a>(
    midi_events: &'a [UmpAt],
    params: &'a ParameterChanges,
    transport: &'a TransportInfo,
) -> ProcessContext<'a> {
    ProcessContext::new()
        .midi(midi_events)
        .params(params)
        .transport(transport)
}

/// Between blocks: takes a Processor on offer, or hands this one back when
/// the control side recalled it, and says why a block with none has none.
///
/// The handoff's reason is read ([`Rt::away`]) before the one poll, and again after it
/// when it read none (a Processor in hand has no reason until the poll hands it back): a
/// block with no Processor and a [`Recall::Restart`] reason is the plugin's own restart's,
/// any other (a new activation's [`Recall::Rate`], or none: a rebind, the first block, a
/// recall raised after the first read) is an unlent one. A lend the poll finds runs the
/// block, so the block that takes the new Processor is counted in neither; a lend that
/// lands after the poll leaves a silent block the reason it read. Every other block is
/// counted in exactly one counter.
pub(super) fn poll_processor<P: Processor>(
    rt: &mut Rt<P, Recall>,
) -> (Option<&mut P>, Option<Recall>) {
    let before = rt.away();
    let lent = rt.poll(Processor::stop).is_some();
    // A Processor in hand reads no reason: the poll that hands it back is the one that
    // makes the reason readable.
    let away = before.or_else(|| rt.away());
    (if lent { rt.held() } else { None }, away)
}

/// What a block did to the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rendered {
    /// The plugin ran the block; its MIDI-out is in the client's `out`.
    Ran,
    /// No Processor in hand: the block was not rendered; `render_with` counted it.
    NoProcessor,
    /// The Processor failed the block, for this reason.
    Failed(&'static str),
}

/// What a failed block's log says: the reason when the Processor gave a
/// constant one ([`PluginError::Block`]), else that it failed. A reason that is
/// text (`PluginError::Process`) is not logged: the log is a constant.
fn cause_of(error: &PluginError) -> &'static str {
    match error {
        PluginError::Block(why) => why,
        _ => "the plugin failed a block",
    }
}

/// What a block, or the piece of one a chunked Processor is handed, carries
/// beside its MIDI and parameter changes.
pub(super) struct Inputs<'a> {
    /// The transport at the first frame.
    pub(super) transport: &'a TransportInfo,
    /// The transport changes inside, each on a frame from the first.
    pub(super) changes: &'a [TransportChange],
    /// Sequencer context, for a plugin that takes it.
    pub(super) expressive: Option<ExpressiveContext<'a>>,
    /// The render's helper threads, or `None` inside a spread block.
    pub(super) helpers: Option<&'a dyn Helpers>,
}

/// Render one block through the plugin, from `inputs` into `outputs`: the
/// graph's own channel buffers, each `size` frames, through the Processor the
/// node took from its realtime end (`None`: it holds none). A free function so
/// it can take disjoint borrows of the fields on the caller side without a
/// self-borrow conflict. A chunked Processor's node calls it once per piece of
/// a block.
///
/// On anything but [`Rendered::Ran`] `outputs` is untouched: the caller writes
/// the silence.
pub(super) fn render_with<P: Processor, S: Float>(
    processor: Option<&mut P>,
    away: Option<Recall>,
    losses: &LossCounts,
    params: &ParamDelivery,
    midi: &mut MidiEventVec,
    out: &mut ProcessOutput,
    with: Inputs<'_>,
    inputs: &[&[S]],
    outputs: &mut [&mut [S]],
    size: usize,
) -> Rendered {
    // Taken whether or not the plugin runs: a block with no Processor drops
    // its MIDI rather than play it a block late. Sorted, stably: a queue may
    // hold it out of order.
    let mut midi_events = std::mem::take(midi);
    tutti_plugin_types::insertion_sort_by_key(&mut midi_events, |e| e.offset);
    // The block's MIDI as the graph's `(Offset, Ump)`: every offset came from
    // an `Offset` of this block (the node's intake), so the clamp only keeps
    // a stray one inside the block.
    let block = Samples::new(size);
    let timed: ArrayVec<UmpAt, MIDI_STACK_CAPACITY> = midi_events
        .iter()
        .map(|e| (Offset::clamped(e.offset, block), e.ump))
        .collect();
    let Some(processor) = processor else {
        match away {
            Some(Recall::Restart) => losses.restart_silent.add(1),
            Some(Recall::Rate) | None => losses.unlent.add(1),
        }
        return Rendered::NoProcessor;
    };
    out.clear();
    let mut ctx =
        block_context(&timed, params.chunk(), with.transport).transport_changes(with.changes);
    if let Some(expressive) = with.expressive {
        ctx = ctx.expressive(expressive);
    }
    if let Some(helpers) = with.helpers {
        ctx = ctx.helpers(helpers);
    }
    let processed = process_block(processor, inputs, outputs, block, &ctx, out);
    match processed {
        Ok(()) => {
            // A plugin's NaN or infinity would poison every node downstream of it.
            let mut wrote = false;
            for channel in outputs.iter_mut() {
                wrote |= sanitize(channel);
            }
            losses.nonfinite.add(u64::from(wrote));
            Rendered::Ran
        }
        Err(error) => {
            losses.failed.add(1);
            Rendered::Failed(cause_of(&error))
        }
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use tutti_graph_node::{
        Env, ProjectValues, TransportChanges, TransportHistory, TransportPosition,
    };
    use tutti_music::TimeSignature;
    use tutti_music::{BeatsPerBar, MeterChange, MeterMap, NoteValue};
    use tutti_tempo::TempoMap;
    use tutti_timeline::ProjectMeter;
    use tutti_units::Latency;
    use tutti_units::{Beat, Bpm, Frame, SampleRate};

    /// A rolling block of 64 frames at 132 BPM from beat 4, at 48 kHz: 132,
    /// not the 120 the default snapshot carries, so a live read is told
    /// apart from the "nothing" answer.
    fn env() -> Env {
        Env {
            frame: Frame::new(0),
            sample_rate: SampleRate::SR_48K,
            block_len: Samples::new(64),
            transport: TransportPosition::new(true, Bpm::of(132.0), Beat::new(4.0), None),
            changes: TransportChanges::NONE,
            play: tutti_graph_node::PlayClock::ZERO,
        }
    }

    /// The project's tempo map for these blocks: the constant 132 BPM
    /// `env()`'s transport carries, so a block reports the tempo the test's
    /// transport has.
    fn map() -> TempoMap {
        TempoMap::constant(Bpm::of(132.0)).expect("a tempo")
    }

    fn feed() -> TransportFeed {
        TransportFeed::new()
    }

    fn cx(e: &Env) -> Cx<'_> {
        Cx {
            env: e,
            arrival: Latency::ZERO,
            history: TransportHistory::none(),
            project: ProjectValues::NONE,
        }
    }

    fn seven_eight() -> TimeSignature {
        TimeSignature::new(BeatsPerBar::of(7), NoteValue::EIGHTH)
    }

    fn seven_eight_meter() -> ProjectMeter {
        ProjectMeter::new(MeterMap::new([MeterChange::new(
            Beat::new(0.0),
            seven_eight(),
        )]))
    }

    /// The context the node hands the plugin carries the block's transport
    /// from its `Cx`: the only thing that gives `audioMasterGetTime`
    /// something to read. With no meter installed it is 4/4.
    #[test]
    fn the_block_context_carries_the_blocks_transport_and_the_4_4_default_meter() {
        let e = env();
        let mut feed = feed();
        let snapshot = feed
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        let params = ParameterChanges::default();
        let ctx = block_context(&[], &params, &snapshot);
        let delivered = ctx.transport.expect("a transport snapshot");
        assert_eq!(delivered.timing.tempo.get(), 132.0);
        assert!(delivered.state.playing);
        assert_eq!(delivered.position.beat.get(), 4.0);
        assert_eq!(delivered.sample_rate.get(), 48_000.0);
        assert_eq!(
            delivered.timing.signature,
            TimeSignature::new(BeatsPerBar::of(4), NoteValue::QUARTER)
        );
    }

    /// The gate decides delivery (fund.capability#17, transport.model#6): a
    /// block with the transport gate on is handed the `Cx`'s snapshot, and one
    /// with it off the default (stopped, 120 BPM) snapshot, whatever the `Cx`.
    #[test]
    fn a_block_is_sent_only_the_feeds_its_gate_allows() {
        let e = env();
        let mut feed = feed();
        let got = feed
            .block(
                &cx(&e),
                64,
                HostGates::default(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        let default = TransportInfo::new(e.sample_rate);
        assert_eq!(got.timing.tempo.get(), default.timing.tempo.get());
        assert_eq!(got.state.playing, default.state.playing);
        assert_eq!(got.position.beat, default.position.beat);

        let sent = feed
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        assert_ne!(sent.timing.tempo.get(), default.timing.tempo.get());
        assert!(sent.state.playing);
    }

    /// A meter installed through one handle on the feed's cell reaches the
    /// feed the node runs (a host installs through the node's controls), and
    /// the snapshot carries its signature.
    #[test]
    fn a_meter_installed_on_one_clone_reaches_another() {
        let e = env();
        let held = feed();
        let mut running = held.clone();
        held.meter.set_meter(seven_eight_meter());
        let got = running
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        assert_eq!(got.timing.signature, seven_eight());
    }

    /// A fork's feed holds the meter installed when it forked, and nothing
    /// installed on the live node afterwards; its counter starts at zero.
    #[test]
    fn a_fork_has_the_meter_installed_when_it_forked() {
        let e = env();
        let mut live = feed();
        live.meter.set_meter(seven_eight_meter());
        let _ = live
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        let mut fork = live.forked(false);
        live.meter.clear_meter();
        let got = fork
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        assert_eq!(got.timing.signature, seven_eight());
        assert_eq!(got.position.continuous_samples, 0);
    }

    /// The free-running counter is the frames the node rendered, block after
    /// block.
    #[test]
    fn the_counter_counts_the_frames_rendered() {
        let e = env();
        let mut feed = feed();
        let _ = feed
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        let second = feed
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        assert_eq!(second.position.continuous_samples, 64);
    }

    /// An empty block has no frame to read the transport at: the plugin is
    /// handed the last snapshot again, not the stopped default.
    #[test]
    fn an_empty_block_repeats_the_last_snapshot() {
        let e = env();
        let mut feed = feed();
        let _ = feed
            .block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        let empty = feed
            .block(
                &cx(&e),
                0,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default(),
            )
            .0;
        assert_eq!(empty.timing.tempo.get(), 132.0);
        assert!(empty.state.playing);
        assert_eq!(empty.position.continuous_samples, 0);
    }

    /// **A live feed tells the plugin the host clock; an offline fork's
    /// does not.** No clock relates to a render that runs at its own speed,
    /// so `nanoSeconds` must not be claimed there. A live fork keeps it.
    #[test]
    fn only_a_live_feed_carries_the_host_clock() {
        let e = env();
        let mut live = feed();
        assert!(
            live.block(
                &cx(&e),
                64,
                crate::walk_tests::transport_gates(),
                &mut map().view(e.sample_rate),
                &mut TransportWalk::default(),
                &mut tutti_plugin_types::TransportChanges::default()
            )
            .0
            .system_time_ns
            .is_some()
        );
        let mut live_fork = live.forked(false);
        assert!(
            live_fork
                .block(
                    &cx(&e),
                    64,
                    crate::walk_tests::transport_gates(),
                    &mut map().view(e.sample_rate),
                    &mut TransportWalk::default(),
                    &mut tutti_plugin_types::TransportChanges::default()
                )
                .0
                .system_time_ns
                .is_some()
        );
        let mut offline = live.forked(true);
        assert_eq!(
            offline
                .block(
                    &cx(&e),
                    64,
                    crate::walk_tests::transport_gates(),
                    &mut map().view(e.sample_rate),
                    &mut TransportWalk::default(),
                    &mut tutti_plugin_types::TransportChanges::default()
                )
                .0
                .system_time_ns,
            None
        );
    }

    /// The tempo a block reports is the project map's at the playhead, not
    /// the transport's own (`Env`'s 132).
    #[test]
    fn a_block_reports_the_maps_tempo() {
        let e = env();
        let mut live = feed();
        let map = TempoMap::constant(Bpm::of(100.0)).expect("a tempo");
        let (got, _) = live.block(
            &cx(&e),
            64,
            crate::walk_tests::transport_gates(),
            &mut map.view(e.sample_rate),
            &mut TransportWalk::default(),
            &mut tutti_plugin_types::TransportChanges::default(),
        );
        assert_eq!(got.timing.tempo.get(), 100.0);
    }
}

/// `render_with`, over a Processor of the test's own: what a block does to the
/// counters and to the plugin's output, for any format.
#[cfg(test)]
mod render_tests {
    use super::*;
    use tutti_buffers::Float;
    use tutti_plugin_types::{PluginError, PluginIo, PluginResult, WireMidi};
    use tutti_rt::Handoff;
    use tutti_ump::Ump;

    /// A Processor that fails every block it is told to, and emits one MIDI
    /// event in each block it is told to.
    struct Scripted {
        fail: bool,
        emit: bool,
    }

    impl Processor for Scripted {
        fn event_input(&self) -> std::num::NonZeroU32 {
            tutti_plugin_types::MIDI_STACK_BOUND
        }

        fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
            if self.fail {
                return Err(PluginError::Block("scripted failure"));
            }
            if self.emit {
                io.out.emit_midi([WireMidi {
                    offset: 3,
                    ump: Ump([0x2090_3C40, 0, 0, 0]),
                }]);
                self.emit = false;
            }
            Ok(())
        }

        fn stop(&mut self) {}

        fn reset(&mut self) {}
    }

    /// One block of 8 frames through `render_with`, the rest of its arguments at
    /// their quiet values.
    fn block(
        rt: &mut Rt<Scripted, Recall>,
        losses: &LossCounts,
        out: &mut ProcessOutput,
    ) -> Rendered {
        let params = ParamDelivery::closed([], Arc::default());
        let mut midi = MidiEventVec::new();
        let mut channel = [0.0f32; 8];
        let (processor, away) = poll_processor(rt);
        render_with(
            processor,
            away,
            losses,
            &params,
            &mut midi,
            out,
            Inputs {
                transport: &TransportInfo::new(SampleRate::SR_48K),
                changes: &[],
                expressive: None,
                helpers: None,
            },
            &[],
            &mut [&mut channel[..]],
            8,
        )
    }

    /// **A block the Processor fails is counted as failed, and a block with no
    /// Processor as unlent, each apart from the other**; the caller renders
    /// silence for both. A failure does not take the Processor away: the next
    /// block runs.
    #[test]
    fn a_failed_block_is_counted_apart_from_an_unlent_one() {
        let losses = LossCounts::default();
        let mut out = ProcessOutput::default();
        let (mut hand, mut rt) = tutti_rt::handoff_with_reason::<Scripted, Recall>();
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::NoProcessor);
        assert_eq!(losses.unlent.get(), 1, "unlent");
        assert_eq!(losses.failed.get(), 0, "failed");

        assert!(
            hand.lend(Scripted {
                fail: true,
                emit: false
            })
            .is_ok()
        );
        assert_eq!(
            block(&mut rt, &losses, &mut out),
            Rendered::Failed("scripted failure"),
            "the Processor's constant reason is the logged cause"
        );
        assert_eq!(losses.unlent.get(), 1, "unlent");
        assert_eq!(losses.failed.get(), 1, "failed");

        rt.held().expect("still in hand").fail = false;
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::Ran);
        assert_eq!(losses.failed.get(), 1, "failed, once");
    }

    /// **A block with no Processor lands in the one count its cause names**:
    /// a restart's in `restart_silent`, any other in `unlent`.
    #[test]
    fn a_block_with_no_processor_is_counted_once_where_its_cause_says() {
        let mut out = ProcessOutput::default();
        let params = ParamDelivery::closed([], Arc::default());
        for (away, restart_silent, unlent) in [
            (Some(Recall::Restart), 1, 0),
            (Some(Recall::Rate), 0, 1),
            (None, 0, 1),
        ] {
            let losses = LossCounts::default();
            let mut midi = MidiEventVec::new();
            let rendered = render_with::<Scripted, f32>(
                None,
                away,
                &losses,
                &params,
                &mut midi,
                &mut out,
                Inputs {
                    transport: &TransportInfo::new(SampleRate::SR_48K),
                    changes: &[],
                    expressive: None,
                    helpers: None,
                },
                &[],
                &mut [],
                8,
            );
            assert_eq!(rendered, Rendered::NoProcessor);
            assert_eq!(losses.restart_silent.get(), restart_silent, "{away:?}");
            assert_eq!(losses.unlent.get(), unlent, "{away:?}");
        }
    }

    fn scripted() -> Scripted {
        Scripted {
            fail: false,
            emit: false,
        }
    }

    /// A handoff whose Processor ran a block and was then recalled for a restart.
    fn recalled_for_restart(
        losses: &LossCounts,
        out: &mut ProcessOutput,
    ) -> (Handoff<Scripted, Recall>, Rt<Scripted, Recall>) {
        let (mut hand, mut rt) = tutti_rt::handoff_with_reason::<Scripted, Recall>();
        assert!(hand.lend(scripted()).is_ok());
        assert_eq!(block(&mut rt, losses, out), Rendered::Ran);
        assert!(hand.recall(Recall::Restart).is_none(), "on the audio end");
        (hand, rt)
    }

    /// **A restart's silent blocks are counted `restart_silent` up to the last one, and
    /// the block that takes the Processor again is counted in neither counter**: the
    /// recall's reason holds until the lend.
    ///
    /// Spec: tutti.life.restart#2, tutti.life.counter#1, tutti.fund.counter#5
    #[test]
    fn a_restarts_silent_blocks_are_counted_restart_silent_to_the_last_one() {
        let losses = LossCounts::default();
        let mut out = ProcessOutput::default();
        let (mut hand, mut rt) = recalled_for_restart(&losses, &mut out);
        for silent in 1..=3 {
            assert_eq!(block(&mut rt, &losses, &mut out), Rendered::NoProcessor);
            assert_eq!(losses.restart_silent.get(), silent, "restart_silent");
            if silent == 1 {
                assert!(hand.take().is_some(), "the Processor came back");
            }
        }
        assert_eq!(losses.unlent.get(), 0, "unlent");
        assert!(hand.lend(scripted()).is_ok());
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::Ran);
        assert_eq!(
            losses.restart_silent.get(),
            3,
            "the lend's block counts none"
        );
        assert_eq!(losses.unlent.get(), 0, "unlent");
    }

    /// **A restart relabelled as a new activation counts its silent blocks as unlent**:
    /// the node counts the reason in the handoff, not one it saw earlier.
    ///
    /// Spec: tutti.life.restart#1, tutti.life.counter#1
    #[test]
    fn a_restart_relabelled_a_rate_change_counts_unlent_blocks() {
        let losses = LossCounts::default();
        let mut out = ProcessOutput::default();
        let (mut hand, mut rt) = recalled_for_restart(&losses, &mut out);
        hand.relabel(Recall::Rate);
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::NoProcessor);
        assert_eq!(losses.unlent.get(), 1, "unlent");
        assert_eq!(losses.restart_silent.get(), 0, "restart_silent");
    }

    /// **The plugin's MIDI out is what it emitted in this block**: the block
    /// after an emitting one reads none of it, because `out` is cleared at the
    /// head of every block.
    #[test]
    fn a_blocks_midi_out_is_what_the_plugin_emitted_in_it() {
        let losses = LossCounts::default();
        let mut out = ProcessOutput::default();
        let (mut hand, mut rt) = tutti_rt::handoff_with_reason::<Scripted, Recall>();
        assert!(
            hand.lend(Scripted {
                fail: false,
                emit: true
            })
            .is_ok()
        );
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::Ran);
        assert_eq!(out.midi_events.len(), 1);
        assert_eq!(out.midi_events[0].offset, 3);
        assert_eq!(block(&mut rt, &losses, &mut out), Rendered::Ran);
        assert!(
            out.midi_events.is_empty(),
            "last block's MIDI is not this one's"
        );
    }
}

/// A plugin that emits a non-finite sample does not reach the graph with it.
#[cfg(test)]
mod sanitize_tests {
    use super::*;
    use tutti_buffers::{ByWidth, Float};
    use tutti_plugin_types::PluginIo;
    use tutti_plugin_types::PluginResult;

    /// Writes NaN, +inf and -inf among finite samples to its first output channel.
    struct Poisoned;

    impl Processor for Poisoned {
        fn event_input(&self) -> std::num::NonZeroU32 {
            tutti_plugin_types::MIDI_STACK_BOUND
        }

        fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
            let ByWidth::F32(buffer) = io.buffer.by_width() else {
                unreachable!("the graph is f32");
            };
            buffer
                .output()
                .plane_mut(0)
                .samples_mut()
                .copy_from_slice(&[0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
            Ok(())
        }

        fn stop(&mut self) {}

        fn reset(&mut self) {}
    }

    /// **The in-process path zeroes NaN and both infinities of a block the
    /// plugin rendered and keeps its finite samples**, as the plugin server does
    /// before a block leaves its process, and counts the block once, however
    /// many samples were bad.
    #[test]
    fn an_in_process_plugins_non_finite_output_is_zeroed_finite_output_kept_and_the_block_counted()
    {
        let losses = LossCounts::default();
        let params = ParamDelivery::closed([], Arc::default());
        let mut midi = MidiEventVec::new();
        let mut out = ProcessOutput::default();
        let mut channel = [1.0f32; 4];
        let (mut hand, mut rt) = tutti_rt::handoff_with_reason::<Poisoned, Recall>();
        assert!(hand.lend(Poisoned).is_ok());
        let rendered = render_with(
            rt.poll(Processor::stop),
            None,
            &losses,
            &params,
            &mut midi,
            &mut out,
            Inputs {
                transport: &TransportInfo::new(SampleRate::SR_48K),
                changes: &[],
                expressive: None,
                helpers: None,
            },
            &[],
            &mut [&mut channel[..]],
            4,
        );
        assert_eq!(rendered, Rendered::Ran);
        assert_eq!(channel, [0.5, 0.0, 0.0, 0.0]);
        assert_eq!(losses.nonfinite.get(), 1, "one block, three bad samples");
    }
}

#[cfg(test)]
mod declared_buses {
    use super::*;
    use tutti_graph_node::BusRole;
    use tutti_plugin_types::MAX_BLOCK_CHANNELS;
    use tutti_plugin_types::{ChannelTopology, Speaker};

    fn width(n: u16) -> ChannelLayout {
        ChannelLayout::from(n)
    }

    fn stereo() -> ChannelTopology {
        ChannelTopology::new([Speaker::FrontLeft, Speaker::FrontRight]).unwrap()
    }

    /// A plugin's buses are the node's, in order, each with the plugin's role
    /// and placement: a stereo main, a mono sidechain and an aux. A bus
    /// without a placement (or with one that disagrees with its width) is
    /// `Unassigned`, and the shape's ports are every channel.
    #[test]
    fn a_plugins_buses_are_the_nodes_in_order_placed_and_with_their_roles() {
        let loaded = PluginWiring {
            inputs: vec![
                PluginBus::new(width(2), BusRole::Main).placed(stereo()),
                PluginBus::new(width(1), BusRole::Sidechain),
                // Declares two speakers for a three-channel bus.
                PluginBus::new(width(3), BusRole::Aux).placed(stereo()),
            ],
            outputs: vec![PluginBus::main(width(2)).placed(stereo())],
            ..PluginWiring::default()
        };
        let shape = Declared::of(&loaded).unwrap().ports;
        assert_eq!(shape.audio_in(), width(6));
        let ins: Vec<_> = shape
            .buses_in()
            .iter()
            .map(|b| (b.role, b.topology.positions().unwrap().to_vec()))
            .collect();
        assert_eq!(
            ins,
            [
                (BusRole::Main, vec![Speaker::FrontLeft, Speaker::FrontRight]),
                (BusRole::Sidechain, vec![Speaker::Unassigned]),
                (BusRole::Aux, vec![Speaker::Unassigned; 3]),
            ]
        );
        assert_eq!(shape.buses_in().first_port(2), Some(3));
        assert_eq!(
            shape
                .buses_out()
                .get(0)
                .unwrap()
                .topology
                .positions()
                .unwrap(),
            &[Speaker::FrontLeft, Speaker::FrontRight]
        );
    }

    /// A plugin with no bus list has no buses; one with more than the node
    /// holds keeps the first ones and every channel as a port.
    #[test]
    fn what_does_not_fit_stays_a_port() {
        let none = Declared::of(&PluginWiring::default()).unwrap().ports;
        assert!(none.buses_in().is_empty() && none.buses_out().is_empty());

        let many = PluginWiring {
            inputs: vec![PluginBus::main(width(1)); 5],
            outputs: vec![PluginBus::main(width(2)); 5],
            ..PluginWiring::default()
        };
        let shape = Declared::of(&many).unwrap().ports;
        assert_eq!(shape.audio_in(), width(5));
        assert_eq!(shape.buses_in().len(), tutti_graph_node::MAX_BUSES);
        assert_eq!(shape.audio_out(), width(10));
        assert_eq!(shape.buses_out().len(), tutti_graph_node::MAX_BUSES);
    }

    /// **A plugin wider than a block serves is refused by name, never narrowed.**
    /// A direction past `MAX_BLOCK_CHANNELS` over all its buses has no node;
    /// the widest out-of-process plugin has one.
    #[test]
    fn a_plugin_wider_than_a_block_is_refused_by_name() {
        let max = MAX_BLOCK_CHANNELS;
        let wiring = |inputs: &[usize], outputs: &[usize]| PluginWiring {
            inputs: inputs
                .iter()
                .map(|&n| PluginBus::main(width(n as u16)))
                .collect(),
            outputs: outputs
                .iter()
                .map(|&n| PluginBus::main(width(n as u16)))
                .collect(),
            ..PluginWiring::default()
        };
        assert!(Declared::of(&wiring(&[max], &[max])).is_ok());
        assert_eq!(
            Declared::of(&wiring(&[8, 9], &[2])).unwrap_err(),
            PluginTooWide {
                direction: "input",
                channels: max + 1
            }
        );
        assert_eq!(
            Declared::of(&wiring(&[2], &[max, 1])).unwrap_err(),
            PluginTooWide {
                direction: "output",
                channels: max + 1
            }
        );
    }

    /// A plugin with a bypass of its own gives its node a shape that declares
    /// it, so the executor leaves the node running in `Bypassed`; a plugin
    /// without one keeps the executor's bypass.
    #[test]
    fn only_a_plugin_with_its_own_bypass_declares_one() {
        let with = PluginWiring {
            own_bypass: Some(tutti_plugin_types::OwnBypass::Property),
            ..PluginWiring::default()
        };
        assert!(
            Declared::of(&with)
                .expect("a plugin of a few channels")
                .ports
                .own_bypass
        );
        assert!(
            !Declared::of(&PluginWiring::default())
                .expect("an empty plugin")
                .ports
                .own_bypass
        );
    }
}

/// The cut of one block's notes past `InProcessClient::note_bound`: the node's
/// own, reported to the graph as dropped events and not as the plugin's loss.
/// [`admits`](Self::admits) refuses only note-ons: every other packet (a
/// note-off, a controller, a SysEx7 packet of a multi-packet message) is
/// admitted, so a cut packet is never part of a message. A packet admitted
/// into a full chunk list is lost there, through the list's cap and
/// `push_displacing`, and the intake marks a refused SysEx group skipping.
pub(super) struct NoteCut {
    left: u32,
    cut: u64,
}

impl NoteCut {
    pub(super) fn new(bound: u32) -> Self {
        Self {
            left: bound,
            cut: 0,
        }
    }

    /// Whether `ump` is delivered; a refused one is counted in [`cut`](Self::cut).
    pub(super) fn admits(&mut self, ump: &tutti_ump::Ump) -> bool {
        if !matches!(ump.note_key_event(), Some(tutti_ump::NoteKeyEvent::On(_))) {
            return true;
        }
        match self.left.checked_sub(1) {
            Some(left) => {
                self.left = left;
                true
            }
            None => {
                self.cut += 1;
                false
            }
        }
    }

    /// The events refused so far.
    pub(super) fn cut(&self) -> u64 {
        self.cut
    }
}

#[cfg(test)]
mod note_cut_tests {
    use super::NoteCut;
    use tutti_ump::{
        CCNumber, ControlValue, Message, MidiChannel, NoteNumber, NoteVelocity, U7, Voice2,
    };

    fn ump(voice: Voice2) -> tutti_ump::Ump {
        tutti_ump::Ump::from(Message::midi2(MidiChannel::of(1), voice))
    }

    /// **A note-off is admitted at any count and only note-ons spend the
    /// bound.** Of two note-ons' room, the first two of four are admitted, every
    /// note-off is, and the cut counts exactly the two note-ons refused.
    #[test]
    fn a_note_off_is_admitted_after_the_bound_and_the_cut_counts_the_refused_note_ons() {
        let key = NoteNumber::of(60);
        let on = ump(Voice2::note_on(key, NoteVelocity::from(U7::of(100))));
        let off = ump(Voice2::note_off(key, NoteVelocity::from(U7::of(0))));
        let mut cut = NoteCut::new(2);
        let admitted: Vec<bool> = [on, off, on, on, off, on]
            .iter()
            .map(|u| cut.admits(u))
            .collect();
        assert_eq!(admitted, [true, true, true, false, true, false]);
        assert_eq!(cut.cut(), 2, "the note-ons refused");
    }

    /// **Every controller is admitted after the bound is spent and none is
    /// counted.** With no room left, All Notes Off, All Sound Off and the Mod
    /// Wheel are admitted; the loss path for them is the chunk's list.
    #[test]
    fn a_controller_is_admitted_after_the_bound_and_none_is_counted() {
        let cc = |n: CCNumber| ump(Voice2::control_change(n, ControlValue::MAX));
        let mut cut = NoteCut::new(0);
        assert!(cut.admits(&cc(CCNumber::ALL_NOTES_OFF)));
        assert!(cut.admits(&cc(CCNumber::ALL_SOUND_OFF)));
        assert!(cut.admits(&cc(CCNumber::MOD_WHEEL)));
        assert_eq!(cut.cut(), 0);
    }

    /// **The cut never refuses a SysEx7 packet, so no message is cut by it.**
    /// With room for one note-on, a Start and a Continue are admitted and the
    /// second note-on is refused; the cut counts the note-on alone.
    #[test]
    fn a_sysex_packet_is_admitted_after_the_bound_and_only_the_note_on_is_counted() {
        use tutti_ump::{MidiGroup, Sysex7Packets, Sysex7Payload};
        let on = |k| {
            ump(Voice2::note_on(
                NoteNumber::of(k),
                NoteVelocity::from(U7::of(100)),
            ))
        };
        let payload: Vec<u8> = (0..14).collect();
        let packets: Vec<tutti_ump::Ump> = Sysex7Packets::from_payload(
            MidiGroup::FIRST,
            Sysex7Payload::try_from(&payload[..]).expect("7-bit bytes"),
        )
        .collect();
        assert!(packets.len() >= 3, "a Start, a Continue and an End");
        let mut cut = NoteCut::new(1);
        assert!(cut.admits(&on(60)));
        assert!(cut.admits(&packets[0]), "Start");
        assert!(cut.admits(&packets[1]), "Continue");
        assert!(!cut.admits(&on(61)));
        assert_eq!(cut.cut(), 1, "the note-on alone");
    }

    /// **A Start and a Continue the chunk's list refuses mark the group
    /// skipping**, so the End that follows does not reach the reassembler.
    #[test]
    fn a_sysex_group_whose_packets_overflow_the_list_is_skipped_to_its_end() {
        use tutti_plugin_types::{MIDI_STACK_CAPACITY, MidiEventVec, MidiIntake, WireMidi};
        use tutti_ump::{MidiGroup, Sysex7Packets, Sysex7Payload};
        let payload: Vec<u8> = (0..14).collect();
        let packets: Vec<WireMidi> = Sysex7Packets::from_payload(
            MidiGroup::FIRST,
            Sysex7Payload::try_from(&payload[..]).expect("7-bit bytes"),
        )
        .map(|ump| WireMidi { offset: 0, ump })
        .collect();
        let (last, rest) = packets.split_last().expect("packets");
        let mut intake = MidiIntake::default();
        let mut list = MidiEventVec::new();
        let note = WireMidi {
            offset: 0,
            ump: ump(Voice2::note_on(
                NoteNumber::of(60),
                NoteVelocity::from(U7::of(100)),
            )),
        };
        let mut cut = NoteCut::new(u32::MAX);
        for _ in 0..MIDI_STACK_CAPACITY {
            assert!(cut.admits(&note.ump));
            assert_eq!(intake.push_displacing(&mut list, note), 0);
        }
        for p in rest {
            assert!(cut.admits(&p.ump));
            assert_eq!(intake.push_displacing(&mut list, *p), 1, "refused, counted");
        }
        assert_eq!(list.len(), MIDI_STACK_CAPACITY, "no packet of the message");
        // The next chunk has room, and the End still does not reach it.
        intake.new_chunk();
        let mut next = MidiEventVec::new();
        assert!(cut.admits(&last.ump));
        assert_eq!(intake.push_displacing(&mut next, *last), 1, "End skipped");
        assert!(next.is_empty());
    }
}
