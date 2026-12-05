//! [`Graph`]: a `tutti-graph` [`Editor`], the nodes inserted through it, the
//! event feeds into them, the replacements waiting on a re-prepare, and — until
//! an engine or a test takes it — the [`Executor`] it sends to.
//!
//! What each method does to the editor:
//!
//! | `Graph` | the editor |
//! |---|---|
//! | `add` | `Editor::insert` of the node's own [`IntoNode`] at a [`NodeKey`] minted by `NodeKey::fresh`, its controls, params and upkeep kept, its cells adopted |
//! | `set_source`, `set_sources`, `add_source`, `remove_source`, the `output` forms | written through the editor's `connect_edge` and `disconnect_edge` (a port holds a set of sources, which the graph sums) |
//! | `replace` | `Editor::replace` with the [`Replacement`]'s [`Fade`]: a plain swap when there is nothing to fade from or the fade is zero, a refusal for a fade over another shape; parked while the graph re-prepares |
//! | `node_latency`, `node_tail`, `node_inputs`, `node_outputs` | the editor's [`Shapes`](tutti_graph::Shapes) |
//! | `set_feed`, `move_feeds` | the union of every feeder's sources, written as a sink's event edges beside the host's own |
//! | `refresh_node_latency` | `Editor::set_latency` |
//! | `add_plugin`, `replace_plugin` | the bound `PluginClient` itself, a node with its own fork source |
//!
//! The commit is the [`Session`](crate::Session)'s: it publishes the plan's
//! compensation with it.
//!
//! # Where the audio side lives
//!
//! `Editor::new` builds the pair. The executor stays here ("local") until
//! the session builder hands it to an engine. While it is local, a commit is
//! applied at once on this thread and its box collected, so a graph still
//! being built never meets back-pressure.
//!
//! # A param write lands on the next block, never at once
//!
//! There is no control-side copy of a node for a setting to land on at once.
//! A write (`Session::set` on a [`ParamTarget`](crate::ParamTarget)) goes into
//! the node's own `Param` cell, and the node reads it at the start of the
//! executor's next block: one block later, on every graph.

use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use tutti_buffers::Float;

#[cfg(feature = "export")]
use crate::fork::PendingExport;

use tutti_buffers::ChannelLayout;
use tutti_buffers::MaxBlock;
use tutti_graph::Compensation;
#[cfg(feature = "device")]
use tutti_graph::CompileError;
use tutti_graph::{BusOutputPort, Buses, EdgeFade, EdgeGain, FeedbackFrom, NodeBus};
use tutti_graph::{
    CommitError, EdgeGainError, Editor, EventEdge, EventInputPort, EventOutputPort, Executor, Fade,
    IntoNode, MeterReader, Prepare, RenderMode,
};
use tutti_graph::{
    Edge as RawEdge, EdgeId, InputPort as RawIn, NodeKey, OutputPort as RawOut, PortSource,
};
use tutti_graph::{ErasedPublished, ErasedSetting};
#[cfg(feature = "midi")]
use tutti_graph::{EventCapacity, EventInletNode, EventInletWriter};
#[cfg(feature = "capture")]
use tutti_graph::{InletNode, InletRing};
#[cfg(feature = "plugin")]
use tutti_graph::{LatencyError, TailError};
use tutti_graph::{MeterId, MeterSpec, MissingSource, NotEditable, TapId};
use tutti_graph::{NodeParts, ParamSet};
use tutti_rt::Mint;
use tutti_rt::{Adopt, Collector, Exclusive};
#[cfg(feature = "plugin")]
use tutti_units::Latency;
use tutti_units::{Gain, PlayReading, SampleRate};
use tutti_units::{Samples, Tail};

mod observe;
mod phases;
mod wiring;

pub use observe::{MainOutputReader, Meters, NotReopened, Reopened, Taps};
pub(crate) use wiring::Pending;

#[cfg(feature = "capture")]
use crate::InletError;
use crate::key::{
    BusEnd, BusInputPort, BusWire, Disconnection, Fanin, InEnd, Inlet, MainSink, Outlet, Removal,
    SetSources, Wire,
};
use crate::value::{GainTarget, GainTargetError, Outgoing, Redeclared, ValueTable, Write};
use crate::{
    ChannelEdge, ConnectError, Connection, DeclarationError, InputPort, Key, NoSuchNode,
    OutputPort, RemoveError, SetRateError,
};

/// The largest block a device's graph is prepared for.
///
/// A device block longer than this is rendered by `tutti_engine::Engine` as
/// consecutive graph blocks of at most this many frames, so it bounds the
/// arena, not the device. 1024 frames covers every buffer size a DAW offers
/// by default.
pub const LIVE_MAX_BLOCK: MaxBlock = MaxBlock::of(Samples::new(1024));

/// A node to swap in at a key, and the fade it swaps in over:
/// [`Graph::replace`]'s argument, and `Graph::replace_plugin`'s (feature
/// `plugin`) with a `Box<PluginClient>`.
///
/// The fade is [`DECLICK`](tutti_graph::DECLICK) along the default
/// [`FadeLaw`](tutti_graph::FadeLaw), at the graph's rate when the swap is made, unless
/// [`fade`](Self::fade) sets one.
#[derive(Clone, Debug)]
pub struct Replacement<N> {
    incoming: N,
    fade: Option<Fade>,
}

impl<N> Replacement<N> {
    /// `incoming` over the graph's declick fade.
    #[must_use]
    pub fn new(incoming: N) -> Self {
        Self {
            incoming,
            fade: None,
        }
    }

    /// Swaps over `fade` instead of the declick: its length in frames and its
    /// law. A zero length is a plain swap at the next block.
    #[must_use]
    pub fn fade(mut self, fade: Fade) -> Self {
        self.fade = Some(fade);
        self
    }
}

/// Why [`Graph::replace`] took nothing. The incoming node was dropped.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ReplaceRefused {
    /// The graph is poisoned (a re-prepare failed with its units out); the
    /// cause is the editor's.
    #[error("the graph is poisoned ({0}); build a new one")]
    Poisoned(String),
    /// The node is not in the graph.
    #[error("{0:?} is not in the graph")]
    NoSuchNode(NodeKey),
    /// The graph is between the two commits of a re-prepare: the swap waits for
    /// the next patch, which tries again.
    #[error("the graph is re-preparing; swap again after an update")]
    Busy,
    /// The incoming node's shape differs from the running node's, and the
    /// [`Replacement`] asked for a fade: a crossfade needs the same ports,
    /// buses and latency. Nothing changed and the incoming node was dropped.
    /// A caller who accepts the cut passes a zero-length [`Fade`]
    /// ([`Replacement::fade`]).
    #[error(
        "{node:?} cannot fade to a node of another shape; replace it with a zero-length fade to cut"
    )]
    ShapeChanged {
        /// The node.
        node: NodeKey,
        /// The running node's shape.
        running: Box<tutti_graph::Shape>,
        /// The incoming node's shape.
        incoming: Box<tutti_graph::Shape>,
    },
}

impl From<tutti_graph::ReplaceError> for ReplaceRefused {
    fn from(error: tutti_graph::ReplaceError) -> Self {
        use tutti_graph::ReplaceError;
        match error {
            ReplaceError::NoSuchNode { node } => Self::NoSuchNode(node),
            ReplaceError::FadeShape {
                node,
                running,
                incoming,
            } => Self::ShapeChanged {
                node,
                running,
                incoming,
            },
            ReplaceError::NotEditable(NotEditable::Poisoned { cause }) => Self::Poisoned(cause),
            ReplaceError::NotEditable(NotEditable::Repreparing) => Self::Busy,
        }
    }
}

/// Why a swap made now took nothing: the graph is re-preparing and hands the
/// incoming value back, or the call is refused for good.
pub(crate) enum SwapRefused<U> {
    /// A sample-rate or block-size change is between its two commits.
    Busy(U),
    Failed(ReplaceRefused),
}

impl<U> From<ReplaceRefused> for SwapRefused<U> {
    fn from(refused: ReplaceRefused) -> Self {
        Self::Failed(refused)
    }
}

/// Who feeds a sink's event input 0 through [`Graph::set_feed`]. Each feeder
/// owns its own entry, so feeders never overwrite each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Feeder {
    /// A clip the session's sequencer plays.
    Sequencer,
    /// A live input the session made.
    LiveInput,
    /// The session's MIDI route rules.
    Routes,
    /// The timed queue of an instrument's handle
    /// (an `InstrumentDecl`, feature `midi`).
    Instrument,
    /// A host's declarations.
    Declared,
    /// The session's MIDI clock, which feeds every output port
    /// (`open_midi_output`, feature `midi-hardware`).
    Clock,
}

/// One node's handle. Its params by address are the value table's.
struct Entry {
    /// What the node's [`NodeParts`] said of it, kept for the node's life: a
    /// removal or a swap moves its controls to the graph's retiring list,
    /// dropped once the outgoing node has left the render, so a handle whose
    /// last drop releases something (a voice's stream) holds it while the node
    /// still renders. `None` for a node placed without [`add`](Graph::add) (a bound plugin). Read
    /// by [`Graph::controls`] and [`Graph::reclaim`].
    controls: Option<Held>,
}

/// What a node's parts said of it ([`NodeParts`]): its controls, its params
/// by address, its published values and what frees what its cells retired,
/// with the type that made them. A swap that is refused when it lands addresses them again to give
/// the outgoing node its values back.
struct Held {
    controls: Box<dyn Any + Send>,
    /// The node's type: the owner its params are addressed under.
    owner: std::any::TypeId,
    params: Option<ParamSet>,
    /// Run by [`Graph::reclaim`] on every tick, for the node's upkeep beyond
    /// freeing ([`NodeParts::reclaimer`]).
    reclaimer: Option<Box<dyn tutti_rt::Reclaim + Send>>,
    /// Registered as the node's slots, each under its kind: an entry of a kind
    /// the session does not address has no slot.
    published: Vec<ErasedPublished>,
    /// Registered as the node's slots, each under its kind.
    settings: Vec<ErasedSetting>,
}

impl Held {
    /// Registers the params and the slots under `node`, each seeded from
    /// `outgoing`, the slots but those `redeclared` names.
    fn provide(
        &self,
        values: &ValueTable,
        node: NodeKey,
        outgoing: &Outgoing,
        redeclared: &Redeclared,
    ) {
        if let Some(set) = &self.params {
            values.address(node, self.owner, set.clone(), outgoing);
        }
        values.provide_node(node, &self.published, &self.settings, outgoing, redeclared);
    }
}

/// What the session keeps of a node it split: what its parts handed back beside the unit.
pub(crate) struct Kept<C> {
    controls: C,
    params: Option<ParamSet>,
    /// The node's unpublished cells, adopted where the node is addressed.
    cells: Option<Box<dyn tutti_rt::Adopt + Send>>,
    reclaimer: Option<Box<dyn tutti_rt::Reclaim + Send>>,
    published: Vec<ErasedPublished>,
    /// The published cells the node owns, adopted with `cells`.
    adopted: Vec<std::sync::Arc<dyn tutti_rt::Adopt + Send + Sync>>,
    settings: Vec<ErasedSetting>,
}

/// What a swap does with a fade over a node that does not fit the running
/// one's shape.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OnShape {
    /// Refuse it ([`ReplaceRefused::ShapeChanged`]): what a caller's
    /// [`replace`](Graph::replace) gets.
    Refuse,
    /// Fade where the shape fits and cut where it does not: what the
    /// session's own swaps (a plugin reloaded, rebuilt for new ports, one
    /// that came back) get.
    #[cfg(feature = "plugin")]
    Cut,
}

/// What the controls under a key were when a replacement parked: the
/// outgoing node's, or the incoming one an earlier parked replacement put
/// there (`None`: a node with no controls), with the params they were
/// addressed as.
struct Stash {
    controls: Option<Held>,
    params: Outgoing,
}

/// A node waiting to be swapped in, its type erased.
trait ErasedSwap<F: Float>: Send {
    /// Swap it in under `node`.
    fn swap(
        self: Box<Self>,
        graph: &mut Graph<F>,
        node: NodeKey,
        fade: Option<Fade>,
    ) -> Result<(), SwapRefused<Box<dyn ErasedSwap<F>>>>;
}

/// A node split into its unit and its controls, the unit as the
/// [`IntoNode`] a swap places: the controls were addressed under the key
/// when the swap parked, and the node still names its own type's kind.
struct Unit<N, F: Float> {
    parts: NodeParts<(), F>,
    node: std::marker::PhantomData<fn() -> N>,
}

impl<N: IntoNode<F>, F: Float> IntoNode<F> for Unit<N, F> {
    type Controls = ();

    fn into_parts(self) -> NodeParts<(), F> {
        self.parts
    }

    fn kind() -> &'static str {
        N::kind()
    }
}

/// A node's unit waiting to be swapped in; its controls are already under
/// the key.
struct Swap<N, F: Float>(Unit<N, F>);

impl<F: Float, N> ErasedSwap<F> for Swap<N, F>
where
    N: IntoNode<F, Controls: Send + 'static> + Send + 'static,
{
    fn swap(
        self: Box<Self>,
        graph: &mut Graph<F>,
        node: NodeKey,
        fade: Option<Fade>,
    ) -> Result<(), SwapRefused<Box<dyn ErasedSwap<F>>>> {
        match graph.place_unit(node, self.0, fade, OnShape::Refuse) {
            Ok(()) => {
                graph.drop_plugin_record(node);
                Ok(())
            }
            Err(SwapRefused::Busy(unit)) => Err(SwapRefused::Busy(Box::new(Swap(unit)))),
            Err(SwapRefused::Failed(refused)) => Err(SwapRefused::Failed(refused)),
        }
    }
}

#[cfg(feature = "plugin")]
struct PluginSwap(Box<tutti_plugin::PluginClient>);

#[cfg(feature = "plugin")]
impl ErasedSwap<f32> for PluginSwap {
    fn swap(
        self: Box<Self>,
        graph: &mut Graph,
        node: NodeKey,
        fade: Option<Fade>,
    ) -> Result<(), SwapRefused<Box<dyn ErasedSwap<f32>>>> {
        match graph.replace_plugin_now(node, self.0, fade) {
            Ok(()) => Ok(()),
            Err(SwapRefused::Busy(c)) => Err(SwapRefused::Busy(Box::new(PluginSwap(c)))),
            Err(SwapRefused::Failed(refused)) => Err(SwapRefused::Failed(refused)),
        }
    }
}

/// A replacement parked while the graph re-prepares.
struct Parked<F: Float> {
    node: NodeKey,
    swap: Box<dyn ErasedSwap<F>>,
    fade: Option<Fade>,
    /// What the key's controls were when it parked, `None` for a plugin
    /// swap, which leaves them alone until it lands.
    stash: Option<Stash>,
}

impl<F: Float> std::fmt::Debug for Parked<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parked")
            .field("node", &self.node)
            .field("fade", &self.fade)
            .finish_non_exhaustive()
    }
}

/// What a parked replacement came to on a retry.
pub(crate) enum Retried {
    Landed {
        node: NodeKey,
    },
    Failed {
        node: NodeKey,
        refused: ReplaceRefused,
    },
}

/// The engine's output folds and the device it renders into.
struct Placed<F: Float> {
    control: tutti_engine::OutputControl<F>,
    device: ChannelLayout,
}

/// The editable audio graph. See the module docs.
///
/// Every method runs on the control side, never on the audio thread; they
/// may allocate. Edits mark the graph edited, and the session's next
/// [`update`](crate::Session::update) commits them, all at once.
///
/// # Why opaque
///
/// Every method is named in graph terms (add a node, connect two ports,
/// replace a node under a fade) and takes a node as `impl Into<NodeKey>` and
/// ports as [`OutputPort`] and [`InputPort`], never a runtime type. There is no access to the
/// `Editor`: the edit/commit boundary stays visible.
pub struct Graph<F: Float = f32> {
    editor: Editor<F>,
    /// The executor, while this side still holds it: from `Editor::new` until
    /// the engine takes it.
    local: Option<Box<Executor<F>>>,
    nodes: BTreeMap<NodeKey, Entry>,
    /// What each node's params are written through: the session's value
    /// table, which the session's `Values` share.
    values: Arc<ValueTable>,
    /// The refusal reported last, until a commit is sent: a spec that keeps
    /// failing the same way is reported once.
    refused: Option<CommitError>,
    /// Threads per block, the caller included (`0` for one per core).
    render_workers: crate::Workers,
    /// Run by each live helper on its own thread, before it takes work.
    render_worker_start: Option<RenderWorkerStart>,
    /// Each sink's event input 0, by feeder: the sources each feeder feeds
    /// it. Written into the spec as their union.
    feeds: BTreeMap<NodeKey, BTreeMap<Feeder, Vec<EventOutputPort>>>,
    /// Each fed sink's event input 0: the sources on it that the feeds put
    /// there and the host did not wire itself, which are all a change of the
    /// feeds may take away. Every other edge on the input is the host's.
    fed_edges: BTreeMap<NodeKey, Vec<EventOutputPort>>,
    /// Names every tap, event tap and meter of this graph.
    ids: Mint,
    /// The main output meter's reader until a host takes it.
    main_output_meter: Option<MeterReader>,
    /// The main output meter's id: the one meter that reads the main output.
    main_output_meter_id: MeterId,
    /// Each open tap on the main output ([`Taps::open_main_output`]) with its capacity;
    /// its width is the spec's, so a main output of another width opens it again.
    output_taps: BTreeMap<TapId, Samples>,
    /// The readers the main output's width opened again, each held under its id until
    /// claimed ([`Graph::take_reopened`]).
    reopened: BTreeMap<MainOutputReader, observe::Held<F>>,
    /// Crossfades refused `Busy`, in request order.
    parked: VecDeque<Parked<F>>,
    /// The nodes whose waiting replacements a removal dropped, until the
    /// session reports them ([`SessionEvent::ReplaceDropped`](crate::SessionEvent::ReplaceDropped)).
    dropped: Vec<NodeKey>,
    /// The wiring each re-insert dropped, by node, until the commit that
    /// carries the re-insert is sent and the session reports it
    /// ([`SessionEvent::Unwired`](crate::SessionEvent::Unwired)).
    unwired: Vec<Unwiring>,
    /// The re-inserts a sent commit carried, until the session names their
    /// wires at the drain.
    unwired_due: Vec<Unwiring>,
    /// The nodes whose wiring the commits since the last call changed: the
    /// first commit's `was` and the last's `now`, until the session reports
    /// them ([`SessionEvent::Rewired`](crate::SessionEvent::Rewired)).
    rewired: Vec<tutti_graph::Rewired>,
    /// The nodes the graph's removal took out since the session last
    /// forgot what it declared on them ([`Graph::take_removed`]).
    removed: Vec<NodeKey>,
    /// The nodes whose event output gained a receiver (an edge to a sink it
    /// did not feed, or its sink swapped at the key) in an edit not yet sent.
    gained: Vec<NodeKey>,
    /// `gained` as the commit sent carried it, until the executor has applied
    /// that commit ([`Graph::take_applied_receivers`]).
    unapplied: Vec<NodeKey>,
    /// The engine's output folds and the device it renders into, once an
    /// engine was built over this graph: a declaration is published through
    /// it, and a commit must fold into the device. One value, so a graph has
    /// folds to publish exactly when it has a device to place them on; a
    /// graph with no engine has neither, and nothing folds its main output.
    output: Option<Placed<F>>,
    /// What the nodes logged on the audio thread, once an engine renders the
    /// graph: drained by the session's reclaim phase ([`Graph::drain_rt_log`]).
    rt_log: Option<tutti_graph::RtLogReaders>,
    /// Why the declaration that waited for a main output crossfade, or a hard one
    /// made through [`harden_main_output`](Self::harden_main_output), could not be applied;
    /// the session takes it as its declaration refusal
    /// ([`take_apply_refusal`](Self::take_apply_refusal)).
    apply_refusal: Option<tutti_graph::MainOutputError>,
    /// A main output declared while a main output crossfade ran, applied when it ends:
    /// the newest declaration.
    pending_main_output: Option<tutti_buffers::ChannelTopology>,
    /// The hosted plugins' records, by node (`plugin.rs`): kept here so a
    /// crossfade to another plugin and a removal update them where they
    /// happen.
    #[cfg(feature = "plugin")]
    pub(crate) plugins: BTreeMap<NodeKey, crate::plugin::HostedPlugin>,
    /// What a removal or a replacement took out of `plugins`, held until the
    /// main thread drains it (`Session::update` there).
    #[cfg(feature = "plugin")]
    pub(crate) graveyard: crate::plugin::Graveyard,
    /// The controls of a node removed or swapped out, held until the editor
    /// hands back its retired unit ([`Editor::collect`]): a node whose edges
    /// fade out keeps rendering until then, and its controls (a voice's
    /// stream) live as long.
    retiring: Vec<(NodeKey, Box<dyn Any + Send>)>,
    /// The session's tempo map as a plugin reads it: each plugin inserted through the
    /// graph is bound with a clone of it. The tempo's publisher is the session's
    /// `TransportSettings`, which the session adopts, cell included.
    #[cfg(feature = "plugin")]
    pub(crate) tempo: tutti_timeline::TempoReader,
    /// A re-prepare resumed in the update's collect: its plan's figures are
    /// published at the commit.
    resumed: bool,
    /// The per-channel pre-roll of the plan sent last, for sources outside
    /// the graph (a disk stream), republished with every plan.
    compensation: Arc<crate::PrerollTable>,
    /// The total latency of the plan sent last.
    latency: Samples,
    /// Adopts every cell the session's control side publishes to, where its
    /// owner takes it ([`adopt`](Self::adopt)): each node's cells and entries
    /// as the node enters, the engine's output folds as the engine is built, the
    /// transport's, the MIDI parts' and the modulation's cells, and each hosted
    /// plugin's meter. The session's `Reclaim` phase ticks it
    /// ([`reclaim`](Self::reclaim)). Last, so it drops after everything that
    /// holds a reader: the session drops its engine (the audio thread) before
    /// the graph, and the graph's own fields before this.
    collector: Exclusive<Collector>,
}

