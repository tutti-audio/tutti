//! Running a node op: its params, its mode and any crossfade, and the call
//! into the node.

use crate::compile::ids::AudioSlotTag;
use std::cell::Cell;
use tutti_buffers::Float;

use tutti_buffers::MaxBlock;
use tutti_units::{Losses, Recoveries, Samples, Tail};

use super::state::{Inject, Unit};
use crate::compile::ids::{Generation, Id, PlanUnitTag};
use crate::compile::plan::{Direct, Form, NodePorts, NodeTables, Plan, PlanUnit, PortSlots};
use crate::edges::rtlog::LogSink;
use crate::exec::arena::Role;
use crate::exec::command::Deliveries;
use crate::exec::held::Held;
use crate::exec::loss::Dropped;
use crate::exec::merge::{merge_into, merge_params, merge_walk};
use crate::exec::slots::{AudioSlots, EventSlot, EventSlots, SlotFlags};
use tutti_graph_node::{
    ConstantTag, Cx, Env, Event, EventWriter, Helpers, InPlaceTag, Io, LogSlots, MAX_PORTS, Mask,
    Node, Offset, ParamEvent, ParamInput, PortCount, ProjectValues, SilenceTag, SortedEvents,
    Status, TransportHistory, fade_gains,
};

/// [`Op::Node`](crate::Op::Node): run `u` for the unit `head` names: the plain op for a unit whose mode asks
/// nothing of it, else the one that applies its mode. Returns whether a
/// crossfade running there reached its end this block.
#[inline(always)]
pub(crate) fn node_dispatch<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    head: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
) -> bool {
    if u.mode.is_plain() {
        return run_node_op(u, head, st);
    }
    super::mode_op::moded_node_op(u, head, st)
}

/// The node op by its borrow form (a crossfade running there takes its own).
/// Returns whether that crossfade reached its end this block.
#[inline(always)]
pub(super) fn run_node_op<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    head: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
) -> bool {
    let (np, plan, frames) = (head.ports, head.plan, head.frames);
    debug_assert_eq!(
        u.generation,
        Generation::new(head.pu.generation),
        "unit generation matches the plan"
    );
    let nodes = &plan.nodes;
    if u.fade.is_some() {
        // A crossfade runs here: both units, then the blend. Off the hot
        // path, whatever the form.
        return fading_node_op(u, head, st, np.slots(nodes), nodes);
    }
    // Each arm hands `node_op` its port slots. For the three direct forms
    // they are literal one-element arrays, so once `node_op` is inlined every
    // per-port loop in it — masks, skip, finish — folds to straight-line
    // code.
    match np.form {
        Form::Source { out } => {
            node_op(
                u,
                head,
                st,
                PortSlots::audio(&[], &[out]),
                |call, node, st| {
                    let mut outs = [st.arena.slot_mut(out, frames)];
                    call.process(node, &[], &mut outs)
                },
            );
        }
        Form::Split { input, out } => node_op(
            u,
            head,
            st,
            PortSlots::audio(&[input], &[out]),
            |call, node, st| {
                let (i, o) = st.arena.pair(input, out, frames);
                call.process(node, &[i], &mut [o])
            },
        ),
        Form::InPlace { slot } => node_op(
            u,
            head,
            st,
            PortSlots::audio(&[slot], &[slot]),
            |call, node, st| {
                let mut outs = [st.arena.slot_mut(slot, frames)];
                call.process(node, &[&[]], &mut outs)
            },
        ),
        // The stereo shapes: fixed widths, so `direct_op` gets the same
        // straight-line call path.
        Form::Direct(d) => match (d.ins, d.outs) {
            (0, 2) => direct_op::<0, 2, F, A, Fl, E>(u, head, st, &d, nodes),
            (1, 2) => direct_op::<1, 2, F, A, Fl, E>(u, head, st, &d, nodes),
            (2, 1) => direct_op::<2, 1, F, A, Fl, E>(u, head, st, &d, nodes),
            (2, 2) => direct_op::<2, 2, F, A, Fl, E>(u, head, st, &d, nodes),
            _ => unreachable!("a direct record has one of `Direct::SHAPES`"),
        },
        // Port tables are stack arrays; pick the smallest bucket that fits
        // so a two-port node does not initialise 64 entries per call. An
        // event-free node builds no event table at all, whatever its width.
        Form::Audio => {
            let borrows = &nodes.audio_borrows[..];
            node_op(u, head, st, np.slots(nodes), |call, node, st| {
                match np.ain.max(np.aout) {
                    0..=4 => call.run_audio::<4, A>(node, &mut *st.arena, borrows),
                    5..=16 => call.run_audio::<16, A>(node, &mut *st.arena, borrows),
                    _ => call.run_audio::<MAX_PORTS, A>(node, &mut *st.arena, borrows),
                }
            });
        }
        Form::General => {
            node_op(u, head, st, np.slots(nodes), |call, node, st| {
                let a = np.ain.max(np.aout);
                let e = np.ein.max(np.eout);
                let (arena, events) = (&mut *st.arena, &mut *st.events);
                let dropped = &mut *st.dropped;
                match (a, e) {
                    (0..=4, 0..=4) => call.run::<4, 4, A, E>(node, arena, events, nodes, dropped),
                    (0..=16, 0..=4) => call.run::<16, 4, A, E>(node, arena, events, nodes, dropped),
                    _ => {
                        call.run::<MAX_PORTS, MAX_PORTS, A, E>(node, arena, events, nodes, dropped)
                    }
                }
            });
        }
    }
    false
}

