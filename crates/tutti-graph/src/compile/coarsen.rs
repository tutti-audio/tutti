//! Grouping (compiler step 6): the ops grouped into **tasks**, the units
//! a parallel executor dispatches. It prices the ops and reads their
//! dependencies; no slot exists yet.
//!
//! Three passes, each keeping the task graph acyclic and every op
//! dependency:
//!
//! 1. **Chains.** Op `b` joins its only predecessor's task when that
//!    predecessor's only successor is `b`. Such an edge needs no activation
//!    counter at all; the task just runs on.
//! 2. **Packing siblings** ([`pack`]). Tasks with the same predecessor set
//!    that the cost model prices under [`GRAIN`] are packed together, one
//!    sibling class at a time, and a class's packing is kept only if the
//!    critical path ([`critical`]) does not grow.
//! 3. **Chains again**, over the packed tasks: a packed fan-out between two
//!    lone tasks (a fan-out of cheap nodes and its sum) becomes one task.
//!    Fusing a chain only ever removes a hand-over from a path, so this
//!    pass never lengthens the critical path either: the coarsened critical
//!    path is never longer than chain fusion alone would give.
//!
//! Passes 2 and 3 repeat until a round merges nothing: a pack makes its
//! members' private successors siblings (one predecessor set, the pack),
//! which only a later round can pack and fuse back into it.
//!
//! A task runs its ops in ascending op index. The serial order numbers ops
//! topologically (every op edge runs from a lower index to a higher one), so
//! that order keeps every dependency inside a task, whatever the passes
//! merged; every op edge between two tasks is a task edge. The verifier
//! (rule 5) checks both against the op DAG, not against this module.

use std::collections::{BTreeMap, BTreeSet};

use tutti_units::Samples;

use crate::compile::ids::{Id, OpTag, PlanUnitTag, Table, TableSlice, TaskTag};
use crate::compile::plan::{Csr, Op, Span};
use crate::compile::program::{ByValue, Program};
use crate::compile::shapes::Units;
use tutti_graph_node::Shape;

/// An estimate of work per block, affine in the block length:
/// `fixed + per_frame × frames`, in the cost model's units (about a
/// nanosecond of one core; see the module docs of `cost.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Work {
    /// Work per block whatever its length.
    pub(crate) fixed: u64,
    /// Work per frame.
    pub(crate) per_frame: u64,
}

impl Work {
    /// No work.
    pub(crate) const ZERO: Self = Self {
        fixed: 0,
        per_frame: 0,
    };

    /// The estimate for a block of `frames`.
    #[must_use]
    pub(crate) const fn at(self, frames: Samples) -> u64 {
        self.fixed
            .saturating_add(self.per_frame.saturating_mul(frames.get() as u64))
    }

    /// The sum of two estimates.
    #[must_use]
    pub(crate) const fn plus(self, other: Self) -> Self {
        Self {
            fixed: self.fixed.saturating_add(other.fixed),
            per_frame: self.per_frame.saturating_add(other.per_frame),
        }
    }
}

/// Charged to every task on top of its ops: taking it off the ready list,
/// its activation counters, its claims, and the cache lines its inputs
/// cross between cores on.
pub(crate) const TASK_DISPATCH: u64 = 400;

/// A task estimated below this at the plan's maximum block is packed with
/// its independent siblings (`compile/coarsen.rs`): five dispatches' worth.
pub(crate) const GRAIN: u64 = 5 * TASK_DISPATCH;

/// A copy of one channel (a main input, an output, a PDC delay, a
/// feedback capture).
const COPY: Work = Work {
    fixed: 50,
    per_frame: 1,
};

/// A level meter's op over `lanes` channels: per lane the scan reads every
/// frame (an absolute value, a maximum and a square-and-add, about twice a
/// copy's per-frame work) and folds the block into its cell (a fence and a few
/// stores, about a copy's fixed cost).
const fn meter_work(lanes: u64) -> Work {
    Work {
        fixed: COPY.fixed * lanes,
        per_frame: 2 * COPY.per_frame * lanes,
    }
}