/// The wiring a re-insert at one key dropped, in the session's port types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unwiring {
    pub(crate) node: NodeKey,
    pub(crate) edges: Vec<ChannelEdge>,
    pub(crate) event_edges: Vec<crate::EventEdge>,
    pub(crate) bus_edges: Vec<(BusOutputPort, BusInputPort)>,
    /// The audio edges of `edges` that were main-bus pairings, by the buses the
    /// nodes had before the re-insert.
    pub(crate) main: Vec<ChannelEdge>,
}

/// A hook each live render helper runs once on its own thread, with its
/// index (`1..`), before it takes work: see
/// [`SessionBuilder::render_worker_start`](crate::SessionBuilder::render_worker_start).
#[derive(Clone)]
pub(crate) struct RenderWorkerStart(Arc<dyn Fn(usize) + Send + Sync>);

impl RenderWorkerStart {
    /// Wrap `hook`.
    pub(crate) fn new(hook: impl Fn(usize) + Send + Sync + 'static) -> Self {
        Self(Arc::new(hook))
    }

    /// Run the hook for helper `index`.
    pub(crate) fn call(&self, index: usize) {
        (self.0)(index);
    }
}

impl std::fmt::Debug for RenderWorkerStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderWorkerStart").finish_non_exhaustive()
    }
}

impl<F: Float> std::fmt::Debug for Graph<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("Graph");
        d.field("editor", &self.editor)
            .field("render_workers", &self.render_workers)
            .field("feeds", &self.feeds)
            .field("fed_edges", &self.fed_edges)
            .field("parked", &self.parked);
        #[cfg(feature = "plugin")]
        d.field("plugins", &self.plugins);
        d.finish_non_exhaustive()
    }
}

/// What a commit came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Committed {
    /// Sent.
    Sent,
    /// Refused, with why. The plan sent last keeps playing and the edit flag
    /// stays set, so each update tries the spec again until an edit fixes it;
    /// [`Session::update`](crate::Session::update) reports a refusal once, as
    /// [`SessionEvent::CommitRefused`](crate::SessionEvent::CommitRefused).
    Refused(CommitError),
    /// Refused for now — the executor has not drained enough commits, or a
    /// re-prepare is between its halves. The edit flag stays set, and the
    /// next update retries.
    Retry,
}

fn compensation_of(plan: &tutti_graph::Plan) -> Compensation {
    Compensation::new(plan.compensation().to_vec(), plan.total_latency().samples())
}

/// The graph's `Prepare`: `rate`, `max_block`, and the device's callback
/// `quantum` when the host knows it (`tutti_engine::OutputSpec::quantum`). A
/// hosted out-of-process plugin ships one quantum per callback to its server,
/// so the quantum is what keeps its pipeline in step with the device. The
/// session's own graph is live: [`RenderMode::Realtime`]. An offline render or
/// a bounce prepares its fork with `RenderGraph::prepare`, which is offline.
pub(crate) fn prepare_for(
    rate: SampleRate,
    max_block: MaxBlock,
    quantum: Option<MaxBlock>,
) -> Prepare {
    let p = Prepare::new(rate, max_block).with_render_mode(RenderMode::Realtime);
    match quantum {
        Some(q) => p.with_quantum(q),
        None => p,
    }
}

/// `latency` clamped to what PDC compensates at `rate`, as the editor clamps a
/// latency it probes at insert.
#[cfg(feature = "plugin")]
fn clamp_latency(latency: Latency, rate: SampleRate) -> Latency {
    Latency::new(
        latency
            .samples()
            .min(tutti_graph::MAX_NODE_LATENCY.to_samples_ceil(rate)),
    )
}

impl<F: Float> Graph<F> {
    /// An empty graph with no main input and the main output `main_output`,
    /// prepared for `rate`, `max_block` and the device's callback `quantum`
    /// (when known), its executor local.
    pub(crate) fn new(
        main_output: tutti_buffers::ChannelTopology,
        rate: SampleRate,
        max_block: MaxBlock,
        quantum: Option<MaxBlock>,
        #[cfg(feature = "plugin")] tempo: tutti_timeline::TempoReader,
    ) -> Self {
        let (mut editor, exec) = Editor::<F>::with_format(prepare_for(rate, max_block, quantum));
        // The engine, built over this editor later, publishes this declaration
        // first.
        let id = editor.spec().main_output_id.next();
        editor
            .declare_main_output(tutti_buffers::ChannelSet::from(main_output), id)
            .expect("a new id declares anything");
        // Declared and on from the start: a host reads the main output level
        // without asking for it.
        // `Outputs` names no source, so the open cannot be refused.
        let ids = Mint::new();
        let main_output_meter_id = MeterId::mint(&ids);
        let main_output_meter = editor
            .open_meter(main_output_meter_id, MeterSpec::Outputs)
            .expect("a main output meter names no source");
        main_output_meter.enable();
        Self {
            editor,
            local: Some(Box::new(exec)),
            nodes: BTreeMap::new(),
            values: ValueTable::new(),
            refused: None,
            render_workers: crate::Workers::SERIAL,
            render_worker_start: None,
            feeds: BTreeMap::new(),
            fed_edges: BTreeMap::new(),
            ids,
            main_output_meter: Some(main_output_meter),
            main_output_meter_id,
            output_taps: BTreeMap::new(),
            reopened: BTreeMap::new(),
            parked: VecDeque::new(),
            dropped: Vec::new(),
            gained: Vec::new(),
            unapplied: Vec::new(),
            unwired: Vec::new(),
            unwired_due: Vec::new(),
            rewired: Vec::new(),
            removed: Vec::new(),
            output: None,
            rt_log: None,
            apply_refusal: None,
            pending_main_output: None,
            #[cfg(feature = "plugin")]
            plugins: BTreeMap::new(),
            #[cfg(feature = "plugin")]
            graveyard: crate::plugin::Graveyard::default(),
            retiring: Vec::new(),
            #[cfg(feature = "plugin")]
            tempo,
            resumed: false,
            compensation: Arc::default(),
            latency: Samples::new(0),
            collector: Exclusive::default(),
        }
    }

    /// Adopts `cells` into the session's collector: every cell the session
    /// publishes to is adopted once, where its owner takes it.
    pub(crate) fn adopt(&mut self, cells: &impl Adopt) {
        cells.adopt(self.collector.get_mut());
    }

    /// What every node is prepared for: the rate, the largest block, and the
    /// device's callback size when the session knows it.
    pub(crate) fn prepared(&self) -> Prepare {
        *self.editor.prepare()
    }

    pub(crate) fn set_render_workers(&mut self, workers: crate::Workers) {
        self.render_workers = workers;
    }

    /// Makes every tap the graph opens from now on carry a bell from `bells`.
    pub(crate) fn notify_with(&mut self, bells: tutti_rt::BellsHandle) {
        self.editor.notify_with(bells);
    }

    pub(crate) fn set_render_worker_start(&mut self, start: Option<RenderWorkerStart>) {
        self.render_worker_start = start;
    }

    /// A fresh pool of the configured size, its threads named `name-<i>`, or
    /// `None` for one participant or when the system refuses a thread
    /// (render on the caller alone). Each helper runs `start` first.
    pub(crate) fn render_pool(
        &self,
        name: &str,
        start: Option<&RenderWorkerStart>,
    ) -> Option<Arc<dyn tutti_graph::Pool>> {
        let n = self.render_workers.threads();
        if n < 2 {
            return None;
        }
        let name = name.to_owned();
        let mut builder = tutti_graph::WorkerPool::builder()
            .num_threads(n)
            .thread_name(move |i| format!("{name}-{i}"));
        if let Some(start) = start {
            let start = start.clone();
            builder = builder.start_handler(move |i| start.call(i));
        }
        let pool = builder
            .build()
            .inspect_err(|e| {
                tracing::warn!("graph: a {n}-thread worker pool was refused, rendering alone: {e}");
            })
            .ok()?;
        Some(Arc::new(pool))
    }

    /// Hand the executor over to the engine.
    fn take_executor(&mut self) -> Executor<F> {
        *self
            .local
            .take()
            .expect("the graph's audio side was already taken")
    }

    /// Build the engine over this graph's audio side, which it takes:
    /// `Engine::new` over the editor and its executor, which bounds the
    /// editor to what the engine can render.
    ///
    /// The engine renders into `device`.
    ///
    /// # Errors
    ///
    /// The engine's refusal of the graph, or the
    /// [`FoldError`](tutti_buffers::FoldError) when the device has no channels.
    pub(crate) fn engine(
        &mut self,
        transport: &tutti_timeline::Transport,
        device: tutti_engine::OutputPlacement,
        dates: tutti_engine::BlockDates,
    ) -> crate::Result<tutti_engine::Engine<F>> {
        let mut exec = self.take_executor();
        exec.set_pool(self.render_pool("tutti-worker", self.render_worker_start.as_ref()));
        // Built here, on the control side, after the pool sized the
        // executor: the engine moves to the audio thread and holds none.
        let rt_log = tutti_graph::RtLogReaders::new(&mut exec);
        let engine = tutti_engine::Engine::new(transport, &mut self.editor, exec)?.dates(dates);
        let control = engine.output_control();
        let width = device.channels.width();
        control.support(width)?;
        control.state_device(device)?;
        self.adopt(&control);
        self.output = Some(Placed {
            control,
            device: width,
        });
        self.publish_output_facts();
        self.rt_log = Some(rt_log);
        Ok(engine)
    }

    /// Re-prepare every node for `rate`, keeping the block and the quantum.
    /// With the executor local, both halves of the re-prepare run here, now;
    /// with it taken, the second half lands on a later collect (and commits
    /// are `Retry` until it does). The session's
    /// [`set_sample_rate`](crate::Session::set_sample_rate) follows it with
    /// the rest of the session.
    ///
    /// # Errors
    ///
    /// [`SetRateError::RateUnsupported`] naming a node that does not run at
    /// `rate`, or [`SetRateError::Commit`] when the editor would not
    /// re-prepare; the graph keeps its rate.
    pub(crate) fn set_sample_rate(&mut self, rate: SampleRate) -> Result<(), SetRateError> {
        if let Some((node, supported)) = self
            .editor
            .first_unsupported_rate(self.nodes.keys().copied(), rate)
        {
            return Err(SetRateError::RateUnsupported {
                node,
                supported,
                rate,
            });
        }
        let current = *self.editor.prepare();
        self.editor
            .reprepare(prepare_for(rate, current.max_block(), current.quantum()))?;
        self.pump_local();
        Ok(())
    }

    /// Whether a replacement of `node` waits out a re-prepare.
    pub(crate) fn is_parked(&self, node: NodeKey) -> bool {
        self.parked.iter().any(|p| p.node == node)
    }

    /// Whether a re-prepare is between its two commits.
    pub(crate) fn is_repreparing(&self) -> bool {
        self.editor.is_repreparing()
    }

    /// Refuse, before a device restart stops anything, a re-prepare to
    /// `max_block` this graph could not start: past the engine's block
    /// capacity (the editor's limits, set by `Engine::new`), past its shortest
    /// feedback delay, with one already between its halves, or on a poisoned
    /// editor.
    #[cfg(feature = "device")]
    pub(crate) fn check_reprepare(&self, max_block: Option<MaxBlock>) -> Result<(), CommitError> {
        if let Some(cause) = self.editor.poison_cause() {
            return Err(NotEditable::Poisoned {
                cause: cause.to_owned(),
            }
            .into());
        }
        if self.editor.is_repreparing() {
            return Err(NotEditable::Repreparing.into());
        }
        let limit = self.editor.limits().max_block;
        let Some(block) = max_block else {
            return Ok(());
        };
        if block.get() > limit {
            return Err(CommitError::BlockTooLong {
                max_block: block.get(),
                limit,
            });
        }
        // The compile refuses a feedback delay shorter than the block, but
        // only once the device has stopped.
        match self.shortest_feedback() {
            Some((edge, delay)) if delay < block.samples() => {
                Err(CommitError::Compile(CompileError::FeedbackTooShort {
                    edge,
                    delay,
                    max_block: block.samples(),
                }))
            }
            _ => Ok(()),
        }
    }

    /// Re-prepare every node for `rate`, the device's callback `quantum` and,
    /// if given, `max_block` (else the block it has): the first half of
    /// `Editor::reprepare`, sent. A no-op when nothing moves.
    #[cfg(feature = "device")]
    pub(crate) fn reprepare(
        &mut self,
        rate: SampleRate,
        max_block: Option<MaxBlock>,
        quantum: Option<MaxBlock>,
    ) -> Result<(), CommitError> {
        let current = *self.editor.prepare();
        let prepare = prepare_for(rate, max_block.unwrap_or(current.max_block()), quantum);
        if prepare == current {
            return Ok(());
        }
        self.editor.reprepare(prepare)?;
        self.pump_local();
        Ok(())
    }

    /// Apply whatever the editor sent to a local executor, and collect what
    /// comes back, until nothing is in flight. A no-op once the executor is
    /// taken. Bounded: a re-prepare is two round trips, anything else one.
    fn pump_local(&mut self) {
        let Some(local) = &mut self.local else {
            return;
        };
        for _ in 0..4 {
            if self.editor.in_flight() == 0 {
                break;
            }
            local.apply_pending();
            let retired = self.editor.collect();
            Self::bury(&mut self.retiring, &retired);
        }
    }

    // --- Nodes ---

    /// Adds `node` to the graph, unwired, and returns its key: **the one way a
    /// node enters**. Its fork source goes to the editor, so an export forks it
    /// as its type says; it is prepared at the graph's rate. What the node's
    /// [`NodeParts`] say of it is kept: its params are addressed
    /// ([`NodeParts::params`], so a [`ParamTarget`](crate::ParamTarget) write and control-rate
    /// modulation find them), its cells and published entries are adopted by the
    /// session's collector, which the [`Reclaim`](crate::Phase::Reclaim) phase ticks
    /// ([`NodeParts::cells`]), its upkeep runs in that phase ([`NodeParts::reclaimer`]), and
    /// its published values are its slots ([`NodeParts::published`]). Any [`IntoNode`] whose controls are
    /// `Send + 'static` enters: a host's own is wrapped as
    /// [`ForkByClone`](tutti_graph::ForkByClone) or
    /// [`Unforkable`](tutti_graph::Unforkable), is a [`Params`](struct@tutti_graph::Params), or
    /// is its own `IntoNode`, with nothing implemented for the session. Writing the node
    /// is `tutti_graph`'s crate guide ("Writing a node").
    ///
    /// The graph keeps the node's controls for the node's life and an app never
    /// holds them: every value of the node is a target on its key.
    ///
    /// ```
    /// # use tutti_graph::IntoNode;
    /// # use tutti_session::Graph;
    /// fn cells<N: IntoNode<f32, Controls: Send + 'static> + Send + 'static>(
    ///     graph: &mut Graph,
    ///     node: N,
    /// ) {
    ///     let _key = graph.add(node);
    /// }
    /// ```
    pub fn add<N: IntoNode<F, Controls: Send + 'static> + Send + 'static>(
        &mut self,
        node: N,
    ) -> Key<N> {
        self.add_split(NodeKey::fresh(), Split::of(node))
    }

    /// A node already split, placed at `id` (a key no node holds).
    pub(crate) fn add_split<N: IntoNode<F, Controls: Send + 'static> + Send + 'static>(
        &mut self,
        id: NodeKey,
        split: Split<N, F>,
    ) -> Key<N> {
        let (key, placed) = self.place(id, split);
        self.address::<N>(
            key.erase(),
            placed,
            &Outgoing::default(),
            &Redeclared::default(),
        );
        key
    }

    /// The enum the setting of `kind` on `node` holds, as its cell declares it.
    pub(crate) fn setting_enum(
        &self,
        node: NodeKey,
        kind: tutti_units::SettingKind,
    ) -> Option<std::any::TypeId> {
        let held = self.nodes.get(&node)?.controls.as_ref()?;
        held.settings
            .iter()
            .find(|s| s.kind() == kind)
            .map(tutti_graph::ErasedSetting::word)
    }

    /// The controls [`add`](Self::add) kept for the node at `key`; `None` when
    /// the node is gone.
    pub(crate) fn controls<N: IntoNode<F, Controls: Send + 'static> + Send + 'static>(
        &self,
        key: &Key<N>,
    ) -> Option<&N::Controls> {
        self.nodes
            .get(&key.erase())?
            .controls
            .as_ref()?
            .controls
            .downcast_ref()
    }

    /// The sampler handle of the node at `key`, until its commands become
    /// targets ([`Handled`](crate::Handled) names the nodes). `None` when the
    /// node is gone.
    ///
    /// The graph owns the handle for the node's life, so a handle's last drop
    /// (a streamed voice's release) waits until the node has left the render:
    /// after its removal's fade-out, or a replacement's crossfade.
    #[cfg(feature = "sampler")]
    pub fn handle<N: crate::Handled<F>>(&self, key: &Key<N>) -> Option<&N::Controls> {
        self.controls(key)
    }

    /// Band `band`'s largest gain reduction in the last block, the meter of
    /// the multiband compressor at `key`: [`Db::UNITY`](tutti_units::Db::UNITY)
    /// for no reduction. `None` when the node is gone or `band` is past its
    /// last band.
    pub fn gain_reduction<N>(&self, key: &Key<N>, band: usize) -> Option<tutti_units::Db>
    where
        N: IntoNode<F, Controls = tutti_nodes::MultibandControls> + Send + 'static,
    {
        let controls = self.controls(key)?;
        (band < controls.bands()).then(|| controls.gain_reduction_db(band))
    }

    /// Whether the streamed row `row` of the pool at `key` holds its stream's
    /// reader yet ([`StreamHold::Waiting`](tutti_sampler::StreamHold) until the
    /// voice that holds it is collected). `None` when the node is gone, for a
    /// resident row, and for a row whose voice is not installed. A reading: the
    /// pool's controls are not handed out, since they are a second writer of its
    /// table.
    #[cfg(feature = "sampler")]
    pub fn stream_hold(
        &self,
        key: &Key<tutti_sampler::VoicePool<F>>,
        row: tutti_sampler::SlotId,
    ) -> Option<tutti_sampler::StreamHold>
    where
        F: tutti_sampler::SamplerFloat,
    {
        self.controls(key)?.hold(row)
    }

