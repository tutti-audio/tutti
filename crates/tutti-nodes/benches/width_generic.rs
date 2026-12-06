//! **What does one 64-frame block of each per-channel effect cost, at 2 and 6
//! channels?**
//!
//! A 64-frame block at 48 kHz has **1.333 ms**; divide a case's time by that
//! for the fraction of the budget one instance consumes.
//!
//! Every case is driven through `process` with whole blocks, never one frame
//! at a time: the per-block param read and the channel-outer planar loop are
//! exactly what a block of one cannot show.
//! Each node is primed with a few blocks first so the coefficient cache and any
//! delay line are warm, and the input is broadband noise rather than silence —
//! a filter fed zeros can take denormal-free shortcuts a real signal never does.
//!
//! The `*_mod` cases feed the cutoff per frame, as the graph's param
//! modulation does, with a sweep that moves every sample: the path where a
//! per-sample coefficient solve (a `tan` per sample for the SVF) would be the
//! dominant cost.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use tutti_buffers::{ChannelLayout, ChannelTopology};
use tutti_graph_node::Node;
use tutti_node_contract::Direct;
use tutti_nodes::{
    DelayConfig, DelayControls, DelayLayout, DelayNode, LadderFilterConfig, LadderFilterNode,
    LadderType, MaxDelay, ModDelayConfig, ModDelayNode, PhaserConfig, PhaserNode, Stages, Stagger,
    SvfFilterConfig, SvfFilterNode, SvfType,
};
use tutti_units::{Feedback, Hz, Q, Resonance, SampleRate, Seconds};

const BLOCK: usize = 64;
const SR: SampleRate = SampleRate::SR_48K;

/// Deterministic broadband input: `tutti_fixtures::Noise`, a cheap LCG, so the
/// bench needs no `rand`.
/// Planar, `channels` × `BLOCK`.
fn noise_block(channels: usize) -> Vec<[f32; BLOCK]> {
    let mut buf = vec![[0.0f32; BLOCK]; channels];
    let mut stream = tutti_fixtures::Noise::seeded(0x2545_f491);
    for ch in &mut buf {
        for s in ch.iter_mut() {
            *s = stream.next().expect("endless");
        }
    }
    buf
}

/// A cutoff sweep that moves every sample.
fn sweep(lo: f32, hi: f32) -> [f32; BLOCK] {
    std::array::from_fn(|i| lo + (hi - lo) * (i as f32 / BLOCK as f32))
}

/// [`run`] for a graph node, called by hand through
/// `tutti_node_contract::Direct`; `fed` feeds its first param port.
fn run_node(c: &mut Criterion, group: &str, width: usize, node: impl Node, fed: Option<&[f32]>) {
    let mut g = c.benchmark_group(group);
    g.throughput(Throughput::Elements((BLOCK * width) as u64));
    let mut d = Direct::new(node, SR, BLOCK);
    let input = noise_block(width);
    for (ch, buf) in d.inputs_mut().iter_mut().enumerate() {
        let buf = buf.into_samples_mut();
        for (i, x) in buf.iter_mut().enumerate() {
            *x = input[ch][i];
        }
    }
    // Live until cleared: every block of the bench reads it. A node with no
    // param ports (the chorus, the phaser) has nothing to feed.
    if fed.is_some() {
        d.feed(0, fed);
    }
    for _ in 0..16 {
        d.block();
    }
    g.bench_with_input(BenchmarkId::from_parameter(width), &width, |b, _| {
        b.iter(|| {
            d.block();
            black_box(d.output().plane(0).samples()[BLOCK - 1]);
        })
    });
    g.finish();
}

fn svf(c: &mut Criterion) {
    for w in [2usize, 6] {
        let make = || {
            SvfFilterNode::<f32>::from(
                SvfFilterConfig::new(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                    SvfType::LowPass,
                )
                .freq(Hz::new(1_000.0))
                .q(Q::new(0.707)),
            )
        };
        run_node(c, "svf", w, make(), None);
        run_node(c, "svf_mod", w, make(), Some(&sweep(300.0, 6_000.0)));
    }
}

fn ladder(c: &mut Criterion) {
    for w in [2usize, 6] {
        let node = LadderFilterNode::<f32>::from(
            LadderFilterConfig::new(
                ChannelLayout::try_from(w).expect("a test width is small"),
                LadderType::LP24,
            )
            .freq(Hz::new(1_000.0))
            .res(Resonance::new(0.5)),
        );
        run_node(c, "ladder", w, node, None);
    }
}

fn delay(c: &mut Criterion) {
    for w in [2usize, 6] {
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
                MaxDelay::of(Seconds::new(1.0)),
            ))
            .controls(DelayControls {
                time: Seconds::new(0.25),
                feedback: Feedback::new(0.4),
                ..DelayControls::DEFAULT
            }),
        );
        run_node(c, "delay", w, node, None);
    }
}

fn mod_delay(c: &mut Criterion) {
    for w in [2usize, 6] {
        run_node(
            c,
            "chorus",
            w,
            ModDelayNode::<f32>::from(ModDelayConfig::chorus(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("a test width is one bus"),
            )),
            None,
        );
    }
}

fn phaser(c: &mut Criterion) {
    for w in [2usize, 6] {
        run_node(
            c,
            "phaser",
            w,
            PhaserNode::<f32>::from(
                PhaserConfig::new(
                    ChannelTopology::default_for(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                    )
                    .expect("a test width is one bus"),
                    Stages::of(6),
                    Stagger::NONE,
                )
                .expect("a step fits any width"),
            ),
            None,
        );
    }
}

criterion_group!(benches, svf, ladder, delay, mod_delay, phaser);
criterion_main!(benches);
