//! Why an editor call was refused.

use tutti_buffers::ChannelLayout;
use tutti_units::{Latency, Samples};

use crate::compile::{CompileError, VerifyError};
use crate::exec::QUEUE_CAPACITY;
use crate::model::spec::GraphInvalid;
use crate::{EventTapId, MeterId, NodeKey, TapId};

/// Why [`Editor::commit`](crate::Editor::commit) failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CommitError {
    /// The spec is malformed.
    #[error("graph is invalid ({} faults)", .0.len())]
    Invalid(Vec<GraphInvalid>),
    /// The spec did not compile against the units' shapes.
    #[error("{0}")]
    Compile(CompileError),
    /// A node in the spec has no unit — it was added to the spec directly
    /// rather than through [`Editor::insert`](crate::Editor::insert).
    #[error("node {} has no unit", .node.0)]
    MissingUnit {
        /// The node.
        node: NodeKey,
    },
    /// [`QUEUE_CAPACITY`] commits are out. Nothing was compiled or sent and
    /// the plan did not advance; retry once the executor has run a block.
    #[error("{} commits in flight", QUEUE_CAPACITY)]
    Backpressure,
    /// The editor is not open to an edit: a re-prepare is between its halves,
    /// or it is poisoned. Nothing was compiled or sent.
    #[error(transparent)]
    NotEditable(#[from] NotEditable),
    /// The graph bypasses, mixes or drives the mix of a node with no pass
    /// ([`Editor::check_pass`](crate::Editor::check_pass)): its input would go where a guess put it.
    /// Nothing was compiled or sent, and the last plan goes on sounding.
    ///
    /// **Recovery:** it is usually a node replaced while bypassed or mixed. Set
    /// that node's mode to [`Active`](crate::NodeMode::Active)
    /// ([`Editor::set_mode`](crate::Editor::set_mode)), its mix to [`Mix::WET`](tutti_units::Mix::WET) ([`Editor::set_mix`](crate::Editor::set_mix)),
    /// or take the lane off its mix, and commit again; or declare the node's
    /// buses so it has a pass.
    #[error("node {} is bypassed or mixed with no pass: {error}", .node.0)]
    Unplaced {
        /// The node.
        node: NodeKey,
        /// What it would need to declare.
        error: crate::PassError,
    },
    /// The graph has more main outputs than the host running the executor
    /// can take ([`Limits::max_main_outputs`](crate::Limits::max_main_outputs), set with
    /// [`Editor::set_limits`](crate::Editor::set_limits)). Nothing was compiled or sent.
    #[error("{outputs} main outputs; the host takes {limit}")]
    TooManyOutputs {
        /// The graph's main outputs.
        outputs: usize,
        /// The host's limit.
        limit: usize,
    },
    /// The spec's main output generation has no folds at its width: the host that
    /// folds the main output into a device was never told of `main_output`
    /// ([`Editor::set_main_output_gate`](crate::Editor::set_main_output_gate)). Nothing was
    /// sent, and the last plan goes on sounding.
    ///
    /// **Recovery:** publish the main output's folds with the host, then commit.
    #[error("main output {main_output} has no folds at {outputs} channels")]
    MainOutputNotPublished {
        /// The main output generation the spec carries.
        main_output: crate::MainOutputId,
        /// The plan's main outputs.
        outputs: usize,
    },
    /// The main output has no fold into the device it renders to: `main_output` at `width`
    /// channels has no place on the `device` ([`MainOutputId`](crate::MainOutputId), and a
    /// device has no order for, or a declaration it cannot take). Nothing was
    /// sent, and the last plan goes on sounding. Raised by the host that owns
    /// the device, not by the editor.
    ///
    /// **Recovery:** declare a main output the device can place, or widen the
    /// device.
    #[error("main output {main_output} at {width} channels has no place on a {device:?} device")]
    Unplaceable {
        /// The main output generation the spec carries.
        main_output: crate::MainOutputId,
        /// The plan's main outputs.
        width: usize,
        /// The device's channels.
        device: ChannelLayout,
    },
    /// A re-prepare asked for a larger block than the host running the
    /// executor can take ([`Limits::max_block`](crate::Limits::max_block)). Nothing was sent; the
    /// graph runs on at its current `Prepare`.
    #[error("a {max_block}-frame MaxBlock; the host takes {limit}")]
    BlockTooLong {
        /// The `MaxBlock` asked for.
        max_block: usize,
        /// The host's limit.
        limit: usize,
    },
    /// A delta handed to [`Editor::package`](crate::Editor::package) was
    /// compiled against another plan than the one sent last: what it says
    /// carries over from the plan before it is not what the executor holds.
    /// Nothing was sent.
    #[error("the delta was compiled against another plan than the one sent last")]
    StaleDelta,
    /// A delta handed to [`Editor::package`](crate::Editor::package) carries a crossfade the
    /// verifier refuses ([`Plan::verify_fades`](crate::Plan::verify_fades)). Nothing was
    /// sent.
    #[error("{0}")]
    Fade(VerifyError),
    /// A plan handed to [`Editor::package`](crate::Editor::package) carries an old main
    /// output's channels beside the main output's own: the editor cannot continue a
    /// crossfade it did not begin. Nothing was sent.
    ///
    /// **Recovery:** change the main output with [`Editor::commit`](crate::Editor::commit),
    /// which begins the crossfade.
    #[error("a packaged plan carries a main output crossfade the editor did not begin")]
    PackagedCrossfade,
    /// A meter's lanes in the spec do not fit the cells it was opened with
    /// ([`Editor::open_meter`](crate::Editor::open_meter) fixed them there): the spec's
    /// `MeterSpec::Ports` was edited, or the outputs a main output meter follows
    /// grew past [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS). Nothing was sent. Close the meter and
    /// open another to change its width.
    #[error("meter {} names {sources} lanes but its cells hold {capacity}", .meter)]
    MeterWidth {
        /// The meter.
        meter: MeterId,
        /// The lanes the spec names now.
        sources: usize,
        /// The lanes its cells hold.
        capacity: usize,
    },
}