    /// What the pool at `key` dropped or deferred since it was built. `None` when
    /// the node is gone.
    #[cfg(feature = "sampler")]
    pub fn pool_drops(
        &self,
        key: &Key<tutti_sampler::VoicePool<F>>,
    ) -> Option<tutti_sampler::PoolDrops>
    where
        F: tutti_sampler::SamplerFloat,
    {
        Some(self.controls(key)?.drops())
    }

    /// How many voices of the pool at `key` carry a spare vocoder for a loop wrap,
    /// as the pool's controls sent them. `None` when the node is gone.
    #[cfg(feature = "sampler")]
    pub fn pool_spares(&self, key: &Key<tutti_sampler::VoicePool<F>>) -> Option<usize>
    where
        F: tutti_sampler::SamplerFloat,
    {
        Some(self.controls(key)?.spares())
    }

    /// Puts `split` in the editor under `id`, with nothing addressed and
    /// nothing to sweep: [`add`](Self::add)'s first half.
    fn place<N: IntoNode<F>>(
        &mut self,
        id: NodeKey,
        split: Split<N, F>,
    ) -> (Key<N>, Kept<N::Controls>) {
        let Split { parts, placed } = split;
        // A fresh key has no wiring recorded, so nothing is unwired.
        self.editor.insert(id, N::kind(), parts);
        self.nodes.insert(id, Entry { controls: None });
        self.note_pass(id);
        (Key::new(id), placed)
    }
}

/// A node split into the unit the editor places and what the session keeps of
/// it, so its shape is known before it is placed.
pub(crate) struct Split<N: IntoNode<F>, F: Float> {
    parts: NodeParts<(), F>,
    placed: Kept<N::Controls>,
}

impl<N: IntoNode<F>, F: Float> Split<N, F> {
    pub(crate) fn of(node: N) -> Self {
        let NodeParts {
            node,
            controls,
            fork,
            params,
            cells,
            reclaimer,
            published,
            adopted,
            settings,
        } = node.into_parts();
        Self {
            parts: NodeParts::new(node, (), fork, None),
            placed: Kept {
                controls,
                params,
                cells,
                reclaimer,
                published,
                adopted,
                settings,
            },
        }
    }

    pub(crate) fn shape(&self) -> tutti_graph::Shape {
        self.parts.node.shape()
    }
}

impl<F: Float> Graph<F> {
    /// The node for `ring`, once its rate is the graph's: an input's node and
    /// what its reopening swaps in. An inlet **does not resample**, and its clock is not
    /// the graph's: the producer must run at the graph's rate, checked here, once.
    ///
    /// # Errors
    ///
    /// [`InletError::RateMismatch`] when the ring's rate is not the graph's.
    #[cfg(feature = "capture")]
    pub(crate) fn inlet_node(&self, ring: InletRing<F>) -> Result<InletNode<F>, InletError> {
        let graph = self.editor.prepare().sample_rate();
        if ring.rate() != graph {
            return Err(InletError::RateMismatch {
                producer: ring.rate(),
                graph,
            });
        }
        Ok(InletNode::new(ring))
    }
}

impl<F: Float> Graph<F> {
    /// Opens an event inlet: MIDI a thread of your own pushes into the graph,
    /// each event on its frame. A ring of [`capacity`](EventCapacity) events is read by an
    /// [`EventInletNode`] (unwired; its one event output feeds what you
    /// connect it to, like any node), and the writer is the producer's end:
    /// [`push`](EventInletWriter::push) at a [`Stamp`](tutti_graph::Stamp) from one
    /// thread. The inverse of [`Taps::open_event`]. `capacity`
    /// is the ring, the waiting list and the port's declared event capacity
    /// (a live input's is `tutti_midi_runtime::LIVE_INLET_CAPACITY`, 256).
    ///
    /// Nothing blocks and what does not fit is counted in the writer's
    /// [`Losses`](tutti_units::Losses) (`EventInletWriter::counts`, then
    /// `losses()`: `lost`, `evicted`, `refused`, and `late` for what was found
    /// past). A producer
    /// has no rate to match: an event names a frame, or a
    /// [`Moment`](tutti_units::Moment) that carries its rate, so there is
    /// nothing to refuse and nothing resampled.
    ///
    /// The fork is **silent**: an export of a graph that holds the inlet
    /// renders it with no events, as an offline render has none.
    ///
    /// Several producers are several inlets, merged by the graph's event
    /// fan-in. A handle that must be `Clone` shares the writer behind a lock of
    /// its own, taken on control threads only.
    #[cfg(feature = "midi")]
    pub(crate) fn open_event_inlet(
        &mut self,
        capacity: EventCapacity,
    ) -> (Key<EventInletNode>, EventInletWriter) {
        let (node, writer) = EventInletNode::pair(capacity);
        (self.add(node), writer)
    }

    /// Replaces the event inlet at `inlet` with a new one of `capacity`, wired
    /// as the old one was, and returns the new inlet's writer. The old inlet's
    /// writer is disconnected: a push through it reports
    /// [`PushError::Disconnected`](tutti_rt::PushError::Disconnected) once the
    /// old node has left the graph. The swap may land at a later update; until
    /// it does, the new writer's pushes wait in its ring, and a push past its
    /// capacity is counted.
    ///
    /// # Errors
    ///
    /// [`ReplaceRefused`] as [`replace`](Self::replace): the graph is poisoned
    /// or the inlet is not in it; nothing changes.
    #[cfg(feature = "midi")]
    pub(crate) fn reopen_event_inlet(
        &mut self,
        inlet: Key<EventInletNode>,
        capacity: EventCapacity,
    ) -> Result<EventInletWriter, ReplaceRefused> {
        let (node, writer) = EventInletNode::pair(capacity);
        self.replace(inlet, Replacement::new(node))?;
        Ok(writer)
    }

    /// The table the node's params are addressed in: the session's value
    /// state shares it.
    pub(crate) fn value_table(&self) -> Arc<ValueTable> {
        self.values.clone()
    }

    /// Keeps what the node's parts said of it under `node`: its params,
    /// upkeep and published values, and adopts its cells and entries.
    fn address<N: IntoNode<F, Controls: Send + 'static> + Send + 'static>(
        &mut self,
        node: NodeKey,
        placed: Kept<N::Controls>,
        outgoing: &Outgoing,
        redeclared: &Redeclared,
    ) {
        let Kept {
            controls,
            params,
            cells,
            reclaimer,
            published,
            adopted,
            settings,
        } = placed;
        let collector = self.collector.get_mut();
        if let Some(cells) = &cells {
            cells.adopt(collector);
        }
        for cell in &adopted {
            cell.adopt(collector);
        }
        let held = Held {
            controls: Box::new(controls),
            owner: std::any::TypeId::of::<N>(),
            params,
            reclaimer,
            published,
            settings,
        };
        if let Some(entry) = self.nodes.get_mut(&node) {
            held.provide(&self.values, node, outgoing, redeclared);
            entry.controls = Some(held);
        }
        self.values.bind_lanes(node, |param| {
            self.editor
                .param_effective_cell(tutti_graph::ParamIn { node, param })
        });
    }
}

impl Graph {
    /// Inserts a hosted plugin: bound (`PluginClient::bind`, its typestate
    /// transition to a graph node, with a reader of the session's tempo map,
    /// so the plugin is told the project's tempo) and inserted as the `Node` it then is,
    /// which hands the editor its own fork source (a fork by state transfer)
    /// and declares its latency in its `Shape`. Capture its controls first:
    /// the plugin is out of reach once inserted.
    ///
    /// The session ticks the plugin's rebinder at each update, as a loaded
    /// plugin's: when the plugin changes its audio ports, an out-of-process one
    /// restarts into a new slab and the node at this key is replaced by one
    /// over the new ports.
    #[cfg(feature = "plugin")]
    pub fn add_plugin(&mut self, client: Box<tutti_plugin::PluginClient>) -> Key<crate::AnyPlugin> {
        let (key, rebinder) = self.add_plugin_with_rebinder(client);
        if let Some(hosted) = self.plugins.get_mut(&key.erase()) {
            hosted.set_rebinder(rebinder);
        }
        key
    }

    /// [`add_plugin`](Self::add_plugin), and the builder of the node
    /// that replaces this one when the plugin changes its audio ports.
    #[cfg(feature = "plugin")]
    pub(crate) fn add_plugin_with_rebinder(
        &mut self,
        client: Box<tutti_plugin::PluginClient>,
    ) -> (Key<crate::AnyPlugin>, tutti_plugin::catalog::PluginRebinder) {
        let hosted = crate::plugin::HostedPlugin::served(
            client.handle(),
            client.plugin().clone(),
            client.controls(),
        );
        let tempo = self.tempo.clone();
        let bound = client.bind(tempo);
        let rebinder = tutti_plugin::catalog::PluginRebinder::out_of_process(&bound);
        let node = self.add_split(NodeKey::fresh(), Split::of(bound)).erase();
        self.adopt(&hosted.node.meter());
        self.plugins.insert(node, hosted);
        self.provide_plugin(node);
        self.write_own_bypass(node);
        (Key::new(node), rebinder)
    }

    /// Swaps the plugin at `node` for the replacement's, as
    /// [`replace`](Self::replace) swaps any node: crossfading when the running
    /// node's shape fits the bound plugin's, else a plain swap at the same
    /// key. The incoming plugin's rebinder replaces the old one, and the
    /// plugin's record is carried over to it. Capture the plugin's controls
    /// first: it is out of reach once handed over.
    ///
    /// It always lands, as [`replace`](Self::replace)'s does: now, or on the
    /// first update after a re-prepare resumes
    /// ([`SessionEvent::Replaced`](crate::SessionEvent::Replaced), for a node a
    /// patch declared).
    ///
    /// Unlike [`replace`](Self::replace), the key keeps naming the outgoing
    /// plugin while the swap waits: writes through it reach the outgoing
    /// plugin and `handle` answers for it, because the incoming client is
    /// bound only when the swap lands and a bound plugin cannot be unbound.
    ///
    /// # Errors
    ///
    /// [`ReplaceRefused`] on a poisoned graph or a `node` not in it.
    #[cfg(feature = "plugin")]
    pub fn replace_plugin(
        &mut self,
        node: impl Into<NodeKey>,
        replacement: Replacement<Box<tutti_plugin::PluginClient>>,
    ) -> Result<Key<crate::AnyPlugin>, ReplaceRefused> {
        let node = node.into();
        let Replacement {
            incoming: client,
            fade,
        } = replacement;
        if self.parked.iter().any(|p| p.node == node) {
            self.park(node, Box::new(PluginSwap(client)), fade, None);
            return Ok(Key::new(node));
        }
        match self.replace_plugin_now(node, client, fade) {
            Ok(()) => {}
            Err(SwapRefused::Busy(c)) => self.park(node, Box::new(PluginSwap(c)), fade, None),
            Err(SwapRefused::Failed(refused)) => return Err(refused),
        }
        Ok(Key::new(node))
    }

    /// [`replace_plugin`](Self::replace_plugin) while the graph is not
    /// re-preparing, handing `client` back unbound while it is.
    #[cfg(feature = "plugin")]
    fn replace_plugin_now(
        &mut self,
        node: NodeKey,
        client: Box<tutti_plugin::PluginClient>,
        fade: Option<Fade>,
    ) -> Result<(), SwapRefused<Box<tutti_plugin::PluginClient>>> {
        let rebinder = self.replace_plugin_with_rebinder(node, client, fade, OnShape::Refuse)?;
        if let Some(hosted) = self.plugins.get_mut(&node) {
            hosted.set_rebinder(rebinder);
        }
        Ok(())
    }

    /// [`replace_plugin`](Self::replace_plugin), and the builder of the node
    /// that replaces the incoming one when the plugin changes its audio ports.
    ///
    /// # Errors
    ///
    /// [`SwapRefused::Busy`] while the graph re-prepares, handing `client`
    /// back unbound; [`SwapRefused::Failed`] as [`replace_plugin`](Self::replace_plugin).
    #[cfg(feature = "plugin")]
    pub(crate) fn replace_plugin_with_rebinder(
        &mut self,
        node: impl Into<NodeKey>,
        client: Box<tutti_plugin::PluginClient>,
        fade: Option<Fade>,
        on_shape: OnShape,
    ) -> Result<tutti_plugin::catalog::PluginRebinder, SwapRefused<Box<tutti_plugin::PluginClient>>>
    {
        let node = node.into();
        // Asked here, before binding: `replace` hands back what it refuses,
        // and a bound plugin cannot be unbound.
        if let Some(cause) = self.editor.poison_cause() {
            return Err(SwapRefused::Failed(ReplaceRefused::Poisoned(
                cause.to_owned(),
            )));
        }
        if !self.nodes.contains_key(&node) {
            return Err(SwapRefused::Failed(ReplaceRefused::NoSuchNode(node)));
        }
        if self.editor.is_repreparing() {
            return Err(SwapRefused::Busy(client));
        }
        let handle = client.handle();
        let controls = client.controls();
        let plugin = client.plugin().clone();
        let tempo = self.tempo.clone();
        let bound = client.bind(tempo);
        let rebinder = tutti_plugin::catalog::PluginRebinder::out_of_process(&bound);
        match self.swap_unit(node, bound, fade, on_shape) {
            Ok(_controls) => {
                // The record is carried over to the incoming plugin (unlike
                // `replace`, which takes it out): its handle is what the
                // health watch and the render mode talk to now, its controls
                // what the latency poll reads; nothing of the outgoing
                // plugin's state survives (`HostedPlugin::replace`).
                match self.plugins.get_mut(&node) {
                    Some(hosted) => {
                        controls.meter().adopt(self.collector.get_mut());
                        let outgoing = hosted.replace(handle, controls, plugin);
                        outgoing.retire().settle(node, &mut self.graveyard);
                    }
                    None => {
                        self.adopt(&controls.meter());
                        self.plugins.insert(
                            node,
                            crate::plugin::HostedPlugin::served(handle, plugin, controls),
                        );
                    }
                }
                self.provide_plugin(node);
                self.write_own_bypass(node);
                Ok(rebinder)
            }
            Err(SwapRefused::Failed(refused)) => Err(SwapRefused::Failed(refused)),
            Err(SwapRefused::Busy(_)) => unreachable!("checked above"),
        }
    }

    /// [`replace_plugin`](Self::replace_plugin) for a plugin hosted in process:
    /// bound and swapped in at `node`, its record carried over to it.
    ///
    /// # Errors
    ///
    /// As [`replace_plugin_with_rebinder`](Self::replace_plugin_with_rebinder),
    /// handing `plugin` back while the graph re-prepares.
    #[cfg(feature = "plugin")]
    pub(crate) fn replace_hosted_plugin(
        &mut self,
        node: NodeKey,
        plugin: Box<tutti_plugin::catalog::Plugin>,
        fade: Option<Fade>,
        on_shape: OnShape,
    ) -> Result<
        tutti_plugin::catalog::PluginRebinder,
        SwapRefused<Box<tutti_plugin::catalog::Plugin>>,
    > {
        if let Some(cause) = self.editor.poison_cause() {
            return Err(SwapRefused::Failed(ReplaceRefused::Poisoned(
                cause.to_owned(),
            )));
        }
        if !self.nodes.contains_key(&node) {
            return Err(SwapRefused::Failed(ReplaceRefused::NoSuchNode(node)));
        }
        if self.editor.is_repreparing() {
            return Err(SwapRefused::Busy(plugin));
        }
        let handle = plugin.handle().clone();
        let controls = plugin.node_controls();
        let plugin_ref = plugin.plugin().clone();
        let (bound, rebinder) = (*plugin).bind_with_rebinder(self.tempo.clone());
        match self.swap_unit(node, bound, fade, on_shape) {
            Ok(_) => {
                match self.plugins.get_mut(&node) {
                    Some(hosted) => {
                        controls.meter().adopt(self.collector.get_mut());
                        let outgoing = hosted.replace_hosted(handle, controls, plugin_ref);
                        outgoing.retire().settle(node, &mut self.graveyard);
                    }
                    None => {
                        self.adopt(&controls.meter());
                        self.plugins.insert(
                            node,
                            crate::plugin::HostedPlugin::new(handle, plugin_ref, controls),
                        );
                    }
                }
                self.provide_plugin(node);
                Ok(rebinder)
            }
            Err(SwapRefused::Failed(refused)) => Err(SwapRefused::Failed(refused)),
            Err(SwapRefused::Busy(_)) => unreachable!("checked above"),
        }
    }

    /// Swaps the node of the plugin at `node` for `bound`, the node
    /// [`PluginRebinder::prepare`](tutti_plugin::catalog::PluginRebinder::prepare)
    /// built over the same plugin with the ports it has now: the key, and the
    /// wiring to the ports the new node keeps, stay, and the wiring to the ports
    /// it lacks is dropped and reported
    /// ([`SessionEvent::Unwired`](crate::SessionEvent::Unwired)). The plugin's
    /// record stays.
    ///
    /// # Errors
    ///
    /// [`SwapRefused::Busy`] while the graph re-prepares, handing `bound`
    /// back unplaced; [`SwapRefused::Failed`] on a poisoned graph, a `node`
    /// not in it, or an editor that refuses the swap.
    #[cfg(feature = "plugin")]
    pub(crate) fn replace_rebound(
        &mut self,
        node: NodeKey,
        bound: tutti_plugin::catalog::BoundPlugin,
    ) -> Result<(), SwapRefused<tutti_plugin::catalog::BoundPlugin>> {
        self.swap_unit(node, bound, None, OnShape::Cut).map(|_| ())
    }

    /// Puts the silent stand-in of a plugin that is gone at `node`
    /// ([`Lost`](crate::plugin::Lost)), the plugin's record kept: the node keeps
    /// its key, its ports, its wiring and its latency, renders silence and has
    /// no tail, and the plugin's node is retired to the control thread. Returns
    /// whether the swap was made: not while the graph re-prepares. A swap parked
    /// for the same node (a replacement waiting for the re-prepare) lands after the
    /// stand-in and wins.
    ///
    /// # Errors
    ///
    /// A poisoned graph, or a `node` not in it.
    #[cfg(feature = "plugin")]
    pub(crate) fn silence_plugin(&mut self, node: NodeKey) -> Result<bool, ReplaceRefused> {
        if let Some(cause) = self.editor.poison_cause() {
            return Err(ReplaceRefused::Poisoned(cause.to_owned()));
        }
        let Some(shape) = self.shape(node).filter(|_| self.nodes.contains_key(&node)) else {
            return Err(ReplaceRefused::NoSuchNode(node));
        };
        if self.editor.is_repreparing() {
            return Ok(false);
        }
        let stand_in = tutti_graph::ForkByClone(crate::plugin::Lost::of(shape));
        match self.swap_unit(node, stand_in, None, OnShape::Cut) {
            Ok(_) => Ok(true),
            Err(SwapRefused::Failed(refused)) => Err(refused),
            // A re-prepare is `swap_unit`'s only cause for `Busy`, and it was
            // checked above on this thread.
            Err(SwapRefused::Busy(_)) => unreachable!("checked above"),
        }
    }
}

impl<F: Float> Graph<F> {
    /// The control-thread half of a copy of the main output for an offline render
    /// at `rate`, sharing no state with this graph: `Editor::fork_gather`
    /// prepared as a bounce is (`RenderGraph::prepare`, an offline
    /// `RenderMode`). [`PendingExport::build`] makes the rest on a
    /// worker.
    ///
    /// The fork renders on the session's render pool unless `serial`. It
    /// carries the live main output, and the file is placed from
    /// `main_output` instead where there is one: the bounce's own topology.
    ///
    /// # Errors
    ///
    /// What the gather refuses (a graph with no outputs, a node that cannot be
    /// forked: [`tutti_export::RenderError::NotForkable`]).
    #[cfg(feature = "export")]
    pub(crate) fn gather_for_bounce(
        &self,
        rate: SampleRate,
        serial: bool,
        main_output: Option<tutti_buffers::ChannelTopology>,
    ) -> tutti_export::Result<PendingExport<F>> {
        // Its own pool, not the live engine's: the live callback would find a
        // shared one busy with the bounce's job and render alone. No start
        // hook: a bounce's threads are not the callback's, and promoting
        // them would take cores from it.
        let pool = if serial {
            None
        } else {
            self.render_pool("tutti-export", None)
        };
        PendingExport::gather(
            &self.editor,
            tutti_graph::ForkTarget::MainOutput,
            rate,
            pool,
            main_output,
        )
    }
}