/// A node op with a crossfade running: the outgoing unit on the op's inputs
/// into its scratch, then the incoming unit as any op runs (events and all,
/// through the general borrow), then the blend into the op's output slots.
/// Returns whether the fade reached its end in this block.
///
/// The outgoing unit runs **first**: an input aliased in place is also the
/// incoming unit's output, and holds the input only until that unit runs.
/// It is handed its own output buffers (never in place), no events, and
/// event writers that accept nothing — see the `fade` module (`src/model/fade.rs`).
/// Only the op's own slots are touched, so the verifier's rules about the op
/// cover the fade too.
#[cold]
#[inline(never)]
pub(super) fn fading_node_op<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    h: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
    ports @ PortSlots {
        ain,
        aout,
        ein,
        eout,
    }: PortSlots<'_>,
    nodes: &NodeTables,
) -> bool {
    let frames = h.frames;
    // The key's params, once for both units: the outgoing one hears the
    // modulation the incoming one does.
    let modulated = steps_params(u, h);
    if modulated {
        run_params(u, h, st);
    }
    let params = u.params.inputs(frames);
    let params = &params[..u.params.port_count()];
    let x = u.fade.as_mut().expect("a fading unit");
    let status = {
        let (silent, constant) = in_masks(ain, &*st.flags);
        let mut ins: [&[F]; MAX_PORTS] = [&[]; MAX_PORTS];
        for (i, &s) in ins.iter_mut().zip(ain) {
            *i = st.arena.slot(s, frames);
        }
        let mut outs: [&mut [F]; MAX_PORTS] = std::array::from_fn(|_| &mut [][..]);
        x.scratch.leading_mut(frames, &mut outs[..aout.len()]);
        for o in &mut outs[..aout.len()] {
            o.fill(F::ZERO);
        }
        let evin = [SortedEvents::EMPTY; MAX_PORTS];
        let mut evout: [EventWriter<'_>; MAX_PORTS] =
            std::array::from_fn(|_| EventWriter::detached());
        let io = Io::new(
            h.max,
            frames,
            &ins[..ain.len()],
            &mut outs[..aout.len()],
            silent,
            constant,
            Mask::<InPlaceTag>::NONE,
            &evin[..ein.len()],
            &mut evout[..eout.len()],
        )
        .main_ports(h.ports.main)
        .wiring(h.pu.wired)
        .params(params);
        let io = lend(io, h.helpers);
        let cx = Cx {
            env: h.env,
            arrival: h.pu.arrival,
            history: h.history,
            project: h.project,
        };
        x.out
            .as_mut()
            .expect("a running fade holds its outgoing unit")
            .process(&cx, io)
    };
    // The outgoing unit's status, applied to its scratch as `finish` applies
    // one to the arena.
    for c in 0..aout.len() {
        let o = x.scratch.channel_mut(c, frames);
        match status {
            Status::Modified | Status::Masked { .. } => {}
            Status::Silent | Status::Idle => o.fill(F::ZERO),
            Status::Constant => {
                let v = o[0];
                o.fill(v);
            }
            Status::Bypass => match ain.get(c) {
                Some(&i) => o.copy_from_slice(st.arena.slot(i, frames)),
                None => o.fill(F::ZERO),
            },
        }
    }

    node_op_with(u, h, st, ports, modulated, |call, node, st| {
        let (arena, events) = (&mut *st.arena, &mut *st.events);
        let dropped = &mut *st.dropped;
        call.run::<MAX_PORTS, MAX_PORTS, A, E>(node, arena, events, nodes, dropped)
    });

    // The blend: `outgoing * g_out + incoming * g_in` while the fade lasts,
    // the incoming unit alone after it (`FadeLaw::gains`).
    let x = u.fade.as_mut().expect("still fading");
    let n = (x.len - x.done).min(frames);
    for (c, &s) in aout.iter().enumerate() {
        let y = st.arena.slot_mut(s, frames);
        let out = x.scratch.channel(c, frames);
        for (i, (y, &o)) in y[..n].iter_mut().zip(&out[..n]).enumerate() {
            let (g_out, g_in) =
                fade_gains::<F>(x.law, Samples::new(x.done + i), Samples::new(x.len));
            *y = *y * g_in + o * g_out;
        }
        st.flags.set(s, Flags::NONE);
    }
    x.done += n;
    // Never skipped while fading: the next block's skip test reads these.
    u.last_quiet = false;
    u.last_idle = false;
    x.done >= x.len
}

/// Per audio slot: every sample of the block is exact `0.0` (silent), and the
/// block holds one value throughout (constant). One byte, so a node's input
/// masks are built with a load and two shifts per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Flags(u8);

impl Flags {
    const SILENT: u8 = 1;
    const CONSTANT: u8 = 2;

    /// Nothing is known about the block.
    pub(crate) const NONE: Self = Self(0);
    /// Exact silence, which is constant.
    pub(crate) const SILENCE: Self = Self(Self::SILENT | Self::CONSTANT);

    #[inline]
    pub(crate) const fn new(silent: bool, constant: bool) -> Self {
        Self((silent as u8 * Self::SILENT) | (constant as u8 * Self::CONSTANT))
    }

    /// Every sample of the block is exact `0.0`.
    #[inline]
    pub(crate) const fn is_silent(self) -> bool {
        self.0 & Self::SILENT != 0
    }

    /// The block holds one value throughout.
    #[inline]
    pub(crate) const fn is_constant(self) -> bool {
        self.0 & Self::CONSTANT != 0
    }

    /// The byte a shared atomic holds.
    #[inline]
    pub(crate) const fn to_byte(self) -> u8 {
        self.0
    }

    /// The flags a shared atomic's byte holds (`to_byte`'s inverse).
    #[inline]
    pub(crate) const fn from_byte(byte: u8) -> Self {
        Self(byte)
    }
}

/// A node's input masks from its input slots' flags: one load and two
/// shifts per channel. Channels past 63 are never set (the masks are 64
/// wide, and `compile` refuses a wider node anyway).
#[inline]
pub(super) fn in_masks<Fl: SlotFlags + ?Sized>(
    ain: &[Id<AudioSlotTag>],
    flags: &Fl,
) -> (Mask<SilenceTag>, Mask<ConstantTag>) {
    let (mut silent, mut constant) = (Mask::NONE, Mask::NONE);
    for (c, &s) in (0..64).zip(ain) {
        let f = flags.get(s);
        if f.is_silent() {
            silent = silent.with(c);
        }
        if f.is_constant() {
            constant = constant.with(c);
        }
    }
    (silent, constant)
}

/// A node op's constants: its unit and the block's.
pub(crate) struct Head<'p, 'e> {
    /// The unit's place in [`Plan::units`].
    pub(crate) unit: Id<PlanUnitTag>,
    /// The unit: where it lives in the store, its shape and arrival.
    pub(crate) pu: &'p PlanUnit,
    /// What lowering knows of its call.
    pub(crate) ports: &'p NodePorts,
    /// The plan, for the param tables.
    pub(crate) plan: &'p Plan,
    pub(crate) frames: usize,
    pub(crate) max: MaxBlock,
    pub(crate) cap: usize,
    pub(crate) env: &'e Env,
    /// The executor's transport history, observed before any op runs this
    /// block: every participant reads the same one, and nobody writes it
    /// until the block is done.
    pub(crate) history: &'e TransportHistory,
    /// The project's meter and tempo map for the block: lent by the host,
    /// read-only.
    pub(crate) project: ProjectValues<'e>,
    /// The block's declick length (`BlockInputs::declick`).
    pub(crate) declick: Samples,
    /// The block's [`BlockInputs::helpers`](crate::exec::par::BlockInputs).
    pub(crate) helpers: Option<&'e dyn Helpers>,
}

/// What a node op may write besides its own unit: every buffer through `A`
/// and `E` (the arena and event slots themselves on the calling thread alone,
/// a claimed view of them on a pool), and only its own unit's per-block flags.
pub(crate) struct OpState<'s, A: ?Sized, Fl: ?Sized, E: ?Sized> {
    pub(crate) arena: &'s mut A,
    pub(crate) flags: &'s mut Fl,
    pub(crate) events: &'s mut E,
    /// Flushed events waiting for their sinks: this unit's. Entries are
    /// matched by unit.
    pub(crate) inject: &'s mut [Inject],
    /// Whether flushed events wait for this unit. Read only for a node with
    /// event inputs, so an event-free call pays nothing.
    pub(crate) has_inject: &'s mut bool,
    /// Whether a scheduled command lands on this unit this block.
    pub(crate) has_due: &'s mut bool,
    pub(crate) due: Deliveries<'s>,
    pub(crate) dropped: &'s mut Dropped,
    /// The slots a node's [`Io::log`](tutti_graph_node::Io::log) fills, and where they
    /// are flushed after its call: this participant's own.
    pub(crate) log: &'s LogSlots,
    pub(crate) sink: &'s mut LogSink,
}

