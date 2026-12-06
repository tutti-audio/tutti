//! **What the control thread pays per frame when a patch changes a big
//! session**: `Session::patch` and `Session::update` (which runs
//! `Phase::Reclaim` and so the editor's `Collector::tick`) on an offline session
//! of `n` filters, each into the output.
//!
//! Three rows per size. `quiet` times an update of a settled session. `same`
//! patches the declarations the session already holds, then updates: what the
//! convergence costs with no change. `churn` patches the next window of `n`
//! keys out of a longer run, so `k` nodes enter and `k` leave every frame,
//! then updates. A node entering is adopted by the editor's collector, which
//! scans the cells it holds before adding one, so a churn frame's patch has a
//! term in `k * n`; the `patch` column shows the slope over `n`. The scan is
//! in `arc-lend`, its own repository, and is not worked around here.
//!
//! The figure is a mean and a p99 per frame, printed, with the patch and the
//! update apart. At `FRAMES` = 100 the p99 is the slowest frame of the row, so
//! one preempted frame sets it. Run it with `cargo bench -p tutti-session --bench big_session`.
//!
//! # Measured
//!
//! One run on a 32-core Linux machine, 1-minute load average 2 to 5 (other
//! work on the machine), `FRAMES` frames a row, microseconds, mean (p99) per
//! frame:
//!
//! | n | row | patch | update |
//! |---|---|---|---|
//! | 64 | quiet | | 8 (13) |
//! | 64 | same | 154 (244) | 9 (13) |
//! | 64 | churn k = 8 | 410 (453) | 43 (371) |
//! | 256 | same | 909 (1037) | 34 (45) |
//! | 256 | churn k = 8 | 1931 (2155) | 107 (1104) |
//! | 1024 | same | 4993 (5571) | 137 (148) |
//! | 1024 | churn k = 8 | 13450 (18401) | 394 (5009) |
//! | 4096 | same | 36865 (45226) | 1701 (2284) |
//! | 4096 | churn k = 8 | 104075 (127520) | 3085 (39470) |
//! | 1024 | churn k = 1 | 5592 (5775) | 263 (4123) |
//! | 1024 | churn k = 64 | 117926 (132580) | 1387 (6288) |
//!
//! Re-declaring an unchanged patch already costs about 2 to 9 us a node, rising
//! with `n`, so a patch is at least linear in the session. A node entering adds, over `same`, about
//! 32 us at n = 64, 130 us at 256, 1060 us at 1024 and 8400 us at 4096 (k =
//! 8): the per-node cost grows faster than `n`, which is the shape of a scan
//! of the cells held. At n = 1024 it also grows with `k` (600 us at k = 1,
//! 1770 us at k = 64), so the patch's own work for a new node is in the
//! figure too: the bench does not separate the collector's scan from it. The
//! update after a churn frame has a tail (p99 up to 39 ms at n = 4096), the
//! reclaim of the nodes that left.
//!
//! # Render-ahead
//!
//! These costs are the control thread's: a patch and its update run off the
//! audio thread, and a frame that changes 8 nodes of a 1024-node session
//! costs it about 14 ms. They do not show in a block's load. The case for
//! rendering a partition ahead is blocks that miss their deadline because a
//! few cost far more than the rest, and `render_load` measures that (load average 2 to 14 over its rows): on its
//! heavy scene the mean load is 0.03 to 0.28 of the budget, max/mean is 3.3
//! to 4.6 serial and on the pool, and 1 block of the run's 90000 went over budget (the
//! serial vocoder at 64 frames, with a load average of 5.1). Its spikes are not
//! separable from the machine's preemption at that load. The figures make no
//! case to build render-ahead.
//!
//! The patch figures are linear in the session and super-linear in the nodes
//! entering; where the collector's scan dominates, the change is in `arc-lend`,
//! which is its own repository, not a workaround here.

use std::time::Duration;

use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_nodes::{SvfFilterConfig, SvfType};
use tutti_platform::Instant;
use tutti_session::{Declarations, Graph, MainOutput, Mention, NodeDecl, Session, WireStart};
use tutti_units::{Hz, Q, Samples};

const SIZES: [usize; 4] = [64, 256, 1_024, 4_096];
const FRAMES: usize = 100;
const CHURN: usize = 8;

/// A key that lives as long as the bench.
fn key(i: usize) -> &'static str {
    Box::leak(format!("node{i}").into_boxed_str())
}

/// The filters named `window`, each into the output.
fn patch(window: &[&'static str]) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    for &name in window {
        d.extend([Mention::new(name).connect(MainOutput)]);
        d.extend([NodeDecl::new(
            name,
            SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
                .freq(Hz::new(1_000.0))
                .q(Q::new(0.7)),
        )]);
    }
    d
}

/// The mean and p99 of `times`, in microseconds. The p99 is the sample at
/// index `len * 99 / 100`: the slowest one for 100 samples.
fn figure(mut times: Vec<Duration>) -> String {
    times.sort();
    let mean = times.iter().sum::<Duration>() / times.len() as u32;
    let p99 = times[times.len() * 99 / 100];
    format!(
        "mean {:>9.1} us, p99 {:>9.1} us",
        mean.as_secs_f64() * 1e6,
        p99.as_secs_f64() * 1e6,
    )
}

/// Times `FRAMES` frames of a session of `n` nodes whose patch moves `k` keys
/// a frame (`Some(0)` repeats the patch, `None` patches nothing), and prints the
/// patch and update figures.
fn measure(row: &str, n: usize, k: Option<usize>) {
    let step = k.unwrap_or(0);
    let keys: Vec<_> = (0..n + step * (FRAMES + 1)).map(key).collect();
    let mut s = Session::builder()
        .max_block(MaxBlock::of(Samples::new(512)))
        .build()
        .expect("builds");
    s.patch(patch(&keys[..n])).unwrap();
    for _ in 0..8 {
        let _ = s.update();
    }
    let (mut patches, mut updates) = (Vec::new(), Vec::new());
    let mut removed = 0;
    for f in 0..FRAMES {
        let declared = k.map(|_| patch(&keys[(f + 1) * step..(f + 1) * step + n]));
        let t = Instant::now();
        if let Some(d) = declared {
            removed += s.patch(d).unwrap().removed.len();
        }
        patches.push(t.elapsed());
        let t = Instant::now();
        let _ = s.update();
        updates.push(t.elapsed());
    }
    match k {
        Some(k) if k > 0 => assert_eq!(removed, k * FRAMES, "a churn frame removes k nodes"),
        _ => assert_eq!(removed, 0, "a patch of the same keys removes nothing"),
    }
    println!(
        "{row:>6} n = {n:>4} k = {step:>2}: patch {}; update {}",
        figure(patches),
        figure(updates),
    );
}

fn main() {
    for n in SIZES {
        measure("quiet", n, None);
        measure("same", n, Some(0));
        measure("churn", n, Some(CHURN));
    }
    for k in [1, 64] {
        measure("churn", 1_024, Some(k));
    }
}