impl<F: Float> Graph<F> {
    /// Emits what the nodes logged on the audio thread as `tracing` events
    /// (`rt_log.rs`), naming each node by its kind in the current graph; a
    /// node removed since it logged is named by its id alone. Control
    /// thread: the session's [`Reclaim`](crate::Phase::Reclaim) phase.
    pub(crate) fn drain_rt_log(&self) {
        if let Some(readers) = &self.rt_log {
            let nodes = &self.editor.spec().topology.nodes;
            crate::rt_log::drain(readers, |key| nodes.get(&key).map(|n| n.kind.as_str()));
        }
    }

    /// The graph's tick: runs every node's upkeep ([`NodeParts::reclaimer`],
    /// kept by [`add`](Self::add) and [`replace`](Self::replace) and dropped with
    /// the node), retires the engine's superseded output folds, and ticks the
    /// editor's collector (its range, mode and gain cells) and the session's
    /// (everything else it adopted), so a cell that stopped publishing still has
    /// what it retired freed. Returns how many retired values are still pinned.
    /// Control thread: the session's [`Reclaim`](crate::Phase::Reclaim) phase.
    pub(crate) fn reclaim(&mut self) -> usize {
        for held in self
            .nodes
            .values()
            .filter_map(|entry| entry.controls.as_ref())
        {
            if let Some(reclaimer) = &held.reclaimer {
                reclaimer.reclaim();
            }
        }
        // The engine's output folds (offline or on a device): a main output
        // the audio thread has rendered past, and a crossfade it has finished,
        // leave the published set; the collector frees what that retired once
        // no block holds it (the cell's own behaviour is pinned in
        // `tutti-engine`, `a_replaced_fold_set_is_reclaimed_after_the_block`).
        if let Some(placed) = &self.output {
            placed.control.retire();
        }
        self.editor.reclaim() + self.collector.get_mut().tick().total()
    }

    /// Swaps the node behind `node` for the replacement's under its fade, and
    /// hands back the incoming node's key. The incoming node goes in as
    /// [`add`](Self::add) puts one in: its params are addressed and its
    /// upkeep kept, its cells adopted, and the outgoing node's go with it.
    ///
    /// The fade is the [`Replacement`]'s: the declick unless it set one. A
    /// crossfade needs the incoming node to have the running node's shape
    /// (its ports, buses and latency): over another shape the call is refused
    /// with [`ReplaceRefused::ShapeChanged`] and nothing changes. **The
    /// default declick is not zero, so a [`Replacement::new`] across a shape
    /// change is refused**: a caller who accepts the cut passes
    /// [`Replacement::fade`] with a zero-length [`Fade`], and the node lands
    /// as a plain swap on the next commit. Nothing to fade from (the node
    /// was added since the last commit) is a plain swap too.
    ///
    /// It always lands. While the graph re-prepares (a sample-rate or
    /// block-size change between its two commits) the node waits, and the
    /// first update that finds the graph resumed swaps it in and reports
    /// [`SessionEvent::Replaced`](crate::SessionEvent::Replaced), or
    /// [`SessionEvent::ReplaceFailed`](crate::SessionEvent::ReplaceFailed)
    /// when the shapes then turn out to differ under a fade; a node no patch
    /// declared is swapped and reported nothing. A replacement
    /// asked for while another of the same node waits waits behind it, so the
    /// later one still wins. [`Session::remove`](crate::Session::remove) drops a waiting
    /// replacement and reports it
    /// ([`SessionEvent::ReplaceDropped`](crate::SessionEvent::ReplaceDropped),
    /// for a node a patch declared).
    ///
    /// **The returned key names the incoming node from the call on**, also
    /// while it waits: its params are addressed at once, so a write through
    /// the key's targets reaches the incoming node and lands with it, and
    /// [`handle`](Self::handle) and the other readers of the node's controls
    /// answer for it. The outgoing node plays on, as it was, until the swap
    /// lands.
    ///
    /// **The incoming node keeps the values the outgoing one was set to.** At
    /// the call, under the value lock, each param the two declare at one
    /// address in one unit takes the outgoing node's value when both were
    /// declared at the same initial value and the value is finite; a changed
    /// declaration keeps its new initial. A kinded setting and a published
    /// value (a clip's window, loop, direction and speed, a MIDI clip's events
    /// and harmony) of the same kind take the outgoing node's value, the
    /// session's base for a published one, whatever either was declared at
    /// (a patch, which holds both declarations, takes one that changed). An
    /// address the incoming node lacks is
    /// dropped (a call on it is `NoSuchTarget`). The seeding is no app write:
    /// no watcher sees it and no edit-log mark is made.
    ///
    /// (`plugin`) A hosted plugin replaced this way is no longer hosted: its
    /// record is dropped, so its health, snapshots and render mode stop
    /// (a replacement plugin goes in with
    /// `Graph::replace_plugin`, which carries the record).
    ///
    /// # Errors
    ///
    /// [`ReplaceRefused`] on a poisoned graph, a `node` not in it, or a fade
    /// over another shape, dropping the incoming node.
    pub fn replace<N>(
        &mut self,
        node: impl Into<NodeKey>,
        replacement: Replacement<N>,
    ) -> Result<Key<N>, ReplaceRefused>
    where
        N: IntoNode<F, Controls: Send + 'static> + Send + 'static,
    {
        let Replacement { incoming, fade } = replacement;
        self.replace_split(
            node.into(),
            Split::of(incoming),
            fade,
            &Redeclared::default(),
        )
    }

    /// [`replace`](Self::replace) of a node already split, its slots but
    /// those `redeclared` names seeded from the outgoing node's.
    pub(crate) fn replace_split<N>(
        &mut self,
        node: NodeKey,
        split: Split<N, F>,
        fade: Option<Fade>,
        redeclared: &Redeclared,
    ) -> Result<Key<N>, ReplaceRefused>
    where
        N: IntoNode<F, Controls: Send + 'static> + Send + 'static,
    {
        if let Some(cause) = self.editor.poison_cause() {
            return Err(ReplaceRefused::Poisoned(cause.to_owned()));
        }
        if !self.nodes.contains_key(&node) {
            return Err(ReplaceRefused::NoSuchNode(node));
        }
        let Split { parts, placed } = split;
        let unit = Unit::<N, F> {
            parts,
            node: std::marker::PhantomData,
        };
        if self.parked.iter().any(|p| p.node == node) {
            self.park_typed::<N>(node, unit, placed, fade, redeclared);
            return Ok(Key::new(node));
        }
        match self.place_unit(node, unit, fade, OnShape::Refuse) {
            Ok(()) => {
                let outgoing = self.retire_outgoing(node);
                self.drop_plugin_record(node);
                self.address::<N>(node, placed, &outgoing, redeclared);
            }
            Err(SwapRefused::Busy(unit)) => {
                self.park_typed::<N>(node, unit, placed, fade, redeclared);
            }
            Err(SwapRefused::Failed(refused)) => return Err(refused),
        }
        Ok(Key::new(node))
    }

    /// Parks `unit` behind a re-prepare, with its controls addressed under
    /// `node` now: the outgoing controls wait in the parked swap until it
    /// lands or is refused.
    fn park_typed<N: IntoNode<F, Controls: Send + 'static> + Send + 'static>(
        &mut self,
        node: NodeKey,
        unit: Unit<N, F>,
        placed: Kept<N::Controls>,
        fade: Option<Fade>,
        redeclared: &Redeclared,
    ) {
        let stash = self.nodes.get_mut(&node).and_then(|e| e.controls.take());
        let outgoing = self.values.retire_keeping(node);
        self.address::<N>(node, placed, &outgoing, redeclared);
        let stash = Stash {
            controls: stash,
            params: outgoing,
        };
        self.park(node, Box::new(Swap(unit)), fade, Some(stash));
    }

    /// Registers the plugin hosted at `node` with the value table, as its
    /// record holds it now: the commit step every change of a plugin's handle
    /// or parameter read ends with.
    #[cfg(feature = "plugin")]
    pub(crate) fn provide_plugin(&self, node: NodeKey) {
        if let Some(hosted) = self.plugins.get(&node) {
            hosted.provide_values(node, &self.values);
        }
    }

    /// Takes the record of a plugin hosted at `node` out, as a swap that
    /// took leaves it: the node is no longer hosted.
    fn drop_plugin_record(&mut self, node: NodeKey) {
        #[cfg(feature = "plugin")]
        if let Some(record) = self.plugins.remove(&node) {
            record.retire().settle(node, &mut self.graveyard);
        }
        #[cfg(not(feature = "plugin"))]
        let _ = node;
    }

    /// [`replace`](Self::replace)'s swap of a plugin's node, leaving the
    /// plugin record alone: [`place_unit`](Self::place_unit) and the outgoing
    /// controls retired. A `fade` of `None` is the declick at the graph's
    /// rate.
    #[cfg(feature = "plugin")]
    fn swap_unit<N: IntoNode<F>>(
        &mut self,
        node: NodeKey,
        incoming: N,
        fade: Option<Fade>,
        on_shape: OnShape,
    ) -> Result<N::Controls, SwapRefused<N>> {
        let controls = self.place_unit(node, incoming, fade, on_shape)?;
        drop(self.retire_outgoing(node));
        Ok(controls)
    }

    /// The editor's half of a swap: the unit placed at `node` over `fade`
    /// (`None` is the declick at the graph's rate), what it unwired noted and
    /// the next commit owed. The controls under the key are the caller's.
    fn place_unit<N: IntoNode<F>>(
        &mut self,
        node: NodeKey,
        incoming: N,
        fade: Option<Fade>,
        on_shape: OnShape,
    ) -> Result<N::Controls, SwapRefused<N>> {
        if let Some(cause) = self.editor.poison_cause() {
            return Err(SwapRefused::Failed(ReplaceRefused::Poisoned(
                cause.to_owned(),
            )));
        }
        // Before `Busy`: a node that is not there is refused at this call, not
        // parked for a retry that can only fail.
        if !self.nodes.contains_key(&node) {
            return Err(SwapRefused::Failed(ReplaceRefused::NoSuchNode(node)));
        }
        if self.editor.is_repreparing() {
            return Err(SwapRefused::Busy(incoming));
        }
        let rate = self.editor.prepare().sample_rate();
        let fade = fade.unwrap_or_else(|| Fade::seconds(tutti_graph::DECLICK, rate));
        let before = self.shape(node);
        let (controls, unwired) = match on_shape {
            OnShape::Refuse => {
                let placed = self
                    .editor
                    .replace(node, incoming, fade)
                    .map_err(|e| SwapRefused::Failed(e.into()))?;
                (placed.controls, placed.unwired)
            }
            // The fade where the shape fits, else a cut: a recovered or rebuilt
            // plugin may report another latency, and no app asked for a fade
            // over a swap the session made itself.
            #[cfg(feature = "plugin")]
            OnShape::Cut => {
                let Split { parts, placed } = Split::of(incoming);
                let fits = self.editor.fade_fits(node, &parts.node.shape()) == Some(true);
                let unit = Unit::<N, F> {
                    parts,
                    node: std::marker::PhantomData,
                };
                let fade = if fits { fade } else { Fade::new(Samples::ZERO) };
                let inserted = self
                    .editor
                    .replace(node, unit, fade)
                    .map_err(|e| SwapRefused::Failed(e.into()))?;
                (placed.controls, inserted.unwired)
            }
        };
        self.note_unwired(node, before, &unwired);
        // The unit at `node` is new: whatever feeds it feeds a receiver that
        // has not heard it before.
        let feeding: Vec<NodeKey> = self
            .editor
            .spec()
            .events
            .iter()
            .filter(|(at, _)| at.node() == node)
            .flat_map(|(_, edges)| edges.iter().map(|e| e.from().node()))
            .collect();
        for from in feeding {
            self.note_gained(from);
        }
        self.note_pass(node);
        self.sweep_gain_targets();
        Ok(controls)
    }

    /// The outgoing node's controls at `node`, which a swap that took
    /// replaced: its values go, and the controls are held until the outgoing
    /// unit has left the render. Its params and slots, which the incoming node's are
    /// seeded from, are handed back.
    fn retire_outgoing(&mut self, node: NodeKey) -> Outgoing {
        let Some(entry) = self.nodes.get_mut(&node) else {
            return Outgoing::default();
        };
        let outgoing = self.values.retire_keeping(node);
        if let Some(held) = entry.controls.take() {
            self.retiring.push((node, held.controls));
        }
        outgoing
    }

    /// Drops the retiring controls of the nodes whose units the editor handed
    /// back: one, the oldest, per key in `retired` (a node of several units
    /// names its key once per unit).
    ///
    /// Two swaps at one key whose units both come back in one `retired` drop
    /// only the older box; the other is held until that key retires again or
    /// the graph drops.
    fn bury(retiring: &mut Vec<(NodeKey, Box<dyn Any + Send>)>, retired: &[NodeKey]) {
        let mut seen: Vec<NodeKey> = Vec::new();
        for &key in retired {
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            if let Some(at) = retiring.iter().position(|(k, _)| *k == key) {
                retiring.remove(at);
            }
        }
    }

    /// Records what a re-insert at `node` unwired, in the session's port
    /// types, for the update that commits it to report. A dropped edge no
    /// feed put there stops being one a feed owns.
    fn note_unwired(
        &mut self,
        node: NodeKey,
        before: Option<tutti_graph::Shape>,
        unwired: &tutti_graph::Unwired,
    ) {
        if unwired.is_empty() {
            return;
        }
        let mut edges: Vec<ChannelEdge> = Vec::new();
        for &id in &unwired.edges {
            // A feedback edge is reported as the pair of ports it joins.
            let source = match Self::raw_edge(id) {
                RawEdge::Direct(source) => source,
                RawEdge::Feedback(f) => PortSource::Node(f.from),
            };
            // A main input is no port of a node: nothing to report.
            let Some(from) = OutputPort::of_source(source) else {
                continue;
            };
            let edge = ChannelEdge::new(from, InputPort::of_edge(id));
            if !edges.contains(&edge) {
                edges.push(edge);
            }
        }
        let mut event_edges: Vec<crate::EventEdge> = Vec::new();
        for (at, edge) in &unwired.event_edges {
            let (from, to) = (edge.from(), *at);
            if at.port() == 0
                && let Some(fed) = self.fed_edges.get_mut(&at.node())
            {
                fed.retain(|s| *s != from);
            }
            let edge = crate::EventEdge::new(from, to);
            if !event_edges.contains(&edge) {
                event_edges.push(edge);
            }
        }
        let mut bus_edges: Vec<(BusOutputPort, BusInputPort)> = Vec::new();
        let named = unwired
            .bus_edges
            .iter()
            .map(|(to, feed)| (feed.source, BusInputPort(BusEnd::Node(*to))))
            .chain(
                unwired
                    .main_output_buses
                    .iter()
                    .map(|feed| (feed.source, BusInputPort(BusEnd::MainOutput))),
            );
        for wire in named {
            if !bus_edges.contains(&wire) {
                bus_edges.push(wire);
            }
        }
        if edges.is_empty() && event_edges.is_empty() && bus_edges.is_empty() {
            return;
        }
        let main: Vec<ChannelEdge> = edges
            .iter()
            .copied()
            .filter(|edge| self.was_main_pair(node, before, *edge))
            .collect();
        match self.unwired.iter_mut().find(|u| u.node == node) {
            Some(held) => {
                held.main.extend(main);
                held.edges.extend(edges);
                held.event_edges.extend(event_edges);
                held.bus_edges.extend(bus_edges);
            }
            None => self.unwired.push(Unwiring {
                node,
                edges,
                event_edges,
                bus_edges,
                main,
            }),
        }
    }

    /// Whether `edge` was a pairing of main buses: the channels at the same
    /// offset of the two main buses, or a main output channel fed from a main
    /// bus. `node`'s buses are `before` its re-insert, the other end's are its
    /// own.
    fn was_main_pair(
        &self,
        node: NodeKey,
        before: Option<tutti_graph::Shape>,
        edge: ChannelEdge,
    ) -> bool {
        let shape = |n: NodeKey| if n == node { before } else { self.shape(n) };
        let (from, to) = (edge.source(), edge.sink());
        let Some((out_first, width)) = shape(from.node()).and_then(|s| s.buses_out().main_span())
        else {
            return false;
        };
        let Some(out) = from.index().checked_sub(out_first).filter(|c| *c < width) else {
            return false;
        };
        match to.node() {
            None => true,
            Some(sink) => shape(sink)
                .and_then(|s| s.buses_in().main_span())
                .is_some_and(|(first, w)| w == width && to.index() == first + out),
        }
    }

    /// Folds a commit's rewired nodes into the pending report: a node keeps
    /// its first `was`, takes the last `now`, and drops out when the commits
    /// together left its wiring as it was.
    fn note_rewired(&mut self, rewired: Vec<tutti_graph::Rewired>) {
        // Only a node with a bus besides its main one has a bus to activate;
        // the rest read the answer per block and need no notice.
        let bused = |node| {
            self.shape(node)
                .is_some_and(|s| s.buses_in().len() > 1 || s.buses_out().len() > 1)
        };
        let rewired: Vec<_> = rewired.into_iter().filter(|r| bused(r.node)).collect();
        for r in rewired {
            match self.rewired.iter().position(|p| p.node == r.node) {
                Some(i) if self.rewired[i].was == r.now => {
                    self.rewired.remove(i);
                }
                Some(i) => self.rewired[i].now = r.now,
                None => self.rewired.push(r),
            }
        }
        // A node a commit removed has no wiring to report.
        let nodes = &self.nodes;
        self.rewired.retain(|r| nodes.contains_key(&r.node));
    }

    /// The nodes whose wiring the commits since the last call changed.
    pub(crate) fn take_rewired(&mut self) -> Vec<tutti_graph::Rewired> {
        std::mem::take(&mut self.rewired)
    }

    /// What `name` makes of each re-insert a sent commit carried since the
    /// last call.
    pub(crate) fn name_due_unwired<T>(
        &mut self,
        name: impl FnMut(Unwiring) -> Option<T>,
    ) -> Vec<T> {
        std::mem::take(&mut self.unwired_due)
            .into_iter()
            .filter_map(name)
            .collect()
    }

    /// What the re-inserts since the last call unwired, once the commit that
    /// carries them is sent: nothing while an edit still waits.
    pub(crate) fn take_unwired(&mut self) -> Vec<Unwiring> {
        if self.editor.edited() {
            return Vec::new();
        }
        std::mem::take(&mut self.unwired)
    }

    fn park(
        &mut self,
        node: NodeKey,
        swap: Box<dyn ErasedSwap<F>>,
        fade: Option<Fade>,
        stash: Option<Stash>,
    ) {
        self.parked.push_back(Parked {
            node,
            swap,
            fade,
            stash,
        });
    }

    /// Try every waiting replacement again, in request order: one still
    /// `Busy` goes back on the queue, in order.
    pub(crate) fn retry_replacements(&mut self) -> Vec<Retried> {
        let mut out = Vec::new();
        let mut pending = std::mem::take(&mut self.parked);
        while let Some(parked) = pending.pop_front() {
            let (node, fade) = (parked.node, parked.fade);
            if self.parked.iter().any(|p| p.node == node) {
                // An earlier one of the same node is still waiting.
                self.parked.push_back(parked);
                continue;
            }
            let Parked { swap, stash, .. } = parked;
            match swap.swap(self, node, fade) {
                Ok(()) => {
                    if let Some(Stash {
                        controls: Some(outgoing),
                        ..
                    }) = stash
                    {
                        self.retiring.push((node, outgoing.controls));
                    }
                    out.push(Retried::Landed { node });
                }
                Err(SwapRefused::Busy(swap)) => self.parked.push_back(Parked {
                    node,
                    swap,
                    fade,
                    stash,
                }),
                Err(SwapRefused::Failed(refused)) => {
                    tracing::error!("graph: replacement of {node:?} refused: {refused}");
                    if let Some(stash) = stash {
                        self.give_back(node, stash, &mut pending);
                    }
                    out.push(Retried::Failed { node, refused });
                }
            }
        }
        out
    }

