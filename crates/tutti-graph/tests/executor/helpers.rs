//! `Helpers::for_each`: what a node borrows through `Io::helpers()`.
//!
//! The pool cases run `for_each` on a `TestPool` directly; the executor cases
//! render nodes that call it, so every task of the caller runs inside the
//! realtime scope the binary's allocator checks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

use tutti_graph::testing::{TestPool, WireDeclared, block_in};
use tutti_graph::{
    Edge, EdgeId, Editor, Executor, Fade, InputPort, OutputPort, Pool, PortSource,
    testing as common,
};

use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_graph_node::{
    CallerOnly, Cx, Helpers, Io, Node, NodeKey, Prepare, Shape, Status, TransportPosition,
    Unforkable,
};
use tutti_units::{SampleRate, Samples};

const MAX_BLOCK: usize = 64;
/// Tasks the summing node hands out per block.
const TASKS: usize = 8;

/// Every index of `0..n` ran exactly once, or `for_each` answered false and
/// none ran.
fn runs_each_once(helpers: &dyn Helpers, n: u32) {
    let ran: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
    let all = helpers.for_each(n, &|i| {
        ran[i as usize].fetch_add(1, Relaxed);
    });
    assert!(all, "an idle pool runs {n} tasks");
    for (i, c) in ran.iter().enumerate() {
        assert_eq!(c.load(Relaxed), 1, "task {i} of {n}");
    }
}

/// `for_each(n, task)` calls `task(i)` once per `i` in `0..n` at 1, 2 and 4
/// participants, with `n` below, at and above the participant count.
#[test]
fn for_each_runs_every_index_once() {
    for participants in [1, 2, 4] {
        let pool = TestPool::new(participants);
        for n in [1, 2, 3, 4, 5, 17] {
            runs_each_once(&*pool, n);
        }
    }
    for n in [1, 5] {
        runs_each_once(&CallerOnly, n);
    }
}

/// No task is called for `n == 0`, and the answer is true.
#[test]
fn for_each_of_nothing_runs_nothing() {
    let pool = TestPool::new(2);
    let ran = AtomicUsize::new(0);
    assert!(pool.for_each(0, &|_| {
        ran.fetch_add(1, Relaxed);
    }));
    assert_eq!(ran.load(Relaxed), 0);
}

/// A pool held by another caller's job answers false at once with no task
/// run: `for_each` never waits for the pool.
#[test]
fn a_busy_pool_answers_false_and_runs_nothing() {
    let pool = TestPool::new(2);
    let (entered, release) = (AtomicBool::new(false), AtomicBool::new(false));
    let ran = AtomicUsize::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            let held = pool.try_run(1, &|w| {
                if w == 0 {
                    entered.store(true, Release);
                    while !release.load(Acquire) {
                        std::hint::spin_loop();
                    }
                }
            });
            assert!(held);
        });
        while !entered.load(Acquire) {
            std::hint::spin_loop();
        }
        let all = pool.for_each(5, &|_| {
            ran.fetch_add(1, Relaxed);
        });
        release.store(true, Release);
        assert!(!all, "the pool is held");
    });
    assert_eq!(ran.load(Relaxed), 0);
}

/// `for_each` from inside a job of the same pool is the busy case too.
#[test]
fn for_each_inside_a_job_of_its_pool_is_refused() {
    let pool = TestPool::new(2);
    let (ran, refused) = (AtomicUsize::new(0), AtomicUsize::new(0));
    assert!(pool.try_run(1, &|w| {
        if w == 0
            && !pool.for_each(3, &|_| {
                ran.fetch_add(1, Relaxed);
            })
        {
            refused.fetch_add(1, Relaxed);
        }
    }));
    assert_eq!(refused.load(Relaxed), 1);
    assert_eq!(ran.load(Relaxed), 0);
}

/// `Pool::run` and `Helpers::for_each` are both callable on a `dyn Pool`.
#[test]
fn run_and_for_each_are_both_callable_on_a_dyn_pool() {
    let pool: Arc<dyn Pool> = TestPool::new(2);
    let (jobs, tasks) = (AtomicUsize::new(0), AtomicUsize::new(0));
    pool.run(2, &|_| {
        jobs.fetch_add(1, Relaxed);
    });
    assert!(pool.for_each(3, &|_| {
        tasks.fetch_add(1, Relaxed);
    }));
    assert!(jobs.load(Relaxed) >= 1);
    assert_eq!(tasks.load(Relaxed), 3);
}

