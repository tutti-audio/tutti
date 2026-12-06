//! `InletFollowNode` against analytic figures: the ratio a drifting producer settles at,
//! the fill band of the loop, the latency, and what an empty ring costs.
//!
//! A producer's clock is a count of frames pushed per block, so no test reads a clock.

use tutti_buffers::{ChannelLayout, Interleaved, MaxBlock, Wave};
use tutti_dsp::{LoopBandwidth, VariableRate, VariableResampler};
use tutti_graph::{InletRing, TapWriter};
use tutti_graph_node::{IntoNode, Node};
use tutti_node_contract::{BlockRig, Direct};
use tutti_nodes::{InletFollowConfig, InletFollowControls, InletFollowNode};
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
        let config = InletFollowConfig::new(ring, Samples::new(target)).bandwidth(bandwidth);
        let (rig, controls) = BlockRig::new(config, RATE, BLOCK);
        Self {
            rig,
            controls,
            producer,
        }
    }

    fn push(&mut self, level: f32, frames: usize) {
        push_level(&mut self.producer, level, frames);
    }
}

fn push_level(producer: &mut TapWriter, level: f32, frames: usize) {
    let block = vec![level; frames];
    let view = Interleaved::new(&block, ChannelLayout::MONO).expect("one channel");
    producer
        .push_interleaved(view)
        .expect("the node holds the ring");
}

fn push(producer: &mut TapWriter, frames: usize) {
    push_level(producer, 0.0, frames);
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
    let node = InletFollowNode::from(InletFollowConfig::new(ring, Samples::new(0)));
    assert_eq!(node.shape().latency.samples(), Samples::new(32));
}

/// The fastest ratio reads 1.05 input frames per output frame: a block of 64 reads 67.2,
/// so 67 to 69 frames with the head's position, and the fill and the resampler's latency
/// come on top.
#[test]
fn the_ring_a_follow_node_needs_is_the_fill_the_fastest_block_and_the_latency() {
    let (ring, _producer) = InletRing::<f32>::pair(ChannelLayout::MONO, Samples::new(64), RATE);
    let need = InletFollowConfig::<f32>::ring_need(
        ring.layout(),
        Samples::new(100),
        MaxBlock::of(Samples::new(BLOCK)),
    )
    .get();
    let block = need - 100 - VariableResampler::<f32>::LATENCY.get();
    assert!((67..=69).contains(&block), "a block reads {block} frames");
}

/// **The scratch a prepared node allocates holds what `ring_need` says a block reads.**
/// A ring far above its target drives the ratio to the fastest; once there, a block
/// the scratch could not hold would be silence with the ring untouched, so the frames
/// each block pops are the figure `ring_need` reports (a fill that counts the carried
/// frames moves by that figure within 2), never none.
#[test]
fn a_block_at_the_fastest_ratio_fits_the_scratch_the_need_is_sized_for() {
    const WANT: usize = 100;
    let mut rig = Rig::new(WANT, LoopBandwidth::MAX);
    let need = InletFollowConfig::<f32>::ring_need(
        ChannelLayout::MONO,
        Samples::new(WANT),
        MaxBlock::of(Samples::new(BLOCK)),
    )
    .get();
    let reads = need - WANT - VariableResampler::<f32>::LATENCY.get();
    rig.push(0.0, 3500);
    rig.rig.block();
    let mut before = rig.controls.fill().get();
    let mut popped = Vec::new();
    for _ in 0..40 {
        rig.rig.block();
        let fill = rig.controls.fill().get();
        // Reached at the start of the block that read at the fastest ratio.
        if rig.controls.ratio() == VariableRate::MAX {
            popped.push(before - fill);
        }
        before = fill;
    }
    assert!(!popped.is_empty(), "the ratio never reached the fastest");
    for read in popped {
        assert!(
            (reads - 2..=reads + 2).contains(&read),
            "a block popped {read} of {reads} frames"
        );
    }
}

