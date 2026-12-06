//! What crosses the rings: a commit, a crossfade's outgoing unit, and the
//! rings themselves.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use tutti_buffers::Float;

use tutti_curve::FadeLaw;
use tutti_rt::{
    CappedVec, ControlDrop, CounterWriter, GaugeWriter, PushError, Reading, RingReader, RingWriter,
};
use tutti_units::{Blocks, Samples};

use super::stage::Staged;
use super::state::{Gone, State, Unit};
use crate::NodeKey;
use crate::compile::ids::PlanUnitId;
use crate::compile::plan::{Delta, Placement, Plan, UnitIdx};
use crate::edges::event_tap::EventTapWriter;
use crate::edges::meter::MeterWriter;
use crate::edges::tap::TapWriter;
use crate::event::types::Event;
use crate::exec::arena::Arena;
use crate::exec::command::CommandRx;
use crate::exec::held::{Keys, Tables};
use crate::exec::loss::EventLoss;
use crate::exec::param_state::ParamState;
use crate::model::gain::GainCell;
use crate::model::mode::{BypassLine, ModeState};
use crate::node::play::Played;
use crate::node::wake::Wake;
use crate::node::{Node, Prepare};
use crate::{EdgeFade, EdgeId, EventTapId, MeterId, TapId};

/// A unit, owned. Crate-private, so the only code that can replace or drop
/// the box is this crate's; its drop is checked against the audio-thread
/// marker (a [`ControlDrop`] field). This crate must *run* its
/// units, so the box hands `&mut` out.
///
/// It carries the unit's [`Wake`]: the executor's clone of the flag lives and
/// dies with the unit, so its drop is the control side's too, and the audio
/// thread is never the last owner of the flag's storage.
pub(crate) struct NodeBox<F: Float = f32> {
    _control: ControlDrop<Self>,
    node: Box<dyn Node<F>>,
    wake: Wake,
}

impl<F: Float> NodeBox<F> {
    pub(crate) fn new(node: Box<dyn Node<F>>, wake: Wake) -> Self {
        Self {
            _control: ControlDrop::new(),
            node,
            wake,
        }
    }

    /// Whether the unit's [`Wake`] was raised since the last call, clearing
    /// it.
    #[inline]
    pub(crate) fn take_wake(&self) -> bool {
        self.wake.take()
    }

    /// The unit, out of its box — control side, to re-prepare it.
    pub(crate) fn into_inner(self) -> Box<dyn Node<F>> {
        self.node
    }
}

impl<F: Float> Deref for NodeBox<F> {
    type Target = dyn Node<F>;
    fn deref(&self) -> &(dyn Node<F> + 'static) {
        &*self.node
    }
}

impl<F: Float> DerefMut for NodeBox<F> {
    fn deref_mut(&mut self) -> &mut (dyn Node<F> + 'static) {
        &mut *self.node
    }
}

/// One crossfade's own state (see the `fade` module, `src/model/fade.rs`). Built on
/// the control side with the commit that asks for it, so its scratch is
/// allocated there; it travels back in a commit box, so it is freed there
/// too.
pub(crate) struct Crossfade<F: Float = f32> {
    _control: ControlDrop<Self>,
    key: NodeKey,
    /// The unit fading out, once the fade has started.
    pub(super) out: Option<NodeBox<F>>,
    /// The unit fading in, while this fade waits behind the one running at
    /// its key. It moves into the store when this fade starts.
    pub(super) waiting: Option<NodeBox<F>>,
    /// The outgoing unit's outputs, one aligned slot per channel.
    pub(super) scratch: Arena<F>,
    /// Frames of the fade rendered so far.
    pub(super) done: usize,
    pub(super) len: usize,
    pub(super) law: FadeLaw,
    /// While this fade waits behind the one running at its key: what the unit
    /// fading in wrote for the unit that waits (`Node::chase`), delivered to
    /// it when this fade starts. Empty otherwise.
    pub(super) chase: CappedVec<Event>,
}

impl<F: Float> Crossfade<F> {
    /// Items its chase list refused when it was applied: leaked, not freed.
    pub(crate) fn refused(&self) -> usize {
        self.chase.refused()
    }

    /// The units it carries back: the outgoing one, a waiting one that
    /// never ran, or both after a re-prepare's cut.
    pub(crate) fn units(&self) -> usize {
        usize::from(self.out.is_some()) + usize::from(self.waiting.is_some())
    }