/// Under a realtime scope `for_each` allocates, frees and locks nothing: the
/// binary's allocator aborts one that does.
#[test]
fn for_each_in_a_realtime_scope_allocates_nothing() {
    let pool = TestPool::new(4);
    let sum = AtomicU64::new(0);
    let _inside = tutti_rt::RtScope::enter();
    for _ in 0..16 {
        assert!(pool.for_each(9, &|i| {
            sum.fetch_add(u64::from(i), Relaxed);
        }));
        assert!(CallerOnly.for_each(3, &|_| {}));
    }
    assert_eq!(sum.load(Relaxed), 16 * 36);
}

/// A panic in the caller's own task still waits out every helper inside the
/// job before it unwinds: nothing is running when the panic arrives.
///
/// Every task spins until the caller has panicked, so the helpers are inside
/// tasks when it does, however the draw of the 64 tasks falls.
#[test]
fn a_caller_panic_waits_out_the_helpers() {
    let pool = TestPool::new(4);
    let caller = std::thread::current().id();
    let (panicked, in_flight, entered) = (
        AtomicBool::new(false),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.for_each(64, &|_| {
            if std::thread::current().id() == caller {
                // Hang guard only: a helper that never starts fails the
                // assertion below.
                let end = tutti_platform::Instant::now() + std::time::Duration::from_secs(10);
                while entered.load(Acquire) == 0 && tutti_platform::Instant::now() < end {
                    std::hint::spin_loop();
                }
                panicked.store(true, Release);
                panic!("the caller's task");
            }
            in_flight.fetch_add(1, AcqRel);
            entered.fetch_add(1, AcqRel);
            // Hang guard only: the caller's panic ends the wait.
            let end = tutti_platform::Instant::now() + std::time::Duration::from_secs(10);
            while !panicked.load(Acquire) && tutti_platform::Instant::now() < end {
                std::hint::spin_loop();
            }
            let end = tutti_platform::Instant::now() + std::time::Duration::from_millis(2);
            while tutti_platform::Instant::now() < end {
                std::hint::spin_loop();
            }
            in_flight.fetch_sub(1, AcqRel);
        })
    }));
    assert!(unwound.is_err(), "the panic reaches the caller");
    assert!(entered.load(Acquire) > 0, "a helper was inside the job");
    assert_eq!(in_flight.load(Acquire), 0, "no helper is still in a task");
}

/// What a node saw of `Io::helpers()`: 0 not yet called, 1 none, else one
/// more than the participants of what it lent.
fn seen_code(helpers: Option<&dyn Helpers>) -> usize {
    helpers.map_or(1, |h| 1 + h.participants())
}

/// The value of task `i`: an irrational, so the sum depends on its order.
fn value(i: u32) -> f64 {
    (f64::from(i) + 1.0).sqrt() / 3.0
}

/// Fills its output with the sum of `TASKS` task values, summed in index
/// order from slots the tasks wrote, on whatever helpers it was lent.
struct Sum {
    seen: Arc<AtomicUsize>,
    /// Declares an event input, which compiles the op as `Form::General`.
    events: bool,
}

impl Node for Sum {
    fn shape(&self) -> Shape {
        let shape = Shape::through_unassigned(ChannelLayout::MONO);
        if self.events {
            shape.events(1, 0)
        } else {
            shape
        }
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let helpers = io.helpers();
        self.seen.store(seen_code(helpers), Relaxed);
        let slots: [AtomicU64; TASKS] = std::array::from_fn(|_| AtomicU64::new(0));
        let task = |i: u32| slots[i as usize].store(value(i).to_bits(), Relaxed);
        if !helpers.is_some_and(|h| h.for_each(TASKS as u32, &task)) {
            (0..TASKS as u32).for_each(task);
        }
        let sum = slots
            .iter()
            .fold(0.0, |a, s| a + f64::from_bits(s.load(Relaxed)));
        io.output(0).fill(sum as f32);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// An editor and executor holding `probes` independent copies of the node
/// `make` builds, on a fresh pool of `pool` participants (`None`: no pool),
/// and each node's `seen` cell.
fn rig<N: Node + 'static>(
    pool: Option<usize>,
    probes: u64,
    make: impl Fn(&Arc<AtomicUsize>) -> N,
) -> (Editor, Executor, Vec<Arc<AtomicUsize>>) {
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(MAX_BLOCK)),
    ));
    if let Some(n) = pool {
        exec.set_pool(Some(TestPool::new(n)));
    }
    ed.resize_inputs(ChannelLayout::MONO);
    let seen: Vec<_> = (0..probes).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    for (k, s) in (1..).zip(&seen) {
        ed.insert(NodeKey(k), "probe", Unforkable(make(s)));
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(NodeKey(k), 0),
            Edge::Direct(PortSource::MainInput(0)),
        ))
        .unwrap();
    }
    ed.wire_declared_outputs(
        (1..=probes).map(|k| PortSource::Node(OutputPort::new(NodeKey(k), 0))),
    )
    .unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    (ed, exec, seen)
}

