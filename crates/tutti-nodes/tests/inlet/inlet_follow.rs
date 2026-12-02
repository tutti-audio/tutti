//! `InletFollowNode` against analytic figures: the ratio a drifting producer settles at,
//! the fill band of the loop, the latency, and what an empty ring costs.
//!
//! A producer's clock is a count of frames pushed per block, so no test reads a clock.

use tutti_buffers::{ChannelLayout, Interleaved};
use tutti_dsp::{LoopBandwidth, VariableResampler};
use tutti_graph::contract::BlockRig;
use tutti_graph::{InletRing, Node, TapWriter};
use tutti_nodes::{InletFollowControls, InletFollowNode};
use tutti_units::{Losses, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 64;
const TARGET: usize = 512;

struct Rig {
    rig: BlockRig,
    controls: InletFollowControls,
    producer: TapWriter,
}

impl Rig {
    fn new(target: usize, bandwidth: LoopBandwidth) -> Self {
        let (ring, producer) = InletRing::pair(ChannelLayout::MONO, Samples::new(4096), RATE);
        let node = InletFollowNode::from((ring, Samples::new(target))).bandwidth(bandwidth);
        let (rig, controls) = BlockRig::new(node, RATE, BLOCK);
        Self {
            rig,
            controls,
            producer,
        }
    }

    fn push(&mut self, level: f32, frames: usize) {
        let block = vec![level; frames];
        let view = Interleaved::new(&block, ChannelLayout::MONO).expect("one channel");
        self.producer
            .push_interleaved(view)
            .expect("the node holds the ring");
    }
}

/// A producer running `ppm` parts per million off the graph's clock, pushed one block
/// ahead of each render: the frames it has produced by block `k` are `floor(k * BLOCK * (1 + d))`.
/// The loop settles within `8 / w` of its start (`FillController`'s model); at the widest
/// bandwidth that is 61 000 frames, a thousand blocks, and the window is the thousand after.
fn settled_against(ppm: f64) {
    let drift = ppm * 1e-6;
    let mut rig = Rig::new(TARGET, LoopBandwidth::MAX);
    rig.push(0.0, TARGET - BLOCK);
    let produced = |k: usize| ((k * BLOCK) as f64 * (1.0 + drift)).floor() as usize;
    let (mut ratio_sum, mut widest) = (0.0, 0usize);
    let (settle, window) = (1500, 1000);
    let mut underruns_after_settling = Losses::NONE;
    for k in 0..settle + window {
        rig.push(0.0, produced(k + 1) - produced(k));
        rig.rig.block();
        if k == settle {
            underruns_after_settling = rig.controls.underruns();
        }
        if k >= settle {
            ratio_sum += rig.controls.ratio().get();
            widest = widest.max(rig.controls.fill().get().abs_diff(TARGET));
        }
    }
    let mean = ratio_sum / window as f64;
    // Over the window the input read equals the input pushed up to the fill's own change
    // (a few frames) and the floor of each block: 1 frame in 64 000 is 16 ppm.
    assert!(
        (mean - (1.0 + drift)).abs() < 50e-6,
        "{ppm} ppm: the mean ratio is {mean}"
    );
    // The error peaks at `d / (e w)` frames (3 at 1000 ppm and 1 Hz) and the fill is read
    // to within a frame, a block's push adds another and the integer ratio's dither a few.
    assert!(widest <= 8, "{ppm} ppm: the fill strays {widest} frames");
    assert_eq!(
        rig.controls.underruns(),
        underruns_after_settling,
        "{ppm} ppm: the ring ran dry after settling"
    );
}

#[test]
fn a_fast_producer_is_read_at_its_own_ratio_and_the_fill_settles() {
    settled_against(1000.0);
}

#[test]
fn a_slow_producer_is_read_at_its_own_ratio_and_the_fill_settles() {
    settled_against(-1000.0);
}

#[test]
fn a_constant_comes_out_constant_after_the_latency_at_unity() {
    let mut rig = Rig::new(TARGET, LoopBandwidth::DEFAULT);
    rig.push(0.5, TARGET - BLOCK);
    for block in 0..8 {
        rig.push(0.5, BLOCK);
        rig.rig.block();
        let out = rig.rig.output();
        let from = if block == 0 {
            VariableResampler::<f32>::LATENCY.get()
        } else {
            0
        };
        for (n, &y) in out.plane(0).samples().iter().enumerate().skip(from) {
            assert!((y - 0.5).abs() < 1e-6, "block {block}, frame {n}: {y}");
        }
        assert_eq!(rig.controls.ratio().get(), 1.0, "the fill is on target");
    }
}

#[test]
fn an_empty_ring_is_silence_and_counts_the_frames_it_padded() {
    let mut rig = Rig::new(0, LoopBandwidth::DEFAULT);
    rig.rig.block();
    assert_eq!(rig.rig.output().plane(0).samples(), [0.0; BLOCK]);
    assert_eq!(rig.controls.underruns(), Losses::lost(BLOCK as u64));
    rig.rig.block();
    assert_eq!(rig.controls.underruns(), Losses::lost(2 * BLOCK as u64));
}

#[test]
fn a_short_ring_counts_exactly_the_frames_it_lacked() {
    let mut rig = Rig::new(0, LoopBandwidth::DEFAULT);
    rig.push(0.5, 40);
    rig.rig.block();
    assert_eq!(rig.controls.fill().get(), 40);
    assert_eq!(rig.controls.underruns(), Losses::lost(BLOCK as u64 - 40));
}

#[test]
fn the_reported_latency_is_the_resamplers() {
    let (ring, _producer) = InletRing::<f32>::pair(ChannelLayout::MONO, Samples::new(64), RATE);
    let node = InletFollowNode::from((ring, Samples::new(0)));
    assert_eq!(node.shape().latency.samples(), Samples::new(32));
}