    /// Its key.
    pub(crate) fn key(&self) -> NodeKey {
        self.key
    }
}

/// A unit a commit places, with everything built for it on the control
/// side.
pub(super) struct Incoming<F: Float = f32> {
    pub(super) node: NodeBox<F>,
    /// The crossfade it arrives with, over the unit at its key.
    pub(super) fade: Option<Box<Crossfade<F>>>,
    pub(super) params: ParamState<F>,
    pub(super) mode: ModeState<F>,
    /// The held-key tables of a unit placed now, sized for its shape.
    pub(super) keys: Keys,
    /// The tables it writes into while it waits behind a running fade
    /// (`Keys::wait`); empty for a unit with no event outputs or no fade.
    pub(super) staging: Tables,
}

/// One unit a commit installs, and what applying it needs to know of the
/// unit it replaces: nothing is looked up by key.
pub(super) struct Install<F: Float = f32> {
    /// Where the unit goes.
    pub(super) at: Placement,
    /// The unit it replaces, at the same index.
    pub(super) was: Option<Placement>,
    /// The unit's row in the plan.
    pub(super) unit: PlanUnitId,
    /// The most the unit it replaces hands its successor (`Node::chase`),
    /// set when the commit is staged.
    pub(super) chase: Option<NonZeroU32>,
    pub(super) incoming: Incoming<F>,
}

/// A kept unit's rebuilt bypass line.
pub(super) struct Relined<F: Float = f32> {
    pub(super) idx: UnitIdx,
    pub(super) latency: Samples,
    pub(super) line: Option<BypassLine<F>>,
}

/// A plan and the unit changes that go with it — what travels to the
/// executor and back. Crate-private: nobody outside the pair ever holds one.
///
/// Before it is applied it holds the new plan and the incoming units; after,
/// everything the executor replaced. Dropping it on the audio thread panics
/// in a debug build.
pub(crate) struct Commit<F: Float = f32> {
    _control: ControlDrop<Self>,
    /// The editor's count of commits sent, this one included: a scheduled
    /// command checked against this commit waits until it is applied.
    pub(super) seq: u64,
    /// A re-prepare's first half: check every unit out and adopt this
    /// `Prepare` (see `Editor::reprepare`). Carries no plan.
    pub(super) suspend: Option<Prepare>,
    pub(super) plan: Option<Arc<Plan>>,
    pub(super) delta: Delta,
    /// This is a re-prepare's resume: the executor's store is empty, every
    /// unit of the plan comes back, and the held-key tables of those the plan
    /// keeps go back to them.
    pub(super) resumed: bool,
    /// The units it installs: the delta's inserts, then its replaces.
    pub(super) install: Vec<Install<F>>,
    /// Kept units whose declared latency changed, each with its rebuilt
    /// bypass line (`Editor::set_latency`).
    pub(super) relined: Vec<Relined<F>>,
    pub(super) retired: CappedVec<(NodeKey, NodeBox<F>)>,
    /// Param state the executor let go of, carried back to be freed on the
    /// control side: a retired unit's, and one built for an incoming unit
    /// that crossfades in over one already at its key, which keeps its own
    /// (the port's modulation runs on across a replace).
    pub(super) spare_params: CappedVec<ParamState<F>>,
    /// Mode state the executor let go of (a retired unit's, an unused
    /// incoming one's), freed on the control side.
    pub(super) spare_modes: CappedVec<ModeState<F>>,
    /// Bypass lines a rebuilt one replaced.
    pub(super) spare_lines: CappedVec<BypassLine<F>>,
    /// Held-key tables the executor let go of, freed on the control side.
    pub(super) spare_held: CappedVec<Tables>,
    pub(super) old_state: Option<State<F>>,
    /// The state the plan needs, built on the control side (`stage.rs`);
    /// after applying, what applying did not use.
    pub(super) staged: Option<Box<Staged<F>>>,
    /// The lists applying fills, with room reserved here.
    pub(super) gone: Gone,
    /// A re-prepare's first half: where the units' held-key tables wait for
    /// the resume (`Executor::parked`), with room for every unit.
    pub(super) parked: CappedVec<(UnitIdx, Keys)>,
    /// Tap producers and meter cells the editor opened since the last commit.
    pub(super) opened: Opened<F>,
}