    /// A parked replacement of `node` that failed: its incoming node is
    /// dropped, and the controls it stashed go to the next waiting one of the
    /// node (in `pending`, the ones this pass has yet to try, or parked again)
    /// or, with none, back under the key.
    fn give_back(&mut self, node: NodeKey, stash: Stash, pending: &mut VecDeque<Parked<F>>) {
        if let Some(next) = pending
            .iter_mut()
            .chain(self.parked.iter_mut())
            .filter(|p| p.node == node)
            .find_map(|p| p.stash.as_mut())
        {
            *next = stash;
            return;
        }
        let Some(entry) = self.nodes.get_mut(&node) else {
            return;
        };
        self.values.retire(node);
        entry.controls = stash.controls;
        self.values.reinstate(node, stash.params);
    }

    /// How many event inputs `node` declares.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_event_inputs(&self, node: impl Into<NodeKey>) -> Result<usize, NoSuchNode> {
        self.shape_of(node.into()).map(|s| usize::from(s.event_in))
    }

    /// Adds the event edge `from -> to`, a feedback edge when `delay`:
    /// whether it was new. Events are never faded. An edge a feed
    /// ([`set_feed`](Self::set_feed)) put there becomes the caller's: it
    /// stays when the feed drops it. A pair of ports holds one edge: ports
    /// that already hold one, of either kind, are held as they are.
    pub(crate) fn add_event_edge(
        &mut self,
        from: EventOutputPort,
        to: EventInputPort,
        delay: Option<Samples>,
    ) -> Result<bool, ConnectError> {
        self.check_event_wire(None, from, to)?;
        let held = self
            .editor
            .spec()
            .events
            .get(&to)
            .is_some_and(|edges| edges.iter().any(|e| e.from() == from));
        if to.port() == 0
            && let Some(ours) = self.fed_edges.get_mut(&to.node())
        {
            ours.retain(|s| *s != from);
            if ours.is_empty() {
                self.fed_edges.remove(&to.node());
            }
        }
        if held {
            return Ok(false);
        }
        self.connect_event(to, from, delay);
        Ok(true)
    }

    /// Writes the event edge `from -> at` into the editor, the one place an
    /// event edge is added, and notes that `from`'s node gained a receiver.
    fn connect_event(&mut self, at: EventInputPort, from: EventOutputPort, delay: Option<Samples>) {
        let edge = match delay {
            None => EventEdge::Direct(from),
            Some(delay) => EventEdge::Feedback { from, delay },
        };
        self.editor
            .connect_events(at, edge)
            .expect("checked: both ends exist");
        self.note_gained(from.node());
    }

    fn note_gained(&mut self, node: NodeKey) {
        if !self.gained.contains(&node) {
            self.gained.push(node);
        }
    }

    /// The nodes whose event output gained a receiver, and every node that feeds
    /// them through event edges (a clip behind the transform it feeds), once
    /// the executor has applied the commit that carried it: the session tells a
    /// node that cannot see its own edges, and a block that reads the telling
    /// runs the new plan. The editor hands a commit back only after the
    /// executor applied it and in the order sent, so nothing in flight means
    /// every commit sent, this edit's included, is applied; a session that
    /// keeps a commit in flight on every update delays the telling until an
    /// update finds none. Until then the nodes wait (a stopped engine never
    /// applies; the list holds each node once and forgets a removed one).
    pub(crate) fn take_applied_receivers(&mut self) -> Vec<NodeKey> {
        if self.editor.in_flight() != 0 {
            return Vec::new();
        }
        let mut seen: std::collections::BTreeSet<NodeKey> =
            std::mem::take(&mut self.unapplied).into_iter().collect();
        let mut stack: Vec<NodeKey> = seen.iter().copied().collect();
        // Over the spec as applied: a source wired upstream in the same edit is
        // found, and a feedback edge is walked once.
        while let Some(node) = stack.pop() {
            let feeding = self
                .editor
                .spec()
                .events
                .range(EventInputPort::new(node, 0)..=EventInputPort::new(node, u16::MAX))
                .flat_map(|(_, edges)| edges.iter().map(|e| e.from().node()));
            for from in feeding {
                if seen.insert(from) {
                    stack.push(from);
                }
            }
        }
        seen.into_iter().collect()
    }

    /// Takes the event edge `from -> to` out: whether it was there.
    pub(crate) fn remove_event_edge(&mut self, from: EventOutputPort, to: EventInputPort) -> bool {
        let held = self.held_event_edge(from, to);
        let removed = held.is_some_and(|edge| self.editor.disconnect_events(to, edge));
        if removed && let Some(ours) = self.fed_edges.get_mut(&to.node()) {
            ours.retain(|s| *s != from);
        }
        removed
    }

    /// The event edge `from -> to` the graph holds, of either kind.
    pub(crate) fn held_event_edge(
        &self,
        from: EventOutputPort,
        to: EventInputPort,
    ) -> Option<EventEdge> {
        self.editor
            .spec()
            .events
            .get(&to)?
            .iter()
            .copied()
            .find(|e| e.from() == from)
    }

    /// Feeds `to` from exactly `sources` (fan-in merges them by offset; the
    /// graph orders ties by source), beside what the feeds
    /// ([`set_feed`](Self::set_feed)) feed it on input 0: the feeds are
    /// partial, as audio's declarations are, and own only their own
    /// sources. Touches nothing when that is what it already holds. Event
    /// edges from a node the graph did not add through
    /// [`add`](Self::add) (a modulation lane on a plugin's event
    /// input) are not the caller's, and stay.
    pub(crate) fn set_event_sources_of(
        &mut self,
        to: EventInputPort,
        sources: &[EventOutputPort],
    ) -> Result<(), ConnectError> {
        self.check_event_in(None, to)?;
        for &from in sources {
            self.check_event_wire(None, from, to)?;
        }
        let sink = to.node();
        let port = to.port();
        if port != 0 {
            self.write_event_sources(sink, port, sources);
            return Ok(());
        }
        let fed = self.fed_in_graph(sink);
        let theirs: Vec<EventOutputPort> =
            fed.into_iter().filter(|s| !sources.contains(s)).collect();
        let mut all = sources.to_vec();
        all.extend_from_slice(&theirs);
        self.set_fed_edges(sink, theirs);
        self.write_event_sources(sink, 0, &all);
        Ok(())
    }

    /// Feeds `sink`'s event input `port` from exactly `sources`, but for
    /// edges from nodes the graph did not insert.
    fn write_event_sources(&mut self, sink: NodeKey, port: u16, sources: &[EventOutputPort]) {
        let at = EventInputPort::new(sink, port);
        let mut want: Vec<EventOutputPort> = sources.to_vec();
        want.sort();
        want.dedup();
        let nodes = &self.nodes;
        let ours: Vec<EventEdge> = self
            .editor
            .spec()
            .events
            .get(&at)
            .into_iter()
            .flatten()
            .copied()
            .filter(|e| nodes.contains_key(&e.from().node()))
            .collect();
        // A feedback edge is a patch's: a set of sources leaves it, and a
        // source it holds is not wired again beside it.
        let feedback = |e: &EventEdge| matches!(e, EventEdge::Feedback { .. });
        want.retain(|from| !ours.iter().any(|e| feedback(e) && e.from() == *from));
        let have: Vec<EventEdge> = ours.into_iter().filter(|e| !feedback(e)).collect();
        if have.iter().map(|e| e.from()).eq(want.iter().copied()) {
            return;
        }
        // An edge that stays is not rewritten: only the difference moves.
        for edge in &have {
            if !matches!(edge, EventEdge::Direct(from) if want.contains(from)) {
                self.editor.disconnect_events(at, *edge);
            }
        }
        for from in want {
            let edge = EventEdge::Direct(from);
            if !have.contains(&edge) {
                self.connect_event(at, from, None);
            }
        }
    }

    /// The event outputs feeding `to`, in the graph's order: every edge the
    /// spec holds, a modulation lane's included.
    pub(crate) fn event_sources_of(&self, to: EventInputPort) -> Vec<EventOutputPort> {
        self.editor
            .spec()
            .events
            .get(&to)
            .into_iter()
            .flatten()
            .map(|e| e.from())
            .collect()
    }

    // --- Event feeds ---

    /// Sets what `feeder` feeds `sink`'s event input 0, replacing what it fed
    /// before (empty: nothing). The sink's input reads the union of every
    /// feeder's sources that are in the graph, written when it changes; a
    /// sink with no event input takes nothing, and keeps the feed.
    ///
    /// Each [`Feeder`] owns only its own entry, so feeders never overwrite
    /// each other.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `sink` is not in the graph; nothing changes.
    pub fn set_feed(
        &mut self,
        sink: impl Into<NodeKey>,
        feeder: Feeder,
        sources: Vec<EventOutputPort>,
    ) -> Result<(), NoSuchNode> {
        let sink = sink.into();
        if !self.nodes.contains_key(&sink) {
            return Err(NoSuchNode::new(sink));
        }
        if sources.is_empty() {
            // No entry is made for a feeder that feeds nothing.
            let Some(feeds) = self.feeds.get_mut(&sink) else {
                return Ok(());
            };
            if feeds.remove(&feeder).is_none() {
                return Ok(());
            }
            if feeds.is_empty() {
                self.feeds.remove(&sink);
            }
        } else {
            let feeds = self.feeds.entry(sink).or_default();
            if feeds.get(&feeder) == Some(&sources) {
                return Ok(());
            }
            feeds.insert(feeder, sources);
        }
        self.write_feeds(sink);
        Ok(())
    }

    /// What `feeder` feeds `sink`: empty when nothing.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `sink` is not in the graph.
    pub fn feed(
        &self,
        sink: impl Into<NodeKey>,
        feeder: Feeder,
    ) -> Result<&[EventOutputPort], NoSuchNode> {
        let sink = sink.into();
        if !self.nodes.contains_key(&sink) {
            return Err(NoSuchNode::new(sink));
        }
        Ok(self
            .feeds
            .get(&sink)
            .and_then(|f| f.get(&feeder))
            .map_or(&[], Vec::as_slice))
    }

    /// The sinks `feeder` feeds, each with the sources it feeds it.
    #[cfg(feature = "midi")]
    pub(crate) fn feed_sinks(
        &self,
        feeder: Feeder,
    ) -> impl Iterator<Item = (NodeKey, &[EventOutputPort])> {
        self.feeds
            .iter()
            .filter_map(move |(&sink, feeds)| Some((sink, feeds.get(&feeder)?.as_slice())))
    }

    /// Every source any feeder feeds `sink`, sorted and without repeats.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `sink` is not in the graph.
    pub fn feeds(&self, sink: impl Into<NodeKey>) -> Result<Vec<EventOutputPort>, NoSuchNode> {
        let sink = sink.into();
        if !self.nodes.contains_key(&sink) {
            return Err(NoSuchNode::new(sink));
        }
        Ok(self.fed_sources(sink))
    }

    /// [`feeds`](Self::feeds) for a sink known to be in the graph.
    fn fed_sources(&self, sink: NodeKey) -> Vec<EventOutputPort> {
        let mut all: Vec<EventOutputPort> = self
            .feeds
            .get(&sink)
            .into_iter()
            .flat_map(|f| f.values().flatten().copied())
            .collect();
        all.sort();
        all.dedup();
        all
    }

    /// Moves every feeder's sources from sink `from` to sink `to`, replacing
    /// what each fed `to`: a host whose sink was re-bound to a new node keeps
    /// its feeds. `from` is left fed by nothing.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `from` or `to` is not in the graph; nothing changes.
    pub fn move_feeds(
        &mut self,
        from: impl Into<NodeKey>,
        to: impl Into<NodeKey>,
    ) -> Result<(), NoSuchNode> {
        let from = from.into();
        let to = to.into();
        if let Some(missing) = [from, to].into_iter().find(|k| !self.nodes.contains_key(k)) {
            return Err(NoSuchNode::new(missing));
        }
        if from == to {
            return Ok(());
        }
        let Some(moved) = self.feeds.remove(&from) else {
            return Ok(());
        };
        let into = self.feeds.entry(to).or_default();
        for (feeder, sources) in moved {
            into.insert(feeder, sources);
        }
        self.write_feeds(from);
        self.write_feeds(to);
        Ok(())
    }

    /// Write `sink`'s feeds into its event input 0: the union of every
    /// feeder's sources still in the graph, beside the edges the host wired
    /// there itself (every edge the feeds did not put there), which stay.
    fn write_feeds(&mut self, sink: NodeKey) {
        if !self.nodes.contains_key(&sink) || self.node_event_inputs(sink) == Ok(0) {
            return;
        }
        let union = self.fed_in_graph(sink);
        let ours = self.fed_edges.get(&sink).cloned().unwrap_or_default();
        let mut all: Vec<EventOutputPort> = self
            .event_sources_of(EventInputPort::new(sink, 0))
            .into_iter()
            .filter(|s| self.nodes.contains_key(&s.node()) && !ours.contains(s))
            .collect();
        let hand = all.len();
        let theirs: Vec<EventOutputPort> = union
            .into_iter()
            .filter(|s| !all[..hand].contains(s))
            .collect();
        all.extend_from_slice(&theirs);
        self.set_fed_edges(sink, theirs);
        self.write_event_sources(sink, 0, &all);
    }

    /// Every source any feeder feeds `sink` that is an event output the graph
    /// has: a source re-inserted without that port is not fed until it has it
    /// again.
    fn fed_in_graph(&self, sink: NodeKey) -> Vec<EventOutputPort> {
        self.fed_sources(sink)
            .into_iter()
            .filter(|s| self.check_event_out(None, *s).is_ok())
            .collect()
    }

    /// Records `sources` as the edges the feeds own on `sink`'s input 0.
    fn set_fed_edges(&mut self, sink: NodeKey, sources: Vec<EventOutputPort>) {
        if sources.is_empty() {
            self.fed_edges.remove(&sink);
        } else {
            self.fed_edges.insert(sink, sources);
        }
    }

    /// Takes `node` out of the graph, the one removal behind
    /// [`Session::remove`](crate::Session::remove), which says what it does. A
    /// removal the session's own code makes (a clip, a port's node) is forgotten
    /// by the session at its next update.
    ///
    /// # Errors
    ///
    /// [`RemoveError::NoSuchNode`] when `node` is not in the graph (removed
    /// already, or never added); nothing changes.
    pub(crate) fn remove(
        &mut self,
        node: impl Into<NodeKey>,
    ) -> Result<Removal<'_, F>, RemoveError> {
        let node = node.into();
        self.values.retire(node);
        self.values.retire_node_controls(node);
        let Some(entry) = self.nodes.remove(&node) else {
            return Err(RemoveError::NoSuchNode(node));
        };
        self.drop_parked(node, entry.controls);
        #[cfg(feature = "plugin")]
        if let Some(record) = self.plugins.remove(&node) {
            record.retire().settle(node, &mut self.graveyard);
        }
        self.removed.push(node);
        self.gained.retain(|n| *n != node);
        self.unapplied.retain(|n| *n != node);
        // The edges it feeds fade out first: the node stays in the editor,
        // rendering, until they have.
        self.editor.remove_declicked(node);
        self.sweep_gain_targets();
        self.feeds.remove(&node);
        for feeds in self.feeds.values_mut() {
            for sources in feeds.values_mut() {
                sources.retain(|s| s.node() != node);
            }
            feeds.retain(|_, s| !s.is_empty());
        }
        self.feeds.retain(|_, f| !f.is_empty());
        self.fed_edges.remove(&node);
        for sources in self.fed_edges.values_mut() {
            sources.retain(|s| s.node() != node);
        }
        self.fed_edges.retain(|_, s| !s.is_empty());
        Ok(Removal::new(self, node))
    }

    /// The cut of [`Removal::unfaded`]: `node` leaves the editor at the next
    /// block boundary, its edges not faded out.
    pub(crate) fn cut_removal(&mut self, node: NodeKey) {
        if self.editor.is_leaving(node) {
            self.editor.remove(node);
        }
    }

    /// Drops the replacements waiting on `node`, which left the graph, and
    /// holds what the outgoing node's controls were until its unit is gone.
    /// `current` is what the entry held: the newest incoming node's, which
    /// never ran, when a replacement waited.
    fn drop_parked(&mut self, node: NodeKey, current: Option<Held>) {
        // A replacement waiting on it would only fail at its retry, dropping
        // the incoming node then: drop it here, on the control thread.
        let mut stashes = Vec::new();
        for parked in std::mem::take(&mut self.parked) {
            if parked.node == node {
                self.dropped.push(node);
                stashes.extend(parked.stash);
            } else {
                self.parked.push_back(parked);
            }
        }
        // The first stash is the controls of the node that is rendering; the
        // rest, and the entry's, are of incoming nodes that never ran.
        let mut stashes = stashes.into_iter();
        match stashes.next() {
            Some(Stash {
                controls: outgoing, ..
            }) => {
                if let Some(held) = outgoing {
                    self.retiring.push((node, held.controls));
                }
            }
            None => {
                if let Some(held) = current {
                    self.retiring.push((node, held.controls));
                }
            }
        }
    }

    /// The nodes whose waiting replacements a removal dropped since the last
    /// call.
    pub(crate) fn take_dropped(&mut self) -> Vec<NodeKey> {
        std::mem::take(&mut self.dropped)
    }

    /// The nodes removed since the last call: what the session forgets its
    /// own declarations on (modulation, MIDI, inputs), whichever way the
    /// removal came, [`Session::remove`](crate::Session::remove) or the
    /// graph's own.
    pub(crate) fn take_removed(&mut self) -> Vec<NodeKey> {
        std::mem::take(&mut self.removed)
    }

    /// How many nodes the graph holds.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Whether `node` is in the graph, a modulation lane or signal node
    /// included (staged, committed or not).
    pub fn contains(&self, node: impl Into<NodeKey>) -> bool {
        let node = node.into();
        self.editor.spec().topology.nodes.contains_key(&node) && !self.editor.is_leaving(node)
    }

    /// Whether `node` is in what a bounce of the main output forks: an output
    /// reads it, or it feeds one that is read. A bounce's stem names such a
    /// node. A graph whose bus edges do not lower reaches none.
    #[cfg(feature = "export")]
    pub(crate) fn reaches_outputs(&self, node: NodeKey) -> bool {
        self.editor.reaches_outputs(node).unwrap_or(false)
    }
}

impl<F: Float> Graph<F> {
    /// Applies `decl` to the editor through `m`, resolving the keys of the
    /// session's own declarations `own`. A native target's knob is its node's own `Param`
    /// cell, from the node's `ParamSet`; a plugin target's lane starts at the
    /// plugin's mirrored value (the session's record of it,
    /// `Plugin::param_values`). Marks the graph edited when the apply asks
    /// for a commit.
    ///
    /// # Errors
    ///
    /// The apply's refusal: nothing is written, the graph keeps what the last
    /// apply built.
    pub(crate) fn modulate(
        &mut self,
        m: &mut crate::modulation::derived::Derived,
        decl: &tutti_modulation::Declarations<'_>,
        own: &crate::modulation::patched::PatchedMods,
        now: PlayReading,
    ) -> Result<crate::modulation::derived::Applied, crate::modulation::lower::Refusal> {
        let values = &self.values;
        // A node the session hosts no plugin at has no mirror: its lane has
        // no knob to start from. A plugin target waits for its mirror.
        #[cfg(feature = "plugin")]
        let plugins = &self.plugins;
        #[cfg(feature = "plugin")]
        let mirror = |node: NodeKey, id: tutti_units::ParamId| {
            Some(
                plugins
                    .get(&node)
                    .map_or(Some(None), |p| p.param_value(id))?
                    .map(|v| tutti_units::Normalized::clamped(f64::from(v))),
            )
        };
        #[cfg(not(feature = "plugin"))]
        let mirror = |_: NodeKey, _: tutti_units::ParamId| Some(None);
        let applied = m.apply(
            decl,
            own,
            &mut self.editor,
            &|at| values.cell(at.node, at.param),
            &mirror,
            now,
        )?;
        Ok(applied)
    }
}

impl<F: Float> Graph<F> {
    /// Points each hosted plugin's driven parameters at the lanes `state` holds:
    /// where a set of a driven parameter goes.
    #[cfg(feature = "plugin")]
    pub(crate) fn refresh_driven(&self, state: &crate::modulation::ModState) {
        for (&node, hosted) in &self.plugins {
            hosted.driven.replace(state.plugin_lanes(node));
        }
    }
}

