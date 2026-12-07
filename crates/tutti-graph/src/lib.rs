#![doc = include_str!("../README.md")]
//! The audio graph of the Tutti engine: a graph described as a value, a pure
//! compiler from that value to an immutable [`Plan`], and a real-time
//! [`Executor`] that runs the plan block by block, on one thread or spread over
//! a [`Pool`]'s threads.
//!
//! Use it directly to host audio processors ([`Node`]s) in a graph you build
//! and edit at run time. A node is written against `tutti-graph-node`, which
//! this crate depends on and does not re-export; `tutti-engine`'s engine
//! renders an [`Executor`] behind its device callback, and the `tutti` facade
//! names both crates under `tutti::graph`.
//!
//! # Quick start
//!
//! Implement [`Node`] for a processor, add it to a [`GraphBuilder`], wire it
//! and render:
//!
//! ```
//! # use tutti_buffers::Planes;
//! use tutti_buffers::MaxBlock;
//! use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{SampleRate, Samples};
//! use tutti_buffers::ChannelLayout;
//!
//! /// A one-pole lowpass.
//! #[derive(Clone)]
//! struct Lowpass {
//!     a: f32,
//!     y: f32,
//! }
//!
//! impl Node for Lowpass {
//!     fn shape(&self) -> Shape {
//!         Shape::through_unassigned(ChannelLayout::MONO)
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         let (ins, mut outs) = io.split();
//!         for (o, i) in outs.get(0).iter_mut().zip(ins.get(0)) {
//!             self.y += self.a * (i - self.y);
//!             *o = self.y;
//!         }
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {
//!         self.y = 0.0;
//!     }
//! }
//!
//! let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
//! let lp = g.add(ForkByClone(Lowpass { a: 0.1, y: 0.0 }));
//! g.pipe_input(lp).pipe_output(lp);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(256))))
//!     .expect("builds");
//! let out = r.render_input(Planes::new(&[&[1.0; 1_000]]).unwrap());
//! assert!(out[0][999] > 0.9); // a lowpass passes DC
//! ```
//!
//! [`GraphBuilder`] is a convenience for fixed graphs (tests, examples,
//! simple hosts). A host that edits its graph while it plays uses the
//! [`Editor`]/[`Executor`] pair directly; see [`Editor`] for an example.
//!
//! # How it fits together
//!
//! ```text
//!  GraphSpec          Topology + event edges + param sources        plain value, Eq + Hash
//!      │ validate()
//!  ValidGraph         checked without the nodes' shapes
//!      │ compile(&ValidGraph, &Shapes, &Prepare, prev) -> (Plan, Delta)
//!  Plan               ops, buffer slots, delay and feedback tables   immutable, Send + Sync
//!      │ Editor::commit ──queue──▶ Executor, which sends the replaced state back
//!  Executor           owns the units; runs the plan's ops, one block per call
//! ```
//!
//! - [`GraphSpec`] is the graph as data: a
//!   [`Topology`] (nodes, audio edges, main inputs
//!   and outputs) plus event edges and each param port's event source.
//! - [`Editor`] (control thread) holds the spec and the units not yet
//!   shipped. [`Editor::insert`] adds a node and returns its typed controls;
//!   [`Editor::commit`] validates, [`compile()`]s against the plan sent last
//!   and sends the result — the new [`Plan`] and only the units that changed
//!   — over a preallocated queue.
//! - [`Executor`] (audio thread) installs each commit at the start of a
//!   block and sends everything it replaced back, so nothing is freed on the
//!   audio thread. With no commit pending, [`Executor::process`] does not
//!   allocate, lock or block.
//!
//! [`Editor::new`] is the only way to build an executor, and builds the two
//! as a pair from one [`Prepare`](tutti_graph_node::Prepare) (sample rate and maximum block), so the
//! block size every node sized its buffers for is the one it is handed.
//!
//! # Writing a node
//!
//! The [`Node`] trait, its [`Shape`], [`Io`], events, params and transport
//! time are `tutti-graph-node`'s, with a guide and a doctest for each part of
//! writing one. This crate takes a node through [`IntoNode`], at
//! [`Editor::insert`] or [`GraphBuilder::add`].
//!
//! # Editing a running graph
//!
//! - [`Editor::replace`] swaps a node's unit with a crossfade ([`Fade`],
//!   along a [`FadeLaw`](tutti_graph_node::FadeLaw)); the outgoing unit retires on the control
//!   thread.
//! - [`Editor::set_latency`] changes a node's declared latency (a hosted
//!   plugin's pipeline changing).
//! - [`Editor::reprepare`] changes the sample rate or maximum block,
//!   re-preparing every unit on the control thread.
//! - [`GraphSpec::connect_param`] drives one of a node's declared params
//!   ([`Shape::params`](tutti_graph_node::Shape::params)) from another node's event output (a control
//!   lane's value and ramp segments); the node reads the result through
//!   [`Io::param`](tutti_graph_node::Io::param), and an unconnected param reads its own control, never 0.
//! - [`Editor::fork`] builds an independent copy of the graph, or of the part
//!   feeding one node, for an offline export or a live duplicate.
//! - A feedback loop is an explicit edge with its own delay
//!   (`crate::FeedbackFrom`), so an offline bounce at a larger
//!   block loops like playback; a delay shorter than the maximum block is
//!   [`CompileError::FeedbackTooShort`].
//!
//! # Precision
//!
//! A quantity has one width, and data is generic over the graph's float `F`.
//! Every buffer between nodes is planar, in the sample format of the
//! [`Executor<F>`](Executor) that runs them, and an executor sums fan-ins in
//! that format. [`Editor::new`] and [`GraphBuilder::new`] build the `f32`
//! graph; [`Editor::with_format`] and [`GraphBuilder::with_format`] build one
//! in another format.
//!
//! A node is `Node<F>` for any `F`: `impl<F: Float> Node<F>`. It reads a
//! param as a `&[F]` lane ([`ParamInput::frames`]) or as a `Param<U>` cell,
//! which holds the unit's own width and crosses
//! into the node's data with `F::from_unit(cell.load())` once per block. Its
//! state is `F`: there is no `f64` state inside an `f32` node. A cell, a
//! [`Node::param_base`](tutti_graph_node::Node::param_base) and a [`ParamSet`] value are all the unit's width, so
//! a param written through a [`ParamSet`] reaches the node at the width it was
//! written in; the crossing to `F` is the node's. An `f32` graph and an `f64`
//! graph never mix.
//!
//! A control value (a param's base, an edge weight, a mix, a fade's gain
//! law) is a quantity; the graph renders it into a per-sample lane in `F`
//! once per block or segment ([`ramp_in`](tutti_graph_node::ramp_in), [`fade_gains`](tutti_graph_node::fade_gains),
//! [`fade_in`](tutti_graph_node::fade_in)), so a param lane ([`ParamInput::frames`]), an edge weight's
//! ramp, a mix and a crossfade all run in the graph's float. A param event's
//! ramp or segment is rendered in `f64`, from the unit's quantity and `u32`
//! frame counts, and crosses to `F` once per frame ([`control_in`](tutti_graph_node::control_in)): a
//! segment ten minutes long advances one frame per frame at its end in an
//! `f32` graph as in an `f64` one, and a circular param (`Azimuth`) turns the
//! short arc before the crossing. A meter
//! accumulates a block's figures in `F` over chunks of at most 256 frames, each
//! folded into `f64`, and reads them as `f64`. Quantities are `f64` too: time
//! ([`Env::frame`](tutti_graph_node::Env::frame) is a `u64` [`Frame`](tutti_units::Frame) and the transport
//! position a `f64` [`Beat`](tutti_units::Beat)), and a param's value, as far
//! as its unit goes; a plugin that processes in another width converts at its
//! boundary. [`Io`] exposes buffers through methods rather than fields.
//!
//!
//! # Testing
//!
//! - [`Plan::verify`] and [`Plan::verify_fades`] check a [`Plan`] against its
//!   op DAG; [`compile()`] runs `verify` in every debug build.
//! - [`GraphBuilder::renderer`] returns a [`Renderer`] that drives an
//!   executor and hands back planar or interleaved output.
//! - `tutti-node-contract` (a dev-dependency of the node crates) drives a
//!   node by hand and through every path the graph can put it on.
//!
//! # Feature flags
//!
//! - `testing` (off by default): the `testing` module: the small test nodes
//!   (`TestNode`, `Kind`), the harness that drives an executor block by block
//!   (`Harness`) and a worker pool for tests (`TestPool`).
//!   Test support: this crate's own tests turn it on through a self
//!   dev-dependency, and a node crate's tests may do the same.
//!
//! # Import paths
//!
//! Every public item is re-exported at the crate root; import from there
//! (`tutti_graph::Plan`). The only public module is `testing`, test support.
//! A node item (`Node`, `Io`, `Shape`, `Event`, `NodeKey`) is
//! `tutti_graph_node`'s.
//!
//! [`IntoNode`]: tutti_graph_node::IntoNode
//! [`Io`]: tutti_graph_node::Io
//! [`Node`]: tutti_graph_node::Node
//! [`ParamInput::frames`]: tutti_graph_node::ParamInput::frames
//! [`ParamSet`]: tutti_graph_node::ParamSet
//! [`Shape`]: tutti_graph_node::Shape

#![deny(missing_docs)]
// No `unsafe` anywhere in the crate: the arena's disjoint borrows are proven
// by `split_at_mut`, not by a comment. See `arena.rs`.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

mod compile;
mod edges;
mod edit;
mod exec;
mod model;
#[cfg(feature = "testing")]
pub mod testing;

pub use compile::{CompileError, CycleEdge, Shapes, VerifyError, compile};
pub use edges::event_inlet::{
    EventCapacity, EventCapacityError, EventInletNode, EventInletWriter, InletCounts, Stamp,
};
pub use edges::event_tap::{EventTapOptions, EventTapReader, EventTapWriter, TapEvent};
pub use edit::builder::{GraphBuilder, Renderer};
pub use edit::editor::{
    CloseError, CommitError, Editor, Inserted, LatencyError, Limits, MainOutputGate, MissingSource,
    NotEditable, ReplaceError, TailError, Unwired, WireError,
};
pub use edit::fork::{ForkError, ForkRemains, ForkTarget, PendingFork};
pub use exec::command::{CANCEL_CAPACITY, COMMAND_CAPACITY, CommandId, ScheduleError, Scheduled};
pub use exec::{DEFAULT_EVENT_CAPACITY, Executor, FADE_CAPACITY, MainOutputFade, QUEUE_CAPACITY};
pub use model::fade::Fade;
// The audio graph as a value, and the two passes over it. `plan` is the
// latency pass and is exported as `latency_plan`.
pub use compile::ids::{
    AudioDelayTag, AudioFeedbackTag, AudioSlotTag, EventDelayTag, EventFeedbackTag, EventSlotTag,
    Id, OpTag, PlanEventTapTag, PlanMeterTag, PlanTapTag, PlanUnitTag, TaskTag,
};
pub use compile::latency::{
    ChannelFeed, Compensation, Delays, Feed, LatencyGraph, PortFeed, delays, plan as latency_plan,
};
pub use compile::main_output::{MainOutputBank, MainOutputError, MainOutputId};
pub use compile::plan::{
    AudioDelay, AudioDelayKey, AudioFeedbackKey, Csr, Delta, EventDelay, EventDelayKey,
    EventFeedbackKey, EventSlotCapacity, FeedbackSpec, GainPortOp, InputBound, Op, ParamPortOp,
    Placement, Plan, PlanUnit, Rewired, Span, UnitIdx, Value,
};
pub use compile::tail::{GraphTail, TailGraph, graph_tail};
pub use edges::inlet::{InletNode, InletRing};
pub use edges::meter::{Level, MeterReader, MeterWriter};
pub use edges::rtlog::RtLogReaders;
pub use edges::tap::{PlanTap, ReaderGone, TapOptions, TapReader, TapWriter};
pub use exec::loss::EventLoss;
pub use exec::par::Pool;
pub use exec::pool::{WorkerPool, WorkerPoolBuilder};
pub use exec::render_graph::render_graph;
pub use model::bus_edge::{BusError, BusFeed, BusFold, BusOutputPort, BusSide, Lowering, NodeBus};
pub use model::gain::{EdgeFade, EdgeGain, EdgeGainError};
pub use model::graph::{
    Edge, EdgeId, EventTapId, EventTapPort, EventTapSpec, FeedbackFrom, InputPort, Invalid,
    LaneSources, MeterId, MeterSpec, NodeSpec, OutputPort, PortSource, TapAlign, TapId, TapSpec,
    Topology, Valid,
};
pub use model::mode::{MixError, ModeError, NodeMix, NodeMode};
pub use model::param_cells::{EffectiveCell, MixIn, MixRangeError, ParamIn, ParamRangeError};
pub use model::pass::{Pass, PassError};
pub use model::spec::{
    EventEdge, EventInputPort, EventOutputPort, GraphInvalid, GraphSpec, ValidGraph,
};

#[cfg(test)]
mod error_bounds {
    //! Each error type this crate returns is an `Error` a caller can box and move (`?` into
    //! `Box<dyn Error + Send + Sync>`); the bound is checked where the function
    //! is written, so a non-`Send` field fails the build.

    fn err<T: std::error::Error + Send + Sync + 'static>() {}

    #[allow(dead_code)]
    fn the_errors_are_boxable() {
        err::<crate::CompileError>();
        err::<crate::EventCapacityError>();
        err::<crate::ForkError>();
        err::<crate::ParamRangeError>();
        err::<crate::MixRangeError>();
        err::<crate::EdgeGainError>();
        err::<crate::VerifyError>();
    }
}
