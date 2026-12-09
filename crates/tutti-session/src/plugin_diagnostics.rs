//! A hosted plugin's diagnostics and its buses: the counts and figures a host shows beside a
//! plugin, and the graph's
//! bus handles for wiring it.
//!
//! Neither depends on where the plugin runs: a figure that exists only out of
//! process (a server's pid) is `None`, a count that cannot happen in process
//! (a pipeline's missed chunks) is zero, and everything else reads the same.

use crate::BusInputPort;
use tutti_graph::{BusOutputPort, NodeBus};
use tutti_graph_node::MAX_BUSES;
use tutti_plugin_host::PluginControls;
use tutti_plugin_types::{
    BridgeLosses, BusRole, ChunkOutcomes, PipelineCounts, PluginBus, ServerLosses,
    TerminationReason,
};
use tutti_units::{Latency, Tail};

use crate::plugin::HostedPlugin;

/// What the graph holds of a plugin's node: the figures a view is made with.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    pub(crate) compensated: Latency,
    pub(crate) past_limit: bool,
    pub(crate) tail: Tail,
}

/// A plugin's latency as three figures, read from
/// [`Diagnostics::latency_reading`]: what the plugin reports, what its hosting
/// adds, and what the graph compensates.
///
/// The reading is the same in either hosting; only the hosting's figure
/// differs. The plugin's own figure is what a plugin reports of itself, so it
/// moves the moment the plugin says so ([`PluginChange::LatencyChanged`](crate::PluginChange::LatencyChanged)
/// follows it alone); the graph's moves at the next update after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LatencyReading {
    /// The latency the plugin itself reports, as it last said it, before the
    /// graph takes it.
    pub plugin: Latency,
    /// What the plugin's hosting adds to the plugin's own figure: the chunk of
    /// the pipeline that carries a served plugin's audio, and zero for a
    /// plugin that runs in this process.
    pub hosting: Latency,
    /// The latency the graph compensates for the plugin's node, as of the last
    /// update: `plugin` and `hosting` together, but never more than what the
    /// graph can compensate for a node (`past_limit`).
    pub compensated: Latency,
    /// Whether `plugin` and `hosting` together are past what the graph can
    /// compensate for a node, so that `compensated` is that limit and the
    /// plugin's audio is late by the rest
    /// ([`PluginChange::LatencyPastLimit`](crate::PluginChange::LatencyPastLimit)).
    pub past_limit: bool,
}

/// The plugin's own latency and its hosting's, as `hosted` reports them now.
///
/// The cell holds a [`Samples`](tutti_units::Samples) count that the pipeline's
/// chunk is added to; both become a [`Latency`] here, once.
pub(crate) fn declared_latency(hosted: &HostedPlugin) -> (Latency, Latency) {
    let hosting = hosted
        .hosting
        .controls()
        .map_or(Latency::ZERO, |controls| Latency::new(controls.pipeline()));
    (Latency::new(hosted.node.latency()), hosting)
}

/// A hosted plugin's counts and figures, lent by
/// [`Plugin::diagnostics`](crate::Plugin::diagnostics).
///
/// What a host shows in a plugin's corner (its server, its dropouts, its
/// latency), kept off the main surface. What it lost, in events, is
/// [`Plugin::losses`](crate::Plugin::losses).
#[derive(Debug, Clone, Copy)]
pub struct Diagnostics<'a> {
    hosted: &'a HostedPlugin,
    figures: Figures,
}

impl<'a> Diagnostics<'a> {
    pub(crate) fn new(hosted: &'a HostedPlugin, figures: Figures) -> Self {
        Self { hosted, figures }
    }

    /// The OS process id of the `plugin-server` hosting the plugin, or `None`
    /// for a plugin that runs in this process.
    pub fn server_pid(&self) -> Option<u32> {
        self.hosted.handle.server_pid()
    }

    /// The blocks the audio path gave up waiting for, and the replies it took,
    /// over the plugin's life. What the node itself did not render is
    /// [`block_losses`](Self::block_losses). A plugin that runs in this process has no
    /// replies to wait for: both are zero.
    pub fn block_counts(&self) -> PipelineCounts {
        self.hosted.handle.block_counts()
    }