/// Why an editor is not open to an edit: [`Editor::commit`](crate::Editor::commit),
/// [`Editor::replace`](crate::Editor::replace),
/// [`Editor::set_latency`](crate::Editor::set_latency) and
/// [`Editor::set_tail`](crate::Editor::set_tail) refuse for these two reasons.
/// Nothing changed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotEditable {
    /// A [`reprepare`](crate::Editor::reprepare) is waiting for the executor to
    /// hand its units back. Retry once the executor has run a block (the next
    /// [`collect`](crate::Editor::collect) or `commit` finishes the re-prepare
    /// first).
    #[error("a re-prepare is waiting for its units")]
    Repreparing,
    /// A re-prepare failed after the units had left the executor: a node
    /// panicked in [`Node::prepare`](crate::Node::prepare), or the re-prepared shapes no longer
    /// compile (a unit's event resolution coarsened under a marked edge,
    /// say). The units are gone and the executor is suspended: it renders
    /// silence, forever, and never panics. Every later call on this editor
    /// returns this error. **Recovery: build a new editor/executor pair.**
    #[error("the editor is poisoned ({cause}); build a new pair")]
    Poisoned {
        /// What went wrong.
        cause: String,
    },
}

/// Why [`Editor::replace`](crate::Editor::replace) refused. Nothing changed and
/// the node is dropped.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplaceError {
    /// No node at this key.
    #[error("no node {}", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// The unit's shape differs from the running one's in more than its tail
    /// (ports, latency, in-place acceptance, event resolution or event
    /// capacity), with a fade of non-zero length. A zero-length fade swaps it
    /// instead.
    #[error("node {} cannot crossfade to a unit of another shape", .node.0)]
    FadeShape {
        /// The node.
        node: NodeKey,
        /// The running unit's shape.
        running: Box<crate::Shape>,
        /// The incoming unit's shape.
        incoming: Box<crate::Shape>,
    },
    /// The editor is not open to an edit.
    #[error(transparent)]
    NotEditable(#[from] NotEditable),
}

/// Why [`Editor::set_latency`](crate::Editor::set_latency) refused. Nothing
/// changed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LatencyError {
    /// No node at this key.
    #[error("no node {}", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// A latency past what PDC compensates
    /// (`crate::MAX_NODE_LATENCY` at the editor's rate), refused rather than
    /// silently clamped.
    #[error("node {}: latency {} frames; PDC compensates at most {}", .node.0, .latency.samples().get(), .limit.samples().get())]
    TooLong {
        /// The node.
        node: NodeKey,
        /// The latency asked for.
        latency: Latency,
        /// The most PDC compensates.
        limit: Latency,
    },
    /// The editor is not open to an edit.
    #[error(transparent)]
    NotEditable(#[from] NotEditable),
}

/// Why [`Editor::set_tail`](crate::Editor::set_tail) refused. Nothing changed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TailError {
    /// No node at this key.
    #[error("no node {}", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// A finite tail past what the graph's tail figures bound
    /// (`crate::MAX_NODE_TAIL` at the editor's rate), refused rather than
    /// silently clamped.
    #[error("node {}: tail {} frames; a finite tail is at most {}", .node.0, .tail.get(), .limit.get())]
    TooLong {
        /// The node.
        node: NodeKey,
        /// The tail asked for, in frames.
        tail: Samples,
        /// The longest finite tail a node may declare.
        limit: Samples,
    },
    /// The editor is not open to an edit.
    #[error(transparent)]
    NotEditable(#[from] NotEditable),
}

