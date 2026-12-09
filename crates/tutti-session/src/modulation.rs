//! Modulation in the session: the declarations a [patch](crate::Session::patch)
//! makes ([`ModulatorDecl`](crate::ModulatorDecl),
//! [`Modulation`](crate::Modulation)) lowered to lanes, signal-source nodes and
//! event edges, and kept in the graph, by [`Phase::Modulation`].
//!
//! Per update:
//!
//! 1. **Apply** (`derived`): when the declarations were rebuilt, the editor's
//!    revision or the play epoch moved, or a target waits for its node, they
//!    are lowered (`lower`) and the difference from what is built is written
//!    to the editor. A program edit republishes its lane and stages nothing;
//!    a new lane, a signal node or a moved edge is staged for the commit. A
//!    target is bound to the cells its node declared when it was staged, so a
//!    lane resolves in the update its node is added in.
//! 2. **Commit** (`Commit`): one plan carries the lane and its target. A
//!    source's resync follows the plan it was owed for: a scheduled command
//!    waits for the plan sent before it.
//!
//! **Why is nothing modulating** has one answer,
//! [`Session::modulation_problems`](crate::Session::modulation_problems): a
//! problem each for a refusal (which changes nothing in the graph), a
//! target still unresolved and a follower that cannot be fed, each naming
//! the end or the source by the keys the patch declared it under. A refusal is
//! reported once, when it starts or changes, as [`SessionEvent::Modulation`]; a
//! target that stays unresolved for
//! [`SessionBuilder::unresolved_warning`](crate::SessionBuilder::unresolved_warning)
//! (4 s by default) of [`PhaseCx::now`](crate::PhaseCx::now) is logged and
//! reported once the same way.
//!
//! [`Phase::Modulation`]: crate::Phase::Modulation
//! [`SessionEvent::Modulation`]: crate::SessionEvent::Modulation

use std::sync::Arc;
use std::time::Duration;
use tutti_platform::Instant;

use tutti_nodes::automation::{AutomationRecorder, RecordMode, Trajectory};

use tutti_buffers::Float;
use tutti_units::LineRange;

use crate::graph::Graph;
use crate::value::{Automation, AutomationCell, ValueTable};

pub(crate) mod derived;
pub(crate) mod lower;
pub(crate) mod patched;
mod state;
pub use state::{ModState, Problem};

/// How long a modulation target may stay unresolved before it is logged:
/// 240 frames at 60 Hz. A target waits for its node to be added, and a
/// plugin's for its values' read; one still waiting after this long is likely
/// never to resolve (a key no node is ever bound to).
pub(crate) const UNRESOLVED_WARNING: Duration = Duration::from_secs(4);

/// A recording take on an automated target.
/// While it is open the target declares no automation, so its knob (the
/// gesture) drives it; when it is finished, its trajectory becomes the target's
/// automation.
///
/// It is finished once [stopped](Self::stop), or, in a mode that stops on
/// release ([`RecordMode::Touch`]), once the recorder is released after a
/// touch. Feed the recorder through [`recorder_mut`](Self::recorder_mut) as
/// the gesture moves.
///
/// A take is typed over the unit `U` of the value it records, which is the unit
/// of the target it is opened on.
#[derive(Debug)]
pub struct AutomationTake<U: crate::Scalar> {
    recorder: AutomationRecorder<U>,
    touched: bool,
    closed: bool,
}

impl<U: crate::Scalar> AutomationTake<U> {
    /// A take recording into `recorder` (a fresh one, or
    /// `AutomationRecorder::overdub` over the lane's trajectory).
    #[must_use]
    pub fn new(recorder: AutomationRecorder<U>) -> Self {
        Self {
            recorder,
            touched: false,
            closed: false,
        }
    }

    /// A fresh `mode` take over `range`.
    pub fn record(mode: RecordMode, range: LineRange<U>) -> Self {
        Self::new(AutomationRecorder::new(mode, range))
    }

    /// The recorder.
    pub fn recorder(&self) -> &AutomationRecorder<U> {
        &self.recorder
    }