/// A sum of `addends`, `weighted` of them lanes with a gain: a copy's fixed
/// cost, and one unit per addend per frame, two for a weighted one (a
/// multiply and an add). An estimate; `graph_render` measures it.
const fn sum_work(addends: u64, weighted: u64) -> Work {
    Work {
        fixed: COPY.fixed,
        per_frame: COPY.per_frame * (addends + weighted),
    }
}

/// An event op (a merge, an event delay, an event capture, an event tap).
const EVENTS: Work = Work {
    fixed: 100,
    per_frame: 0,
};

/// The estimated work of `op`, whose node ops run units of `shapes` (by
/// plan unit index).
pub(crate) fn op_work<A, E>(
    op: &Op<A, E>,
    shapes: &TableSlice<PlanUnitTag, Shape>,
    sum_lanes: &[Option<crate::EdgeId>],
) -> Work {
    match *op {
        Op::MainInput { .. }
        | Op::Delay { .. }
        | Op::Output { .. }
        | Op::Capture { .. }
        | Op::Tap { .. } => COPY,
        Op::Meter { srcs, .. } => meter_work(srcs.len() as u64),
        Op::Sum { srcs, .. } => sum_work(srcs.len() as u64, 0),
        // A driven lane also runs the param step per frame (one more unit
        // each for its values and its clamp), over the weight of a plain one.
        Op::WeightedSum {
            srcs, lanes, gains, ..
        } => sum_work(
            srcs.len() as u64,
            sum_lanes[lanes.range()].iter().flatten().count() as u64 + gains.len() as u64,
        ),
        Op::EventDelay { .. }
        | Op::EventMerge { .. }
        | Op::EventCapture { .. }
        | Op::EventTap { .. } => EVENTS,
        Op::Node { unit, .. } => node_work(&shapes[unit]),
    }
}

/// A node's estimated work: its declared class, per channel of its wider
/// side (at least one: an event-only node still runs per frame).
pub(crate) fn node_work(shape: &Shape) -> Work {
    let (fixed, per) = shape.cost.weights();
    let channels = shape
        .audio_in()
        .count()
        .max(shape.audio_out().count())
        .max(1) as u64;
    Work {
        fixed,
        per_frame: per * channels,
    }
}

/// The task tables.
pub(super) struct Tasks {
    pub(super) tasks: Table<TaskTag, Span<Id<OpTag>>>,
    pub(super) task_ops: Vec<Id<OpTag>>,
    pub(super) succ: Csr<Id<TaskTag>>,
    pub(super) activation: Table<TaskTag, u32>,
}

/// The ops of each group, in ascending op order, and each op's group.
type Grouping = (Table<TaskTag, Vec<Id<OpTag>>>, Table<OpTag, Id<TaskTag>>);

/// Groups the ops of `program` into tasks, each op priced by its work over
/// `units`' shapes and packed at the program's `max_block`.
pub(super) fn group(program: &Program<ByValue>, units: &Units, max_block: Samples) -> Tasks {
    let work: Table<OpTag, Work> = program
        .ops
        .iter()
        .map(|op| op_work(op, &units.shapes, &program.sum_lanes))
        .collect();
    let preds: Table<OpTag, BTreeSet<Id<OpTag>>> = program
        .deps
        .to_table::<OpTag>()
        .into_iter()
        .map(|row| row.into_iter().collect())
        .collect();
    let succ = program.deps.inverse().to_table::<OpTag>();
    coarsen(&preds, &succ, &work, max_block)
}