/// What the editor hands the executor with a commit: what it opened since its
/// last one (a tap's producers and a meter's cells), and the cell of every
/// weighted lane the plan lists (the plan's sum lanes).
#[derive(Debug)]
pub(crate) struct Opened<F: Float = f32> {
    /// The live base of each weighted lane of the plan, by edge. The editor
    /// owns the cells and keeps one per edge across commits.
    pub(crate) gains: BTreeMap<EdgeId, GainCell>,
    pub(crate) taps: Vec<(TapId, TapWriter<F>)>,
    pub(crate) event_taps: Vec<(EventTapId, EventTapWriter)>,
    pub(crate) meters: Vec<(MeterId, MeterWriter)>,
}

impl<F: Float> Default for Opened<F> {
    fn default() -> Self {
        Self {
            gains: BTreeMap::new(),
            taps: Vec::new(),
            event_taps: Vec::new(),
            meters: Vec::new(),
        }
    }
}

impl<F: Float> Commit<F> {
    /// `params` builds each incoming unit's param state from its key and
    /// declared port count (the editor's range cells).
    ///
    /// A unit arrives for each key `delta` inserts or replaces. On a `resumed`
    /// commit the store is empty, so every unit of the plan arrives, and
    /// `delta` is the one `compile` found against the plan before the
    /// re-prepare: its `retire` and `replace` only depart held keys and parked
    /// tables. They never touch the store: no retire of an empty slot, no
    /// chase, and no copy from a ring the suspend dropped.
    pub(crate) fn build(
        seq: u64,
        plan: Arc<Plan>,
        delta: Delta,
        resumed: bool,
        mut units: BTreeMap<NodeKey, Box<dyn Node<F>>>,
        mut params: impl FnMut(NodeKey, usize, usize) -> ParamState<F>,
        mut modes: impl FnMut(NodeKey) -> ModeState<F>,
        mut wakes: impl FnMut(NodeKey) -> Wake,
        opened: Opened<F>,
    ) -> Box<Commit<F>> {
        let wanted: Vec<(Placement, Option<Placement>)> = if resumed {
            plan.units().iter().map(|u| (u.placement(), None)).collect()
        } else {
            delta
                .insert()
                .iter()
                .map(|&p| (p, None))
                .chain(delta.replace().iter().map(|&(old, new)| (new, Some(old))))
                .collect()
        };
        let max_block = plan.prepare.max_block().get();
        let install = wanted
            .into_iter()
            .map(|(p, was)| {
                let unit = units
                    .remove(&p.key)
                    .unwrap_or_else(|| panic!("no unit supplied for node {}", p.key.0));
                // A fade's scratch holds the outgoing unit's outputs, which
                // have the incoming unit's width (`verify_fades`).
                let fade = delta
                    .fades()
                    .iter()
                    .find(|(k, f)| *k == p.key && !f.is_cut())
                    .map(|&(key, f)| {
                        let width = plan.unit(key).map_or(0, |u| u.shape.audio_out().count());
                        Box::new(Crossfade {
                            _control: ControlDrop::new(),
                            key,
                            out: None,
                            waiting: None,
                            scratch: Arena::new(width as usize, max_block),
                            done: 0,
                            len: f.duration.get(),
                            law: f.law,
                            chase: CappedVec::with_capacity(0),
                        })
                    });
                // The unit's param state, sized here so the audio thread
                // never allocates it (see the `param` module).
                let params = params(
                    p.key,
                    plan.unit(p.key).map_or(0, |u| u.shape.params.len()),
                    max_block,
                );
                Install {
                    at: p,
                    was,
                    unit: plan.unit_id(p.key).expect("a placed key is in the plan"),
                    chase: None,
                    incoming: Incoming {
                        node: NodeBox::new(unit, wakes(p.key)),
                        fade,
                        params,
                        mode: modes(p.key),
                        keys: Keys::default(),
                        staging: Tables::new(),
                    },
                }
            })
            .collect::<Vec<_>>();
        // A kept unit whose declared latency changed gets the line its new
        // latency needs, built here (`Editor::set_latency` cuts it).
        let relined = delta
            .cuts()
            .iter()
            .filter_map(|p| {
                let shape = &plan.unit(p.key)?.shape;
                Some(Relined {
                    idx: p.idx,
                    latency: shape.latency.samples(),
                    line: BypassLine::for_shape(shape),
                })
            })
            .collect::<Vec<_>>();
        assert!(
            units.is_empty(),
            "units supplied for nodes the delta does not place: {:?}",
            units.keys().collect::<Vec<_>>()
        );
        // Reserved here so applying moves retirees in without growing.
        let delta_units = delta.retire().len() + delta.replace().len();
        let retired = CappedVec::with_capacity(delta_units);
        // Every incoming unit's may come back unused, and every unit leaving
        // brings its own.
        let spare_params = CappedVec::with_capacity(install.len() + delta_units);
        let spare_modes = CappedVec::with_capacity(install.len() + delta_units);
        let spare_lines = CappedVec::with_capacity(relined.len());
        Box::new(Self {
            _control: ControlDrop::new(),
            seq,
            suspend: None,
            plan: Some(plan),
            delta,
            resumed,
            install,
            relined,
            retired,
            spare_params,
            spare_modes,
            spare_lines,
            spare_held: CappedVec::with_capacity(0),
            old_state: None,
            staged: None,
            gone: Gone::default(),
            parked: CappedVec::with_capacity(0),
            opened,
        })
    }