impl<F: Float> Graph<F> {
    /// Schedules the source resyncs `m` owes, after the commit that
    /// sent their nodes (`Derived::send_resyncs`).
    pub(crate) fn send_mod_resyncs(&mut self, m: &mut crate::modulation::derived::Derived) {
        // A resync refused for now stays owed (the next update retries); one
        // refused for good is counted (`Derived::resyncs_dropped`).
        if let Err(e) = m.send_resyncs(&mut self.editor) {
            tracing::debug!("modulation: a resync waits: {e}");
        }
        self.pump_local();
    }
}

impl<F: Float> Graph<F> {
    // --- Edges ---

    /// The graph's raw source for an [`OutputPort`].
    fn raw_source(port: OutputPort) -> Option<PortSource> {
        Some(PortSource::Node(RawOut::new(
            port.node(),
            u16::try_from(port.index()).ok()?,
        )))
    }

    /// The graph's raw sources for `ports`, one fed lane each: a port whose
    /// index no `u16` holds is a source that does not exist, named, never dropped.
    fn raw_sources(&self, ports: &[OutputPort]) -> Result<Vec<Option<PortSource>>, MissingSource> {
        ports
            .iter()
            .map(|&port| {
                Self::raw_source(port)
                    .map(Some)
                    .ok_or_else(|| MissingSource::Port {
                        node: port.node(),
                        port: u16::MAX,
                        width: self
                            .shape(port.node())
                            .map_or(0, |s| s.audio_out().count() as usize),
                    })
            })
            .collect()
    }

    /// The graph's raw input port of a node's [`InputPort`], `None` for a main output
    /// channel or an index no port has.
    fn raw_in(port: InputPort) -> Option<RawIn> {
        match port.end() {
            InEnd::Node(node, index) => Some(RawIn::new(node, u16::try_from(index).ok()?)),
            InEnd::Output(_) => None,
        }
    }

    /// The graph's name for `edge`: a direct one, or the feedback edge of
    /// `delay`. `None` for an index no port has, and for a feedback edge into
    /// a main output channel, which the graph has none of.
    pub(crate) fn edge_id(edge: ChannelEdge, delay: Option<Samples>) -> Option<EdgeId> {
        let source = Self::raw_source(edge.source())?;
        match edge.sink().end() {
            InEnd::Node(..) => {
                let at = Self::raw_in(edge.sink())?;
                let from = match (delay, source) {
                    (None, source) => RawEdge::Direct(source),
                    (Some(delay), PortSource::Node(from)) => {
                        RawEdge::Feedback(FeedbackFrom::new(from, delay))
                    }
                    (Some(_), _) => return None,
                };
                Some(EdgeId::into_port(at, from))
            }
            InEnd::Output(channel) => delay
                .is_none()
                .then(|| u16::try_from(channel).ok())
                .flatten()
                .map(|channel| EdgeId::into_output(channel, source)),
        }
    }

    /// The edge `id` names, as the graph stores it: an output channel's source
    /// is a direct edge.
    fn raw_edge(id: EdgeId) -> RawEdge {
        match id {
            EdgeId::Port { from, .. } => from,
            EdgeId::Output { from, .. } => RawEdge::Direct(from),
        }
    }

    /// The graph's name for the edge of `edge`'s ports it holds: the one not
    /// fading out, else the one that is, else the direct name. A patch keeps
    /// one edge, direct or feedback, on a pair of ports.
    pub(crate) fn held_edge_id(&self, edge: ChannelEdge) -> Option<EdgeId> {
        Self::held_edge_id_in(&self.editor, edge)
    }

    /// [`held_edge_id`](Self::held_edge_id) in `editor`'s spec: the one rule
    /// the graph's edge readers and a modulation route onto an edge's gain
    /// resolve an edge by.
    pub(crate) fn held_edge_id_in(editor: &Editor<F>, edge: ChannelEdge) -> Option<EdgeId> {
        let direct = Self::edge_id(edge, None)?;
        let EdgeId::Port {
            at,
            from: RawEdge::Direct(source),
        } = direct
        else {
            return Some(direct);
        };
        let held: Vec<EdgeId> = editor
            .spec()
            .topology
            .edges
            .get(&at)
            .into_iter()
            .flatten()
            .filter(|e| {
                **e == RawEdge::Direct(source)
                    || matches!(e, RawEdge::Feedback(f) if PortSource::Node(f.from) == source)
            })
            .map(|&e| EdgeId::into_port(at, e))
            .collect();
        Some(
            held.iter()
                .copied()
                .find(|id| !Self::fading_out_in(editor, *id))
                .or_else(|| held.first().copied())
                .unwrap_or(direct),
        )
    }

    /// The delay of the edge of `edge`'s ports the graph holds and is not
    /// fading out: `None` for no edge, `Some(None)` for a direct one.
    pub(crate) fn held_delay(&self, edge: ChannelEdge) -> Option<Option<Samples>> {
        let id = self.held_edge_id(edge)?;
        (self.editor.spec().has_edge(id) && !self.fading_out(id)).then_some(
            match Self::raw_edge(id) {
                RawEdge::Direct(_) => None,
                RawEdge::Feedback(f) => Some(f.delay),
            },
        )
    }

    /// The source a raw [`PortSource`] names, `None` for a node the session did
    /// not insert (a lane) or a main input.
    fn lift(&self, source: PortSource) -> Option<OutputPort> {
        match source {
            PortSource::Node(p) => self
                .nodes
                .contains_key(&p.node())
                .then(|| OutputPort::new(p.node(), usize::from(p.port()))),
            PortSource::MainInput(_) => None,
        }
    }

    /// Adds the edge `from -> to`: whether it was new (the graph is marked
    /// edited only then). A new edge **fades in** over
    /// [`DECLICK`](tutti_graph::DECLICK), and an edge that
    /// is fading out is brought back (and counts as new): see
    /// [`Connection::unfaded`](crate::Connection::unfaded).
    ///
    /// A feedback edge (`delay`) is the same edge in every way but its name.
    /// A pair of ports holds one edge: ports that already hold another kind
    /// (a direct one, or a feedback one of another delay) are held as they
    /// are.
    pub(crate) fn add_edge(
        &mut self,
        from: OutputPort,
        to: InputPort,
        delay: Option<Samples>,
    ) -> Result<bool, ConnectError> {
        self.check_wire(None, from, to)?;
        let edge = ChannelEdge::new(from, to);
        let id = Self::edge_id(edge, delay).expect("checked: the ports fit");
        if self.held_delay(edge).is_some_and(|held| held != delay) {
            return Ok(false);
        }
        let leaving = self.fading_out(id);
        let added = self
            .editor
            .connect_edge(id)
            .expect("checked: both ends exist");
        if added || leaving {
            // The edge exists now, so the fade is the editor's to take.
            self.editor
                .set_edge_fade(id, EdgeFade::In)
                .expect("the edge was just wired");
        }
        Ok(added || leaving)
    }

    /// Whether `id` is an edge the session has already taken out and is only
    /// fading to silence.
    fn fading_out(&self, id: EdgeId) -> bool {
        Self::fading_out_in(&self.editor, id)
    }

    fn fading_out_in(editor: &Editor<F>, id: EdgeId) -> bool {
        editor.spec().has_edge(id) && editor.edge_fade(id) == Some(EdgeFade::Out)
    }

    /// Makes the edge `edge` a plain, unfaded connection: no fade in or out
    /// (and no entry, when the fade was all it carried). The step
    /// [`Connection::unfaded`](crate::Connection::unfaded) takes.
    pub(crate) fn harden_edge(&mut self, edge: ChannelEdge) {
        let Some(id) = self.held_edge_id(edge) else {
            return;
        };
        if !self
            .editor
            .edge_fade(id)
            .is_some_and(|fade| fade != EdgeFade::None)
        {
            return;
        }
        self.editor
            .set_edge_fade(id, EdgeFade::None)
            .expect("the edge has a gain entry");
        let plain = self
            .editor
            .spec()
            .gains
            .get(&id)
            .is_some_and(|g| g.source.is_none())
            && self.editor.edge_gain(id) == Some(Gain::UNITY)
            && self.editor.edge_gain_range(id) == Some(EdgeGain::default_range());
        if plain {
            self.editor.clear_edge_gain(id);
            self.sweep_gain_targets();
        }
    }

    /// Removes the edge `from -> to`, its gain with it: whether it was there.
    /// With `hard` false an edge the plan has heard **fades out** first and
    /// leaves the spec when the fade ends (`Editor::finish_fades`), and one
    /// already fading out is not there.
    pub(crate) fn remove_edge(&mut self, from: OutputPort, to: InputPort, hard: bool) -> bool {
        match self.held_edge_id(ChannelEdge::new(from, to)) {
            Some(id) => self.drop_edge(id, hard),
            None => false,
        }
    }

    fn drop_edge(&mut self, id: EdgeId, hard: bool) -> bool {
        let dropped = self.drop_edge_now(id, hard);
        self.sweep_gain_targets();
        dropped
    }

    fn drop_edge_now(&mut self, id: EdgeId, hard: bool) -> bool {
        if !self.editor.spec().has_edge(id) {
            return false;
        }
        let out = self.fading_out(id);
        if out && !hard {
            return false;
        }
        if !hard
            && self.editor.edge_is_live(id)
            && self.editor.set_edge_fade(id, EdgeFade::Out).is_ok()
        {
            return true;
        }
        self.editor.disconnect_edge(id)
    }

    /// Every edge of `to`'s sink the session holds and is not fading out.
    fn live_edges(&self, to: InputPort) -> Vec<EdgeId> {
        let spec = self.editor.spec();
        let all: Vec<EdgeId> = match to.end() {
            InEnd::Node(..) => {
                let Some(at) = Self::raw_in(to) else {
                    return Vec::new();
                };
                spec.topology
                    .edges
                    .get(&at)
                    .into_iter()
                    .flatten()
                    .map(|&from| EdgeId::into_port(at, from))
                    .collect()
            }
            InEnd::Output(channel) => spec
                .topology
                .outputs
                .get(channel)
                .into_iter()
                .flatten()
                .map(|&s| EdgeId::into_output(channel as u16, s))
                .collect(),
        };
        all.into_iter().filter(|id| !self.fading_out(*id)).collect()
    }

    /// What feeds `to`: every source of its set, in the order the graph sums
    /// them (the compiler's: by node, then port, then a main input). Empty
    /// for a port nothing feeds, which reads silence. `to` is an [`InputPort`]
    /// (its sources are [`OutputPort`]s) or an [`EventInputPort`] (its sources are
    /// [`EventOutputPort`]s, every edge the graph holds there, a modulation
    /// lane's included).
    ///
    /// # Errors
    ///
    /// [`ConnectError`] for a node or port that does not exist.
    pub fn sources<P: Fanin>(&self, to: P) -> Result<Vec<P::Source>, ConnectError> {
        to.sources(self)
    }

    pub(crate) fn channel_sources(&self, to: InputPort) -> Vec<OutputPort> {
        // An edge fading out is no longer a source: it is only the tail of
        // the old wiring, until its fade ends.
        self.live_edges(to)
            .into_iter()
            .filter_map(|id| match Self::raw_edge(id) {
                RawEdge::Direct(source) => self.lift(source),
                RawEdge::Feedback(f) => self.lift(PortSource::Node(f.from)),
            })
            .collect()
    }