    /// The recorder, to touch, record and release.
    pub fn recorder_mut(&mut self) -> &mut AutomationRecorder<U> {
        &mut self.recorder
    }

    /// Stops the take: on the next modulation phase its trajectory becomes the
    /// automation. A touch take stops by itself on release; a write or latch
    /// take stops here.
    pub fn stop(&mut self) {
        self.closed = true;
    }

    /// Whether the take is finished: stopped ([`stop`](Self::stop)), or a touch
    /// take released after a touch. Notes a touch in progress, so call it once
    /// per update.
    pub fn is_finished(&mut self) -> bool {
        if self.recorder.is_taking() {
            self.touched = true;
        }
        self.closed
            || (self.touched
                && !self.recorder.is_taking()
                && self.recorder.mode().stops_on_release())
    }

    /// The finished trajectory: the automation curve it becomes.
    #[must_use]
    pub fn finish(self) -> Trajectory<U> {
        self.recorder.finish()
    }
}

/// An open take with its unit erased: what a declared automation holds, since
/// the automation's end names its unit, not the take. `automation_take_mut`
/// names the unit again.
pub(crate) trait OpenTake: std::fmt::Debug + Send {
    fn is_finished(&mut self) -> bool;
    /// Makes the trajectory the curve of `cell`, which automates the take's
    /// unit (`record_automation` took no other).
    fn finish_into(self: Box<Self>, cell: &dyn AutomationCell);
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

impl<U: crate::Scalar> OpenTake for AutomationTake<U> {
    fn is_finished(&mut self) -> bool {
        AutomationTake::is_finished(self)
    }
    fn finish_into(self: Box<Self>, cell: &dyn AutomationCell) {
        if let Some(cell) = cell.as_any().downcast_ref::<Automation<U>>() {
            cell.set(Arc::new(AutomationTake::finish(*self)));
        }
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// The session's modulation: what it applied, and what the last patch declared.
#[derive(Debug)]
pub(crate) struct ModSession {
    pub(crate) state: ModState,
    /// Where the targets of the declarations are registered.
    pub(crate) table: Arc<ValueTable>,
    /// Names sources, routes and edges: a slot id is made of those keys.
    pub(crate) minted: tutti_rt::Mint,
    /// What a patch declared.
    pub(crate) patched: patched::PatchedMods,
    /// The problems the modulation phase found, for the update's drain to name
    /// by the keys the patch declared.
    pub(crate) reported: Vec<Problem>,
}

impl ModSession {
    pub(crate) fn new(warn_after: Duration, table: Arc<ValueTable>) -> Self {
        Self {
            state: ModState::new(warn_after),
            table,
            minted: tutti_rt::Mint::new(),
            patched: patched::PatchedMods::default(),
            reported: Vec::new(),
        }
    }

    /// `Phase::Modulation`: applies what a patch declared when something is
    /// declared or was ever applied (taking every declaration away tears down
    /// what they built).
    pub(crate) fn modulation_phase<F: Float>(&mut self, graph: &mut Graph<F>, now: Instant) {
        let declared = self.patched.take_dirty();
        if self.patched.is_empty() && !self.state.applied {
            return;
        }
        let decl = self.patched.declarations();
        if !self.state.run(
            graph,
            &self.patched,
            &decl,
            declared,
            now,
            &mut self.reported,
        ) {
            self.state.warn(now, &mut self.reported);
        }
    }

    /// Before `Phase::Commit` sends (see `ModState::before_commit`).
    pub(crate) fn before_commit<F: Float>(&mut self, graph: &Graph<F>) {
        self.state.before_commit(graph.modulation_clock().0);
    }

    /// After `Phase::Commit` (see `ModState::after_commit`).
    pub(crate) fn after_commit<F: Float>(&mut self, graph: &Graph<F>) {
        self.state.after_commit(graph.modulation_clock().0);
    }

    /// `Phase::Commit`'s resyncs: sent on an update that owes them and has
    /// nothing left to commit.
    pub(crate) fn resync<F: Float>(&mut self, graph: &mut Graph<F>) {
        self.state.resync(graph);
    }
}