/// The output of the last of `blocks` blocks of `probes` outputs.
fn blocks(exec: &mut Executor, probes: u64, blocks: usize) -> Vec<Vec<f32>> {
    let input = vec![0.5f32; MAX_BLOCK];
    let mut out = Vec::new();
    for _ in 0..blocks {
        out = block_in(
            exec,
            MAX_BLOCK,
            &[&input],
            probes as usize,
            &TransportPosition::default(),
        );
    }
    out
}

/// Renders `blocks` blocks of the rig. Returns every node's last `seen` code
/// and the output of the last block.
fn render<N: Node + 'static>(
    pool: Option<usize>,
    probes: u64,
    block_count: usize,
    make: impl Fn(&Arc<AtomicUsize>) -> N,
) -> (Vec<usize>, Vec<Vec<f32>>) {
    let (_ed, mut exec, seen) = rig(pool, probes, make);
    let out = blocks(&mut exec, probes, block_count);
    (seen.iter().map(|s| s.load(Relaxed)).collect(), out)
}

fn sum_node(seen: &Arc<AtomicUsize>) -> Sum {
    Sum {
        seen: Arc::clone(seen),
        events: false,
    }
}

/// A `Sum` with an event port, which compiles to the general op form.
fn sum_node_with_events(seen: &Arc<AtomicUsize>) -> Sum {
    Sum {
        events: true,
        ..sum_node(seen)
    }
}

/// A plan of one task does not spread: the node is lent the pool, or
/// `CallerOnly` (one participant) with no pool and with a pool of one.
#[test]
fn a_block_that_does_not_spread_lends_the_pool_or_the_caller() {
    for make in [sum_node, sum_node_with_events] {
        for (pool, participants) in [(None, 1), (Some(1), 1), (Some(2), 2), (Some(4), 4)] {
            let (seen, _) = render(pool, 1, 2, make);
            assert_eq!(seen, [1 + participants], "pool {pool:?}");
        }
    }
}

/// The outgoing unit of a crossfade is lent the pool or the caller too.
#[test]
fn the_outgoing_unit_of_a_crossfade_is_lent_the_pool_or_the_caller() {
    for (pool, participants) in [(None, 1), (Some(1), 1), (Some(2), 2), (Some(4), 4)] {
        let (mut ed, mut exec, outgoing) = rig(pool, 1, sum_node);
        blocks(&mut exec, 1, 1);
        let incoming = Arc::new(AtomicUsize::new(0));
        ed.replace(
            NodeKey(1),
            Unforkable(sum_node(&incoming)),
            Fade::new(Samples::new(4 * MAX_BLOCK)),
        )
        .expect("replaces");
        ed.commit().expect("commits");
        exec.apply_pending();
        outgoing[0].store(0, Relaxed);
        blocks(&mut exec, 1, 1);
        assert_eq!(
            outgoing[0].load(Relaxed),
            1 + participants,
            "outgoing, pool {pool:?}"
        );
        assert_eq!(
            incoming.load(Relaxed),
            1 + participants,
            "incoming, pool {pool:?}"
        );
    }
}

/// Stores 2 in `seen` when the helpers it is lent run a job, else 1.
struct RunsJob {
    seen: Arc<AtomicUsize>,
}