    /// Feeds `to` from exactly `from`, which the graph sums. A source listed
    /// twice is one source, and the order does not matter (the graph orders
    /// them). Touches nothing, and marks nothing edited, when that is what
    /// the sink already holds. An empty set clears the sink: silence is the empty set.
    /// For an [`EventInputPort`] it takes what the caller wired; a feed's and a
    /// modulation lane's edges stay.
    ///
    /// What is added fades in and what is taken out fades out;
    /// [`SetSources::unfaded`] makes the change step at the next block
    /// boundary instead (as [`Connection::unfaded`](crate::Connection::unfaded)
    /// does for [`connect`](Self::connect)).
    ///
    /// # Errors
    ///
    /// [`ConnectError`], with nothing changed: a node or port that does not
    /// exist, or a node among its own sources.
    pub fn set_sources<P: Fanin>(
        &mut self,
        to: P,
        from: impl IntoIterator<Item = P::Source>,
    ) -> Result<SetSources<'_, P, F>, ConnectError> {
        let from: Vec<P::Source> = from.into_iter().collect();
        let cut = to.set_sources(self, from.clone(), false)?;
        Ok(SetSources::new(self, to, from, cut))
    }

    pub(crate) fn set_channel_sources(
        &mut self,
        to: InputPort,
        from: Vec<OutputPort>,
        hard: bool,
    ) -> Result<Vec<EdgeId>, ConnectError> {
        let mut want: Vec<(PortSource, OutputPort)> = Vec::new();
        for port in from {
            self.check_wire(None, port, to)?;
            let source = Self::raw_source(port).ok_or(ConnectError::NoSuchOutPort(port))?;
            want.push((source, port));
        }
        self.check_in(None, to)?;
        if matches!(to.end(), InEnd::Node(..)) && Self::raw_in(to).is_none() {
            return Err(ConnectError::NoSuchInPort(to));
        }
        want.sort_by_key(|(source, _)| *source);
        want.dedup_by_key(|(source, _)| *source);
        // What the sink holds and is not asked for goes (fading out, if it
        // has been heard); what it is asked for and lacks comes (fading in).
        // What it already holds is left alone, so a set of what is there
        // touches nothing.
        let mut cut = Vec::new();
        for id in self.live_edges(to) {
            // A feedback edge is a patch's: a set of sources leaves it.
            let RawEdge::Direct(held) = Self::raw_edge(id) else {
                continue;
            };
            let keep = want.iter().any(|(w, _)| *w == held);
            if !keep {
                self.drop_edge(id, hard);
                cut.push(id);
            }
        }
        for (_, port) in want {
            self.add_edge(port, to, None)?;
            if hard {
                self.harden_edge(ChannelEdge::new(port, to));
            }
        }
        Ok(cut)
    }

    /// Takes the edges `ids` out at the next block boundary, ones already
    /// fading out included: the step [`SetSources::unfaded`] takes.
    pub(crate) fn cut_edges(&mut self, ids: &[EdgeId]) {
        for &id in ids {
            self.drop_edge(id, true);
        }
    }

    /// Connects `from` to `to` and returns the connection, which a gain can
    /// follow: `g.connect(osc.output(0), lp.input(0))?.gain(Gain::new(0.5))?`.
    ///
    /// What the two ends are says what is connected:
    ///
    /// - an [`OutputPort`] into an [`InputPort`]: **one channel**
    ///   ([`MainOutput::channel`](crate::MainOutput::channel) is the main output's channel);
    /// - a [`Key`] (or [`NodeKey`]) into a key, or into [`MainOutput`](crate::MainOutput): **a main
    ///   bus**, channel `c` of the source into channel `c` of the sink. The two
    ///   must be the same width. A bus into the main output may be narrower than it:
    ///   it is placed by speaker, on the topology the main output was declared with,
    ///   else on the engine's order for the main output's width
    ///   ([`Fold::to_channels`](tutti_buffers::Fold::to_channels)), so a mono source
    ///   feeds both channels of a stereo main output at gain 1.0. A placement that
    ///   would weight a channel (a centre into a main output with none) is refused:
    ///   a weighted fold is a bus edge. A connection never truncates;
    /// - a [`BusOutputPort`] into a [`BusInputPort`] (`key.bus_output(i)`,
    ///   `key.bus_input(i)`) or into [`MainOutput`](crate::MainOutput): **a bus edge**, a fold between two
    ///   declared topologies, lowered at the commit to one weighted lane per
    ///   contribution (`Fold::contributions`) and summed with any other source
    ///   of the sink's ports. Into the main output it folds to the topology the main output
    ///   was declared with
    ///   ([`Session::declare_main_output_topology`](crate::Session::declare_main_output_topology)).
    ///   Its lanes carry the fold's weights and no gain of their own;
    /// - an [`EventOutputPort`] into an [`EventInputPort`] (`key.event_output(0)`,
    ///   `key.event_input(0)`): **an event edge**. Events merge by offset at the
    ///   sink, and an event edge is never faded (a note-off is a message, not
    ///   a level), so `.unfaded()` on a [`Connection`] or a
    ///   [`Disconnection`] changes nothing for it.
    ///
    /// It **adds**: what already feeds the sink stays (the graph sums them),
    /// and an edge already connected is kept once. To replace what feeds a
    /// sink, [`set_sources`](Self::set_sources).
    ///
    /// # Errors
    ///
    /// [`ConnectError`], with nothing stored: a node or port that does not
    /// exist, a node fed by itself, a node with no main bus on the side used,
    /// two main buses of different widths, or, for a bus edge, the
    /// [`BusError`](tutti_graph::BusError) (a fold that does not exist is `FoldError`, never a silent
    /// drop).
    pub fn connect<O: Outlet, T: Inlet<O::Wire>>(
        &mut self,
        from: O,
        to: T,
    ) -> Result<Connection<'_, O::Wire, F>, ConnectError> {
        let (from, to) = (from.out(), to.sink());
        let edges = <O::Wire as Wire>::connect(self, from, to)?;
        Ok(Connection::new(self, edges, from, to))
    }

    /// The edge of one channel wire, delayed by `delay` for a feedback edge:
    /// what [`connect`](Self::connect) and a patch's feedback wire both add.
    pub(crate) fn add_channel_wire(
        &mut self,
        from: OutputPort,
        to: InputPort,
        delay: Option<Samples>,
    ) -> Result<Vec<(ChannelEdge, bool)>, ConnectError> {
        let added = self.add_edge(from, to, delay)?;
        Ok(vec![(ChannelEdge::new(from, to), added)])
    }

    /// The edges of one main bus wire, delayed by `delay` for feedback
    /// edges.
    pub(crate) fn add_main_wire(
        &mut self,
        from: NodeKey,
        to: MainSink,
        delay: Option<Samples>,
    ) -> Result<Vec<(ChannelEdge, bool)>, ConnectError> {
        let wires = self.main_wires(None, from, to)?;
        let mut edges = Vec::with_capacity(wires.len());
        for (out, input) in wires {
            let added = self.add_edge(out, input, delay)?;
            edges.push((ChannelEdge::new(out, input), added));
        }
        Ok(edges)
    }

    /// Takes the edge `from -> to` out, its gain with it (for a bus edge, its
    /// lanes and weights; the edges and gains the author set stay). The
    /// returned [`Disconnection`] says whether it was connected
    /// ([`was_connected`](Disconnection::was_connected)), and the graph is
    /// marked edited when it was. For a main bus it takes out the edges
    /// [`connect`](Self::connect) adds.
    ///
    /// **The edge fades out** over [`DECLICK`](tutti_graph::DECLICK),
    /// from the weight it has, and leaves the graph when the fade
    /// ends (the next [`update`](crate::Session::update) after that drops it
    /// from the spec). It is already not a source of its sink
    /// ([`sources`](Self::sources)), and connecting it again brings it back
    /// from where the fade has got to. An edge no plan has heard (connected
    /// since the last commit) has nothing to fade and goes at once.
    /// [`Disconnection::unfaded`] cuts at a block boundary, as
    /// `tutti_graph::Editor` does: for a test, or an analysis graph nobody
    /// listens to.
    ///
    /// # Errors
    ///
    /// [`ConnectError`] for a node or port that does not exist; nothing
    /// changes. An edge that is not there is not an error:
    /// [`was_connected`](Disconnection::was_connected) is false.
    pub fn disconnect<O: Outlet, T: Inlet<O::Wire>>(
        &mut self,
        from: O,
        to: T,
    ) -> Result<Disconnection<'_, O::Wire, F>, ConnectError> {
        let (from, to) = (from.out(), to.sink());
        let was_connected = <O::Wire as Wire>::disconnect(self, from, to, false)?;
        Ok(Disconnection::new(self, was_connected, from, to))
    }

    pub(crate) fn add_bus_edge(
        &mut self,
        from: BusOutputPort,
        to: BusInputPort,
    ) -> Result<(), ConnectError> {
        let at = Self::bus_sink(to);
        let was = self.editor.spec().bus_fade(from, at);
        match to.0 {
            BusEnd::Node(to) => self.editor.connect_bus(from, to),
            BusEnd::MainOutput => self.editor.connect_bus_to_main_output(from),
        }?;
        // A new bus edge, or one on its way out, fades in: each lane of its
        // fold does.
        if was.is_none_or(|fade| fade == EdgeFade::Out) {
            self.editor.set_bus_fade(from, at, EdgeFade::In);
        }
        Ok(())
    }

    fn bus_sink(to: BusInputPort) -> Option<NodeBus> {
        match to.0 {
            BusEnd::Node(bus) => Some(bus),
            BusEnd::MainOutput => None,
        }
    }

    pub(crate) fn remove_bus_edge(
        &mut self,
        from: BusOutputPort,
        to: BusInputPort,
        hard: bool,
    ) -> bool {
        let at = Self::bus_sink(to);
        let Some(fade) = self.editor.spec().bus_fade(from, at) else {
            return false;
        };
        if fade == EdgeFade::Out && !hard {
            return false;
        }
        if !hard && self.editor.bus_edge_is_live(from, at) {
            self.editor.set_bus_fade(from, at, EdgeFade::Out);
            return true;
        }
        match to.0 {
            BusEnd::Node(to) => self.editor.disconnect_bus(from, to),
            BusEnd::MainOutput => self.editor.disconnect_bus_from_main_output(from),
        }
    }

    /// Makes the bus edge `from -> to` a plain, unfaded one.
    pub(crate) fn harden_bus_edge(&mut self, from: BusOutputPort, to: BusInputPort) {
        self.editor
            .set_bus_fade(from, Self::bus_sink(to), EdgeFade::None);
    }

    /// What feeds a bus edge's sink (an input bus of a node, or the main output), in
    /// source order. An edge fading out is no longer a source.
    ///
    /// # Errors
    ///
    /// [`ConnectError::NoSuchNode`] when the bus's node is not in the graph.
    pub fn bus_sources(&self, to: impl Inlet<BusWire>) -> Result<Vec<BusOutputPort>, ConnectError> {
        let to = to.sink();
        if let BusEnd::Node(bus) = to.0
            && !self.contains(bus.node())
        {
            return Err(ConnectError::NoSuchNode(bus.node()));
        }
        let spec = self.editor.spec();
        let feeds = match to.0 {
            BusEnd::Node(bus) => spec.bus_edges.get(&bus),
            BusEnd::MainOutput => Some(&spec.main_output_sources),
        };
        Ok(feeds.map_or_else(Vec::new, |feeds| {
            feeds
                .iter()
                .filter(|f| f.fade != EdgeFade::Out)
                .map(|f| f.source)
                .collect()
        }))
    }

    /// Gives `edge` a gain lane at `gain`: the declaration of a weighted
    /// wire ([`Connection::gain`](crate::Connection::gain)), which is
    /// structural, as a plain edge aliases where a lane needs a sum. An edge
    /// that has one keeps it at `gain`. The lane's value is then the
    /// [`GainTarget`]'s.
    pub(crate) fn declare_edge_gain(
        &mut self,
        edge: ChannelEdge,
        gain: Gain,
    ) -> Result<(), DeclarationError> {
        if !gain.get().is_finite() {
            return Err(DeclarationError::NotFinite);
        }
        let Some(id) = self.held_edge_id(edge) else {
            return Ok(());
        };
        if self.fading_out(id) {
            return Ok(());
        }
        // The wire is in the graph (a connection just made it), and a bus
        // lane is not a wire a connection weights: the only refusal left is
        // the gain, checked above.
        let _ = self.editor.set_edge_gain(id, gain);
        Ok(())
    }

    /// Whether `edge` still has the gain lane its target was made for: it is
    /// in the graph, not fading out, and holds an entry.
    fn has_gain_lane(&self, edge: ChannelEdge) -> bool {
        let ends = [Some(edge.source().node()), edge.sink().node()];
        ends.into_iter()
            .flatten()
            .all(|node| self.nodes.contains_key(&node))
            && self.held_edge_id(edge).is_some_and(|id| {
                !self.fading_out(id) && self.editor.spec().gains.contains_key(&id)
            })
    }

    /// Forgets the gain target of every edge that has lost its lane: removed,
    /// fading out, or cleared. Control thread.
    fn sweep_gain_targets(&mut self) {
        for edge in self.values.gain_edges() {
            if !self.has_gain_lane(edge) {
                self.values.retire_gain(edge);
            }
        }
    }

    /// The gain target of `edge`, made on the first ask and seeded with the
    /// lane's value.
    ///
    /// # Errors
    ///
    /// [`GainTargetError::NoLane`] when the edge is not in the graph or has
    /// no gain lane, [`GainTargetError::BusLane`] for a lane of a bus edge.
    pub fn gain_target(
        &self,
        from: OutputPort,
        to: InputPort,
    ) -> Result<GainTarget, GainTargetError> {
        let edge = ChannelEdge::new(from, to);
        let id = self
            .held_edge_id(edge)
            .ok_or(GainTargetError::NoLane(edge))?;
        match self.editor.check_gain_edge(id) {
            Ok(()) => {}
            Err(EdgeGainError::BusLane { .. }) => return Err(GainTargetError::BusLane(edge)),
            Err(_) => return Err(GainTargetError::NoLane(edge)),
        }
        if !self.has_gain_lane(edge) {
            return Err(GainTargetError::NoLane(edge));
        }
        let seed = self.editor.edge_gain(id).unwrap_or(Gain::UNITY);
        self.values.provide_gain(edge, seed);
        if let Some(cell) = self.editor.edge_gain_effective_cell(id) {
            self.values.bind_gain_lane(edge, cell);
        }
        Ok(GainTarget::new(edge))
    }

    pub(crate) fn clear_edge_gain_of(&mut self, edge: ChannelEdge) -> bool {
        let Some(id) = self.held_edge_id(edge) else {
            return false;
        };
        if self.fading_out(id) {
            return false;
        }
        // A fade in is not the author's gain: the edge goes on rising, to unity.
        let cleared = if self.editor.edge_fade(id) == Some(EdgeFade::In) {
            if let Some(source) = self.editor.spec().gains.get(&id).and_then(|g| g.source) {
                self.editor.disconnect_edge_gain(id, source);
            }
            self.editor
                .set_edge_gain(id, Gain::UNITY)
                .expect("the lane has its entry");
            self.editor
                .set_edge_gain_range(id, EdgeGain::default_range())
                .expect("the lane has its entry");
            true
        } else {
            self.editor.clear_edge_gain(id)
        };
        self.sweep_gain_targets();
        cleared
    }

    /// The buses `node` declares, input and output, as its shape holds them
    /// (`Shape::buses_in`, `buses_out`).
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_buses(&self, node: impl Into<NodeKey>) -> Result<(Buses, Buses), NoSuchNode> {
        self.shape_of(node.into())
            .map(|s| (*s.buses_in(), *s.buses_out()))
    }

    /// Records why `node` has no pass, if it has none, and whether it
    /// bypasses itself: what its mode and mix targets check a write against.
    /// Called wherever a node's shape is taken (an insert, a replacement).
    fn note_pass(&self, node: NodeKey) {
        let no_pass = self.editor.check_pass(node).err();
        self.values
            .provide_node_controls(node, no_pass, self.editor.bypasses_itself(node));
    }

    /// Hands the editor the controls written since the last call: each
    /// node's mode and mix and each edge's gain, as the editor's own
    /// controls, which a running node reads from its next block with no
    /// commit and no edit. A control whose node or edge has since left the
    /// graph is dropped.
    ///
    /// A hosted plugin with a bypass of its own is not bypassed by the
    /// executor: the host writes the plugin's bypass with the mode
    /// (`PluginHandle::set_bypassed`) and compares it on every control tick.
    /// Off the main thread an in-process plugin's write is lost, and it is
    /// kept only by a tick on the main thread.
    pub(crate) fn apply_controls(&mut self) {
        self.sweep_gain_targets();
        for write in self.values.take_writes() {
            match write {
                Write::Mode(node, mode) => {
                    if self.editor.is_leaving(node) || self.editor.set_mode(node, mode).is_err() {
                        continue;
                    }
                    // A plugin with a bypass of its own keeps running in
                    // `Bypassed` (its node declares it), so its bypass is
                    // written here, once per change. `set_bypassed` leaves a
                    // plugin without one alone.
                    #[cfg(feature = "plugin")]
                    self.write_own_bypass(node);
                }
                Write::Mix(node, mix) => {
                    if !self.editor.is_leaving(node) {
                        let _ = self.editor.set_mix(node, mix);
                    }
                }
                Write::Gain(edge, gain) => {
                    if let Some(id) = self.held_edge_id(edge)
                        && !self.fading_out(id)
                    {
                        let _ = self.editor.set_edge_gain(id, gain);
                    }
                }
            }
        }
    }

    /// Writes the bypass of the plugin hosted at `node`, if any, to what the
    /// node's mode says: on every change of mode, and when a plugin enters the
    /// node (an insert, a host, a replacement or a reload). A plugin without a
    /// bypass of its own is left alone. The write is not assumed applied:
    /// [`reconcile_own_bypass`](Self::reconcile_own_bypass) compares on every
    /// tick, and a write that never reached the plugin is written again there.
    #[cfg(feature = "plugin")]
    pub(crate) fn write_own_bypass(&mut self, node: NodeKey) {
        let Ok(mode) = self.mode(node) else { return };
        if let Some(hosted) = self.plugins.get_mut(&node) {
            hosted
                .bypass
                .assert_mode(&hosted.handle, &hosted.mirror, mode);
        }
    }

    /// Makes every healthy hosted plugin's own bypass the node's mode, on the
    /// control tick and with no round trip (`BypassSync::reconcile`): an
    /// in-process plugin's bypass is read, without waiting for its instance, and
    /// an out-of-process plugin's is compared with its mirrored parameter values. A
    /// plugin that differs, or whose write never reached it, is written again,
    /// each episode counted once
    /// ([`Plugin::bypass_writes_unapplied`](crate::Plugin::bypass_writes_unapplied)).
    /// A plugin that refused the mode is not written again until the node's mode
    /// changes: the refusal is latched, and counted as an episode only when the
    /// plugin held another bypass.
    ///
    /// Until a plugin is back in the node's mode the executor does not bypass its
    /// node, so it plays processed audio under `Bypassed` for that long: a tick
    /// or two for an in-process plugin; for an out-of-process one until the plugin
    /// reports its change, or a dropped write is retried (the wait doubles up to
    /// 32 ticks). An out-of-process plugin that refuses a delivered write is not seen. An
    /// in-process plugin's bypass is kept only on a session ticked on the main
    /// thread (its write and read are the main thread's); an in-process plugin on
    /// another thread's tick is not refused, and its node stays unbypassed under
    /// `Bypassed`.
    #[cfg(feature = "plugin")]
    pub(crate) fn reconcile_own_bypass(&mut self) {
        let wants: Vec<(NodeKey, tutti_graph::NodeMode)> = self
            .plugins
            .keys()
            .filter_map(|&node| Some((node, self.mode(node).ok()?)))
            .collect();
        for (node, want) in wants {
            if let Some(hosted) = self.plugins.get_mut(&node)
                && hosted.is_healthy()
            {
                hosted
                    .bypass
                    .reconcile(&hosted.handle, &hosted.mirror, want);
            }
        }
    }

    /// `node`'s mode as the editor holds it, [`Active`](tutti_graph::NodeMode::Active) for a node
    /// never given one: [`ModeTarget`](crate::ModeTarget) holds the value a
    /// write has just made, which the editor takes at the next update.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[cfg(feature = "plugin")]
    pub(crate) fn mode(
        &self,
        node: impl Into<NodeKey>,
    ) -> Result<tutti_graph::NodeMode, NoSuchNode> {
        let node = node.into();
        self.shape_of(node)?;
        Ok(self.editor.mode(node))
    }

    /// The graph's taps: open and close audio and event copies of it.
    pub fn taps(&mut self) -> Taps<'_, F> {
        Taps { graph: self }
    }

    /// The graph's level meters.
    pub fn meters(&mut self) -> Meters<'_, F> {
        Meters { graph: self }
    }

    /// Closes the taps whose readers were dropped, and returns how many.
    /// The session's [`Reclaim`](crate::Phase::Reclaim) phase runs it.
    pub(crate) fn prune_taps(&mut self) -> usize {
        let pruned = self.editor.prune_taps();
        if pruned > 0 {
            let open = &self.editor.spec().topology.taps;
            self.output_taps.retain(|id, _| open.contains_key(id));
            // A held reader keeps its tap alive, and a claimed one has left the map.
            debug_assert!(
                self.reopened.keys().all(|id| match id {
                    MainOutputReader::Tap(tap) => open.contains_key(tap),
                    MainOutputReader::Meter(_) => true,
                }),
                "no held reader names a pruned tap"
            );
        }
        pruned
    }

    /// Closes the event taps whose readers were dropped, and returns how many.
    /// The session's [`Reclaim`](crate::Phase::Reclaim) phase runs it.
    pub(crate) fn prune_event_taps(&mut self) -> usize {
        self.editor.prune_event_taps()
    }

    /// Closes the meters whose readers were dropped, and returns how many.
    /// The session's [`Reclaim`](crate::Phase::Reclaim) phase runs it.
    pub(crate) fn prune_meters(&mut self) -> usize {
        let pruned = self.editor.prune_meters();
        if pruned > 0 {
            let open = &self.editor.spec().topology.meters;
            // A held reader keeps its meter alive, and a claimed one has left the map.
            debug_assert!(
                self.reopened.keys().all(|id| match id {
                    MainOutputReader::Meter(meter) => open.contains_key(meter),
                    MainOutputReader::Tap(_) => true,
                }),
                "no held reader names a pruned meter"
            );
        }
        pruned
    }

    // --- Shape ---

    /// The graph's main output count.
    pub fn outputs(&self) -> usize {
        self.editor.spec().topology.outputs.len()
    }

    pub(crate) fn shape(&self, node: NodeKey) -> Option<tutti_graph::Shape> {
        self.editor.shapes().get(&node).copied()
    }

    /// The shape of `node`, or the refusal for a key no node has.
    pub(crate) fn shape_of(&self, node: NodeKey) -> Result<tutti_graph::Shape, NoSuchNode> {
        if !self.contains(node) {
            return Err(NoSuchNode::new(node));
        }
        self.shape(node).ok_or(NoSuchNode::new(node))
    }

    /// `node`'s input port count.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_inputs(&self, node: impl Into<NodeKey>) -> Result<usize, NoSuchNode> {
        self.shape_of(node.into())
            .map(|s| s.audio_in().count() as usize)
    }

    /// `node`'s output port count.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_outputs(&self, node: impl Into<NodeKey>) -> Result<usize, NoSuchNode> {
        self.shape_of(node.into())
            .map(|s| s.audio_out().count() as usize)
    }

    /// The latency `node` reports: the shape the editor holds, read when the
    /// node was inserted (prepared at the graph's rate) and moved since only
    /// by a re-prepare or a hosted plugin's latency change.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_latency(&self, node: impl Into<NodeKey>) -> Result<Samples, NoSuchNode> {
        self.shape_of(node.into()).map(|s| s.latency.samples())
    }

    /// What a plugin's view reports of `node`: the figures the graph holds.
    #[cfg(feature = "plugin")]
    pub(crate) fn plugin_figures(&self, node: NodeKey) -> crate::plugin_diagnostics::Figures {
        crate::plugin_diagnostics::Figures {
            latency: self.node_latency(node).unwrap_or_default(),
            tail: self.node_tail(node).unwrap_or_default(),
        }
    }

    /// The tail `node` reports.
    ///
    /// # Errors
    ///
    /// [`NoSuchNode`] when `node` is not in the graph.
    #[must_use = "the call refuses a node that does not exist"]
    pub fn node_tail(&self, node: impl Into<NodeKey>) -> Result<Tail, NoSuchNode> {
        self.shape_of(node.into()).map(|s| s.tail)
    }

    /// The generation of the main output the next commit carries
    /// ([`MainOutputId`](tutti_graph::MainOutputId)); a restart names it.
    #[cfg(feature = "device")]
    pub(crate) fn main_output_id(&self) -> tutti_graph::MainOutputId {
        self.editor.spec().main_output_id
    }

    /// The topology the main output was declared with: the one in force, which
    /// a declaration that waits for a crossfade has not yet replaced.
    ///
    /// # Panics
    ///
    /// Never: the session declares only topologies (at most `MAX_CHANNELS`).
    pub fn main_output_topology(&self) -> &tutti_buffers::ChannelTopology {
        self.editor
            .spec()
            .main_output
            .topology()
            .expect("the session declares topologies, at most MAX_CHANNELS wide")
    }

    /// Whether `main_output` can be a main output, and be placed on `device` when there is
    /// one: not empty (a topology is never wider than the engine renders), and every
    /// channel has a place on the device ([`Fold::to_channels`](tutti_buffers::Fold::to_channels)).
    pub(crate) fn check_main_output(
        main_output: &tutti_buffers::ChannelTopology,
        device: Option<&tutti_buffers::ChannelSet>,
    ) -> Result<(), tutti_buffers::FoldError> {
        use tutti_buffers::BufferError;
        if main_output.width().count() == 0 {
            return Err(BufferError::ZeroWidth.into());
        }
        if let Some(device) = device {
            tutti_buffers::Fold::<f32>::to_channels(
                &tutti_buffers::ChannelSet::from(*main_output),
                device,
            )
            .build()?;
        }
        Ok(())
    }

    /// What the engine takes the device of `device` channels to be, and
    /// whether that was stated. `None` before an engine is built over this
    /// graph.
    pub(crate) fn output_placement(
        &self,
        device: ChannelLayout,
    ) -> Option<tutti_engine::OutputPlacement> {
        self.output.as_ref()?.control.device(device)
    }

    /// The device the engine renders into and what it is for a fold; `None`
    /// with no engine.
    ///
    /// The channels are what was stated for the device, else the engine's
    /// order for its width.
    pub(crate) fn placed_device(&self) -> Option<tutti_buffers::ChannelSet> {
        let placed = self.output.as_ref()?;
        Some(placed.control.device(placed.device).map_or_else(
            || tutti_buffers::ChannelSet::default_for(placed.device),
            |p| p.channels,
        ))
    }

    /// Publishes the device and the main output the output policy is checked
    /// against ([`placed_device`](Self::placed_device),
    /// [`main_output_topology`](Self::main_output_topology)), after any of them changed.
    fn publish_output_facts(&self) {
        let facts = self
            .placed_device()
            .map(|device| crate::policy::OutputFacts {
                device,
                main_output: *self.main_output_topology(),
            });
        *self.values.output_facts().lock() = facts;
    }

    /// The control side of the engine's output folds; `None` with no engine.
    pub(crate) fn output_control(&self) -> Option<&tutti_engine::OutputControl<F>> {
        self.output.as_ref().map(|placed| &placed.control)
    }

    /// Moves the engine to a new output `device`, folding every main output
    /// published into it. A restart's step; a graph with no engine has no
    /// device to move.
    ///
    /// # Errors
    ///
    /// The [`FoldError`](tutti_buffers::FoldError) when the device has no
    /// channels. Nothing is changed.
    #[cfg(feature = "device")]
    pub(crate) fn place_device(
        &mut self,
        device: tutti_engine::OutputPlacement,
    ) -> Result<(), tutti_buffers::FoldError> {
        if let Some(placed) = &mut self.output {
            let width = device.channels.width();
            placed.control.support(width)?;
            placed.control.state_device(device)?;
            placed.device = width;
        }
        self.publish_output_facts();
        Ok(())
    }

    /// Makes the main output declaration last made a cut: the commit that carries
    /// it renders no old main output. A declaration that waits for a running
    /// crossfade is applied now instead, and is the cut.
    pub(crate) fn harden_main_output(&mut self) {
        match self.pending_main_output.take() {
            Some(main_output) => self.apply_declared(main_output, true),
            None => self.editor.set_main_output_fade(None),
        }
    }

    /// Whether a main output declaration waits for the running crossfade to end.
    pub(crate) fn main_output_pending(&self) -> bool {
        self.pending_main_output.is_some()
    }

    /// The refusal of a declaration when it was applied, taken: the session
    /// holds it as its own. See [`apply_refusal`](Self).
    pub(crate) fn take_apply_refusal(&mut self) -> Option<tutti_graph::MainOutputError> {
        self.apply_refusal.take()
    }

    /// The refusal of a declaration when it was applied, not yet taken.
    pub(crate) fn apply_refusal(&self) -> Option<tutti_graph::MainOutputError> {
        self.apply_refusal
    }

    /// Applies the declaration that waited, once the crossfade it waited for
    /// is over: the spec, the readers and the announcement change together.
    /// A refusal now (the device no longer places it, the main outputs in flight are
    /// at their limit) is [`take_apply_refusal`](Self::take_apply_refusal)'s.
    fn apply_pending_main_output(&mut self) {
        if self.editor.main_output_fade_running() {
            return;
        }
        if let Some(main_output) = self.pending_main_output.take() {
            self.apply_declared(main_output, false);
        }
    }

    fn apply_declared(&mut self, main_output: tutti_buffers::ChannelTopology, hard: bool) {
        let applied = self
            .check_declaration(&main_output)
            .and_then(|()| self.apply_main_output(main_output, hard));
        if let Err(e) = applied {
            self.apply_refusal = Some(e);
        }
    }

    /// Declares the main output's topology. A declaration that changes it is the next
    /// main output, and the commit that carries it crossfades the old main output's outputs
    /// into the new main output's over the declick length (`Editor::set_main_output_fade`),
    /// unless `hard`: the new main output takes over at the commit's block.
    ///
    /// While a main output crossfade runs, a declaration that is not `hard` is held
    /// (checked now, applied by [`collect`](Self::collect) once the fade is
    /// over, the newest replacing an older one): the spec, the readers and the
    /// main output in force do not change until then. A declaration refused at the
    /// call drops nothing: the one waiting still applies. The fade is over
    /// when the executor has rendered it, so a held declaration also waits
    /// while no blocks render, and travels with the graph through a restart,
    /// to be checked against the device it finds when it is applied.
    pub(crate) fn declare_main_output(
        &mut self,
        main_output: tutti_buffers::ChannelTopology,
        hard: bool,
    ) -> Result<(), tutti_graph::MainOutputError> {
        self.check_declaration(&main_output)?;
        if !hard && self.editor.main_output_fade_running() {
            self.pending_main_output = Some(main_output);
            self.apply_refusal = None;
            return Ok(());
        }
        self.pending_main_output = None;
        self.apply_refusal = None;
        self.apply_main_output(main_output, hard)
    }

    /// Whether `main_output` can be placed on the device:
    /// [`declare_main_output`](Self::declare_main_output)'s checks.
    fn check_declaration(
        &self,
        main_output: &tutti_buffers::ChannelTopology,
    ) -> Result<(), tutti_graph::MainOutputError> {
        Ok(Self::check_main_output(
            main_output,
            self.placed_device().as_ref(),
        )?)
    }

    fn apply_main_output(
        &mut self,
        main_output: tutti_buffers::ChannelTopology,
        hard: bool,
    ) -> Result<(), tutti_graph::MainOutputError> {
        // A changed declaration is the next main output: its folds are published
        // first, so the commit that carries its id finds them. The engine
        // checks the device again, and a refusal there leaves the graph as it
        // was.
        let set = tutti_buffers::ChannelSet::from(main_output);
        let next = if set == self.editor.spec().main_output {
            None
        } else {
            let id = self.editor.spec().main_output_id.next();
            if let Some(placed) = &self.output {
                placed.control.publish_main_output(id, set, placed.device)?;
            }
            Some(id)
        };
        // Both main outputs render the same nodes, in phase.
        self.editor.set_main_output_fade((!hard).then(|| {
            tutti_graph::Fade::seconds(tutti_graph::DECLICK, self.editor.prepare().sample_rate())
        }));
        let spec = self.editor.spec();
        let before = spec.topology.outputs.len();
        let id = next.unwrap_or(spec.main_output_id);
        self.editor
            .declare_main_output(set, id)
            .expect("the id is new, or the declaration is the one it holds");
        let resized = self.editor.spec().topology.outputs.len() != before;
        if resized {
            // The channels cut took their gain entries with them.
            self.sweep_gain_targets();
        }
        self.reopen_main_output_readers(resized);
        self.publish_output_facts();
        Ok(())
    }

    // --- Latency ---

    /// Whether an edit waits for a commit: what the session's next update
    /// commits on.
    pub fn has_uncommitted_edits(&self) -> bool {
        self.editor.edited()
    }

    /// What a pass that is a function of the editor compares: its revision,
    /// which moves with anything an apply reads of the spec and the shapes, and
    /// the play clock, whose epoch the audio thread moves.
    pub(crate) fn modulation_clock(&self) -> (u64, PlayReading) {
        (self.editor.revision(), self.editor.play_reading())
    }

    /// The compensation of the plan sent last: what the session publishes,
    /// since it is what the executor is handed.
    pub(crate) fn sent_compensation(&self) -> Option<Compensation> {
        self.editor.base().map(|plan| compensation_of(plan))
    }

    /// Publishes the compensation of the plan sent last: the per-channel
    /// pre-roll and the total latency. Nothing before the first plan.
    pub(crate) fn publish_sent(&mut self) {
        if let Some(sent) = self.sent_compensation() {
            self.latency = sent.total();
            self.compensation.set(sent.channels());
        }
    }

    /// The per-channel pre-roll of the plan sent last.
    pub(crate) fn compensation(&self) -> &Arc<crate::PrerollTable> {
        &self.compensation
    }

    /// The total latency of the plan sent last.
    pub(crate) fn latency(&self) -> Samples {
        self.latency
    }

    /// A node's latency moved at runtime (a plugin's latency cell): hand
    /// `latency` — the figure the node's `Shape` declares now, which for a
    /// plugin is `PluginControls::declared_latency` — to the editor
    /// (`Editor::set_latency`), clamped to what PDC compensates, so the next
    /// commit moves PDC to it without touching the running node.
    ///
    /// Returns whether the editor's figure moved.
    #[cfg(feature = "plugin")]
    pub(crate) fn refresh_node_latency(
        &mut self,
        node: impl Into<NodeKey>,
        latency: Latency,
    ) -> bool {
        let node = node.into();
        if !self.nodes.contains_key(&node) {
            return false;
        }
        // Clamped to what PDC compensates, as the editor clamps a latency it
        // probes at insert: `set_latency` refuses a figure past it. Every
        // update hands the plugin's figure again until the editor holds it,
        // so a refusal between a re-prepare's two commits is retried.
        let latency = clamp_latency(latency, self.editor.prepare().sample_rate());
        if self.node_latency(node) == Ok(latency.samples()) {
            return false;
        }
        match self.editor.set_latency(node, latency) {
            Ok(()) => true,
            Err(LatencyError::NotEditable(NotEditable::Repreparing)) => false,
            Err(e) => {
                tracing::error!("graph: latency of {node:?} refused: {e}");
                false
            }
        }
    }

    /// A node's tail ceiling moved at runtime (a plugin's tail-changed
    /// callback): hand `tail` (the ceiling its `Shape` declares now) to the
    /// editor (`Editor::set_tail`), a finite figure past what a node may
    /// declare (`MAX_NODE_TAIL` at the editor's rate) becoming `Unbounded`, so
    /// the next commit moves the plan, the export length and the silence skip
    /// to it without touching the running node. The ceiling moves at that
    /// commit, as a latency does.
    ///
    /// Returns whether the editor's figure moved.
    #[cfg(feature = "plugin")]
    pub(crate) fn refresh_node_tail(&mut self, node: impl Into<NodeKey>, tail: Tail) -> bool {
        let node = node.into();
        if !self.nodes.contains_key(&node) {
            return false;
        }
        // A finite figure past what a node may declare is `Unbounded`, never
        // clamped (a clamp would declare a ceiling shorter than the plugin
        // rings), and so never refused for its length. Every update hands the
        // plugin's figure again until the editor holds it, so a refusal
        // between a re-prepare's two commits is retried.
        let rate = self.editor.prepare().sample_rate();
        let tail = tutti_plugin_types::Processing::new(tail).ceiling(rate);
        if self.node_tail(node) == Ok(tail) {
            return false;
        }
        match self.editor.set_tail(node, tail) {
            Ok(()) => true,
            Err(TailError::NotEditable(NotEditable::Repreparing)) => false,
            Err(e) => {
                tracing::error!("graph: tail of {node:?} refused: {e}");
                false
            }
        }
    }

    // --- Committing and rendering ---

    /// Drain what the executor sent back, freeing the retired units here. A
    /// retired in-process plugin closes on the main thread whichever thread
    /// this is: off the main thread it hands its close to the session's
    /// `MainWork`.
    pub(crate) fn collect(&mut self) {
        let retired = self.editor.collect();
        Self::bury(&mut self.retiring, &retired);
        // An edge whose declick fade has ended leaves the spec (or forgets the
        // fade); the commit that follows compiles it away.
        self.editor.finish_fades();
        self.apply_pending_main_output();
    }

    /// The output ports that lost events since the last call
    /// (`Editor::take_event_losses`).
    pub(crate) fn take_event_losses(
        &mut self,
    ) -> impl Iterator<Item = tutti_graph::EventLoss> + '_ {
        self.editor.take_event_losses()
    }

    /// Refusals no loss entry named (`Editor::take_unreported_event_losses`).
    pub(crate) fn take_unreported_event_losses(&mut self) -> u64 {
        self.editor.take_unreported_event_losses()
    }

    /// The plan sent last.
    #[cfg(feature = "plugin")]
    pub(crate) fn sent_plan(&self) -> Option<Arc<tutti_graph::Plan>> {
        self.editor.base().cloned()
    }

    /// Whether a plan other than `then` has been sent since `then` was the
    /// plan sent last. Holding `then` keeps its address from being reused.
    #[cfg(feature = "plugin")]
    pub(crate) fn sent_since(&self, then: Option<&Arc<tutti_graph::Plan>>) -> bool {
        match (then, self.editor.base()) {
            (Some(then), Some(now)) => !Arc::ptr_eq(then, now),
            (None, None) => false,
            _ => true,
        }
    }

    /// `Editor::commit`. `Sent` clears the edit flag; `Refused` and `Retry` keep it.
    pub(crate) fn commit(&mut self) -> Committed {
        if let Some(refused) = self.unplaceable() {
            return Committed::Refused(refused);
        }
        match self.editor.commit() {
            Ok(rewired) => {
                self.note_rewired(rewired);
                self.refused = None;
                for node in std::mem::take(&mut self.gained) {
                    if !self.unapplied.contains(&node) {
                        self.unapplied.push(node);
                    }
                }
                self.pump_local();
                Committed::Sent
            }
            Err(CommitError::Backpressure | CommitError::NotEditable(NotEditable::Repreparing)) => {
                Committed::Retry
            }
            // Kept edited: an edit the flag does not see (a mix, a mode) can
            // make the same spec compile.
            Err(e) => Committed::Refused(e),
        }
    }

    /// The refusal for a spec whose main output has no fold into the device: the
    /// engine would render that plan as a silent, counted block. A commit
    /// names the pair, and nothing is sent.
    fn unplaceable(&self) -> Option<CommitError> {
        // No engine, no folds: a graph rendered locally places nothing.
        let Placed { control, device } = self.output.as_ref()?;
        let device = *device;
        let spec = self.editor.spec();
        let width = usize::from(spec.main_output.width().count());
        (width > 0 && !control.has_fold(spec.main_output_id, device)).then_some(
            CommitError::Unplaceable {
                main_output: spec.main_output_id,
                width,
                device,
            },
        )
    }

    /// Whether `e` differs from the refusal reported last since a commit was
    /// sent, remembering it: a refusal is reported once, not every update.
    pub(crate) fn newly_refused(&mut self, e: &CommitError) -> bool {
        if self.refused.as_ref() == Some(e) {
            return false;
        }
        self.refused = Some(e.clone());
        true
    }
}

