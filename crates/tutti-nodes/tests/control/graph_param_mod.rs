//! This crate's modulatable nodes under the graph's compiler-owned param
//! ports, run as they run in an engine: a control lane (`ControlLaneNode`)
//! sending into a node's param port, the node reading it through
//! `Io::param`.
//!
//! What is pinned:
//!
//! - an unconnected param reads its base (`tutti-graph`'s
//!   `an_unconnected_param_reads_its_base_never_zero`), and an unmodulated
//!   param adds nothing to the plan
//!   (`an_unmodulated_param_adds_nothing_to_the_plan`, below);
//! - the port a node advertises is the one its DSP reads, at every width:
//!   `each_fed_param_is_the_one_the_dsp_reads`, below;
//! - the edge changes what the node produces, and a crossed range is
//!   survivable: below;
//! - the lane's knob is the node's own control, so a write to it moves the
//!   driven param, the lane's offset riding on it
//!   (`an_authored_write_moves_the_base_under_modulation`).

// These tests pin the `f32` instantiation, the session's audio format, so their tolerances are `f32`'s.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use tutti_buffers::{ChannelLayout, ChannelTopology, MaxBlock, Mono, Planes};
use tutti_fixtures::Noise;

use atomic_float::AtomicF64;
use tutti_curve::Law;
use tutti_graph::NodeKey;
use tutti_graph::{
    Editor, EventOutputPort, GraphBuilder, IntoNode, NodeMix, NodeParts, ParamIn, ParamNode,
    Prepare, Renderer, declick_frames,
};
use tutti_modulation::{
    Amount, ControlProgram, ControlProgramBuilder, Layer, LayerClock, LayerId, Polarity, Waveform,
};
use tutti_nodes::automation::{ControlLaneNode, UnitLaneConfig};
use tutti_nodes::{
    BrickwallLimiterConfig, BrickwallLimiterNode, BusStripConfig, BusStripNode, CompressorConfig,
    CompressorControls, CompressorNode, DelayConfig, DelayControls, DelayLayout, DelayNode,
    DistortionConfig, DistortionNode, GateConfig, GateControls, GateNode, KeySource,
    LadderFilterConfig, LadderFilterNode, LadderType, LimiterConfig, LimiterControls, LimiterNode,
    MaxDelay, ModDelayConfig, ModDelayNode, PhaserConfig, PhaserNode, ShapeKind, Stages, Stagger,
    SvfFilterConfig, SvfFilterNode, SvfType, Waveshape,
};
use tutti_rt::ParamCell;
use tutti_units::ParamRange;
use tutti_units::{
    Amplitude, BeatsPerCycle, Bipolar, CompressionRatio, Db, Drive, Feedback, Hz, Mix,
    PhaseIncrement, Q, Resonance, SampleRate, Samples, Seconds, UnitAddr, UnitParam,
};

const FRAMES: usize = 24_000;
/// Where [`each_fed_param_is_the_one_the_dsp_reads`] starts comparing: far
/// past the connection's declick, and past the slowest node's memory of it
/// (a compressor's 50 ms release, a filter's integrators).
const SETTLED: usize = 20_000;

fn noise(seed: u32) -> Vec<f32> {
    Noise::seeded(seed).take(FRAMES).map(|x| 0.8 * x).collect()
}

/// Bursts of [`noise`] (100 frames in every 2 400) over a quiet bed at a quarter of its
/// level: what a limiter's release is heard on. On dense noise the gain is the minimum of
/// a lookahead window that nearly always holds a peak, whatever the release; between
/// bursts it is the release that brings the gain back up.
fn bursts(seed: u32) -> Vec<f32> {
    noise(seed)
        .into_iter()
        .enumerate()
        .map(|(i, x)| if i % 2_400 < 100 { x } else { 0.25 * x })
        .collect()
}

/// A delay `w` channels wide: 10 ms of line, a 0.3 ms time and half feedback.
fn delay_of(w: usize) -> DelayNode<f32> {
    DelayNode::<f32>::from(
        DelayConfig::new(DelayLayout::new(
            ChannelTopology::default_for(
                ChannelLayout::try_from(w).expect("a test width is small"),
            )
            .expect("at most one bus wide"),
            MaxDelay::of(Seconds::new(0.01)),
        ))
        .controls(DelayControls {
            sync: tutti_nodes::DelaySync::Free,
            time: Seconds::new(0.0003),
            feedback: Feedback::new(0.5),
            cross_feedback: Feedback::NONE,
        }),
    )
}

/// The key a test's lane goes in at: no builder key reaches it.
const LANE: NodeKey = NodeKey(9_000);