/// Run one node op: the silence skip, flushed-event injection, the call
/// itself (`call_node` borrows the buffers its [`Form`] names and runs the
/// node), and the status bookkeeping.
///
/// `#[inline(always)]` so each [`Form`] gets its own copy: the direct forms
/// pass literal one-element port arrays, and every per-port loop here then
/// folds to straight-line code. That, and not the borrow alone, is most of
/// what the direct forms save.
#[inline(always)]
pub(super) fn node_op<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    h: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
    ports: PortSlots<'_>,
    call_node: impl FnOnce(&Call<'_, '_, F>, &mut dyn Node<F>, &mut OpState<'_, A, Fl, E>) -> Status,
) {
    node_op_with(u, h, st, ports, false, call_node);
}

/// Run a unit's fused param step (see the `param` module docs,
/// `src/node/param.rs`): each declared param, from its source this plan, into
/// the unit's param buffers. Off the hot path: only a unit with a driven
/// param, one mid-declick, or one whose base the graph smooths gets here. A
/// port that lands whole and is at rest (undriven, with nothing running) is
/// not visited, so its node is not asked its base; a smoothed port is asked
/// every block, to see its base move. The unit's first block visits every
/// port.
#[inline(never)]
pub(super) fn run_params<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    h: &Head<'_, '_>,
    st: &OpState<'_, A, Fl, E>,
) {
    let (frames, plan) = (h.frames, h.plan);
    let Unit { node, params, .. } = u;
    params.begin();
    let mut driven = plan.program.param_ports[h.ports.params.range()]
        .iter()
        .peekable();
    let declared = &h.pu.shape.params;
    let declick = h.declick;
    // The state was sized from the unit's shape; a fade's two units declare
    // the same params (checked where it is asked for), so the two agree.
    let n = declared.len().min(params.port_count());
    for (k, &param) in declared.as_slice().iter().enumerate().take(n) {
        let source = driven.next_if(|p| p.port as usize == k);
        let whole = declared.lands_whole(k);
        if source.is_none() && params.at_rest(k, whole) {
            continue;
        }
        let base = node.param_base(k);
        match source {
            Some(p) => {
                let events = st.events.pev(p.slot);
                params.node_port(
                    k,
                    param,
                    frames,
                    declick,
                    Some((p.from, events)),
                    base,
                    whole,
                );
            }
            None => params.node_port(k, param, frames, declick, None, base, whole),
        }
    }
}

