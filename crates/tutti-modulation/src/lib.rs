#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
//! Modulation for the tutti engine, as a **pure compiler**.
//! A host declares sources, routes and targets; [`compile()`] turns them into one
//! [`ControlProgram`] per modulated target, a description of each
//! signal-driven source's node, and the event edges between them. The
//! `tutti` facade re-exports it as `tutti::modulation`.
//!
//! ## What is here
//!
//! - **The compiler.** `compile(&Declarations, prev, now, rate)`: time sources
//!   (`TimeSource::Lfo`, `Macro`), signal sources (`SignalKind::Follower`,
//!   `NoteEnvelope`), routes (`RouteDecl`,
//!   to a param or to another route's depth) and targets (`TargetDecl`: range
//!   and automation) in, a `Compiled` out. Pure: no clock, no state, no
//!   `Publisher`. Equal declarations compile equal, so a host republishes only
//!   the programs that changed. Refusals are by name (`ProgramCompileError`).
//! - **The program.** `ControlProgram`: automation (which replaces the knob
//!   where it has a value) plus time-function layers and event-input layers
//!   (which add), summed in `LayerId` order. A description: equal programs
//!   evaluate to equal bits.
//! - **The source builders.** `Lfo` (`Lfo::sine().rate(BeatDuration::new(0.5))`)
//!   and `Macro`, each a `TimeSource` through `TimeSource::from`; the source
//!   halves of a follower (`Ballistics`: attack and release) and a note
//!   envelope (`NoteEnvelope`: the ADSR), each a `SignalKind` through
//!   `SignalKind::from`. Each holds only values in its domain, so the compile
//!   has no such refusal. What feeds a follower or a note envelope is the
//!   host's to wire.
//! - **The vocabulary.** `Curve` / `CurveSegment` (a value as a pure function
//!   of a beat: automation), `LfoShape`, `Polarity`, and the one shaping
//!   function every offset goes through, `shape(raw, depth, polarity, curve)`.
//!
//! ## What this crate does not own
//!
//! - **A graph runtime.** Nothing here holds a cell or knows the graph. The
//!   control sources' math is here (`ControlSource`: a value as legs on the play
//!   clock, `PlayGrid`; the follower's detector `LevelFollower` and the note
//!   envelope's `NoteAdsr`), but the node that walks the play clock and sends
//!   them (`SourceNode<S>`, aliased `EnvelopeFollowerNode` and
//!   `NoteEnvelopeNode`), the control lane that evaluates a program
//!   (`ControlLaneNode`) are `tutti-nodes`'; the session lowers a declaration to
//!   them.
//!
//! It depends only on `tutti-units`, `tutti-music`, `tutti-curve` and `tutti-ump` (for `Law`).
//!
//! ## Example
//!
//! An LFO on a filter's cutoff, a quarter of the range deep:
//!
//! ```rust
//! use tutti_modulation::{
//!     compile, LayerClock, Law, Declarations, LfoShape, Polarity, ProgramTime, RouteDecl,
//!     RouteKey, RouteSource, TargetDecl, TargetKey, TimeKey, TimeSource, Waveform,
//! };
//! use tutti_rt::Param;
//! use tutti_units::{Beat, BeatsPerCycle, Bipolar, Frame, Hz, LineRange, ParamAddr, PhaseIncrement, PlayReading, SamplePosition, SampleRate, UnitParam};
//!
//! let cutoff = TargetKey::param(7, ParamAddr::Unit(UnitParam::Cutoff));
//! let time = [(
//!     TimeKey(1),
//!     TimeSource::Lfo {
//!         wave: Waveform::Shape { shape: LfoShape::Square, seed: 0 },
//!         clock: LayerClock::Beats { per_cycle: BeatsPerCycle::of(4.0), phase: PhaseIncrement::new(0.0) },
//!     },
//! )];
//! let routes = [(
//!     RouteKey(1),
//!     RouteDecl {
//!         source: RouteSource::Time { key: TimeKey(1), scale: None },
//!         to: cutoff,
//!         depth: Param::new(Bipolar::of(0.25)),
//!         polarity: Polarity::Bipolar,
//!         curve: Law::Linear,
//!     },
//! )];
//! let cutoff_range = LineRange::new(Hz::new(200.0), Hz::new(1_000.0)).unwrap();
//! let targets = [(cutoff, TargetDecl { range: cutoff_range.into(), automation: None })];
//! let decl = Declarations { time: &time, signals: &[], routes: &routes, targets: &targets };
//! let rate = SampleRate::SR_48K;
//! let compiled = compile(&decl, None, PlayReading { epoch: 1, play: Frame::new(0) }, rate).unwrap();
//!
//! // One program, for the cutoff. Its lane evaluates it against the knob (the
//! // node's own cell) and the range's span (800): a square, ±200.
//! let program = &compiled.programs[&cutoff];
//! let at = |beat| ProgramTime {
//!     beat: Beat::new(beat),
//!     play: SamplePosition::new(0.0),
//!     play_epoch: 1,
//!     rate,
//! };
//! assert_eq!(program.value_at(None, Some(600.0), &at(1.0), 800.0, &[]), Some(800.0));
//! assert_eq!(program.value_at(None, Some(600.0), &at(3.0), 800.0, &[]), Some(400.0));
//! // An LFO needs no node and no edge: only signal sources do.
//! assert!(compiled.nodes.is_empty() && compiled.edges.is_empty());
//! ```
//!
//! ## Features
//!
//! `default = []`: everything above.

extern crate alloc;

mod compile;
mod curve;
mod program;
mod shape;
mod source;
mod sources;

pub use compile::{
    Compiled, Declarations, MAX_CLOCK_PHASE, NoteEnvelope, ProgramCompileError, RATE_ANCHOR_MARGIN,
    RouteDecl, RouteKey, RouteSource, Scale, SignalKey, SignalKind, SignalSource, TargetDecl,
    TargetKey, TimeKey, TimeSource, compile, layer_id,
};
pub use curve::{Curve, CurveSegment};
pub use program::{
    Amount, ControlProgram, ControlProgramBuilder, Corners, DepthBy, DepthSnapshot, InputLayer,
    Layer, LayerClock, LayerId, MAX_LANE_DEPTHS, MAX_LANE_INPUTS, MAX_LANE_LAYERS, Parts,
    PeriodPoint, ProgramError, ProgramTime, RateAnchor, SourceId, Waveform,
};
pub use shape::{LfoShape, Polarity, shape};
pub use source::{CONTROL_GRID, ControlSource, Leg, LevelFollower, NoteAdsr, PlayGrid};
pub use sources::{Lfo, LfoRate, Macro};
pub use tutti_curve::{Curvature, Exponent, Law};
pub use tutti_music::Adsr;