/// A constant offset of `depth` × the port's span.
fn konst(depth: f64) -> Layer {
    Layer {
        id: LayerId(1),
        clock: LayerClock::Beats {
            per_cycle: BeatsPerCycle::of(1.0),
            phase: PhaseIncrement::new(0.0),
        },
        wave: Waveform::Const(1.0),
        amount: Amount {
            depth: Bipolar::of(depth),
            polarity: Polarity::Bipolar,
            curve: Law::Linear,
        },
        depth_by: None,
    }
}

/// A control lane at [`LANE`] driving `at`, with `knob` as its knob (the
/// node's own cell, in an engine) and `layers` on top, then a commit: how
/// an engine drives a param port. Layers scale by the port's range, so a
/// lane with any is built on the port's range cell (the port's node must
/// have been committed); one without sends its knob, unranged.
fn drive(ed: &mut Editor, at: ParamIn, knob: impl Into<ParamCell>, layers: Vec<Layer>) {
    let range = (!layers.is_empty()).then(|| ed.param_range_cell(at).expect("committed"));
    let program = ControlProgramBuilder::new()
        .layers(layers)
        .build()
        .expect("a valid program");
    let mut config = UnitLaneConfig::new(at.param, program).knob(knob.into());
    if let Some(range) = range {
        config = config.range(range);
    }
    let lane = ControlLaneNode::from(config);
    ed.insert(LANE, "lane", lane);
    ed.connect_param(at, EventOutputPort::new(LANE, 0)).unwrap();
    ed.commit().expect("the lane commits");
}

/// `node` with every input on a main input carrying noise, its outputs
/// the graph's, and — when `fed` — `param` driven to exactly `v` by a
/// control lane whose knob is at `v`, whatever the node's own control.
/// Renders `FRAMES` in 100-frame blocks (not a multiple of 64).
fn render(
    node: NodeParts<()>,
    fed: Option<(UnitParam, f32)>,
    input: fn(u32) -> Vec<f32>,
) -> Vec<Vec<f32>> {
    let shape = node.node.shape();
    let (ins, outs) = (
        usize::from(shape.audio_in().count()),
        usize::from(shape.audio_out().count()),
    );
    let mut g = GraphBuilder::new(
        ChannelLayout::try_from(ins).expect("a test width is small"),
        ChannelLayout::try_from(outs).expect("a test width is small"),
    );
    let n = g.add(node);
    for c in 0..ins {
        g.connect_input(c, n, c);
    }
    for c in 0..outs {
        g.connect_output(n, c, c);
    }
    let mut r = g
        .renderer(Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(100)),
        ))
        .expect("builds");
    if let Some((param, v)) = fed {
        let at = ParamIn {
            node: n,
            param: param.into(),
        };
        drive(
            r.editor_mut(),
            at,
            Arc::new(AtomicF64::new(f64::from(v))),
            vec![],
        );
    }
    let input: Vec<Vec<f32>> = (0..ins).map(|c| input(c as u32 + 7)).collect();
    let refs: Vec<&[f32]> = input.iter().map(Vec::as_slice).collect();
    r.render_input(Planes::new(&refs).unwrap())
}

/// How the graph's mix of the node under test is given.
#[derive(Clone, Copy)]
enum MixIs {
    /// Set to `v` before the unit is placed (steady from the first block).
    Set(f64),
    /// Driven to `v` by a control lane on the mix's port.
    Fed(f32),
}

/// [`render`] with the node's mix, the graph's: a mix is not a node's param,
/// but a port at a reserved address (`NodeMix::ADDR`) a lane drives like any.
fn render_mix(node: NodeParts<()>, mix: MixIs) -> Vec<Vec<f32>> {
    let shape = node.node.shape();
    let (ins, outs) = (
        usize::from(shape.audio_in().count()),
        usize::from(shape.audio_out().count()),
    );
    let mut g = GraphBuilder::new(
        ChannelLayout::try_from(ins).expect("a test width is small"),
        ChannelLayout::try_from(outs).expect("a test width is small"),
    );
    let n = g.add(node);
    for c in 0..ins {
        g.connect_input(c, n, c);
    }
    for c in 0..outs {
        g.connect_output(n, c, c);
    }
    if let MixIs::Set(v) = mix {
        g.mix(n, Mix::new(v));
    }
    let mut r = g
        .renderer(Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(100)),
        ))
        .expect("builds");
    if let MixIs::Fed(v) = mix {
        let at = ParamIn {
            node: n,
            param: NodeMix::ADDR,
        };
        drive(
            r.editor_mut(),
            at,
            Arc::new(AtomicF64::new(f64::from(v))),
            vec![],
        );
    }
    let input: Vec<Vec<f32>> = (0..ins).map(|c| noise(c as u32 + 7)).collect();
    let refs: Vec<&[f32]> = input.iter().map(Vec::as_slice).collect();
    r.render_input(Planes::new(&refs).unwrap())
}