    /// A re-prepare's first half: when applied, every unit leaves the store
    /// and comes back in this box, and the executor adopts `prepare`.
    /// `units` is how many the running plan has, reserved here so applying
    /// moves them in without growing.
    pub(crate) fn suspend(seq: u64, prepare: Prepare, units: usize) -> Box<Commit<F>> {
        Box::new(Self {
            _control: ControlDrop::new(),
            seq,
            suspend: Some(prepare),
            plan: None,
            delta: Delta::default(),
            resumed: false,
            install: Vec::new(),
            relined: Vec::new(),
            retired: CappedVec::with_capacity(units),
            spare_params: CappedVec::with_capacity(units),
            spare_modes: CappedVec::with_capacity(units),
            spare_lines: CappedVec::with_capacity(0),
            spare_held: CappedVec::with_capacity(units),
            old_state: None,
            staged: None,
            gone: Gone::default(),
            parked: CappedVec::with_capacity(units),
            opened: Opened::default(),
        })
    }

    /// Items the lists this box carries back refused when it was applied:
    /// each was leaked, not freed on the audio thread. Control side, once
    /// the box is back.
    pub(crate) fn refused(&self) -> usize {
        [
            self.retired.refused(),
            self.spare_params.refused(),
            self.spare_modes.refused(),
            self.spare_lines.refused(),
            self.spare_held.refused(),
            self.parked.refused(),
            self.gone.refused(),
            self.staged.as_ref().map_or(0, |s| s.refused()),
        ]
        .into_iter()
        .fold(0, usize::saturating_add)
    }

    /// Whether this box is a re-prepare's first half.
    pub(crate) fn is_suspend(&self) -> bool {
        self.suspend.is_some()
    }

    /// The units applying removed, by key.
    pub(crate) fn retired(&self) -> impl Iterator<Item = NodeKey> + '_ {
        self.retired.iter().map(|(k, _)| *k)
    }

    /// The units applying removed, out of their boxes (control side).
    pub(crate) fn take_retired(&mut self) -> Vec<(NodeKey, Box<dyn Node<F>>)> {
        self.retired
            .drain(..)
            .map(|(k, b)| (k, b.into_inner()))
            .collect()
    }
}

/// Send an applied box back to the editor. The credit count keeps at most
/// `QUEUE_CAPACITY` boxes out and the return ring holds one more
/// (`RETURN_CAPACITY`, module docs), so the push is refused only when the
/// editor is gone.
pub(super) fn send_back<F: Float>(back: &mut RingWriter<Box<Commit<F>>>, commit: Box<Commit<F>>) {
    if let Err(refused) = back.push(commit) {
        let editor_gone = refused.error == PushError::Disconnected;
        debug_assert!(editor_gone, "the return ring has room for every box out");
        // Nothing can collect the box and no app can act on a count of it, so
        // it is leaked: the audio thread never frees it.
        std::mem::forget(refused);
    }
}

/// Send a crossfade that ended, or was cut, superseded or never started,
/// back to the editor on the fade-return ring, with the units it carries.
/// A crossfade is built only for a non-cut fade of a commit's delta, and the
/// editor takes one of [`FADE_CAPACITY`](crate::FADE_CAPACITY) slots for each
/// of those before sending the commit, freeing it only when the crossfade
/// comes back; it is retired at most once, by value. So the in-flight
/// crossfades never exceed the ring's capacity, whichever way one retires
/// (ended, cut, superseded, never started), and the push is refused only when
/// the editor is gone: the crossfade is then leaked rather than freed on the
/// audio thread.
pub(super) fn retire_fade<F: Float>(
    fade_back: &mut RingWriter<Box<Crossfade<F>>>,
    x: Box<Crossfade<F>>,
) {
    if let Err(refused) = fade_back.push(x) {
        let editor_gone = refused.error == PushError::Disconnected;
        debug_assert!(editor_gone, "the fade-return ring has a slot per fade");
        std::mem::forget(refused);
    }
}