/// Whether the unit's fused param step runs this block: a unit with a
/// modulated param, one still declicking off one, or one with a param whose
/// base the graph smooths (it steps to see the base move). Every other unit
/// pays this one branch.
#[inline]
pub(super) fn steps_params<F: Float>(u: &Unit<F>, h: &Head<'_, '_>) -> bool {
    !h.ports.params.is_empty() || u.params.busy() || u.params.smooths()
}

/// [`node_op`], with the unit's params already run this block when
/// `params_done` (a crossfade runs them once for both units).
#[inline(always)]
pub(super) fn node_op_with<
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    h: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
    PortSlots {
        ain,
        aout,
        ein,
        eout,
    }: PortSlots<'_>,
    params_done: bool,
    call_node: impl FnOnce(&Call<'_, '_, F>, &mut dyn Node<F>, &mut OpState<'_, A, Fl, E>) -> Status,
) {
    let (np, frames) = (h.ports, h.frames);
    let unit = h.unit;
    // Flushed events and scheduled commands only ever go to an event input.
    let injected = !ein.is_empty() && *st.has_inject;
    // A bypassed node is sent no events but the closes of what it holds
    // (`mode.rs`): its scheduled commands are dropped.
    let discards = !ein.is_empty() && u.mode.discards_events();
    let scheduled = !ein.is_empty() && !discards && *st.has_due;
    // Whether a bypassed node still owes the close of something it holds,
    // before this block's views drain it.
    let owes_closes = discards && u.mode.holds_input();

    // Every event input is assembled once, into its view: the node, the
    // held-key tables, the quiet test and the input taps all read that.
    let arrived = if ein.is_empty() {
        false
    } else {
        let flow = Flow {
            discards,
            injected,
            scheduled,
        };
        let (held_in, inject, due) = (u.mode.held_in(), &mut *st.inject, st.due);
        let (events, dropped) = (&mut *st.events, &mut *st.dropped);
        let arrived = match np.ein {
            0..=4 => assemble::<4, E>(h, flow, held_in, inject, due, events, dropped),
            5..=16 => assemble::<16, E>(h, flow, held_in, inject, due, events, dropped),
            _ => assemble::<MAX_PORTS, E>(h, flow, held_in, inject, due, events, dropped),
        };
        // What was flushed and what was scheduled is in the views now.
        if injected {
            let mut owing = false;
            for inj in st.inject.iter_mut().filter(|i| i.unit == unit) {
                inj.consumed();
                owing |= inj.live;
            }
            *st.has_inject = owing;
        }
        *st.has_due = false;
        arrived
    };

    let (in_silent, in_constant) = in_masks(ain, &*st.flags);
    // A notified `Wake` counts as input. Taken for every node every block, so a
    // notify on a node that is not parked is consumed and cannot wake it later.
    let woken = u.node.take_wake();
    // Nothing is sent: the views are empty, and a bypassed node discarded
    // nothing.
    let quiet_inputs = !woken
        && !injected
        && !scheduled
        && !(discards && arrived)
        && in_silent.covers(ain.len())
        && ein
            .iter()
            .all(|&s| st.events.ev(s).is_empty() && st.events.pev(s).is_empty());

    // See the module docs: a node with event inputs parks only on its own
    // say-so (`Status::Idle`); one without parks when its inputs, its last
    // output and its latency plus tail agree.
    let skip = quiet_inputs && u.at_rest(np, &h.pu.shape);
    // A bypassed node is called until it has been sent the close of what
    // it holds, whatever it says of itself.
    let skip = skip && !owes_closes;
    u.quiet = if quiet_inputs {
        u.quiet + Samples::new(frames)
    } else {
        Samples::ZERO
    };
    // The fused param step: only for a unit with a modulated param, or one
    // still declicking off one; every other unit pays this one branch. Run
    // whether or not the node is then skipped, so its ramps and declick
    // advance with the timeline.
    if !params_done && steps_params(u, h) {
        run_params(u, h, st);
    }
    if skip {
        for &s in aout {
            st.arena.slot_mut(s, frames).fill(F::ZERO);
            st.flags.set(s, Flags::SILENCE);
        }
        for &s in eout {
            st.events.slot_mut(s).clear();
        }
        return;
    }

    // The table only for a unit whose step delivered frames this block;
    // every other node reads `Base` for every param (`Io::param`).
    let table;
    let params: &[ParamInput<'_, F>] = if u.params.busy() {
        table = u.params.inputs(frames);
        &table[..u.params.port_count()]
    } else {
        &[]
    };
    let reported = Cell::new(None);
    let log = st.log;
    let call = Call {
        reported: &reported,
        log,
        env: h.env,
        history: h.history,
        project: h.project,
        helpers: h.helpers,
        max: h.max,
        frames,
        unit,
        pu: h.pu,
        ports: np,
        silent: in_silent,
        constant: in_constant,
        cap: h
            .pu
            .shape
            .event_capacity
            .map_or(h.cap, |n| n.get() as usize),
        params,
    };
    let status = call_node(&call, &mut *u.node, st);
    st.sink.flush(log, h.plan.units[unit].key, h.env.frame);
    // This call's report, or the ceiling when it made none.
    u.reported = reported
        .get()
        .and_then(|r| tutti_graph_node::narrow_tail(h.pu.shape.tail, r));

    u.last_idle = status == Status::Idle;
    finish(
        status,
        frames,
        ain,
        aout,
        np.in_place,
        &mut *st.arena,
        st.flags,
    );
    // A node with no outputs claims nothing by being "all silent": it is a
    // sink, called for its side effects, and a skip would starve them.
    u.last_quiet = !(aout.is_empty() && eout.is_empty())
        && aout.iter().all(|&s| st.flags.get(s).is_silent())
        && eout
            .iter()
            .all(|&s| st.events.ev(s).is_empty() && st.events.pev(s).is_empty());
    if u.keys.is_closing() {
        // A replace took over from a unit that held keys: close them ahead
        // of this block's events, as many as the slot takes; the rest next
        // block.
        for (port, &s) in eout.iter().enumerate() {
            u.keys.close_port(port, st.events.ev_mut(s));
        }
        u.keys.settle();
    }
    for (port, &s) in eout.iter().enumerate() {
        u.keys.observe(port, st.events.ev(s));
    }
}