/// A phaser of `w` channels, four stages, at its default sweep and controls.
fn phaser_of_width(w: usize) -> PhaserNode<f32> {
    PhaserNode::<f32>::from(
        PhaserConfig::new(
            ChannelTopology::default_for(
                ChannelLayout::try_from(w).expect("a test width is small"),
            )
            .expect("at most one bus wide"),
            Stages::of(4),
            Stagger::NONE,
        )
        .expect("a step fits any width"),
    )
}

/// A node's parts, its controls dropped.
fn parts_of<N: IntoNode>(node: N) -> NodeParts<()> {
    let NodeParts { node, fork, .. } = node.into_parts();
    NodeParts::new(node, (), fork, None)
}

/// One modulatable param of one node type: how to build the node at a
/// width with the param's control at `v` (or its default), and two values
/// far enough apart to be heard.
struct Case {
    name: &'static str,
    param: UnitParam,
    make: fn(usize, Option<f32>) -> NodeParts<()>,
    lo: f32,
    hi: f32,
    /// The input every channel is fed, by its seed.
    input: fn(u32) -> Vec<f32>,
}

fn cases() -> Vec<Case> {
    fn svf(w: usize) -> SvfFilterNode<f32> {
        SvfFilterNode::from(
            SvfFilterConfig::new(
                ChannelLayout::try_from(w).expect("a test width is small"),
                SvfType::LowPass,
            )
            .freq(Hz::new(1_000.0))
            .q(Q::new(0.707)),
        )
    }
    fn ladder(w: usize) -> LadderFilterNode<f32> {
        LadderFilterNode::from(
            LadderFilterConfig::new(
                ChannelLayout::try_from(w).expect("a test width is small"),
                LadderType::LP24,
            )
            .freq(Hz::new(1_000.0))
            .res(Resonance::new(0.3)),
        )
    }
    fn delay(w: usize) -> DelayNode<f32> {
        delay_of(w)
    }
    fn comp(w: usize) -> CompressorNode<f32> {
        CompressorNode::<f32>::from(
            CompressorConfig::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
            )
            .key(KeySource::Sidechain)
            .controls(CompressorControls {
                threshold: Db::new(-20.0),
                ratio: CompressionRatio::new(8.0),
                attack: Seconds::new(0.001),
                release: Seconds::new(0.05),
                ..CompressorControls::DEFAULT
            }),
        )
    }
    fn gate(w: usize) -> GateNode<f32> {
        GateNode::<f32>::from(
            GateConfig::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
            )
            .key(KeySource::Sidechain)
            .controls(GateControls {
                threshold: Db::new(-30.0),
                attack: Seconds::new(0.001),
                hold: Seconds::new(0.004),
                release: Seconds::new(0.02),
                range: Db::new(-80.0),
                ..GateControls::DEFAULT
            }),
        )
    }
    fn lim(w: usize) -> LimiterNode<f32> {
        LimiterNode::<f32>::from(
            LimiterConfig::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
            )
            .controls(LimiterControls::DEFAULT),
        )
    }
    let mut cases = vec![
        Case {
            name: "svf cutoff",
            param: UnitParam::Cutoff,
            make: |w, v| {
                let n = svf(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Cutoff, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 200.0,
            hi: 8_000.0,
            input: noise,
        },
        Case {
            name: "svf q",
            param: UnitParam::Q,
            make: |w, v| {
                let n = svf(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Q, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.5,
            hi: 8.0,
            input: noise,
        },
        Case {
            name: "ladder cutoff",
            param: UnitParam::Cutoff,
            make: |w, v| {
                let n = ladder(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Cutoff, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 200.0,
            hi: 8_000.0,
            input: noise,
        },
        Case {
            name: "ladder resonance",
            param: UnitParam::Q,
            make: |w, v| {
                let n = ladder(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Q, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0,
            hi: 0.9,
            input: noise,
        },
        Case {
            name: "ladder drive",
            param: UnitParam::Drive,
            make: |w, v| {
                let n = ladder(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Drive, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 1.0,
            hi: 8.0,
            input: noise,
        },
        Case {
            name: "delay feedback",
            param: UnitParam::Feedback,
            make: |w, v| {
                let n = delay(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Feedback, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0,
            hi: 0.9,
            input: noise,
        },
        Case {
            name: "delay time",
            param: UnitParam::DelayTime,
            make: |w, v| {
                let n = delay(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::DelayTime, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0002,
            hi: 0.0008,
            input: noise,
        },
        Case {
            name: "distortion drive",
            param: UnitParam::Drive,
            make: |w, v| {
                let n = DistortionNode::<f32>::from(
                    DistortionConfig::new(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                        Waveshape::new(ShapeKind::Tanh),
                    )
                    .drive(Drive::new(1.0)),
                );
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Drive, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.5,
            hi: 5.0,
            input: noise,
        },
        Case {
            name: "compressor threshold",
            param: UnitParam::Threshold,
            make: |w, v| {
                let n = comp(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Threshold, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -40.0,
            hi: 0.0,
            input: noise,
        },
        Case {
            name: "gate threshold",
            param: UnitParam::Threshold,
            make: |w, v| {
                let n = gate(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Threshold, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -60.0,
            // Above the noise's peak: the gate stays shut.
            hi: 6.0,
            input: noise,
        },
        Case {
            name: "limiter ceiling",
            param: UnitParam::Ceiling,
            make: |w, v| {
                let n = lim(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Ceiling, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -12.0,
            hi: -0.3,
            input: noise,
        },
        Case {
            name: "limiter threshold",
            param: UnitParam::Threshold,
            make: |w, v| {
                let n = lim(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Threshold, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -20.0,
            hi: -1.0,
            input: noise,
        },
        Case {
            name: "brickwall ceiling",
            param: UnitParam::Ceiling,
            make: |w, v| {
                let n = BrickwallLimiterNode::<f32>::from(BrickwallLimiterConfig::new(
                    ChannelTopology::unassigned(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                    )
                    .expect("a test width is one bus"),
                    Db::new(f64::from(v.unwrap_or(0.0))),
                ));
                parts_of(n)
            },
            lo: -12.0,
            hi: 0.0,
            input: noise,
        },
        Case {
            name: "strip volume",
            param: UnitParam::Volume,
            make: |w, v| {
                let n = BusStripNode::from(BusStripConfig::new(
                    ChannelLayout::try_from(w)
                        .ok()
                        .and_then(ChannelTopology::default_for)
                        .expect("a test width fits a bus"),
                ));
                if let Some(v) = v {
                    n.volume().store(Amplitude::new(f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.2,
            hi: 0.9,
            input: noise,
        },
        Case {
            name: "strip balance",
            param: UnitParam::Balance,
            make: |w, v| {
                let n = BusStripNode::from(BusStripConfig::new(
                    ChannelLayout::try_from(w)
                        .ok()
                        .and_then(ChannelTopology::default_for)
                        .expect("a test width fits a bus"),
                ));
                if let Some(v) = v {
                    assert!(ParamNode::<f32>::param_set(&n).set(UnitParam::Balance, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -1.0,
            hi: 1.0,
            input: noise,
        },
    ];
    cases.extend(block_rate_cases());
    cases
}

/// Every param a node reads once per block, as a port read the same way
/// (its last frame per block).
fn block_rate_cases() -> Vec<Case> {
    fn comp(w: usize) -> CompressorNode<f32> {
        CompressorNode::<f32>::from(
            CompressorConfig::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
            )
            .key(KeySource::Sidechain)
            .controls(CompressorControls {
                threshold: Db::new(-20.0),
                ratio: CompressionRatio::new(8.0),
                attack: Seconds::new(0.001),
                release: Seconds::new(0.05),
                ..CompressorControls::DEFAULT
            }),
        )
    }
    // Near the noise's peak, no hold: the gate opens and shuts all the
    // time, so its times are heard.
    fn gate(w: usize) -> GateNode<f32> {
        GateNode::<f32>::from(
            GateConfig::new(
                ChannelTopology::default_for(
                    ChannelLayout::try_from(w).expect("a test width is small"),
                )
                .expect("at most one bus wide"),
            )
            .key(KeySource::Sidechain)
            .controls(GateControls {
                threshold: Db::new(-3.0),
                attack: Seconds::new(0.001),
                hold: Seconds::new(0.0),
                release: Seconds::new(0.02),
                range: Db::new(-80.0),
                ..GateControls::DEFAULT
            }),
        )
    }
    fn chorus(w: usize) -> ModDelayNode<f32> {
        ModDelayNode::<f32>::from(ModDelayConfig::chorus(
            ChannelTopology::default_for(
                ChannelLayout::try_from(w).expect("a test width is small"),
            )
            .expect("at most one bus wide"),
        ))
    }
    fn phaser(w: usize) -> PhaserNode<f32> {
        phaser_of_width(w)
    }
    #[allow(unused_mut)]
    let mut cases = vec![
        Case {
            name: "svf gain",
            param: UnitParam::GainDb,
            make: |w, v| {
                let n = SvfFilterNode::<f32>::from(
                    SvfFilterConfig::new(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                        SvfType::Bell,
                    )
                    .freq(Hz::new(1_000.0))
                    .q(Q::new(0.707)),
                );
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::GainDb, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -12.0,
            hi: 12.0,
            input: noise,
        },
        Case {
            name: "compressor ratio",
            param: UnitParam::Ratio,
            make: |w, v| {
                let n = comp(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Ratio, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 1.5,
            hi: 20.0,
            input: noise,
        },
        Case {
            name: "compressor attack",
            param: UnitParam::Attack,
            make: |w, v| {
                let n = comp(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Attack, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0005,
            hi: 0.05,
            input: noise,
        },
        Case {
            name: "compressor release",
            param: UnitParam::Release,
            make: |w, v| {
                let n = comp(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Release, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.005,
            hi: 0.5,
            input: noise,
        },
        Case {
            name: "compressor makeup",
            param: UnitParam::GainDb,
            make: |w, v| {
                let n = comp(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::GainDb, f64::from(v)));
                }
                parts_of(n)
            },
            lo: -6.0,
            hi: 6.0,
            input: noise,
        },
        Case {
            name: "gate attack",
            param: UnitParam::Attack,
            make: |w, v| {
                let n = gate(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Attack, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0005,
            hi: 0.05,
            input: noise,
        },
        Case {
            name: "gate release",
            param: UnitParam::Release,
            make: |w, v| {
                let n = gate(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Release, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.002,
            hi: 0.2,
            input: noise,
        },
        Case {
            name: "limiter release",
            param: UnitParam::Release,
            make: |w, v| {
                // Bursts over a quiet bed, the threshold between them: the
                // limiter lets go between bursts, so its release is heard.
                let n = LimiterNode::<f32>::from(
                    LimiterConfig::new(
                        ChannelTopology::default_for(
                            ChannelLayout::try_from(w).expect("a test width is small"),
                        )
                        .expect("at most one bus wide"),
                    )
                    .controls(LimiterControls {
                        threshold: Db::new(-6.0),
                        ceiling: Db::new(-6.0),
                        ..LimiterControls::DEFAULT
                    }),
                );
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Release, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.005,
            hi: 0.5,
            input: bursts,
        },
        Case {
            name: "chorus rate",
            param: UnitParam::Rate,
            make: |w, v| {
                let n = chorus(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Rate, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.5,
            hi: 5.0,
            input: noise,
        },
        Case {
            name: "chorus depth",
            param: UnitParam::Depth,
            make: |w, v| {
                let n = chorus(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Depth, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.001,
            hi: 0.02,
            input: noise,
        },
        Case {
            name: "chorus feedback",
            param: UnitParam::Feedback,
            make: |w, v| {
                let n = chorus(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Feedback, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0,
            hi: 0.8,
            input: noise,
        },
        Case {
            name: "flanger depth",
            param: UnitParam::Depth,
            make: |w, v| {
                let n = ModDelayNode::<f32>::from(ModDelayConfig::flanger(
                    ChannelTopology::default_for(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                    )
                    .expect("at most one bus wide"),
                ));
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Depth, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0005,
            hi: 0.008,
            input: noise,
        },
        Case {
            name: "phaser rate",
            param: UnitParam::Rate,
            make: |w, v| {
                let n = phaser(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Rate, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.5,
            hi: 5.0,
            input: noise,
        },
        Case {
            name: "phaser depth",
            param: UnitParam::Depth,
            make: |w, v| {
                let n = phaser(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Depth, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.2,
            hi: 1.0,
            input: noise,
        },
        Case {
            name: "phaser feedback",
            param: UnitParam::Feedback,
            make: |w, v| {
                let n = phaser(w);
                if let Some(v) = v {
                    assert!(n.param_set().set(UnitParam::Feedback, f64::from(v)));
                }
                parts_of(n)
            },
            lo: 0.0,
            hi: 0.8,
            input: noise,
        },
    ];
    cases
}

/// Frames past the connection's declick.
fn settled(out: &[Vec<f32>]) -> impl Iterator<Item = (usize, usize, f32)> + '_ {
    out.iter().enumerate().flat_map(|(c, o)| {
        o.iter()
            .enumerate()
            .skip(SETTLED)
            .map(move |(i, &x)| (c, i, x))
    })
}

/// **Each param a node's feed declares is the one its DSP reads**, at every
/// width, through the graph: driving the param to `v` sounds like the node
/// with its own control at `v` (within the few ulps a per-frame path and a
/// held one differ by), for two values that sound different from each other.
/// The port of `param_ports.rs`' "the advertised port is the one the DSP
/// reads at every width".
///
/// The block-rate cases (`block_rate_cases`) each read the driven port, never the node's own cell:
/// the LFO rate (chorus and phaser), the
/// chorus depth and feedback, the phaser depth, the compressor's
/// ratio and makeup, its attack and release swapped, the gate's attack and
/// release, the limiter's release and the SVF's gain. (The mixes of the delay,
/// the chorus and flanger, the phaser and the convolver are the graph's:
/// `each_fed_mix_is_the_one_the_graph_blends`.)
#[test]
fn each_fed_param_is_the_one_the_dsp_reads() {
    for w in [1usize, 2, 6] {
        for case in cases() {
            // A node declares a param only where it can act (a mono strip has no
            // balance), and the graph refuses a feed to one it does not declare.
            if !(case.make)(w, None)
                .node
                .shape()
                .params
                .as_slice()
                .contains(&UnitAddr::first(case.param))
            {
                continue;
            }
            let at = |v: f32| {
                (
                    render((case.make)(w, None), Some((case.param, v)), case.input),
                    render((case.make)(w, Some(v)), None, case.input),
                )
            };
            let (fed_lo, ctl_lo) = at(case.lo);
            let (fed_hi, ctl_hi) = at(case.hi);
            for (fed, ctl, v) in [(&fed_lo, &ctl_lo, case.lo), (&fed_hi, &ctl_hi, case.hi)] {
                for (c, i, x) in settled(fed) {
                    let want = ctl[c][i];
                    assert!(
                        (x - want).abs() <= 2e-3,
                        "{} (width {w}) fed {v}: channel {c} frame {i} is {x}, the control \
                         at {v} gives {want}",
                        case.name
                    );
                }
            }
            let moved = settled(&fed_lo).any(|(c, i, x)| (x - fed_hi[c][i]).abs() > 1e-2);
            assert!(
                moved,
                "{} (width {w}): {} and {} sound the same",
                case.name, case.lo, case.hi
            );
        }
    }
}

/// One node type whose mix is driven: how to build it at a width.
struct MixCase {
    name: &'static str,
    make: fn(usize) -> NodeParts<()>,
}

fn mix_cases() -> Vec<MixCase> {
    let cases = vec![
        MixCase {
            name: "delay mix",
            make: |w| parts_of(delay_of(w)),
        },
        MixCase {
            name: "chorus mix",
            make: |w| {
                parts_of(ModDelayNode::<f32>::from(ModDelayConfig::chorus(
                    ChannelTopology::default_for(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                    )
                    .expect("at most one bus wide"),
                )))
            },
        },
        MixCase {
            name: "flanger mix",
            make: |w| {
                parts_of(ModDelayNode::<f32>::from(ModDelayConfig::flanger(
                    ChannelTopology::default_for(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                    )
                    .expect("at most one bus wide"),
                )))
            },
        },
        MixCase {
            name: "phaser mix",
            make: |w| parts_of(phaser_of_width(w)),
        },
    ];
    // The convolver joins only with its feature: the cases are rebound, not
    // pushed to, so the list needs no `mut` the featureless build leaves unused.
    let cases: Vec<MixCase> = cases
        .into_iter()
        .chain([MixCase {
            name: "convolver mix",
            make: |w| {
                parts_of(
                    shared_ir_node(
                        ChannelLayout::try_from(w).expect("a test width is small"),
                        Mono::new(&[0.0, 0.0, 1.0, -0.5]),
                        Samples::new(64),
                    )
                    .unwrap(),
                )
            },
        }])
        .collect();
    cases
}

/// **A node's mix is the graph's, and a route onto it is the one a node's own
/// mix param was**: driving the mix port (a mix end's lane) to `v`
/// sounds like the graph's mix set to `v` (within the few ulps a per-frame
/// path and a held one differ by), for two values that sound different from
/// each other. These nodes had a `Wet` param of their own, whose port this
/// replaces; the blend itself is `tutti-graph/tests/mixing/mix.rs`'s.
#[test]
fn each_fed_mix_is_the_one_the_graph_blends() {
    for w in [1usize, 2, 6] {
        for case in mix_cases() {
            let at = |v: f64| {
                (
                    render_mix((case.make)(w), MixIs::Fed(v as f32)),
                    render_mix((case.make)(w), MixIs::Set(v)),
                )
            };
            let (lo, hi) = (0.1, 0.9);
            let (fed_lo, set_lo) = at(lo);
            let (fed_hi, set_hi) = at(hi);
            for (fed, set, v) in [(&fed_lo, &set_lo, lo), (&fed_hi, &set_hi, hi)] {
                for (c, i, x) in settled(fed) {
                    let want = set[c][i];
                    assert!(
                        (x - want).abs() <= 2e-3,
                        "{} (width {w}) fed {v}: channel {c} frame {i} is {x}, the mix \
                         set to {v} gives {want}",
                        case.name
                    );
                }
            }
            let moved = settled(&fed_lo).any(|(c, i, x)| (x - fed_hi[c][i]).abs() > 1e-2);
            assert!(
                moved,
                "{} (width {w}): {lo} and {hi} sound the same",
                case.name
            );
        }
    }
}

/// A distortion at drive `d` over `x`, as the node renders it: the expected
/// output of a modulated drive, from the unmodulated node.
fn plain_distortion(d: f64) -> Vec<f32> {
    render(
        parts_of(DistortionNode::<f32>::from(
            DistortionConfig::new(1u16, Waveshape::new(ShapeKind::Tanh)).drive(Drive::new(d)),
        )),
        None,
        noise,
    )
    .remove(0)
}

/// The lane's knob is the node's own control: a write to that cell (through
/// the node's own handle, or `ParamSet::set`) moves the driven param, and
/// the lane's offset keeps riding on it. There is no second base cell to
/// lose.
#[test]
fn an_authored_write_moves_the_base_under_modulation() {
    let node = DistortionNode::<f32>::from(
        DistortionConfig::new(1u16, Waveshape::new(ShapeKind::Tanh)).drive(Drive::new(1.0)),
    );
    let cell: Arc<AtomicF64> = tutti_graph::ParamNode::param_set(&node)
        .cell(UnitParam::Drive)
        .expect("a distortion has a drive")
        .into();
    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
    let (n, _) = g.add_with_controls(node);
    g.connect_input(0, n, 0).connect_output(n, 0, 0);
    let at = ParamIn {
        node: n,
        param: UnitParam::Drive.into(),
    };
    g.param_range(at, ParamRange::of(0.0, 10.0));
    let mut r = g
        .renderer(Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(100)),
        ))
        .expect("builds");
    drive(r.editor_mut(), at, Arc::clone(&cell), vec![konst(0.05)]);
    let x = noise(7);
    let before = r
        .render_input(Planes::new(&[&x[..1_000]]).unwrap())
        .remove(0);
    let at_1_5 = plain_distortion(1.5);
    for i in declick_frames(SampleRate::SR_48K).get()..1_000 {
        assert!(
            (before[i] - at_1_5[i]).abs() < 1e-6,
            "frame {i}: knob 1.0 + 0.5 is drive 1.5"
        );
    }
    cell.store(3.0, Ordering::Release);
    // One block for the lane to hear it, then the new knob under the same
    // offset.
    let after = r
        .render_input(Planes::new(&[&x[1_000..]]).unwrap())
        .remove(0);
    let at_3_5 = plain_distortion(3.5);
    for i in 200..after.len() {
        assert!(
            (after[i] - at_3_5[1_000 + i]).abs() < 1e-6,
            "frame {}: the written 3.0 + 0.5 is drive 3.5",
            1_000 + i
        );
    }
}

/// A crossed range (its min above its max) is ordered, never a panic: a
/// value past it clamps to the higher bound.
#[test]
fn a_crossed_range_is_survivable() {
    let node = DistortionNode::<f32>::from(
        DistortionConfig::new(1u16, Waveshape::new(ShapeKind::Tanh)).drive(Drive::new(1.0)),
    );
    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
    let (n, _) = g.add_with_controls(node);
    g.connect_input(0, n, 0).connect_output(n, 0, 0);
    let at = ParamIn {
        node: n,
        param: UnitParam::Drive.into(),
    };
    g.param_range(at, ParamRange::of(4.0, 2.0));
    let mut r = g
        .renderer(Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(100)),
        ))
        .expect("builds");
    drive(r.editor_mut(), at, Arc::new(AtomicF64::new(100.0)), vec![]);
    let out = r.render_input(Planes::new(&[&noise(7)]).unwrap()).remove(0);
    let at_4 = plain_distortion(4.0);
    for i in declick_frames(SampleRate::SR_48K).get()..FRAMES {
        assert!((out[i] - at_4[i]).abs() < 1e-6, "frame {i}: clamped at 4");
    }
}

/// An undriven param adds nothing to the plan — no op, no slot, no param
/// port — and connecting and disconnecting a lane is a commit that keeps
/// the unit (the same generation throughout: nothing is rebuilt, so a
/// stateful node's state would survive), with no step reaching the output.
#[test]
fn an_unmodulated_param_adds_nothing_to_the_plan() {
    let node = DistortionNode::<f32>::from(
        DistortionConfig::new(1u16, Waveshape::new(ShapeKind::Tanh)).drive(Drive::new(1.0)),
    );
    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
    let (n, _) = g.add_with_controls(node);
    g.connect_input(0, n, 0).connect_output(n, 0, 0);
    let mut r: Renderer = g
        .renderer(Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(100)),
        ))
        .expect("builds");
    // The lane is in the graph, unconnected, from the start.
    let lane = ControlLaneNode::from(
        UnitLaneConfig::new(UnitParam::Drive, ControlProgram::default())
            .knob(Arc::new(AtomicF64::new(5.0)).into()),
    );
    let controls = r.editor_mut().insert(LANE, "lane", lane).controls;
    r.editor_mut().commit().expect("commits");
    // A steady tone, so a jump in drive is a jump in level.
    let tone = vec![0.25f32; 600];
    let mut out = r.render_input(Planes::new(&[&tone]).unwrap()).remove(0);
    let plan = r.executor().plan().expect("a plan");
    assert!(plan.param_ports().is_empty(), "no param step at all");
    let generation = plan.unit(n).expect("the distortion").generation;

    let at = ParamIn {
        node: n,
        param: UnitParam::Drive.into(),
    };
    let from = EventOutputPort::new(LANE, 0);
    r.editor_mut().connect_param(at, from).unwrap();
    r.editor_mut().commit().expect("connects");
    // The lane has sent its knob already, into nothing: a re-wired lane
    // re-sends on request.
    controls.resync();
    out.extend(r.render_input(Planes::new(&[&tone]).unwrap()).remove(0));
    assert!(r.editor_mut().disconnect_param(at, from));
    r.editor_mut().commit().expect("disconnects");
    out.extend(r.render_input(Planes::new(&[&tone]).unwrap()).remove(0));

    let plan = r.executor().plan().expect("a plan");
    assert_eq!(
        plan.unit(n).expect("the distortion").generation,
        generation,
        "never rebuilt"
    );
    assert!(plan.param_ports().is_empty(), "and nothing left behind");
    // Every frame-to-frame step is bounded by the declick's slope: the drive
    // moves 4 over `DECLICK` along the smootherstep (steepest slope 15/8), and
    // `tanh(0.25 d)` moves at most
    // 0.25 per unit of drive.
    let slope = 0.25 * 4.0 * 1.875 / declick_frames(SampleRate::SR_48K).get() as f32 + 1e-6;
    for (i, w) in out.windows(2).enumerate() {
        assert!(
            (w[1] - w[0]).abs() <= slope,
            "frame {i}: a step of {}",
            w[1] - w[0]
        );
    }
    // The connection was heard, and undone.
    let (base, fed, back) = (out[599], out[1_199], out[1_799]);
    assert!(fed > base + 0.5, "{base} → {fed}");
    assert_eq!(back, base, "back on the base");
}

/// A fork (an export) drives as the live graph does: the port's source is part of the graph
/// value it copies, the lane is upstream of the node it drives (so it is forked too, even when
/// no output reaches it), and the fork's lane is fresh, so it sends its value on its first
/// block. From the fork's first frame: a forked unit's first block is not a change of sources,
/// so nothing fades in.
#[test]
fn a_fork_modulates_as_the_live_graph_does() {
    let node = DistortionNode::<f32>::from(
        DistortionConfig::new(1u16, Waveshape::new(ShapeKind::Tanh)).drive(Drive::new(1.0)),
    );
    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
    let (n, _) = g.add_with_controls(node);
    g.connect_input(0, n, 0).connect_output(n, 0, 0);
    let prepare = Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(100)));
    let (mut editor, _exec) = g.build(prepare).expect("builds");
    let at = ParamIn {
        node: n,
        param: UnitParam::Drive.into(),
    };
    drive(&mut editor, at, Arc::new(AtomicF64::new(3.0)), vec![]);
    let (fed, fexec) = editor
        .fork(tutti_graph::ForkTarget::MainOutput, prepare)
        .expect("forks");
    let mut fork = Renderer::new(fed, fexec);
    let x = noise(7);
    let out = fork
        .render_input(Planes::new(&[&x[..2_000]]).unwrap())
        .remove(0);
    let at_3 = plain_distortion(3.0);
    for i in 0..2_000 {
        assert!(
            (out[i] - at_3[i]).abs() < 1e-6,
            "frame {i}: the fork plays the lane's drive 3"
        );
    }
}

fn unassigned_bus(
    width: impl Into<tutti_buffers::ChannelLayout>,
) -> tutti_buffers::ChannelTopology {
    tutti_buffers::ChannelTopology::unassigned(width.into()).expect("a test width fits a bus")
}

/// `width` unassigned channels sharing the response `ir`.
fn shared_ir_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    width: impl Into<tutti_buffers::ChannelLayout>,
    ir: tutti_buffers::Mono<'_, S>,
    block_size: tutti_units::Samples,
) -> Result<tutti_nodes::ConvolverNode<F>, tutti_nodes::ConvolverError> {
    tutti_nodes::ConvolverConfig::new(
        unassigned_bus(width),
        tutti_nodes::IrLayout::PerChannel,
        std::sync::Arc::new(tutti_nodes::ImpulseResponses::new(&[ir])),
    )
    .map(|config| tutti_nodes::ConvolverNode::from(config.block_size(block_size)))
}