/// Group the op DAG (`preds` / `succ` by op, ops numbered topologically)
/// into tasks, pricing op `i` at `work[i]` and packing at `max_block`.
pub(super) fn coarsen(
    preds: &TableSlice<OpTag, BTreeSet<Id<OpTag>>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
    work: &TableSlice<OpTag, Work>,
    max_block: Samples,
) -> Tasks {
    debug_assert_eq!(work.len(), preds.len());
    // 1. Chains over ops.
    let (mut groups, mut of) = chained(preds, succ);
    // 2 and 3, to a fixed point: pack cheap siblings, then fuse the chains
    // that leaves. One round is not enough: packing two siblings makes
    // their private successors siblings of each other (their predecessor
    // set is now the pack), which only the next round's sibling classes
    // see. Without it, cheap nodes each feeding their own outputs packed
    // to *more* tasks than undeclared ones (the pack kept its successors
    // as separate tasks, where an undeclared node fuses with its own).
    //
    // The critical path still never exceeds chain fusion's: each round's
    // pack keeps a class only if it does not lengthen the critical path of
    // the groups it starts from, and chain fusion only removes hand-overs,
    // so every round is at most the last. The loop ends because a round
    // that does not merge groups stops it, and groups cannot fall below one.
    loop {
        let before = groups.len();
        let (packed, packed_of) = pack(groups, &of, succ, work, max_block);
        let (gpreds, gsucc) = group_dag(&packed_of, succ, packed.len());
        (groups, of) = chains(packed, &gpreds, &gsucc);
        if groups.len() >= before {
            break;
        }
    }
    finish(groups, &of, succ)
}

/// Pass 1 alone: every op its own item, chains fused.
fn chained(
    preds: &TableSlice<OpTag, BTreeSet<Id<OpTag>>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
) -> Grouping {
    let ops: Table<OpTag, Vec<Id<OpTag>>> = preds.ids().map(|o| vec![o]).collect();
    chains(ops, preds, succ)
}

/// Fuse chains over a DAG of `items` (each a sorted op list), numbered
/// topologically: item `b` joins its only predecessor's group when that
/// predecessor's only successor is `b`. Returns the groups (sorted op
/// lists, numbered topologically: each by its first item, and an edge into
/// a group always enters its first item) and each op's group.
fn chains<I>(
    items: Table<I, Vec<Id<OpTag>>>,
    preds: &TableSlice<I, BTreeSet<Id<I>>>,
    succ: &TableSlice<I, Vec<Id<I>>>,
) -> Grouping {
    let mut group_of: Table<I, Option<Id<TaskTag>>> = Table::filled(items.len(), None);
    let mut groups: Table<TaskTag, Vec<Id<OpTag>>> = Table::default();
    for (i, ops) in items.ids().zip(items) {
        let fused = (preds[i].len() == 1)
            .then(|| *preds[i].iter().next().expect("len 1"))
            .filter(|&p| succ[p].len() == 1);
        match fused {
            Some(p) => {
                let g = group_of[p].expect("a predecessor is grouped before its successor");
                group_of[i] = Some(g);
                groups[g].extend(ops);
            }
            None => group_of[i] = Some(groups.push(ops)),
        }
    }
    for ops in groups.iter_mut() {
        ops.sort_unstable();
    }
    let of = ops_of(&groups);
    (groups, of)
}

/// Each op's group.
fn ops_of(groups: &TableSlice<TaskTag, Vec<Id<OpTag>>>) -> Table<OpTag, Id<TaskTag>> {
    let mut of = Table::filled(groups.iter().map(Vec::len).sum(), None);
    for (g, ops) in groups.iter_enumerated() {
        for &o in ops {
            of[o] = Some(g);
        }
    }
    of.into_iter()
        .collect::<Option<Table<OpTag, Id<TaskTag>>>>()
        .expect("every op is in a group")
}

/// The DAG between groups (`of`: each op's group), as distinct predecessor
/// sets and sorted successor rows.
fn group_dag(
    of: &TableSlice<OpTag, Id<TaskTag>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
    groups: usize,
) -> (
    Table<TaskTag, BTreeSet<Id<TaskTag>>>,
    Table<TaskTag, Vec<Id<TaskTag>>>,
) {
    let mut preds: Table<TaskTag, BTreeSet<Id<TaskTag>>> = Table::filled(groups, BTreeSet::new());
    let mut rows: Table<TaskTag, BTreeSet<Id<TaskTag>>> = Table::filled(groups, BTreeSet::new());
    for (a, ss) in succ.iter_enumerated() {
        for &b in ss {
            let (ga, gb) = (of[a], of[b]);
            if ga != gb {
                rows[ga].insert(gb);
                preds[gb].insert(ga);
            }
        }
    }
    let rows = rows.iter().map(|r| r.iter().copied().collect()).collect();
    (preds, rows)
}