/// A [`Form::Direct`] node op with `I` inputs and `O` outputs: its port
/// slots as fixed-size arrays, so `node_op`'s per-port loops fold as they do
/// for the one-channel forms, and its buffers borrowed by
/// [`Arena::direct`](crate::exec::arena::Arena::direct).
#[inline(always)]
pub(super) fn direct_op<
    const I: usize,
    const O: usize,
    F: Float,
    A: AudioSlots<F>,
    Fl: SlotFlags + ?Sized,
    E: EventSlots + ?Sized,
>(
    u: &mut Unit<F>,
    h: &Head<'_, '_>,
    st: &mut OpState<'_, A, Fl, E>,
    d: &Direct,
    nodes: &NodeTables,
) {
    let PortSlots { ain, aout, .. } = h.ports.slots(nodes);
    let ain: &[Id<AudioSlotTag>; I] = ain.try_into().expect("a direct row's input count");
    let aout: &[Id<AudioSlotTag>; O] = aout.try_into().expect("a direct row's output count");
    let frames = h.frames;
    node_op(u, h, st, PortSlots::audio(ain, aout), |call, node, st| {
        let (ins, mut outs) = st.arena.direct::<I, O>(frames, d);
        call.process(node, &ins, &mut outs)
    });
}

/// What reaches a node's event inputs this block, besides its source slots.
#[derive(Clone, Copy)]
struct Flow {
    /// The node is bypassed: it is handed only the closes of what it holds.
    discards: bool,
    /// Events were flushed to it.
    injected: bool,
    /// Commands landed on it.
    scheduled: bool,
}