#[cfg(all(test, feature = "plugin"))]
mod tail_tests {
    use super::*;
    use tutti_graph::ForkByClone;
    use tutti_nodes::testing::Const;

    fn graph() -> Graph {
        graph_at(SampleRate::SR_48K)
    }

    fn graph_at(rate: SampleRate) -> Graph {
        Graph::new(
            tutti_buffers::ChannelTopology::STEREO,
            rate,
            MaxBlock::of(Samples::new(64)),
            None,
            test_tempo(),
        )
    }

    /// **The tail and latency limits are the graph's rate's**: sixty and ten
    /// seconds in frames at the graph's rate. A tail at the limit is a figure and
    /// one past it is `Unbounded`; a tail of 4 000 000 frames (83 s at 48 kHz,
    /// 41.7 s at 96 kHz) is `Unbounded` at 48 kHz and a figure at 96 kHz. A
    /// reported latency at the limit is kept and one past it is clamped to it.
    #[test]
    fn plugin_refreshes_use_the_graphs_rate() {
        use tutti_graph::{MAX_NODE_LATENCY, MAX_NODE_TAIL};
        for rate in [SampleRate::SR_48K, SampleRate::SR_96K] {
            let tail_limit = MAX_NODE_TAIL.to_samples_ceil(rate);
            let latency_limit = MAX_NODE_LATENCY.to_samples_ceil(rate);
            // The two rates' limits, spelled out.
            let (want_tail, want_latency) = if rate == SampleRate::SR_48K {
                (Samples::new(2_880_000), Samples::new(480_000))
            } else {
                (Samples::new(5_760_000), Samples::new(960_000))
            };
            assert_eq!((tail_limit, latency_limit), (want_tail, want_latency));

            let tail_after = |frames: Samples| {
                let mut g = graph_at(rate);
                let node = g.add(ForkByClone(Const::mono(0.0)));
                g.commit();
                assert!(g.refresh_node_tail(node, Tail::Finite(frames)), "{rate:?}");
                g.node_tail(node).expect("a node")
            };
            assert_eq!(tail_after(tail_limit), Tail::Finite(tail_limit), "{rate:?}");
            assert_eq!(
                tail_after(tail_limit + Samples::new(1)),
                Tail::Unbounded,
                "{rate:?}"
            );
            let four_million = Samples::new(4_000_000);
            let finite_here = four_million <= tail_limit;
            assert_eq!(finite_here, rate == SampleRate::SR_96K);
            let want = if finite_here {
                Tail::Finite(four_million)
            } else {
                Tail::Unbounded
            };
            assert_eq!(tail_after(four_million), want, "{rate:?}");

            let latency_after = |frames: Samples| {
                let mut g = graph_at(rate);
                let node = g.add(ForkByClone(Const::mono(0.0)));
                g.commit();
                assert!(
                    g.refresh_node_latency(node, Latency::new(frames)),
                    "{rate:?}"
                );
                g.node_latency(node).expect("a node")
            };
            assert_eq!(latency_after(latency_limit), latency_limit, "{rate:?}");
            assert_eq!(
                latency_after(latency_limit + Samples::new(1)),
                latency_limit,
                "{rate:?}"
            );
        }
    }

    /// **A node's tail ceiling follows the figure the host hands the graph,
    /// a finite figure past what a node may declare becomes `Unbounded`, and edits nothing when it has
    /// not moved**: an idle poll must not recompile and republish every
    /// frame. A node the graph does not have is not touched.
    #[test]
    fn refresh_node_tail_follows_the_figure_and_bounds() {
        let mut g = graph();
        let node = g.add(ForkByClone(Const::mono(0.0)));
        g.commit();
        assert!(!g.has_uncommitted_edits());

        let new = Tail::Finite(Samples::new(500));
        assert!(g.refresh_node_tail(node, new), "a moved tail is taken");
        assert_eq!(g.node_tail(node), Ok(new));
        assert!(
            g.has_uncommitted_edits(),
            "the next commit moves the ceiling"
        );
        g.commit();
        assert!(
            !g.refresh_node_tail(node, new),
            "an unmoved tail edits nothing"
        );
        assert!(!g.has_uncommitted_edits());

        let limit = tutti_graph::MAX_NODE_TAIL.to_samples_ceil(g.editor.prepare().sample_rate());
        let past = Tail::Finite(limit + Samples::new(1));
        assert!(g.refresh_node_tail(node, past));
        assert_eq!(
            g.node_tail(node),
            Ok(Tail::Unbounded),
            "a figure past the most a node declares is unbounded: not clamped, not refused"
        );
        g.commit();
        assert!(
            !g.has_uncommitted_edits(),
            "the graph took it: nothing is left to retry"
        );
        assert!(
            !g.refresh_node_tail(node, Tail::Unbounded),
            "the same figure again edits nothing"
        );
        assert!(g.refresh_node_tail(node, Tail::None));
        assert_eq!(g.node_tail(node), Ok(Tail::None));

        assert!(
            !g.refresh_node_tail(NodeKey(9_999), Tail::None),
            "no such node"
        );
    }
}

/// A tempo reader over a constant 120 BPM, for a graph built by hand.
#[cfg(all(test, feature = "plugin"))]
fn test_tempo() -> tutti_timeline::TempoReader {
    let map = tutti_tempo::TempoMap::constant(tutti_units::Bpm::of(120.0)).expect("a tempo");
    tutti_timeline::TempoReader::fixed(Arc::new(map))
}

#[cfg(test)]
mod main_output_fade_tests {
    use super::*;
    use tutti_buffers::Bed;
    use tutti_graph::{FadeLaw, ForkByClone, OutputPort, PortSource};
    use tutti_nodes::testing::Const;

    fn graph() -> (Graph, NodeKey) {
        let mut g = Graph::new(
            tutti_buffers::ChannelTopology::STEREO,
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(64)),
            None,
            #[cfg(feature = "plugin")]
            test_tempo(),
        );
        let node = g.add(ForkByClone(Const::mono(1.0)));
        let node = NodeKey::from(node);
        g.editor
            .wire_outputs([Some(PortSource::Node(OutputPort::new(node, 0))), None])
            .unwrap();
        g.commit();
        (g, node)
    }

    /// **A main output declaration crossfades by the declick unless it is hard**: the
    /// plan of the commit that carries the next main output also renders the old
    /// main output's outputs, the old main output's id and the main output's width naming where
    /// they begin, over the declick length (5 ms, 240 frames at 48 kHz) along
    /// the equal-amplitude law; a hard declaration carries none.
    #[test]
    fn a_main_output_declaration_crossfades_for_the_declick_unless_hard() {
        let (mut g, _) = graph();
        let first = g.editor.spec().main_output_id;
        g.declare_main_output(Bed::Surround51.topology(), false)
            .expect("declares");
        assert!(matches!(g.commit(), Committed::Sent));
        let plan = g.editor.base().expect("a plan");
        let bank = plan
            .main_output_bank()
            .expect("the old main output is carried");
        assert_eq!(bank.old, first);
        assert_eq!(bank.base, 6, "the new main output's width");
        assert_eq!(
            plan.rendered_outputs(),
            6 + 2,
            "and the old main output's after it"
        );
        assert_eq!(plan.main_outputs(), 6);
        assert_eq!(
            (bank.fade.duration, bank.fade.law),
            (Samples::new(240), FadeLaw::EqualAmplitude)
        );

        g.declare_main_output(Bed::Stereo.topology(), true)
            .expect("declares");
        assert!(matches!(g.commit(), Committed::Sent));
        let plan = g.editor.base().expect("a plan");
        assert_eq!(plan.main_output_bank(), None, "a hard declaration cuts");
        assert_eq!(plan.rendered_outputs(), 2);
    }

    /// **A session-owned swap fades where the shape fits and cuts where it
    /// does not**: a node of the running shape swaps in under a crossfade, and
    /// one of another width swaps in as a cut, neither refused.
    #[cfg(feature = "plugin")]
    #[test]
    fn a_session_owned_swap_fades_where_the_shape_fits_and_cuts_where_it_does_not() {
        for (incoming, fades) in [
            (Const::mono(2.0), 1),
            (Const::new(2.0, ChannelLayout::STEREO), 0),
        ] {
            let (mut g, node) = graph();
            g.collect();
            let swapped = g.swap_unit(node, ForkByClone(incoming), None, OnShape::Cut);
            assert!(swapped.is_ok(), "never refused for its shape");
            assert!(matches!(g.commit(), Committed::Sent));
            assert_eq!(g.editor.fades_in_flight(), fades);
        }
    }
}