#[test]
fn reset_returns_the_ratio_to_unity_and_drops_the_carry() {
    // A ring holding half its target of 400 reads at the slowest ratio (0.95, 5% under
    // unity), so the head is fractional and some block reads a frame it does not consume. A mirror
    // resampler fed the ratios the node publishes gives, block by block, the input each
    // block needs and consumes, so the frames the node carries are known. After a reset
    // the carried frames are gone and the controller is cleared: with the ring topped up
    // to exactly the target, the next block reads at unity and reports the target as its
    // fill (a carried frame would add to it).
    const WANT: usize = 400;
    let (ring, mut producer) =
        InletRing::<f32>::pair(ChannelLayout::MONO, Samples::new(4096), RATE);
    let config = InletFollowConfig::new(ring, Samples::new(WANT)).bandwidth(LoopBandwidth::MAX);
    let (node, controls) = config.into_node();
    let mut direct = Direct::boxed(node, RATE, BLOCK);
    let mut pushed = WANT / 2;
    push(&mut producer, pushed);
    let mut mirror = VariableResampler::<f32>::new(ChannelLayout::MONO);
    let (mut consumed_total, mut carry) = (0, 0);
    for _ in 0..40 {
        push(&mut producer, 60);
        pushed += 60;
        direct.block();
        let ratio = controls.ratio();
        assert!(ratio.get() < 1.0, "the ring holds less than its target");
        let need = mirror.input_needed(Samples::new(BLOCK), ratio);
        let input = Wave::<f32>::zero(1, RATE, need.to_seconds(RATE));
        let mut out = Wave::<f32>::zero(1, RATE, Samples::new(BLOCK).to_seconds(RATE));
        let consumed = mirror
            .process(input.planes(), out.planes_mut(), ratio)
            .expect("the input holds what was needed")
            .get();
        consumed_total += consumed;
        carry = need.get() - consumed;
        if carry > 0 {
            break;
        }
    }
    assert!(carry > 0, "a block leaves a frame unconsumed");
    let in_ring = pushed - consumed_total - carry;
    push(&mut producer, WANT - in_ring);
    direct.node.reset();
    direct.block();
    assert_eq!(controls.ratio(), VariableRate::UNITY);
    assert_eq!(controls.fill(), Samples::new(WANT));
}

#[test]
fn each_channel_of_a_stereo_ring_stays_its_own() {
    let (ring, mut producer) =
        InletRing::<f32>::pair(ChannelLayout::STEREO, Samples::new(4096), RATE);
    let (mut rig, controls) = BlockRig::new(
        InletFollowConfig::new(ring, Samples::new(TARGET)),
        RATE,
        BLOCK,
    );
    let frames: Vec<f32> = (0..TARGET).flat_map(|_| [0.25, -0.5]).collect();
    let view = Interleaved::new(&frames, ChannelLayout::STEREO).expect("two channels");
    producer
        .push_interleaved(view)
        .expect("the node holds the ring");
    rig.block();
    let out = rig.output();
    let from = VariableResampler::<f32>::LATENCY.get();
    for (channel, level) in [0.25_f32, -0.5].into_iter().enumerate() {
        for &y in &out.plane(channel).samples()[from..] {
            assert!((y - level).abs() < 1e-6, "channel {channel}: {y}");
        }
    }
    assert_eq!(controls.underruns(), Losses::NONE);
}

#[test]
fn padding_is_never_counted_as_ring_fill() {
    // A ring that holds 16 frames and no more, against a target of 100: the ratio sits below
    // unity so the head is fractional and a block reads a frame it does not consume. Every
    // real frame is consumed in the first block, so the fill each later block starts with
    // is zero; a padded frame carried as fill would show as one.
    let mut rig = Rig::new(100, LoopBandwidth::MAX);
    rig.push(0.5, 16);
    rig.rig.block();
    for block in 1..200 {
        rig.rig.block();
        assert_eq!(rig.controls.fill(), Samples::ZERO, "block {block}");
    }
    assert!(rig.controls.ratio().get() < 1.0);
}