/// Cut `u`'s crossfades: the newest unit at the key (a waiting one, if
/// any — the one the plan's generation names) becomes `u`'s unit, and the
/// others go back on the fade-return ring with their crossfades.
///
/// Returns the keys of the unit that stopped writing, if the cut displaced
/// one (`Keys::displace`).
pub(super) fn cut_fades<F: Float>(
    u: &mut Unit<F>,
    fade_back: &mut RingWriter<Box<Crossfade<F>>>,
) -> Option<Tables> {
    let mut stale = None;
    if let Some(mut q) = u.queued.take() {
        let newest = q.waiting.take().expect("a queued fade holds its unit");
        q.out = Some(std::mem::replace(&mut u.node, newest));
        retire_fade(fade_back, q);
        stale = Some(u.keys.displace());
    }
    if let Some(f) = u.fade.take() {
        retire_fade(fade_back, f);
        // A cut is a step: never skip the next call on stale flags.
        u.quiet = Samples::ZERO;
        u.last_quiet = false;
        u.last_idle = false;
        u.reported = None;
    }
    stale
}

/// The pool participants the executor runs on, as a gauge reads them: `0` is
/// no pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Participants(pub(crate) usize);

impl Reading for Participants {
    fn to_bits(self) -> u64 {
        self.0 as u64
    }
    fn from_bits(bits: u64) -> Self {
        Self(usize::try_from(bits).unwrap_or(usize::MAX))
    }
}

/// The blocks the executor has rendered, as a gauge reads them: a count the
/// audio thread keeps and sets each block, so the editor's read pairs with
/// that store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rendered(pub(crate) Blocks);

impl Reading for Rendered {
    fn to_bits(self) -> u64 {
        self.0.get()
    }
    fn from_bits(bits: u64) -> Self {
        Self(Blocks::new(bits))
    }
}

/// A commit's `seq`, as a gauge reads it: `0` is no commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommitSeq(pub(crate) u64);

impl Reading for CommitSeq {
    fn to_bits(self) -> u64 {
        self.0
    }
    fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
}

/// The executor's ends of the link to its editor: the rings it drains and
/// answers on, the command ring, and one writer per reading it publishes.
/// `link()` builds it with the editor's end.
pub(crate) struct ExecLink<F: Float = f32> {
    pub(crate) queue: RingReader<Box<Commit<F>>>,
    pub(crate) back: RingWriter<Box<Commit<F>>>,
    pub(crate) fade_back: RingWriter<Box<Crossfade<F>>>,
    pub(crate) losses: RingWriter<EventLoss>,
    pub(crate) edge_fades: RingWriter<(EdgeId, EdgeFade)>,
    pub(crate) commands: CommandRx,
    /// The play clock, as the executor last published it.
    pub(crate) played: GaugeWriter<Played>,
    /// Refusals the log and the ring could not name.
    pub(crate) unreported: CounterWriter<u64>,
    /// The pool participants, and the blocks rendered (`Stager`).
    pub(crate) participants: GaugeWriter<Participants>,
    pub(crate) rendered: GaugeWriter<Rendered>,
    /// The `seq` of the commit whose main output crossfade the executor last
    /// finished (`Editor::finish_fades`).
    pub(crate) fade_ended: GaugeWriter<CommitSeq>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_buffers::MaxBlock;
    use tutti_units::{SampleRate, Samples};

    /// A box's `refused` is the sum over every list it carries: the commit's
    /// own, those of `gone`, and none for a box nothing was refused in.
    #[test]
    fn a_commits_refused_sums_every_list_it_carries() {
        let prepare = Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64)));
        let mut c = Commit::<f32>::suspend(1, prepare, 0);
        assert_eq!(c.refused(), 0);
        c.spare_held.mark_overflowed();
        c.spare_held.mark_overflowed();
        c.parked.mark_overflowed();
        c.gone.spare.mark_overflowed();
        c.gone.chased.mark_overflowed();
        assert_eq!(c.refused(), 5);
    }
}