/// Fill the views of the unit's event inputs: what each input is handed this
/// block. A bypassed node (`discards`) is handed only the closes of what it
/// holds. Any other node is handed, per port and merged by `(offset, source
/// order)` with ties to the older: the events flushed to it, the port's
/// source slot, and the commands scheduled to it; under the node's declared
/// input bound they are cut together over all ports, the earliest by frame,
/// note-offs first. What a cut or a short view refuses is charged to the
/// node. The held-key tables observe the result.
///
/// `N` must hold the node's event inputs. Returns whether any source slot held
/// an event or a param event this block.
#[inline(never)]
fn assemble<const N: usize, E: EventSlots + ?Sized>(
    h: &Head<'_, '_>,
    flow: Flow,
    held_in: &mut [Held],
    inject: &mut [Inject],
    due: Deliveries<'_>,
    events: &mut E,
    dropped: &mut Dropped,
) -> bool {
    let np = h.ports;
    let (unit, frames, ports) = (h.unit, h.frames, usize::from(np.ein));
    debug_assert!(ports <= N);
    let bound = h.plan.units[unit].shape.event_input_capacity;

    let mut sourced: [&[Event]; N] = [&[]; N];
    let mut sourced_params: [&[ParamEvent]; N] = [&[]; N];
    let mut views: [Option<&mut EventSlot>; N] = std::array::from_fn(|_| None);
    events.borrow_sorted(
        &h.plan.nodes.event_assemble[np.event_assemble.range()],
        |port, v| {
            sourced[usize::from(port)] = &v.events[..];
            sourced_params[usize::from(port)] = &v.params[..];
        },
        |port, v| views[usize::from(port)] = Some(v),
    );
    debug_assert!(
        views[..ports].iter().all(Option::is_some),
        "every input has a view: the loops below pair views with ports by position"
    );
    let arrived = (0..ports).any(|p| !sourced[p].is_empty() || !sourced_params[p].is_empty());
    for view in views[..ports].iter_mut().flatten() {
        view.clear();
    }
    // Nothing reaches the node: its views are empty.
    if !arrived && !flow.discards && !flow.injected && !flow.scheduled {
        return false;
    }

    if flow.discards {
        let mut written = 0;
        for (view, held) in views.iter_mut().flatten().zip(held_in.iter_mut()) {
            // A node with an input bound is sent at most that many closes a
            // block, all its inputs together; the rest stays held for the
            // next block.
            let budget = bound.map_or(usize::MAX, |n| n.get() as usize - written);
            written += held.drain_upto(&mut view.events, budget);
        }
        return arrived;
    }

    // Flushed events keep their spacing where it fits in this block; what
    // does not is clamped to its last frame. Their closes drain in behind.
    let mut flushed: [&[Event]; N] = [&[]; N];
    if flow.injected {
        for inj in inject.iter_mut().filter(|i| i.live && i.unit == unit) {
            for e in inj.events.iter_mut() {
                e.offset = Offset::clamped(e.offset.get(), Samples::new(frames));
            }
            inj.drain_owed();
        }
        for inj in inject.iter().filter(|i| i.live && i.unit == unit) {
            flushed[usize::from(inj.port)] = &inj.events[..];
        }
    }
    let mut commanded: [&[Event]; N] = [&[]; N];
    let mut commanded_params: [&[ParamEvent]; N] = [&[]; N];
    if flow.scheduled {
        for port in 0..ports {
            commanded[port] = due.events.port(unit, port as u16);
            commanded_params[port] = due.params.port(unit, port as u16);
        }
    }

    let sources = |port: usize| [flushed[port], sourced[port], commanded[port]];
    let total: usize = (0..ports)
        .map(|p| sources(p).iter().map(|s| s.len()).sum::<usize>())
        .sum();
    let mut lost = 0u32;
    match bound.filter(|b| total > b.get() as usize) {
        Some(bound) => {
            // The bound is over all the node's inputs together, so every
            // pass walks the same sources with the same room, `bound`, and
            // keeps its own port's share: the walk's loss is one fact, the
            // same from each pass (the first is taken, the others checked).
            // A share fits its view: its sources are the flushed events, the
            // port's slot and its commands, which the view's room holds
            // whole (`stage.rs`), so a refused push is a bug; it is counted
            // as lost all the same.
            let mut all: [&[Event]; 3 * MAX_PORTS] = [&[]; 3 * MAX_PORTS];
            for port in 0..ports {
                all[3 * port..3 * port + 3].copy_from_slice(&sources(port));
            }
            let mut cut = None;
            let mut refused = 0u32;
            for (port, view) in views.iter_mut().flatten().enumerate() {
                let dropped = merge_walk(&all[..3 * ports], bound.get() as usize, |i, e| {
                    if i / 3 == port && !view.events.push(e) {
                        refused += 1;
                    }
                });
                // Taken outside the assertion: a release build compiles the
                // assertion's arguments away.
                let first = *cut.get_or_insert(dropped);
                debug_assert_eq!(first, dropped, "one walk, one loss");
            }
            debug_assert_eq!(refused, 0, "a port's share fits its view");
            lost += cut.unwrap_or(0) + refused;
        }
        None => {
            for (port, view) in views.iter_mut().flatten().enumerate() {
                lost += merge_into(&sources(port), &mut view.events);
            }
        }
    }
    // Param events are never bounded by the input bound: the view holds
    // every one its source and the commands can bring.
    for (port, view) in views.iter_mut().flatten().enumerate() {
        if !sourced_params[port].is_empty() || !commanded_params[port].is_empty() {
            lost += merge_params(
                &[sourced_params[port], commanded_params[port]],
                &mut view.params,
            );
        }
    }
    if lost > 0 {
        dropped.at_node(unit, Losses::lost(u64::from(lost)));
    }
    for (view, held) in views.iter().flatten().zip(held_in.iter_mut()) {
        held.observe(&view.events);
    }
    arrived
}