    /// What the node did not render, or the plugin did not take, over the
    /// life of the plugin at this node: blocks with no Processor in hand
    /// (the plugin's own restart's counted apart,
    /// [`restart_silent`](tutti_plugin_host::BlockLosses::restart_silent)),
    /// blocks the plugin failed, blocks it wrote a NaN or an infinity in, and
    /// the entries and input messages it refused. Cumulative, and carried
    /// across a rebuild of the node and a swap of the plugin, as
    /// [`Plugin::losses`](crate::Plugin::losses) is. Counted in blocks and
    /// entries, not events (what such a block costs in MIDI is in `losses`),
    /// and in pieces of a block for a plugin that renders in chunks.
    ///
    /// Not [`block_counts`](Self::block_counts), which are the replies a
    /// served plugin's pipeline waited for: those are the pipeline's, these
    /// are the node's own renders, whichever hosting runs the plugin.
    pub fn block_losses(&self) -> tutti_plugin_host::BlockLosses {
        self.hosted.block_losses()
    }

    /// What became of the chunks the plugin's pipeline had not answered by
    /// the time the node played them (each played as silence: a dropout),
    /// since the plugin was bound: late, refused, skipped or unanswered. A
    /// late chunk means an overloaded plugin or machine (raise the buffer
    /// size); an unanswered one is a loss no count explains. See
    /// [`ChunkOutcomes`] for how the counts add up. All zero for a plugin
    /// that runs in this process, which has no pipeline to be late.
    pub fn chunks(&self) -> ChunkOutcomes {
        self.hosted
            .hosting
            .controls()
            .map_or_else(ChunkOutcomes::default, PluginControls::chunk_outcomes)
    }

    /// What the host side of the plugin's server lost of its own work:
    /// commands it could not hand the bridge (a refused block plays as
    /// silence), responses it could not queue, buffers it leaked, editor
    /// transfers refused, editor requests dropped and tasks left running.
    /// All zero for a plugin that runs in this process.
    pub fn bridge_losses(&self) -> BridgeLosses {
        self.hosted
            .hosting
            .controls()
            .map_or_else(BridgeLosses::default, PluginControls::bridge_losses)
    }

    /// What the plugin's server lost of its own work (commands its render
    /// thread never got, one-way edits the plugin refused, callbacks off the
    /// context its format allows, kept or refused), as the server last told them. Not
    /// [`bridge_losses`](Self::bridge_losses), which are the host side's. All
    /// zero for a plugin that runs in this process; its off-context
    /// calls are in [`off_context_calls`](Self::off_context_calls),
    /// which counts them for every hosting. The counts are the current
    /// server's: a recovery starts a new server, whose counts start at zero.
    pub fn server_losses(&self) -> ServerLosses {
        self.hosted
            .hosting
            .controls()
            .map_or_else(ServerLosses::default, PluginControls::server_losses)
    }

    /// Periodic state snapshots the plugin failed (it refused or did not
    /// answer the save), over the life of the node. The last good snapshot
    /// stays the recovery point.
    pub fn failed_snapshots(&self) -> tutti_units::Calls {
        self.hosted.failed_snapshots.get()
    }

    /// The messages the host cannot translate for an entry it applies, whether
    /// the app's [`midi_map`](crate::Plugin::midi_map) names it or the plugin
    /// declared it (a program change or polyphonic pressure on a channel such
    /// an entry names it for), counted once per
    /// message in a block the plugin ran and cumulative over the plugin at this
    /// node: the message reaches the plugin as MIDI. A block with no Processor
    /// loses the message, which [`block_losses`](Self::block_losses) counts.
    /// Unlike [`block_losses`](Self::block_losses), it starts
    /// again at zero when the plugin is swapped
    /// ([`Session::swap_plugin`](crate::Session::swap_plugin)), as the new plugin
    /// has a translation of its own.
    pub fn untranslatable_messages(&self) -> tutti_units::Messages {
        self.hosted.node.midi_translation().untranslatable()
    }

    /// Parameters a [`PluginDecl`](crate::PluginDecl) declared an initial for
    /// that were not written because the plugin no longer lists them (a rescan
    /// dropped them), over the life of the node. A later patch that declares one
    /// is refused ([`PluginPatchError::NoSuchParam`](crate::PluginPatchError::NoSuchParam)).
    pub fn unlisted_initials(&self) -> tutti_units::Calls {
        self.hosted.unlisted_initials.get()
    }

    /// The callbacks the plugin made off the context its format allows, kept or
    /// refused, over the life of the node: a nonzero count is a plugin that
    /// breaks its format's thread rules. CLAP and VST3 count them; a served
    /// plugin's is the server's, as it last told.
    pub fn off_context_calls(&self) -> tutti_units::Calls {
        self.hosted.off_context_calls()
    }