impl Node for RunsJob {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let ran = io.helpers().is_some_and(|h| h.try_run(1, &|_| {}));
        self.seen.store(1 + usize::from(ran), Relaxed);
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A pool of one that another job holds is no helper: the node is lent
/// `CallerOnly`, whose `try_run` always runs the job.
#[test]
fn a_one_participant_pool_held_elsewhere_lends_the_caller() {
    let pool = TestPool::new(1);
    let (entered, release) = (AtomicBool::new(false), AtomicBool::new(false));
    let (_ed, mut exec, seen) = rig(None, 1, |seen| RunsJob {
        seen: Arc::clone(seen),
    });
    exec.set_pool(Some(pool.clone()));
    std::thread::scope(|s| {
        s.spawn(|| {
            let held = pool.try_run(1, &|_| {
                entered.store(true, Release);
                // Hang guard only: a render that panics never releases, and
                // a hold that ends early fails the assertion below.
                let end = tutti_platform::Instant::now() + std::time::Duration::from_secs(10);
                while !release.load(Acquire) && tutti_platform::Instant::now() < end {
                    std::hint::spin_loop();
                }
            });
            assert!(held);
        });
        while !entered.load(Acquire) {
            std::hint::spin_loop();
        }
        blocks(&mut exec, 1, 2);
        release.store(true, Release);
    });
    assert_eq!(seen[0].load(Relaxed), 2, "the lent helpers ran the job");
}

/// Inside a block spread over the pool, every node, on the caller or a helper,
/// is lent nothing.
#[test]
fn a_spread_block_lends_nothing() {
    for make in [sum_node, sum_node_with_events] {
        for workers in [2, 4] {
            let (seen, _) = render(Some(workers), 8, 4, make);
            assert_eq!(seen, vec![1; 8], "{workers} participants");
        }
    }
}

/// A node that sums disjoint per-task results renders the same bits whether
/// it ran its tasks alone or on any number of participants.
#[test]
fn a_node_using_for_each_renders_the_same_at_any_participant_count() {
    let (_, alone) = render(None, 1, 2, sum_node);
    assert!(alone[0].iter().all(|&x| x > 0.0));
    for workers in [1, 2, 4] {
        let (_, out) = render(Some(workers), 1, 2, sum_node);
        assert_eq!(
            common::bits(&out),
            common::bits(&alone),
            "{workers} participants"
        );
    }
}

/// Each task of `participants` tasks waits until all have started, so every
/// participant, the caller and each helper, holds exactly one; each then
/// multiplies to a subnormal product and reports whether it read 0.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod denormals {
    use super::*;
    use std::hint::black_box;

    struct Flush {
        met: Arc<AtomicUsize>,
        bad: Arc<AtomicUsize>,
    }

    impl Node for Flush {
        fn shape(&self) -> Shape {
            Shape::through_unassigned(ChannelLayout::MONO)
        }
        fn prepare(&mut self, _: &Prepare) {}
        fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
            let h = io.helpers().expect("a block of one task is not spread");
            let n = h.participants();
            let here = AtomicUsize::new(0);
            let all = h.for_each(n as u32, &|_| {
                here.fetch_add(1, AcqRel);
                // Hang guard only: a participant that never starts leaves
                // `met` short, which the test asserts.
                let end = tutti_platform::Instant::now() + std::time::Duration::from_secs(10);
                while here.load(Acquire) < n && tutti_platform::Instant::now() < end {
                    std::hint::spin_loop();
                }
                // The smallest normal times one half is subnormal: zero iff
                // flushed.
                if black_box(f32::MIN_POSITIVE) * black_box(0.5_f32) != 0.0 {
                    self.bad.fetch_add(1, Relaxed);
                }
            });
            if !all {
                self.bad.fetch_add(1000, Relaxed);
            }
            self.met.fetch_add(here.load(Acquire), Relaxed);
            io.output(0).fill(0.0);
            Status::Modified
        }
        fn reset(&mut self) {}
    }

    /// A task on every participant of four reads the subnormal product as 0.
    #[test]
    fn every_participant_of_for_each_flushes_denormals() {
        let (met, bad) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let blocks = 4;
        render(Some(4), 1, blocks, |_| Flush {
            met: Arc::clone(&met),
            bad: Arc::clone(&bad),
        });
        assert_eq!(bad.load(Relaxed), 0, "a task read a subnormal product");
        assert_eq!(
            met.load(Relaxed),
            4 * blocks,
            "every participant took a task"
        );
    }
}