/// What [`Editor::close_tap`](crate::Editor::close_tap), [`Editor::close_event_tap`](crate::Editor::close_event_tap) and
/// [`Editor::close_meter`](crate::Editor::close_meter) found not open: the id that was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CloseError {
    /// No plan tap with this id is open.
    #[error("no tap {} is open", .0)]
    Tap(TapId),
    /// No event tap with this id is open.
    #[error("no event tap {} is open", .0)]
    EventTap(EventTapId),
    /// No meter with this id is open.
    #[error("no meter {} is open", .0)]
    Meter(MeterId),
}

/// Why [`Editor::open_tap`](crate::Editor::open_tap), [`Editor::open_event_tap`](crate::Editor::open_event_tap),
/// [`Editor::open_meter`](crate::Editor::open_meter) or a wiring call
/// ([`Editor::connect_edge`](crate::Editor::connect_edge),
/// [`Editor::connect_events`](crate::Editor::connect_events),
/// [`Editor::connect_param`](crate::Editor::connect_param)) refused: a node
/// or port that does not exist in the spec **at the time of the call**, edits
/// not yet committed included. Nothing was opened or wired.
///
/// Only the open is checked. A port that narrows or vanishes *later* (a node
/// replaced by one with fewer outputs, a removed node) makes its lane read
/// silence and the commit succeeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MissingSource {
    /// No node has this key.
    #[error("no node {}", .node.0)]
    Node {
        /// The key.
        node: NodeKey,
    },
    /// The node has no such output port.
    #[error("node {} has no output {port} (it has {width})", .node.0)]
    Port {
        /// The node.
        node: NodeKey,
        /// The port asked for.
        port: u16,
        /// The node's output width.
        width: usize,
    },
    /// The graph has no such main input channel.
    #[error("no main input {channel} (the graph has {width})")]
    MainInput {
        /// The channel asked for.
        channel: u16,
        /// The graph's input width.
        width: usize,
    },
    /// The node declares no such modulatable param
    /// ([`Shape::params`](crate::Shape::params)).
    #[error("node {} does not declare {param:?} modulatable", .node.0)]
    Param {
        /// The node.
        node: NodeKey,
        /// The param asked for.
        param: tutti_units::UnitAddr,
    },
    /// The node has no such event input port.
    #[error("node {} has no event input {port} (it has {width})", .node.0)]
    EventInputPort {
        /// The node.
        node: NodeKey,
        /// The port asked for.
        port: u16,
        /// The node's event input width.
        width: usize,
    },
    /// The node has no such event output port.
    #[error("node {} has no event output {port} (it has {width})", .node.0)]
    EventPort {
        /// The node.
        node: NodeKey,
        /// The port asked for.
        port: u16,
        /// The node's event output width.
        width: usize,
    },
}

/// Why a wiring call refused: [`Editor::connect_edge`](crate::Editor::connect_edge),
/// [`Editor::connect_events`](crate::Editor::connect_events),
/// [`Editor::connect_param`](crate::Editor::connect_param) or
/// [`Editor::connect_edge_gain`](crate::Editor::connect_edge_gain). The graph
/// is as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum WireError {
    /// A node, or a port of one, that the call names does not exist.
    #[error(transparent)]
    Missing(#[from] MissingSource),
    /// The sink node has no such audio input port.
    #[error("node {} has no input {port} (it has {width})", .node.0)]
    NoInputPort {
        /// The node.
        node: NodeKey,
        /// The port asked for.
        port: u16,
        /// The node's input width.
        width: usize,
    },
    /// The graph has no such main output channel.
    #[error("no main output {channel} (the graph has {width})")]
    NoOutputChannel {
        /// The channel asked for.
        channel: u16,
        /// The graph's output width.
        width: usize,
    },
    /// More sources than the main output has channels: the width is the
    /// declared main output's.
    #[error("{sources} sources for a main output of {width} channels")]
    OutputPastWidth {
        /// The sources given.
        sources: usize,
        /// The declared main output's width.
        width: usize,
    },
    /// The main output was declared again under the id it already holds, as
    /// something else: a change is a declaration under a new id.
    #[error("main output {id} is already declared as another set")]
    MainOutputChanged {
        /// The id both declarations carry.
        id: crate::MainOutputId,
    },
    /// A main output channel takes direct sources only: there is no feedback
    /// edge into one.
    #[error("main output {channel} takes no feedback edge")]
    FeedbackIntoOutput {
        /// The channel asked for.
        channel: u16,
    },
    /// No event edge from `from` into `at` exists to mark.
    #[error("no event edge from node {} into node {}", .from.node().0, .at.node().0)]
    NoSuchEventEdge {
        /// The sink port.
        at: crate::EventInputPort,
        /// The source port.
        from: crate::EventOutputPort,
    },
    /// The gain's edge is not one the author may weight.
    #[error(transparent)]
    Gain(#[from] crate::EdgeGainError),
}