    /// The plugin's calls into a host callback that panicked over the life of
    /// the node, each contained and answered with the callback's fallback: a
    /// nonzero count is a bug in the host. A served
    /// plugin's is the server's, as it last told.
    pub fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.hosted.panicked_callbacks()
    }

    /// The plugin's latency as three figures, in either hosting: the plugin's
    /// own, its hosting's and the graph's. Asks the plugin nothing: it reads
    /// what the plugin last reported and the graph last took.
    pub fn latency_reading(&self) -> LatencyReading {
        let (plugin, hosting) = declared_latency(self.hosted);
        LatencyReading {
            plugin,
            hosting,
            compensated: self.figures.compensated,
            past_limit: self.figures.past_limit,
        }
    }

    /// Whether the chunk the node submitted last, and has not played yet, has
    /// been answered (`true` with none in flight, and always in process).
    ///
    /// For a host driving the graph by hand, block by block, with no device
    /// clock: it waits on this before the next block, so that block plays the
    /// answer and not a dropout ([`chunks`](Self::chunks)). A
    /// live host does not wait: the device's callback period is the deadline.
    pub fn chunk_in_flight_answered(&self) -> bool {
        self.hosted
            .hosting
            .controls()
            .is_none_or(tutti_plugin_host::PluginControls::chunk_in_flight_answered)
    }

    /// The tail the graph holds for the node, as of the last update: what the
    /// plugin reports, which may be unbounded or not yet reported.
    pub fn tail(&self) -> Tail {
        self.figures.tail
    }

    /// Whether the node follows the project's meter (the time signature and bar
    /// it tells the plugin). True for every plugin the session hosts.
    pub fn follows_project_meter(&self) -> bool {
        self.hosted.node.has_meter()
    }

    /// Ends the plugin's server process: the death follows as it would for any
    /// crash ([`PluginHealth::Died`](crate::PluginHealth::Died), with
    /// `reason` as its cause), and recovery, if on, reloads it. Nothing for a
    /// plugin that runs in this process. Not for the audio thread.
    pub fn terminate(&self, reason: TerminationReason) {
        self.hosted.handle.terminate(reason);
    }
}

/// A plugin's buses as the graph's bus handles, lent by
/// [`Plugin::buses`](crate::Plugin::buses): what to wire with
/// a bus connection ([`BusOutputPort`] into [`BusInputPort`]).
///
/// `connect(kick.bus_output(0), comp.buses().input(1).unwrap())` feeds a plugin's
/// second input bus: no loader marks a sidechain (CLAP and AU have no marker and
/// VST3 says aux), so an app wires a key input by index. A bus index here is the graph's bus index, the plugin's own bus
/// order, so each handle is the one `key.bus_input(i)` and `key.bus_output(i)` name.
/// The graph tracks [`MAX_BUSES`] of a side: a plugin with more has its later
/// buses reached by port.
#[derive(Debug, Clone, Copy)]
pub struct PluginBuses<'a> {
    node: tutti_graph_node::NodeKey,
    inputs: &'a [PluginBus],
    outputs: &'a [PluginBus],
}

impl<'a> PluginBuses<'a> {
    pub(crate) fn new(node: tutti_graph_node::NodeKey, hosted: &'a HostedPlugin) -> Self {
        Self::over(
            node,
            hosted.handle.input_buses(),
            hosted.handle.output_buses(),
        )
    }

    fn over(
        node: tutti_graph_node::NodeKey,
        inputs: &'a [PluginBus],
        outputs: &'a [PluginBus],
    ) -> Self {
        Self {
            node,
            inputs,
            outputs,
        }
    }

    /// Bus `index` of this node (below [`MAX_BUSES`], so it fits the `u8`).
    fn bus(&self, index: usize) -> NodeBus {
        NodeBus::new(self.node, index as u8)
    }

    /// The main input bus, if the plugin has an input.
    pub fn main_input(&self) -> Option<BusInputPort> {
        let index = self
            .inputs
            .iter()
            .position(|bus| bus.role == BusRole::Main)?;
        self.input(index)
    }

    /// Input bus `index`, in the plugin's bus order.
    pub fn input(&self, index: usize) -> Option<BusInputPort> {
        (index < self.inputs.len().min(MAX_BUSES)).then(|| BusInputPort::node(self.bus(index)))
    }

    /// Output bus `index`, in the plugin's bus order: the main bus is the one
    /// the plugin marks main, and the rest are its extra outputs.
    pub fn output(&self, index: usize) -> Option<BusOutputPort> {
        (index < self.outputs.len().min(MAX_BUSES)).then(|| BusOutputPort::Node(self.bus(index)))
    }

    /// How many input buses the graph tracks.
    pub fn input_count(&self) -> usize {
        self.inputs.len().min(MAX_BUSES)
    }

    /// How many output buses the graph tracks.
    pub fn output_count(&self) -> usize {
        self.outputs.len().min(MAX_BUSES)
    }
}