fn cost(ops: &[Id<OpTag>], work: &TableSlice<OpTag, Work>) -> Work {
    ops.iter().fold(Work::ZERO, |acc, &o| acc.plus(work[o]))
}

/// Pass 2: pack **siblings** — tasks with the same predecessor set — that
/// the cost model prices under [`GRAIN`] into `max(1, total / GRAIN)` tasks
/// of about equal cost, one sibling class at a time, keeping a class's
/// packing only if it does not lengthen the critical path ([`critical`]).
/// Returns the new groups, renumbered topologically, and each op's group.
///
/// Why siblings: tasks with one predecessor set become ready at the same
/// moment (when the last of those predecessors finishes), so packing them
/// makes none of them wait for anything it did not already wait for.
/// (Packing by level, the first version, also binned cheap tasks waiting
/// on *different* heavy nodes, which serialised independent heavy work
/// behind one another.) What packing siblings can still cost is on the far
/// side — a successor of one sibling now waits for the whole pack — and the
/// critical-path check refuses exactly those packs. Siblings never reach
/// one another (a path from one to another would make one a predecessor of
/// the other, so of itself), and the check refuses any pack whose task
/// graph would cycle, so the task graph stays acyclic.
fn pack(
    groups: Table<TaskTag, Vec<Id<OpTag>>>,
    of: &TableSlice<OpTag, Id<TaskTag>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
    work: &TableSlice<OpTag, Work>,
    max_block: Samples,
) -> Grouping {
    let (preds, _) = group_dag(of, succ, groups.len());
    let price = |g: &[Id<OpTag>]| cost(g, work).at(max_block);
    let mut classes: BTreeMap<Vec<Id<TaskTag>>, Vec<Id<TaskTag>>> = BTreeMap::new();
    for (g, ops) in groups.iter_enumerated() {
        if price(ops) < GRAIN {
            classes
                .entry(preds[g].iter().copied().collect())
                .or_default()
                .push(g);
        }
    }
    let mut cur: Table<TaskTag, Option<Vec<Id<OpTag>>>> =
        groups.iter().cloned().map(Some).collect();
    let length = |groups: &TableSlice<TaskTag, Option<Vec<Id<OpTag>>>>| {
        critical(&compact(groups), succ, work, max_block).map(|c| c.at(max_block))
    };
    let mut best = length(&cur).expect("chains are acyclic");
    for members in classes.into_values().filter(|m| m.len() >= 2) {
        let total: u64 = members
            .iter()
            .map(|&g| price(cur[g].as_deref().expect("unpacked")))
            .sum();
        let bins = (total / GRAIN).max(1);
        let target = total.div_ceil(bins);
        let mut packs: Vec<Vec<Id<TaskTag>>> = vec![Vec::new()];
        let mut bin_cost = 0u64;
        for &g in &members {
            bin_cost += price(cur[g].as_deref().expect("unpacked"));
            packs.last_mut().expect("one").push(g);
            if bin_cost >= target && (packs.len() as u64) < bins {
                packs.push(Vec::new());
                bin_cost = 0;
            }
        }
        let mut trial = cur.clone();
        for pack in packs.iter().filter(|p| p.len() >= 2) {
            let mut ops: Vec<Id<OpTag>> = Vec::new();
            for &g in pack {
                ops.extend(trial[g].take().expect("unpacked"));
            }
            ops.sort_unstable();
            trial[pack[0]] = Some(ops);
        }
        if let Some(c) = length(&trial)
            && c <= best
        {
            best = c;
            cur = trial;
        }
    }
    let groups = topological(compact(&cur), succ);
    let of = ops_of(&groups);
    (groups, of)
}

fn compact(groups: &TableSlice<TaskTag, Option<Vec<Id<OpTag>>>>) -> Table<TaskTag, Vec<Id<OpTag>>> {
    groups.iter().flatten().cloned().collect()
}

