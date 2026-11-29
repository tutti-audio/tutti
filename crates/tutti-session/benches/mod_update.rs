//! **What a steady-state update costs with modulation declared**: the
//! control thread's `Session::update` on an offline session whose
//! declarations and graph do not change between updates.
//!
//! The scene, for each `n`, declared in a patch: a chain of `n` `SvfFilterNode`s into the
//! output, one LFO per filter routed into its cutoff (a range on each), and
//! one follower of the first filter routed into the last one's cutoff (so
//! the cycle check has an edge to walk). Each size settles (its
//! lanes and the follower placed), then `UPDATES` updates are timed. The
//! `bare` row is the same chain with nothing declared: the floor the rest
//! of the update costs. The `changing` row is the modulated scene with one
//! patch that declares another range for the first filter's cutoff before every
//! update (the patch is outside the timing; the update that follows it is
//! timed), so the apply is never skipped: what an apply costs when the
//! declarations changed.
//!
//! A percentile harness, not criterion: the figure is a mean and a p99 per
//! update, printed. Run it with
//! `cargo bench -p tutti-session --bench mod_update`.

use std::time::Duration;

use tutti_buffers::ChannelLayout;
use tutti_buffers::MaxBlock;
use tutti_modulation::Lfo;
use tutti_nodes::{SvfFilterConfig, SvfType};
use tutti_platform::Instant;
use tutti_session::{
    Declarations, Graph, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session,
    SessionEvent, WireStart,
};
use tutti_units::Samples;
use tutti_units::{Ballistics, BeatsPerCycle, Bipolar, Hz, LineRange, Q, Seconds};

const UPDATES: usize = 2_000;

/// A key that lives as long as the bench.
fn key(prefix: &str, i: usize) -> &'static str {
    Box::leak(format!("{prefix}{i}").into_boxed_str())
}

/// The chain of `names`' filters into the output, and, when `modulated`, the LFO
/// of each routed into its cutoff over `20..=hi` (the first filter's `hi`) and
/// the follower of the first routed into the last one's.
fn patch(
    names: &[&'static str],
    lfos: &[&'static str],
    modulated: bool,
    hi: f64,
) -> Declarations<&'static str, Graph> {
    let filters: Vec<_> = names
        .iter()
        .map(|&name| {
            NodeDecl::new(
                name,
                SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
                    .freq(Hz::new(1_000.0))
                    .q(Q::new(0.7)),
            )
        })
        .collect();
    let mut d = Declarations::default();
    for pair in names.windows(2) {
        d.extend([Mention::new(pair[0]).connect(Mention::new(pair[1]))]);
    }
    d.extend([Mention::new(*names.last().expect("n > 0")).connect(MainOutput)]);
    if modulated {
        for (i, (filter, &lfo)) in filters.iter().zip(lfos).enumerate() {
            let range = LineRange::new(Hz::new(20.0), Hz::new(if i == 0 { hi } else { 20_000.0 }))
                .expect("20 is below the top");
            let lfo = ModulatorDecl::lfo(
                lfo,
                Lfo::sine().rate(BeatsPerCycle::new(0.25 + i as f64 / 64.0).expect("above zero")),
            );
            d.extend([RangeDecl::new(filter.ends().cutoff(), range)]);
            d.extend([lfo.modulate(filter.ends().cutoff(), Bipolar::of(0.1))]);
            d.extend([lfo]);
        }
        let follower = ModulatorDecl::follower(
            "follower",
            Ballistics::new(Seconds::new(0.005), Seconds::new(0.1)).expect("valid times"),
            &filters[0],
        );
        let last = filters.last().expect("n > 0");
        d.extend([follower.modulate(last.ends().cutoff(), Bipolar::of(-0.2))]);
        d.extend([follower]);
    }
    for filter in filters {
        d.extend([filter]);
    }
    d
}

fn scene(n: usize, modulated: bool) -> (Session, Vec<&'static str>, Vec<&'static str>) {
    let mut s = Session::builder()
        .max_block(MaxBlock::of(Samples::new(512)))
        .build()
        .expect("builds");
    let names: Vec<_> = (0..n).map(|i| key("filter", i)).collect();
    let lfos: Vec<_> = (0..n).map(|i| key("lfo", i)).collect();
    s.patch(patch(&names, &lfos, modulated, 20_000.0)).unwrap();
    for _ in 0..8 {
        let _ = s.update();
    }
    if modulated {
        assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
    }
    (s, names, lfos)
}

fn measure(label: &str, n: usize, modulated: bool, edit: bool) {
    let (mut s, names, lfos) = scene(n, modulated);
    let mut commits = 0;
    let mut times = Vec::with_capacity(UPDATES);
    for i in 0..UPDATES {
        if edit {
            s.patch(patch(&names, &lfos, modulated, 20_000.0 + (i % 2) as f64))
                .unwrap();
        }
        let t = Instant::now();
        let events = s.update();
        times.push(t.elapsed());
        commits += events
            .iter()
            .filter(|e| matches!(e, SessionEvent::Committed))
            .count();
    }
    assert_eq!(commits, 0, "a steady state commits nothing");
    times.sort();
    let mean = times.iter().sum::<Duration>() / UPDATES as u32;
    let p99 = times[UPDATES * 99 / 100];
    println!(
        "{label:>10} n = {n:>4}: mean {:>9.2} us, p99 {:>9.2} us",
        mean.as_secs_f64() * 1e6,
        p99.as_secs_f64() * 1e6,
    );
}

fn main() {
    for n in [16, 64, 256] {
        measure("bare", n, false, false);
        measure("modulated", n, true, false);
        measure("changing", n, true, true);
    }
}
