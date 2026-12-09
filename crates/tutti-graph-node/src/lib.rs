//! What a node author writes against the tutti audio graph: the [`Node`]
//! trait and everything its four methods name, with no engine in it.
//!
//! A node is a processor the graph runs block by block: [`Node`] with its
//! [`Shape`] (ports, latency, tail), [`Prepare`], [`Cx`] and [`Io`], the
//! event and param types it reads and writes, and the transport time it
//! sees ([`Env`]). The graph that compiles, edits and renders nodes is
//! `tutti-graph`; this crate is what a plugin host, a DSP node library or a
//! test rig depends on to write one.
//!
//! The crate also holds the few pieces the engine shares with the node
//! contract and nothing else reads: the host-side constructors of [`Io`] and
//! [`EventWriter`], the audio-thread log record types, [`TransportHistory`]
//! and the published-value cells ([`Published`]).
//!
//! # Writing a node
//!
//! A [`Node`] has four methods: [`shape`](Node::shape) declares its ports,
//! latency and tail as a [`Shape`]; [`prepare`](Node::prepare) sizes its
//! buffers on the control thread; [`process`](Node::process) renders one
//! block from an [`Io`] on the audio thread and returns a [`Status`];
//! [`reset`](Node::reset) clears its state. A node is inserted through
//! [`IntoNode`], which also says whether it can be forked: wrap a plain node
//! in [`ForkByClone`] or [`Unforkable`], or implement `IntoNode` to hand out
//! typed controls. [`ParamNode`] and [`param_parts`] cover a node whose
//! controls are `Param<U>` cells addressed by [`ParamSet`]. `impl Node for X`
//! is the `f32` node; a node that does not care about the sample format is
//! `impl<F: Float> Node<F> for X`, with an [`Io<F>`](Io); an
//! `Executor<F>` runs the nodes of its format. Every example below is a
//! doctest: it compiles and runs.
//!
//! ## The shortest node
//!
//! A gain: one mono channel in and out, `Io::channel(c).map(..)` applying a
//! function to each sample whether the executor gave the node separate
//! buffers or one it works in place.
//!
//! ```
//! # use tutti_buffers::Planes;
//! use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{SampleRate, Samples};
//! use tutti_buffers::{ChannelLayout, MaxBlock};
//!
//! #[derive(Clone)]
//! struct Gain(f32);
//!
//! impl Node for Gain {
//!     fn shape(&self) -> Shape {
//!         Shape::through_unassigned(ChannelLayout::MONO)
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         let g = self.0;
//!         io.channel(0).map(|x| x * g);
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
//! let gain = g.add(ForkByClone(Gain(0.5)));
//! g.pipe_input(gain).pipe_output(gain);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! assert_eq!(r.render_input(Planes::new(&[&[1.0; 8]]).unwrap())[0], [0.5; 8]);
//! ```
//!
//! `ForkByClone` says the clone shares nothing with the original, so an
//! export can fork the node; a node that cannot be copied is `Unforkable`.
//!
//! The same gain for any sample format: `impl<F: Float> Node<F>`, with a
//! literal crossing into `F` through `F::lit`.
//!
//! ```
//! # use tutti_buffers::{Float, Planes};
//! use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{SampleRate, Samples};
//! use tutti_buffers::{ChannelLayout, ChannelSet, MaxBlock};
//!
//! #[derive(Clone)]
//! struct Half;
//!
//! impl<F: Float> Node<F> for Half {
//!     fn shape(&self) -> Shape {
//!         Shape::through_unassigned(ChannelLayout::MONO)
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
//!         io.channel(0).map(|x| x * F::lit(0.5));
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! let mut g = GraphBuilder::<f64>::with_format(ChannelLayout::MONO, ChannelSet::default_for(ChannelLayout::MONO));
//! let half = g.add(ForkByClone(Half));
//! g.pipe_input(half).pipe_output(half);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! assert_eq!(r.render_input(Planes::new(&[&[1.0f64; 8]]).unwrap())[0], [0.5; 8]);
//! ```
//!
//! ## Shape
//!
//! [`Shape`] is everything the compiler needs to know about a node before it
//! runs: its audio ports and buses ([`Shape::through_unassigned`],
//! [`Shape::source_unassigned`], [`Shape::buses`] for a node with a
//! sidechain or several buses), its event ports ([`events`](Shape::events)),
//! its [`Cost`] ([`cost`](Shape::cost): a cheap node says so, one that
//! says nothing is `Heavy`, worth a thread), its **processing** latency
//! ([`latency`](Shape::latency), which feeds delay compensation: a
//! musical delay is not latency) and its **tail**, the ceiling on how long it
//! keeps sounding after its input stops ([`tail`](Shape::tail)).
//! A node that changes width declares its buses; the graph never guesses a
//! dry path.
//!
//! A ducker has a main input and a mono sidechain, so its shape is two
//! buses in and one out. The sidechain is read through the handle the shape
//! issued, not by index:
//!
//! ```
//! use tutti_graph_node::{Bus, BusRole, Buses, Cost, Cx, InBus, Io, Node, Prepare, Shape, Status};
//! use tutti_units::{Latency, Samples, Tail};
//! use tutti_buffers::{ChannelTopology, ChannelLayout};
//!
//! struct Ducker {
//!     key: InBus,
//! }
//!
//! impl Ducker {
//!     fn ports() -> Shape {
//!         let mono = ChannelTopology::unassigned(ChannelLayout::MONO).unwrap();
//!         let ins = Buses::main(mono)
//!             .with(Bus::new(mono, BusRole::Sidechain))
//!             .unwrap();
//!         Shape::buses(ins, Buses::unassigned(ChannelLayout::MONO))
//!             .cost(Cost::Light)
//!             .latency(Latency::new(Samples::new(0)))
//!             .tail(Tail::None)
//!     }
//!     fn new() -> Self {
//!         Self { key: Self::ports().input_bus(1).expect("the sidechain is the second bus") }
//!     }
//! }
//!
//! impl Node for Ducker {
//!     fn shape(&self) -> Shape {
//!         Self::ports()
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         // The main input in place or not, the sidechain by its handle.
//!         let (inputs, mut outputs) = io.split();
//!         let key = inputs.bus(self.key);
//!         for (o, k) in outputs.get(0).iter_mut().zip(key.get(0)) {
//!             *o = (1.0 - k.abs().min(1.0)) * *o;
//!         }
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! let shape = Ducker::new().shape();
//! assert_eq!(shape.audio_in().count(), 2);
//! assert_eq!(shape.audio_out().count(), 1);
//! assert_eq!(shape.cost, Cost::Light);
//! ```
//!
//! ## A node with params
//!
//! A param is a `Param<U>` cell in the node, in a unit (never a bare float).
//! `#[derive(Params)]` on the node's config struct states the node's params once, with
//! their cells: what a host reaches by address, what the graph may modulate (the
//! shape's ports) and the unit each is in. `process` reads a driven param **through
//! the declaration** (`declared_param`), never by a port index, so reordering the
//! fields cannot swap which param a node reads. A lane on the port overrides the
//! cell for the block (`last_frame` for a block-rate control, `frames` for
//! per-sample); undriven, the node reads its own cell.
//!
//! The derive writes the node's `ParamNode` and [`IntoNode`], so the node is added
//! bare and its fork starts from the values set through its [`ParamSet`], not the
//! live cell. In a session it is `graph.add(node)`, which returns the key and gives
//! it its typed param methods from the declaration. A switch or a mode is a
//! [`Stepped`] field (`#[param(Bypass, stepped, ..)]`): one cell holding the step
//! index, read and written as the type through [`LiveWriter`].
//!
//! ```
//! # use tutti_buffers::Planes;
//! use tutti_graph_node::{Cx, Io, Node, Params, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{Amplitude, Real, SampleRate, Samples, UnitParam};
//! use tutti_buffers::{ChannelLayout, MaxBlock};
//!
//! #[derive(Clone)]
//! struct Volume {
//!     cells: VolumeCells,
//! }
//!
//! #[derive(Clone, Debug, Params)]
//! #[params(node = Volume, cells = VolumeCells)]
//! struct VolumeConfig {
//!     #[param(Volume, default = Amplitude::UNITY)]
//!     level: Amplitude,
//! }
//!
//! impl From<VolumeConfig> for Volume {
//!     fn from(config: VolumeConfig) -> Self {
//!         Self { cells: VolumeCells::from_config(&config) }
//!     }
//! }
//!
//! impl Node for Volume {
//!     fn shape(&self) -> Shape {
//!         Shape::through_unassigned(ChannelLayout::MONO)
//!             .param_ports(self.declared_ports())
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         let level = self
//!             .declared_param::<{ UnitParam::Volume as u16 }, _>(&io)
//!             .narrowed()
//!             .and_then(|v| v.last().copied())
//!             .unwrap_or_else(|| f32::from_unit(self.cells.level.load()));
//!         io.channel(0).map(|x| x * level);
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//!     fn param_base(&self, port: usize) -> Option<f64> {
//!         self.declared_base(port)
//!     }
//! }
//!
//! let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
//! let (volume, controls) = g.add_with_controls(Volume::from(VolumeConfig::new()));
//! g.pipe_input(volume).pipe_output(volume);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! assert_eq!(r.render_input(Planes::new(&[&[1.0; 4]]).unwrap())[0], [1.0; 4]);
//! // A host sets it by address; the graph ramps the base to it over the
//! // declick (5 ms), and the node then reads the cell again.
//! assert_eq!(controls.set(UnitParam::Volume, 0.25), Ok(()));
//! for _ in 0..5 {
//!     r.render_input(Planes::new(&[&[1.0; 64]]).unwrap());
//! }
//! assert_eq!(r.render_input(Planes::new(&[&[1.0; 4]]).unwrap())[0], [0.25; 4]);
//! ```
//!
//! ## Its config
//!
//! A node written with `#[derive(Params)]` is made from a
//! config, and the config implements [`NodeConfig`]: `build` makes the node
//! (from the config and the host's [`HostValues`]), `same_structure` says whether
//! another config makes the same node but for its param values, and `initials`
//! lists those values by address. The `#[required]` and `#[option]` fields, and a
//! setting with no kind, are structure and must be `PartialEq`; a shared resource in
//! one is a [`Shared`], equal only to itself. A config with a field that is not
//! `PartialEq` has no `NodeConfig`.
//!
//! ## Events in and out
//!
//! Events travel on ports the shape declares. A node reads an input with
//! [`Io::sub_blocks`], which splits the block at the events' offsets so it is
//! sample-accurate by construction, and writes an output with
//! [`Io::event_out`]. Here a source emits a note-on at frame 3 and a gate
//! opens on it:
//!
//! ```
//! use tutti_graph_node::{Cx, Event, EventKind, ForkByClone, InEvents, Io, Node, Offset, OutEvents, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{SampleRate, Samples};
//! use tutti_buffers::{ChannelLayout, MaxBlock};
//! use tutti_ump::{Message, MidiChannel, NoteNumber, U7, Ump, Voice1};
//!
//! // A declared capacity is never zero: the type says so.
//! const CAPACITY: std::num::NonZeroU32 = std::num::NonZeroU32::new(4).unwrap();
//!
//! #[derive(Clone)]
//! struct Pulse;
//!
//! impl Pulse {
//!     const SHAPE: Shape = Shape::EMPTY.events(0, 1).event_capacity(CAPACITY);
//!     const OUT: OutEvents = match Self::SHAPE.event_output(0) {
//!         Some(port) => port,
//!         None => panic!("declared"),
//!     };
//! }
//!
//! impl Node for Pulse {
//!     fn shape(&self) -> Shape {
//!         Self::SHAPE
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         let on = Message::midi1(MidiChannel::of(0), Voice1::note_on(NoteNumber::of(60), U7::of(100)));
//!         if let Some(at) = io.offset(3) {
//!             let _ = io.event_out(Self::OUT).push(Event::midi(at, Ump::from(on)));
//!         }
//!         Status::Silent
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! #[derive(Clone)]
//! struct Gate {
//!     open: bool,
//! }
//!
//! impl Gate {
//!     const SHAPE: Shape = Shape::source_unassigned(ChannelLayout::MONO).events(1, 0);
//!     const IN: InEvents = match Self::SHAPE.event_input(0) {
//!         Some(port) => port,
//!         None => panic!("declared"),
//!     };
//! }
//!
//! impl Node for Gate {
//!     fn shape(&self) -> Shape {
//!         Self::SHAPE
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         for (range, events) in io.sub_blocks(Self::IN) {
//!             for e in events {
//!                 if let EventKind::Midi(_) = e.kind {
//!                     self.open = true;
//!                 }
//!             }
//!             io.output(0)[range].fill(f32::from(u8::from(self.open)));
//!         }
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {
//!         self.open = false;
//!     }
//! }
//!
//! let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
//! let pulse = g.add(ForkByClone(Pulse));
//! let gate = g.add(ForkByClone(Gate { open: false }));
//! g.connect_events(pulse, 0, gate, 0).pipe_output(gate);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! assert_eq!(r.render(6)[0], [0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
//! # let _ = Offset::ZERO;
//! ```
//!
//! ## Status and tail
//!
//! `process` returns a [`Status`] that tells the executor what it may skip:
//! `Modified` (outputs written, no claim), `Masked` (some channels silent or
//! constant, a claim the node must back), `Silent` (wrote nothing, output is
//! silence this block), `Idle` (silent with no pending activity: park me until
//! an input arrives), `Constant`, and `Bypass` (the output is the input, the
//! executor copies).
//!
//! [`Shape::tail`] is the node's ceiling. A node whose ring-out follows its
//! params narrows it each block with [`Io::report_tail`]: the report is
//! measured from the last non-quiet input, must cover the ring-out and err
//! long, and only ever moves the silence skip (the plan, delay compensation
//! and export read the ceiling).
//!
//! ```
//! # use tutti_buffers::Planes;
//! use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
//! use tutti_graph::GraphBuilder;
//! use tutti_units::{SampleRate, Samples, Tail};
//! use tutti_buffers::{ChannelLayout, MaxBlock};
//!
//! /// A feedback echo whose ring-out is `taps` repeats of `period` frames.
//! #[derive(Clone)]
//! struct Echo {
//!     taps: usize,
//!     period: usize,
//!     on: bool,
//! }
//!
//! impl Node for Echo {
//!     fn shape(&self) -> Shape {
//!         // The ceiling: never longer than this, whatever the params.
//!         Shape::through_unassigned(ChannelLayout::MONO)
//!             .tail(Tail::Finite(Samples::new(8 * 4_800)))
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
//!         if !self.on {
//!             // Switched off: the output is the input.
//!             return Status::Bypass;
//!         }
//!         // The ring-out follows the params, so say it; err long.
//!         io.report_tail(Tail::Finite(Samples::new(self.taps * self.period)));
//!         io.channel(0).map(|x| x);
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
//! let echo = g.add(ForkByClone(Echo { taps: 3, period: 4_800, on: false }));
//! g.pipe_input(echo).pipe_output(echo);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! assert_eq!(r.render_input(Planes::new(&[&[0.5; 4]]).unwrap())[0], [0.5; 4]);
//! ```
//!
//! ## What not to do
//!
//! - **Share state outside ports.** Nodes communicate only through ports: two
//!   nodes sharing an `Arc<Mutex<_>>` or a cursor are unordered when a block's
//!   tasks run on a worker pool, and the render stops being bit-identical at
//!   every participant count. Share through an edge, or make it one node.
//! - **Allocate, lock or block in `process`.** It runs on the audio thread:
//!   size every buffer in `prepare` (against [`Prepare::max_block`]), and
//!   publish non-scalar state to it through `tutti_rt`'s `Publisher`, never by
//!   swapping an `Arc` the audio thread then drops.
//! - **Report a musical delay as latency.** Latency is processing delay only.
//! - **Read a driven param by port index.** Use the declaration
//!   (`declared_param`), above.
//!
//! Several mistakes are ruled out by types:
//!
//! - **Latency is declared, never a delay time.** [`Shape::latency`] is a
//!   [`Latency`](tutti_units::Latency), which a musical delay in `Samples` or
//!   `Seconds` cannot be passed as, so the graph's delay compensation (PDC)
//!   never drags parallel paths behind an echo.
//! - **Blocks never exceed the [`MaxBlock`](tutti_buffers::MaxBlock) a node was
//!   prepared with** ([`Prepare::max_block`]); every [`Io`] is at most that long,
//!   so a node that sizes its scratch from it never clamps.
//! - **Block offsets are not frames.** An event carries an [`Offset`] inside
//!   its block, a different type from an absolute
//!   [`Frame`](tutti_units::Frame); the two convert only through the block's
//!   [`Env`] ([`Env::offset_of`], [`Env::frame_at`]).
//! - **Events arrive sorted and in range** ([`SortedEvents`]), and
//!   [`Io::sub_blocks`] splits the block at their offsets, so a node written
//!   against it is sample-accurate by construction.
//! - **Params are typed.** A [`ParamRamp`] or [`ParamSegment`] is built
//!   from a typed `ParamKey<U>` and read back as a `U`.
//!
//! # Whole blocks
//!
//! The executor hands every node the **whole block**. It never splits one,
//! not at event offsets (sub-chunking at an event is the node's job), not at
//! a transport loop wrap, and not at a transport change inside the block.
//! That keeps an out-of-process plugin's declared pipeline latency constant.
//! A loop wrap is visible through [`TransportPosition::looping`] and the block-start
//! beat in [`Env`]; a start, stop or seek landing inside a block is carried
//! by [`Env::changes`], and [`Env::transport_at`] answers "what was the
//! transport at this frame". A node behind a latent path reads
//! [`Cx::transport_at`] instead: the transport its *input* was rendered at,
//! [`Cx::arrival`] frames earlier, reaching into earlier blocks through the
//! executor's [`TransportHistory`].
//!
//! # Events and timing

#![deny(missing_docs)]
// No `unsafe` anywhere in the crate.
#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

mod event;
mod history;
mod lane;
mod node;
mod published;
mod rtlog;

pub use event::sorted::{EventOrderError, SortedEvents, SubBlocks};
pub use event::types::{Event, EventKind, Harmony, HarmonyKind, UmpAt};
pub use event::writer::{
    EventDensity, EventRejected, EventWriter, MAX_EVENT_PORT_CAPACITY, MIN_EVENT_PORT_CAPACITY,
    PortCount, note_off_room,
};
pub use history::TransportHistory;
pub use lane::{arc_in, control_in, fade_gains, fade_in, ramp_in, wrap_in};
pub use node::bus::{Bus, BusRole, Buses, InBus, InEvents, MAX_BUSES, OutBus, OutEvents, PortSpan};
pub use node::clock::{ProjectValues, RenderClock};
pub use node::config::{
    HostValues, Initials, NodeConfig, PublishedGroup, PublishedInitial, Shared,
};
pub use node::controls::{
    DeclaredUnit, NodeControls, ParamFork, ParamNode, ParamSet, ParamSetBuilder, Params, SetError,
    param_parts,
};
pub use node::cost::Cost;
pub use node::declare::{HasParam, HasParams, ParamValue, Scalar, Stepped};
pub use node::fork::{
    ForkBuild, ForkByClone, ForkCause, ForkFault, ForkFaultKind, ForkHealth, ForkSource, Forked,
    Unforkable,
};
pub use node::helpers::{CallerOnly, Helpers};
pub use node::instrument::InstrumentNode;
pub use node::io::{BusInput, BusOutput, Channel, Inputs, Io, Outputs, PortKind};
pub use node::key::NodeKey;
pub use node::limits::{MAX_NODE_LATENCY, MAX_NODE_TAIL};
pub use node::live::LiveWriter;
pub use node::param::{
    MAX_PARAM_PORTS, ParamInput, ParamPorts, ParamPortsError, ParamRangeCell, ParamRangeReader,
    RangeView,
};
pub use node::param_event::{
    PARAM_EVENTS_PER_ID, ParamEvent, ParamEventRate, ParamKind, ParamRamp, ParamSegment,
    SegmentTiming,
};
pub use node::play::PlayClock;
pub use node::rates::SampleRates;
pub use node::render_mode::RenderMode;
pub use node::setting::SettingCell;
pub use node::shape::{MainPorts, Shape};
pub use node::time::{
    BeatCrossings, Continuity, Due, Env, MAX_TRANSPORT_CHANGES, Offset, TransportChange,
    TransportChangeRejected, TransportChanges, TransportPosition,
};
pub use node::wake::Wake;
pub use node::{
    Chase, ConstantTag, Cx, InPlaceTag, IntoNode, MAX_PORTS, Mask, Node, NodeParts, Prepare,
    Resolution, Scratch, SilenceTag, Status, Wired, WiredTag, narrow_tail,
};
pub use published::{ErasedPublished, HasPublished, Published, PublishedKind};
pub use rtlog::{
    LogFilter, LogSlots, MAX_FIELDS, RtLevel, RtRecord, RtTarget, RtValue, TEXT_CAPACITY,
};
pub use tutti_curve::{Curvature, DECLICK, Exponent, FadeLaw, Law, declick_frames};
pub use tutti_derive::{Params, Stepped};
pub use tutti_rt::BlockWaits;
// The reading is a value type, `tutti-units`' (the modulation compiler
// carries one without naming the graph); the clock that keeps it is here.
pub use tutti_units::PlayReading;

/// What [`declare_params!`] expands to, and nothing a caller names.
#[doc(hidden)]
pub mod __private {
    pub use crate::node::declare::{
        BuiltFrom, Cells, CompareIn, Initial, OwnedCell, ParamEntry, Row, SettingStructure, Visit,
        base, input, ports, row, set,
    };
    pub use std::sync::Arc;
    pub use tutti_buffers::Float;
    pub use tutti_rt::{AtomicCell, AtomicWord, Param};
    pub use tutti_units::{UnitAddr, UnitParam};
}

#[cfg(test)]
mod error_bounds {
    //! Each error type this crate returns is an `Error` a caller can box and move (`?` into
    //! `Box<dyn Error + Send + Sync>`); the bound is checked where the function
    //! is written, so a non-`Send` field fails the build.

    fn err<T: std::error::Error + Send + Sync + 'static>() {}

    #[allow(dead_code)]
    fn the_errors_are_boxable() {
        err::<crate::EventOrderError>();
        err::<crate::ForkFault>();
        err::<crate::ParamPortsError>();
        err::<crate::SetError>();
        err::<crate::TransportChangeRejected>();
    }
}