/// `io`, lent `helpers` when the block has any to lend.
fn lend<'a, F: Float>(io: Io<'a, F>, helpers: Option<&'a dyn Helpers>) -> Io<'a, F> {
    match helpers {
        Some(helpers) => io.helpers_from(helpers),
        None => io,
    }
}

/// One node call's constants, shared by every borrow form.
pub(super) struct Call<'p, 'e, F: Float> {
    env: &'e Env,
    history: &'e TransportHistory,
    project: ProjectValues<'e>,
    max: MaxBlock,
    frames: usize,
    unit: Id<PlanUnitTag>,
    pu: &'p PlanUnit,
    ports: &'p NodePorts,
    silent: Mask<SilenceTag>,
    constant: Mask<ConstantTag>,
    /// Events each of the node's event output writers accepts: its declared
    /// `Shape::event_capacity`, or the executor's default.
    cap: usize,
    /// What each declared param reads this block.
    params: &'p [ParamInput<'p, F>],
    /// Where the node's [`Io::report_tail`] lands.
    reported: &'p Cell<Option<Tail>>,
    /// Where the node's [`Io::log`] lands.
    log: &'p LogSlots,
    /// What the node's [`Io::helpers`] lends.
    helpers: Option<&'e dyn Helpers>,
}

impl<'p, 'e, F: Float> Call<'p, 'e, F> {
    /// Run an event-free node on buffers already borrowed.
    #[inline]
    fn process<'a>(
        &self,
        node: &mut dyn Node<F>,
        ins: &'a [&'a [F]],
        outs: &'a mut [&'a mut [F]],
    ) -> Status
    where
        'p: 'a,
        'e: 'a,
    {
        let io = Io::new(
            self.max,
            self.frames,
            ins,
            outs,
            self.silent,
            self.constant,
            self.ports.in_place,
            &[],
            &mut [],
        )
        .main_ports(self.ports.main)
        .wiring(self.pu.wired)
        .params(self.params)
        .tail(self.reported)
        .log_into(self.log);
        let io = lend(io, self.helpers);
        node.process(&self.cx(), io)
    }

    /// Built at the call, not kept in `Call`: the node takes it by
    /// reference, so whatever holds it is spilled to the stack.
    #[inline]
    fn cx(&self) -> Cx<'_> {
        Cx {
            env: self.env,
            arrival: self.pu.arrival,
            history: self.history,
            project: self.project,
        }
    }

    /// Borrow an event-free node's audio buffers by its presorted requests
    /// (`borrows` is the plan's whole list; the record names its run) and
    /// run it. `N` must hold the wider of its two sides.
    fn run_audio<const N: usize, A: AudioSlots<F>>(
        &self,
        node: &mut dyn Node<F>,
        arena: &mut A,
        borrows: &[(Id<AudioSlotTag>, Role)],
    ) -> Status {
        let (n_in, n_out) = (self.ports.ain as usize, self.ports.aout as usize);
        debug_assert!(n_in <= N && n_out <= N);
        let mut ins: [&[F]; N] = [&[]; N];
        let mut outs: [&mut [F]; N] = std::array::from_fn(|_| &mut [][..]);
        arena.borrow(
            self.frames,
            &borrows[self.ports.borrows.range()],
            &mut ins,
            &mut outs,
        );
        self.process(node, &ins[..n_in], &mut outs[..n_out])
    }

    /// Borrow a node's audio and event buffers and run it. `N` must hold the
    /// wider audio side and `M` the wider event side. Returns the node's
    /// status, and charges the events its writers refused to `dropped`, by
    /// port.
    fn run<const N: usize, const M: usize, A: AudioSlots<F>, E: EventSlots + ?Sized>(
        &self,
        node: &mut dyn Node<F>,
        arena: &mut A,
        events: &mut E,
        nodes: &NodeTables,
        dropped: &mut Dropped,
    ) -> Status {
        let np = self.ports;
        let frames = self.frames;
        let (n_in, n_out) = (np.ain as usize, np.aout as usize);
        let (e_in, e_out) = (np.ein as usize, np.eout as usize);
        debug_assert!(n_in.max(n_out) <= N && e_in.max(e_out) <= M);

        let mut ins: [&[F]; N] = [&[]; N];
        let mut outs: [&mut [F]; N] = std::array::from_fn(|_| &mut [][..]);
        arena.borrow(
            frames,
            &nodes.audio_borrows[np.borrows.range()],
            &mut ins,
            &mut outs,
        );

        let mut evin: [SortedEvents<'_>; M] = [SortedEvents::EMPTY; M];
        let mut evout_bufs: [Option<&mut EventSlot>; M] = std::array::from_fn(|_| None);
        events.borrow_sorted(
            &nodes.event_borrows[np.event_borrows.range()],
            |port, v| {
                evin[port as usize] =
                    SortedEvents::trusted(&v.events, frames).trusted_params(&v.params, frames);
            },
            |port, v| evout_bufs[port as usize] = Some(v),
        );
        // One count per port, so a loss is charged to the port that had it.
        let drops: [PortCount; M] = std::array::from_fn(|_| PortCount::default());
        let mut evout: [EventWriter<'_>; M] = std::array::from_fn(|_| EventWriter::detached());
        for ((w, b), d) in evout
            .iter_mut()
            .zip(evout_bufs.iter_mut())
            .zip(&drops)
            .take(e_out)
        {
            let slot = b.take().expect("event output borrowed");
            slot.clear();
            let EventSlot { events, params } = slot;
            *w = EventWriter::new(events, params, self.cap, frames as u32, d);
        }
        let unplaced = Cell::new(Losses::NONE);
        let io = Io::new(
            self.max,
            frames,
            &ins[..n_in],
            &mut outs[..n_out],
            self.silent,
            self.constant,
            np.in_place,
            &evin[..e_in],
            &mut evout[..e_out],
        )
        .main_ports(np.main)
        .wiring(self.pu.wired)
        .params(self.params)
        .lost_into(&unplaced)
        .tail(self.reported)
        .log_into(self.log);
        let io = lend(io, self.helpers);
        let status = node.process(&self.cx(), io);
        if unplaced.get() != Losses::NONE {
            dropped.at_node(self.unit, unplaced.get());
        }
        for (port, d) in drops.iter().take(e_out).enumerate() {
            let (refused, recovered) = (d.refused(), d.recovered());
            if refused != Losses::NONE || recovered != Recoveries::ZERO {
                dropped.at_port(self.unit, port as u16, refused, recovered);
            }
        }
        status
    }
}

/// Apply a node's [`Status`] to its output slots and their flags.
#[inline(always)]
pub(super) fn finish<F: Float, A: AudioSlots<F>, Fl: SlotFlags + ?Sized>(
    status: Status,
    frames: usize,
    ain: &[Id<AudioSlotTag>],
    aout: &[Id<AudioSlotTag>],
    in_place: Mask<InPlaceTag>,
    arena: &mut A,
    flags: &mut Fl,
) {
    match status {
        Status::Modified => {
            for &s in aout {
                flags.set(s, Flags::NONE);
            }
        }
        Status::Masked {
            silent: sm,
            constant: cm,
        } => {
            for (c, &s) in aout.iter().enumerate() {
                flags.set(s, Flags::new(sm.get(c), cm.get(c) || sm.get(c)));
            }
        }
        Status::Silent | Status::Idle => {
            for &s in aout {
                arena.slot_mut(s, frames).fill(F::ZERO);
                flags.set(s, Flags::SILENCE);
            }
        }
        Status::Constant => {
            for &s in aout {
                let buf = arena.slot_mut(s, frames);
                let v = buf[0];
                buf.fill(v);
                flags.set(
                    s,
                    Flags::new(
                        v == F::ZERO && Into::<f64>::into(v).is_sign_positive(),
                        true,
                    ),
                );
            }
        }
        Status::Bypass => {
            for (c, &s) in aout.iter().enumerate() {
                match ain.get(c) {
                    Some(_) if in_place.get(c) => {}
                    Some(&i) => {
                        arena.copy_slot(i, s);
                        flags.set(s, flags.get(i));
                    }
                    None => {
                        arena.slot_mut(s, frames).fill(F::ZERO);
                        flags.set(s, Flags::SILENCE);
                    }
                }
            }
        }
    }
}