/// `groups` in a topological order of the DAG between them (Kahn, ties to
/// the lower first op, so deterministic).
///
/// This is not `order::kahn`: it pops the ready group with the lowest first
/// op across the whole ready set, where `order::kahn`'s stack pops the newest
/// ready batch first, and the two orders differ.
fn topological(
    groups: Table<TaskTag, Vec<Id<OpTag>>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
) -> Table<TaskTag, Vec<Id<OpTag>>> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let of = ops_of(&groups);
    let (preds, rows) = group_dag(&of, succ, groups.len());
    let mut left: Table<TaskTag, usize> = preds.iter().map(BTreeSet::len).collect();
    let mut ready: BinaryHeap<Reverse<(Id<OpTag>, Id<TaskTag>)>> = groups
        .ids()
        .filter(|&g| left[g] == 0)
        .map(|g| Reverse((groups[g][0], g)))
        .collect();
    let mut order = Vec::with_capacity(groups.len());
    while let Some(Reverse((_, g))) = ready.pop() {
        order.push(g);
        for &s in &rows[g] {
            left[s] -= 1;
            if left[s] == 0 {
                ready.push(Reverse((groups[s][0], s)));
            }
        }
    }
    debug_assert_eq!(order.len(), groups.len(), "packing kept the DAG acyclic");
    let mut groups: Table<TaskTag, Option<Vec<Id<OpTag>>>> =
        groups.iter().cloned().map(Some).collect();
    order
        .into_iter()
        .map(|g| groups[g].take().expect("once"))
        .collect()
}

/// The cost model's critical path through the task DAG of `groups`, or
/// `None` if that graph has a cycle.
///
/// A task starts when its last predecessor hands it over: the `j`-th
/// successor in a task's row (from 0) is handed over `(j + 1) ×`
/// [`TASK_DISPATCH`] after that task finishes — the executor runs the first
/// ready successor inline and queues the rest in row order on one shared
/// list — and the `k`-th task with no predecessor `(k + 1) ×
/// TASK_DISPATCH` after the block starts. So a wide fan-out of tiny tasks
/// costs its last task the whole queue, which packing shortens, while a
/// pack whose successors now wait for all of it costs them its work. The
/// longest path is chosen at `max_block` and kept as its affine `Work`.
fn critical(
    groups: &TableSlice<TaskTag, Vec<Id<OpTag>>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
    work: &TableSlice<OpTag, Work>,
    max_block: Samples,
) -> Option<Work> {
    let of = ops_of(groups);
    let (preds, rows) = group_dag(&of, succ, groups.len());
    let handoff = |j: usize| Work {
        fixed: TASK_DISPATCH * (j as u64 + 1),
        per_frame: 0,
    };
    let key = |w: Work| w.at(max_block);
    let mut start: Table<TaskTag, Work> = Table::filled(groups.len(), Work::ZERO);
    let mut left: Table<TaskTag, usize> = preds.iter().map(BTreeSet::len).collect();
    let mut ready: Vec<Id<TaskTag>> = Vec::new();
    for (k, g) in groups.ids().filter(|&g| left[g] == 0).enumerate() {
        start[g] = handoff(k);
        ready.push(g);
    }
    let mut done = 0;
    let mut longest = Work::ZERO;
    while let Some(t) = ready.pop() {
        done += 1;
        let end = start[t].plus(cost(&groups[t], work));
        if key(end) > key(longest) {
            longest = end;
        }
        for (j, &s) in rows[t].iter().enumerate() {
            let at = end.plus(handoff(j));
            if key(at) > key(start[s]) {
                start[s] = at;
            }
            left[s] -= 1;
            if left[s] == 0 {
                ready.push(s);
            }
        }
    }
    (done == groups.len()).then_some(longest)
}

/// The plan's task tables.
fn finish(
    groups: Table<TaskTag, Vec<Id<OpTag>>>,
    of: &TableSlice<OpTag, Id<TaskTag>>,
    succ: &TableSlice<OpTag, Vec<Id<OpTag>>>,
) -> Tasks {
    let (_, rows) = group_dag(of, succ, groups.len());
    let mut activation: Table<TaskTag, u32> = Table::filled(groups.len(), 0);
    for (t, row) in rows.iter_enumerated() {
        for &s in row {
            debug_assert!(s > t, "tasks are topologically numbered");
            activation[s] += 1;
        }
    }
    let mut task_ops = Vec::with_capacity(of.len());
    let tasks: Table<TaskTag, Span<Id<OpTag>>> = groups
        .iter()
        .map(|ops| Span::extend(&mut task_ops, ops.iter().copied()))
        .collect();
    Tasks {
        tasks,
        task_ops,
        succ: Csr::from_table(&rows),
        activation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const MAX: Samples = Samples::new(256);
    const COPY: Work = Work {
        fixed: 50,
        per_frame: 1,
    };
    const LIGHT: Work = Work {
        fixed: 100,
        per_frame: 1,
    };
    const HEAVY: Work = Work {
        fixed: 20_000,
        per_frame: 256,
    };

    /// `preds`/`succ` from an edge list over `n` ops (edges low → high).
    type Preds = Table<OpTag, BTreeSet<Id<OpTag>>>;
    type Succ = Table<OpTag, Vec<Id<OpTag>>>;

    fn dag(n: usize, edges: &[(u32, u32)]) -> (Preds, Succ) {
        let mut preds: Preds = Table::filled(n, BTreeSet::new());
        let mut succ: Succ = Table::filled(n, Vec::new());
        let ops: Vec<Id<OpTag>> = preds.ids().collect();
        for &(a, b) in edges {
            assert!(a < b);
            preds[ops[b as usize]].insert(ops[a as usize]);
            succ[ops[a as usize]].push(ops[b as usize]);
        }
        (preds, succ)
    }

    fn run(preds: &Preds, succ: &Succ, work: &[Work]) -> Tasks {
        coarsen(preds, succ, &Table::from(work.to_vec()), MAX)
    }

    /// The critical path chain fusion alone gives.
    fn chain_only(preds: &Preds, succ: &Succ, work: &[Work]) -> u64 {
        let (groups, _) = chained(preds, succ);
        critical(&groups, succ, &Table::from(work.to_vec()), MAX)
            .expect("acyclic")
            .at(MAX)
    }

    /// The critical path of the coarsened task DAG.
    fn final_critical(t: &Tasks, succ: &Succ, work: &[Work]) -> u64 {
        let groups: Table<TaskTag, Vec<Id<OpTag>>> = t
            .tasks
            .iter()
            .map(|s| t.task_ops[s.range()].to_vec())
            .collect();
        critical(&groups, succ, &Table::from(work.to_vec()), MAX)
            .expect("acyclic")
            .at(MAX)
    }

    fn task_of(t: &Tasks, op: u32) -> Id<TaskTag> {
        t.tasks
            .iter_enumerated()
            .find(|(_, s)| {
                t.task_ops[s.range()]
                    .iter()
                    .any(|o| o.index() == op as usize)
            })
            .map(|(task, _)| task)
            .expect("every op has a task")
    }

    fn reaches(t: &Tasks, from: Id<TaskTag>, to: Id<TaskTag>) -> bool {
        let mut stack = vec![from];
        let mut seen = BTreeSet::new();
        while let Some(x) = stack.pop() {
            if x == to {
                return true;
            }
            if seen.insert(x) {
                stack.extend(t.succ.of(x).iter().copied());
            }
        }
        false
    }

    /// Input → HA (heavy) and X (light); HA → a1, a2;
    /// X → b1, b2 (all light); b1 → HB1, b2 → HB2 (heavy); every leaf to
    /// an output. Packing by level made {a1, a2, b1, b2} one task, so HB1
    /// and HB2 waited for HA, and the critical path doubled. Siblings only:
    /// {a1, a2} and {b1, b2} are separate classes, and HB1/HB2 never wait
    /// on HA.
    #[test]
    fn packing_never_serialises_independent_heavy_work() {
        // 0 the input; 1 HA; 2 X; 3 a1; 4 a2; 5 b1; 6 b2; 7 HB1; 8 HB2;
        // 9..=14 the outputs of a1, a2, HB1, HB2, b1 and b2 (b1 and b2
        // feed an output as well as a heavy node, so chains do not fuse
        // them into HB1 / HB2).
        let edges = [
            (0, 1),
            (0, 2),
            (1, 3),
            (1, 4),
            (2, 5),
            (2, 6),
            (5, 7),
            (6, 8),
            (3, 9),
            (4, 10),
            (7, 11),
            (8, 12),
            (5, 13),
            (6, 14),
        ];
        let (preds, succ) = dag(15, &edges);
        let mut work = vec![LIGHT; 15];
        work[0] = COPY;
        for o in [1, 7, 8] {
            work[o] = HEAVY;
        }
        work[9..15].fill(COPY);
        let t = run(&preds, &succ, &work);
        let (ha, hb1, hb2) = (task_of(&t, 1), task_of(&t, 7), task_of(&t, 8));
        assert!(!reaches(&t, ha, hb1) && !reaches(&t, ha, hb2));
        assert!(final_critical(&t, &succ, &work) <= chain_only(&preds, &succ, &work));
    }

    /// A fan-out of cheap siblings packs, and that shortens the critical
    /// path (the hand-over queue).
    #[test]
    fn a_cheap_fan_out_packs() {
        let mut edges: Vec<(u32, u32)> = (1..=16).map(|g| (0, g)).collect();
        edges.extend((1..=16).map(|g| (g, 17)));
        let (preds, succ) = dag(18, &edges);
        let mut work = vec![LIGHT; 18];
        work[0] = COPY;
        let t = run(&preds, &succ, &work);
        assert!(t.tasks.len() < 5, "{} tasks", t.tasks.len());
        assert!(final_critical(&t, &succ, &work) < chain_only(&preds, &succ, &work));
    }

    /// Cheap siblings that each fan out to private successors (a track
    /// wired to its own two outputs) pack to no more tasks than the same
    /// siblings priced heavy: after a pack, its members' outputs are
    /// siblings of one another, and the next round packs them and fuses
    /// them into the pack.
    #[test]
    fn packed_siblings_fuse_with_their_private_outputs() {
        // 0 the input; 1..=14 the nodes; 15 + 2k and 16 + 2k node k's
        // outputs.
        let mut edges: Vec<(u32, u32)> = (1..=14).map(|k| (0, k)).collect();
        for k in 1..=14u32 {
            edges.push((k, 13 + 2 * k));
            edges.push((k, 14 + 2 * k));
        }
        let (preds, succ) = dag(43, &edges);
        let tasks = |node: Work| {
            let mut work = vec![COPY; 43];
            work[1..=14].fill(node);
            run(&preds, &succ, &work).tasks.len()
        };
        let (light, heavy) = (tasks(LIGHT), tasks(HEAVY));
        assert!(light <= heavy, "light {light} tasks, heavy {heavy}");
        assert!(light < heavy / 2, "light {light} tasks, heavy {heavy}");
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: tutti_fixtures::cases(512), ..ProptestConfig::default() })]

        /// On random DAGs of mixed costs the coarsened plan's critical path
        /// is never longer than chain fusion alone gives, and every task
        /// is a partition piece whose ops are ascending.
        #[test]
        fn coarsening_never_lengthens_the_critical_path(
            n in 2usize..40,
            seed in any::<u64>(),
        ) {
            let mut rng = tutti_rt::SplitMix64::new(seed);
            let mut next = move || rng.next_u64();
            let mut edges = Vec::new();
            for b in 1..n as u32 {
                for _ in 0..1 + next() % 3 {
                    let a = (next() % b as u64) as u32;
                    if !edges.contains(&(a, b)) {
                        edges.push((a, b));
                    }
                }
            }
            let (preds, succ) = dag(n, &edges);
            let work: Vec<Work> = (0..n)
                .map(|_| match next() % 4 {
                    0 => HEAVY,
                    1 => COPY,
                    _ => LIGHT,
                })
                .collect();
            let t = run(&preds, &succ, &work);
            prop_assert!(final_critical(&t, &succ, &work) <= chain_only(&preds, &succ, &work));
            let mut seen: Vec<u32> = t.task_ops.iter().map(|o| o.get()).collect();
            seen.sort_unstable();
            prop_assert_eq!(seen, (0..n as u32).collect::<Vec<_>>());
            for s in &t.tasks {
                let ops = &t.task_ops[s.range()];
                prop_assert!(ops.windows(2).all(|w| w[0] < w[1]));
            }
        }
    }
}
