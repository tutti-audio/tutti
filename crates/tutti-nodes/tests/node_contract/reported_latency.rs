//! A node's declared latency (`Shape::latency`) must be the delay the output
//! actually has.
//!
//! PDC reads nothing but that figure: it delays every *other* path by it. So a
//! figure that is too high (a musical delay reported as latency) drags the
//! rest of the mix late, and a figure that is true of only part of the output
//! (the convolver's wet half) leaves the other part early after
//! compensation. Each test therefore pins the reported number **and** measures
//! the output with an impulse, because the number alone cannot fail on a node
//! whose DSP drifted away from it.

use tutti_buffers::{ChannelLayout, ChannelTopology, MaxBlock, Mono, Planes};
use tutti_dsp::{Inline, Tap, TapSet};
use tutti_graph::GraphBuilder;
use tutti_graph_node::{IntoNode, Node, Prepare};
use tutti_node_contract::{drive, prepared};
use tutti_nodes::testing::Through;
use tutti_nodes::{
    ChannelTimes, CrossoverConfig, CrossoverControls, CrossoverNode, DelayConfig, DelayControls,
    DelayLayout, DelayNode, MaxDelay, ModDelayConfig, ModDelayNode, MultibandBands,
    MultibandCompressorConfig, MultibandCompressorNode, PitchShifterConfig, PitchShifterNode,
};
use tutti_nodes::{
    DecorrelatorConfig, DecorrelatorNode, EarlyReflectionsConfig, EarlyReflectionsNode,
};
use tutti_units::{Feedback, Hz, Mix, Seconds};
use tutti_units::{Gain, Latency, SampleSpan};
use tutti_units::{SampleRate, Samples};

const SR: SampleRate = SampleRate::SR_48K;
/// The block the impulse responses are rendered in.
const BLOCK: usize = 64;

/// Run `node` (prepared here) over `frames` frames of a unit impulse at frame
/// 0 on every input, through `process` in [`BLOCK`]-frame blocks. Returns one
/// `Vec` per output.
pub(crate) fn impulse_response<N: Node>(node: N, frames: usize) -> Vec<Vec<f32>> {
    let mut node = prepared(node, SR, BLOCK);
    let ins = usize::from(node.shape().audio_in().count());
    let mut out: Vec<Vec<f32>> = Vec::new();
    let mut done = 0;
    while done < frames {
        let n = BLOCK.min(frames - done);
        let chunk: Vec<f32> = (done..done + n)
            .map(|i| if i == 0 { 1.0 } else { 0.0 })
            .collect();
        let inputs: Vec<&[f32]> = (0..ins).map(|_| &chunk[..]).collect();
        let block = drive(&mut node, SR, Planes::new(&inputs).unwrap(), &[]);
        out.resize(block.len(), Vec::with_capacity(frames));
        for (ch, b) in out.iter_mut().zip(block) {
            ch.extend(b);
        }
        done += n;
    }
    out
}

/// `node` alone in a graph, blended with its aligned input at `mix` (the graph's
/// `set_mix`, set before the unit is placed so no block ramps in from wet), and
/// run over `frames` frames of a unit impulse at frame 0 on every input. One
/// `Vec` per output.
fn mixed_impulse_response<N: IntoNode>(node: N, frames: usize, mix: Mix) -> Vec<Vec<f32>> {
    let (node, _) = node.into_node();
    let shape = node.shape();
    let mut g = GraphBuilder::new(shape.audio_in(), shape.audio_out());
    let key = g.add(tutti_graph_node::Unforkable(node));
    for c in 0..usize::from(shape.audio_in().count()) {
        g.connect_input(c, key, c);
    }
    for c in 0..usize::from(shape.audio_out().count()) {
        g.connect_output(key, c, c);
    }
    g.mix(key, mix);
    let mut r = g
        .renderer(Prepare::new(SR, MaxBlock::of(Samples::new(BLOCK))))
        .expect("a one-node graph builds");
    let mut chunk = vec![0.0f32; frames];
    chunk[0] = 1.0;
    let ins: Vec<&[f32]> = (0..usize::from(shape.audio_in().count()))
        .map(|_| &chunk[..])
        .collect();
    r.render_input(Planes::new(&ins).unwrap())
}

/// The latency a node declares: one figure for its whole output (a graph
/// node has no per-output latency to get half wrong).
fn declared(node: &dyn Node) -> Latency {
    node.shape().latency
}

/// Frames at which `ch` carries energy.
fn onsets(ch: &[f32]) -> Vec<usize> {
    ch.iter()
        .enumerate()
        .filter(|(_, s)| s.abs() > 1e-4)
        .map(|(i, _)| i)
        .collect()
}

// ---------------------------------------------------------------------------
// An IIR crossover reports zero latency.
// ---------------------------------------------------------------------------

/// The Linkwitz-Riley split is IIR and not linear-phase: it is not delayed,
/// so it declares none, and every band answers an impulse on the impulse's
/// own frame. A low band's first sample is tiny (a 300 Hz low-pass has
/// `b0^4` of order 1e-14) but never zero, so the check is on exactly that;
/// the summed output answers well above zero.
#[test]
fn crossover_and_multiband_report_zero_latency_and_respond_at_frame_0() {
    let xo = CrossoverNode::<f32>::from(
        CrossoverConfig::new(
            ChannelTopology::MONO,
            CrossoverControls::try_from(&[Hz::new(300.0), Hz::new(3_000.0)][..]).unwrap(),
        )
        .unwrap(),
    );
    assert_eq!(declared(&xo), Latency::ZERO);
    for (b, band) in impulse_response(xo, 64).iter().enumerate() {
        assert!(band[0] > 0.0, "band {b} is silent at frame 0");
    }

    let mb = MultibandCompressorNode::<f32>::from(MultibandCompressorConfig::new(
        ChannelTopology::MONO,
        MultibandBands::of(4),
    ));
    assert_eq!(declared(&mb), Latency::ZERO);
    let out = impulse_response(mb, 64);
    assert_eq!(onsets(&out[0]).first(), Some(&0));
    assert!(out[0][0] > 0.1, "the sum answers at frame 0: {}", out[0][0]);
}

// ---------------------------------------------------------------------------
// Early reflections and a decorrelator report zero latency.
// ---------------------------------------------------------------------------

/// The first reflection at 300 frames is the effect, not processing: the node declares 0 and
/// its impulse response is silent until exactly that tap. The decorrelator's first impulse is
/// likewise its sequence, so it declares 0 too.
#[test]
fn early_reflections_and_the_decorrelator_report_zero_latency() {
    let taps = TapSet {
        taps: Inline::from_slice(&[Tap {
            delay: SampleSpan::new(300.0).unwrap(),
            gain: Gain::new(0.5),
            channel: 0,
        }])
        .unwrap(),
    };
    let er = EarlyReflectionsNode::<f32>::from(
        EarlyReflectionsConfig::new(ChannelLayout::MONO, taps).unwrap(),
    );
    assert_eq!(declared(&er), Latency::ZERO);
    let out = impulse_response(er, 512);
    assert_eq!(onsets(&out[0]), vec![300]);

    let dec = DecorrelatorNode::<f32>::from(DecorrelatorConfig::new(ChannelLayout::MONO));
    assert_eq!(declared(&dec), Latency::ZERO);
}

// ---------------------------------------------------------------------------
// A musical delay reports zero latency.
// ---------------------------------------------------------------------------

/// A 500 ms echo is the effect, not processing latency: it must declare 0,
/// and the dry half of the graph's mix at 0.5 must leave at frame 0 to prove
/// that 0 is true.
#[test]
fn delay_line_reports_zero_latency_and_its_dry_path_is_immediate() {
    let node = DelayNode::<f32>::from(
        DelayConfig::new(DelayLayout::new(
            ChannelTopology::MONO,
            MaxDelay::of(Seconds::new(1.0_f64)),
        ))
        .controls(DelayControls {
            time: Seconds::new(0.5_f64),
            feedback: Feedback::new(0.0_f64),
            ..DelayControls::DEFAULT
        }),
    );

    assert_eq!(
        declared(&node),
        Latency::ZERO,
        "a musical delay is not latency"
    );

    let echo = 24_000; // 0.5 s at 48 kHz
    let out = mixed_impulse_response(node, echo + 16, Mix::new(0.5_f64));
    assert_eq!(
        onsets(&out[0]),
        vec![0, echo],
        "dry at frame 0, echo at the delay time — the echo stays an echo"
    );
    assert!((out[0][0] - 0.5).abs() < 1e-6, "dry half is {}", out[0][0]);
}

/// The stereo delay: each channel's dry half leaves at frame 0 and its echo
/// at its own time.
#[test]
fn stereo_delay_line_reports_zero_latency_and_its_dry_path_is_immediate() {
    let layout = DelayLayout::builder(ChannelTopology::STEREO, MaxDelay::of(Seconds::new(1.0_f64)))
        .times(ChannelTimes::try_from(&[Seconds::new(0.5_f64)][..]).unwrap())
        .build()
        .unwrap();
    let node = DelayNode::<f32>::from(DelayConfig::new(layout).controls(DelayControls {
        time: Seconds::new(0.25_f64),
        ..DelayControls::DEFAULT
    }));

    assert_eq!(
        declared(&node),
        Latency::ZERO,
        "a musical delay is not latency"
    );

    let out = mixed_impulse_response(node, 24_016, Mix::new(0.5_f64));
    assert_eq!(
        onsets(&out[0]),
        vec![0, 12_000],
        "left: dry, then 250 ms echo"
    );
    assert_eq!(
        onsets(&out[1]),
        vec![0, 24_000],
        "right: dry, then 500 ms echo"
    );
}

/// Chorus and flanger are one `ModDelayNode`; their base delay is the sound.
#[test]
fn chorus_and_flanger_report_zero_latency_and_their_dry_path_is_immediate() {
    for (name, node) in [
        (
            "chorus",
            ModDelayNode::<f32>::from(ModDelayConfig::chorus(ChannelTopology::STEREO)),
        ),
        (
            "flanger",
            ModDelayNode::<f32>::from(ModDelayConfig::flanger(ChannelTopology::STEREO)),
        ),
    ] {
        assert_eq!(
            declared(&node),
            Latency::ZERO,
            "{name}: base delay is not latency"
        );
        let out = mixed_impulse_response(node, 256, Mix::new(0.5_f64));
        for (c, ch) in out.iter().enumerate() {
            assert!(
                (ch[0] - 0.5).abs() < 1e-6,
                "{name} ch{c}: frame 0 is {}, expected the dry half 0.5",
                ch[0]
            );
        }
    }
}

/// The consequence of a delay reporting latency, measured where it lands:
/// the graph's PDC.
///
/// Three paths from the graph input — one through a 500 ms echo, one through
/// a chorus, one dry — must need no compensation at all: no output pre-rolls
/// and the compiler inserts no delay. Were the echo to declare its delay
/// time, the compiler would delay the dry output by 24 000 samples and the
/// chorus one by 24 000, i.e. PDC would drag the whole rest of the mix half a
/// second late to line up with an echo.
#[test]
fn a_delay_insert_adds_no_compensation_to_the_other_paths() {
    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::from_count(3));
    let echo = DelayNode::<f32>::from(
        DelayConfig::new(DelayLayout::new(
            ChannelTopology::MONO,
            MaxDelay::of(Seconds::new(1.0_f64)),
        ))
        .controls(DelayControls {
            time: Seconds::new(0.5_f64),
            feedback: Feedback::new(0.3_f64),
            ..DelayControls::DEFAULT
        }),
    );
    let (echo, _) = g.add_with_controls(echo);
    g.mix(echo, Mix::new(0.5_f64));
    let (chorus, _) = g.add_with_controls(ModDelayNode::<f32>::from(ModDelayConfig::chorus(
        ChannelTopology::STEREO,
    )));
    let dry = g.add(Through::mono());
    g.connect_input(0, echo, 0)
        .connect_input(0, chorus, 0)
        .connect_input(0, chorus, 1)
        .connect_input(0, dry, 0)
        .connect_output(echo, 0, 0)
        .connect_output(chorus, 0, 1)
        .connect_output(dry, 0, 2);
    let (_editor, exec) = g
        .build(Prepare::new(SR, MaxBlock::of(Samples::new(BLOCK))))
        .expect("the graph builds");
    let plan = exec.plan().expect("committed");
    assert_eq!(
        plan.compensation(),
        &[Samples::new(0); 3],
        "no output pre-rolls"
    );
    assert!(
        plan.audio_delays().is_empty() && plan.event_delays().is_empty(),
        "the compiler spliced a delay"
    );
}

/// A summing bus does not hide the latency of what feeds it.
///
/// The graph's fan-in is the engine's sum: output channel 0 holds two sources,
/// the limiter and a dry pass-through of the input. Were the sum to hide its sources' latency, a
/// lookahead limiter summed with a dry path would read as a zero-latency
/// graph, and an export would pre-roll by nothing. The compiler's PDC aligns
/// each source of the sum: the graph reports the limiter's lookahead, and the
/// dry source is delayed to meet it, so the impulse leaves **once**, at
/// exactly that frame.
#[test]
fn a_limiter_summed_with_a_dry_path_reports_the_limiter_latency() {
    use tutti_buffers::ChannelLayout;
    use tutti_graph::GraphBuilder;
    use tutti_graph_node::Prepare;
    use tutti_nodes::{LimiterConfig, LimiterControls, LimiterNode};
    use tutti_units::Latency;
    use tutti_units::{Db, Samples, Seconds};

    let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::MONO);
    let (lim, _) = g.add_with_controls(LimiterNode::<f32>::from(
        LimiterConfig::new(ChannelTopology::MONO).controls(LimiterControls {
            threshold: Db::new(-1.0),
            ceiling: Db::new(-0.3),
            ..LimiterControls::DEFAULT
        }),
    ));
    g.connect_input(0, lim, 0);
    g.connect_output(lim, 0, 0);
    let dry = g.add(Through::mono());
    g.connect_input(0, dry, 0);
    g.connect_output(dry, 0, 0);
    let mut r = g
        .renderer(Prepare::new(SR, MaxBlock::of(Samples::new(BLOCK))))
        .expect("builds");

    let lookahead = Seconds::new(0.005).to_samples_ceil(SR);
    assert_eq!(
        r.executor().plan().expect("committed").total_latency(),
        Latency::new(lookahead),
        "the graph reports the limiter's lookahead through the bus"
    );
    let mut impulse = vec![0.0f32; 512];
    impulse[0] = 0.25;
    let out = r.render_input(Planes::new(&[&impulse]).unwrap()).remove(0);
    assert_eq!(
        onsets(&out),
        vec![lookahead.get()],
        "the dry path is compensated to meet the limiter"
    );
}

// ---------------------------------------------------------------------------
// The pitch shifter's reported latency is true of the whole output.
// ---------------------------------------------------------------------------

/// At 0 cents the wet path is a pure delay of the reported latency, so at every graph mix the
/// output is one impulse at exactly that latency of amplitude `dry_share + wet_share` = 1: the
/// graph's blend delays the dry by the declared latency and the two land together.
#[test]
fn pitch_shifter_dry_and_wet_leave_together_at_the_reported_latency() {
    for mix in [0.0_f64, 0.5, 1.0] {
        let node = PitchShifterNode::<f32>::from(PitchShifterConfig::new(1u16));
        let latency = declared(&prepared(node.clone(), SR, BLOCK)).samples().get();
        let out = mixed_impulse_response(node, latency + 256, Mix::new(mix));
        // The impulse is 1.0 at the unity COLA sum, to the transforms' rounding; the bound is
        // `4 * 2 log2(2048) eps` of `f32`.
        let bound = 4.0 * 2.0 * 11.0 * f64::from(f32::EPSILON);
        for (i, &y) in out[0].iter().enumerate() {
            let want = if i == latency { 1.0 } else { 0.0 };
            assert!(
                (f64::from(y) - want).abs() < bound,
                "mix {mix}, frame {i}: {y}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The convolver's reported latency is true of the whole output.
// ---------------------------------------------------------------------------
mod convolver {
    use super::*;
    use tutti_nodes::ConvolverNode;

    /// With a unit-impulse IR the wet path is a pure delay of the reported latency.
    /// So at *every* graph mix the output must be one impulse, at exactly that
    /// latency, with amplitude `dry_share + wet_share` = 1 — dry (the input
    /// delayed by the declared latency) and wet land on the same frame.
    #[test]
    fn convolver_dry_and_wet_leave_together_at_the_reported_latency() {
        for mix in [0.0_f64, 0.5, 1.0] {
            let node = mono_node::<f32, _>(Mono::new(&[1.0]), Samples::new(256));

            let latency = node.latency_samples().get();
            assert_eq!(latency, 256);
            assert_eq!(
                declared(&node),
                Latency::new(Samples::new(latency)),
                "mix {mix}"
            );

            let out = mixed_impulse_response(node, latency * 3, Mix::new(mix));
            assert_eq!(
                onsets(&out[0]),
                vec![latency],
                "mix {mix}: one aligned impulse"
            );
            assert!(
                (out[0][latency] - 1.0).abs() < 1e-5,
                "mix {mix}: dry + wet sum to {}, expected 1",
                out[0][latency]
            );
        }
    }

    /// `0.9^k`, alternating in sign: a response of `len` taps whose every tap is distinct.
    fn response(len: usize, sign: f32) -> Vec<f32> {
        (0..len)
            .map(|k| sign.powi(k as i32 + 1) * 0.9_f32.powi(k as i32))
            .collect()
    }

    /// A zero-latency node declares none, and its impulse response is the IR from frame 0:
    /// the head's `64` taps and the levels' remainder both land on their own frames.
    #[test]
    fn a_zero_latency_convolver_declares_none_and_answers_at_frame_zero() {
        use std::sync::Arc;
        use tutti_buffers::{ChannelLayout, ChannelTopology};
        use tutti_dsp::MatrixResponses;
        use tutti_nodes::{
            ConvolverConfig, ConvolverNode, ConvolverPaths, ImpulseResponses, IrLayout,
            MatrixLayout,
        };
        let (a, b) = (response(700, -1.0), response(300, 1.0));
        let (c, d) = (response(90, 1.0), response(1000, -1.0));
        let mono = ConvolverNode::<f32>::from(
            ConvolverConfig::new(
                ConvolverPaths::new(
                    ChannelTopology::MONO,
                    IrLayout::PerChannel,
                    Arc::new(ImpulseResponses::new(&[Mono::new(&a)])),
                )
                .unwrap(),
            )
            .block_size(Samples::new(64))
            .zero_latency(true),
        );
        let stereo = ConvolverNode::<f32>::from(
            ConvolverConfig::new(
                ConvolverPaths::matrix(
                    ChannelTopology::STEREO,
                    MatrixLayout::TrueStereo,
                    Arc::new(
                        MatrixResponses::new(
                            ChannelLayout::STEREO,
                            ChannelLayout::STEREO,
                            &[Mono::new(&a), Mono::new(&c), Mono::new(&b), Mono::new(&d)],
                        )
                        .unwrap(),
                    ),
                )
                .unwrap(),
            )
            .block_size(Samples::new(64))
            .zero_latency(true),
        );
        for node in [&mono, &stereo] {
            assert_eq!(node.latency_samples(), Samples::ZERO);
            assert_eq!(declared(node), Latency::new(Samples::ZERO));
        }
        let near = |got: &[f32], want: &dyn Fn(usize) -> f32| {
            got.iter()
                .enumerate()
                .all(|(k, &g)| (g - want(k)).abs() < 1e-5)
        };
        let at = |v: &[f32], k: usize| v.get(k).copied().unwrap_or(0.0);
        let out = impulse_response(mono, 1000);
        assert!(
            near(&out[0], &|k| at(&a, k)),
            "the mono impulse response is the IR"
        );
        // An impulse on both inputs: each output is the sum of its column's paths.
        let out = impulse_response(stereo, 1100);
        assert!(near(&out[0], &|k| at(&a, k) + at(&b, k)), "left is LL + RL");
        assert!(
            near(&out[1], &|k| at(&c, k) + at(&d, k)),
            "right is LR + RR"
        );
    }

    /// The wide node in all three channel configs, at width 2 and width 6:
    /// each channel's dry input (the graph's aligned input) is delayed by the
    /// same latency as its wet path.
    #[test]
    fn stereo_convolver_dry_and_wet_leave_together_at_the_reported_latency() {
        type Build = fn() -> ConvolverNode<f32>;
        let builds: [(&str, Build); 7] = [
            ("mono", || {
                shared_ir_node::<f32, _>(2u16, Mono::new(&[1.0]), Samples::new(128)).unwrap()
            }),
            ("dual mono", || {
                per_channel_node::<f32, _>(
                    &[Mono::new(&[1.0]), Mono::new(&[1.0])],
                    Samples::new(128),
                )
                .unwrap()
            }),
            ("true stereo", || {
                let one = [1.0_f32];
                true_stereo_node::<f32, _>(
                    Mono::new(&one[..]),
                    Mono::new(&one[..]),
                    Mono::new(&one[..]),
                    Mono::new(&one[..]),
                    Samples::new(128),
                )
            }),
            ("folded", || {
                folded_node::<f32, _>(&[Mono::new(&[1.0]), Mono::new(&[1.0])], Samples::new(128))
                    .unwrap()
            }),
            ("shared x6", || {
                shared_ir_node::<f32, _>(6u16, Mono::new(&[1.0]), Samples::new(128)).unwrap()
            }),
            ("per_channel x6", || {
                per_channel_node::<f32, _>(&[Mono::new(&[1.0_f32]); 6], Samples::new(128)).unwrap()
            }),
            ("folded x6", || {
                folded_node::<f32, _>(&[Mono::new(&[1.0_f32]); 6], Samples::new(128)).unwrap()
            }),
        ];
        for (name, build) in builds {
            for mix in [0.0_f64, 0.5, 1.0] {
                let node = build();
                let latency = node.latency_samples().get();
                assert_eq!(
                    declared(&node),
                    Latency::new(Samples::new(latency)),
                    "{name} mix {mix}"
                );

                let out = mixed_impulse_response(node, latency * 3, Mix::new(mix));
                for (c, ch) in out.iter().enumerate() {
                    assert_eq!(
                        onsets(ch),
                        vec![latency],
                        "{name} mix {mix} ch{c}: dry and wet must share one frame"
                    );
                }
            }
        }
    }

    /// `reset` must clear the convolver's buffered input, or the last take replays
    /// for one latency after a discontinuity. (The dry half is the graph's: its
    /// aligned input is cleared by the graph's own reset.)
    #[test]
    fn convolver_reset_clears_the_buffered_take() {
        let mut node = prepared(
            mono_node::<f32, _>(Mono::new(&[1.0]), Samples::new(64)),
            SR,
            256,
        );

        // Load the convolver with a take, then reset mid-block.
        drive(&mut node, SR, Planes::new(&[&[1.0; 32]]).unwrap(), &[]);
        Node::reset(&mut node);

        let out = drive(&mut node, SR, Planes::new(&[&[0.0; 256]]).unwrap(), &[]);
        let peak = tutti_fixtures::signal::peak(&out[0]);
        assert!(
            peak < 1e-6,
            "reset left {peak} of the previous take in the convolver"
        );
    }

    /// Real processing latency is still compensated, and a musical delay
    /// downstream of it adds nothing on top: convolver → echo on channel 0, the
    /// echo alone on channel 1, dry on channel 2. Only the convolver's block is
    /// latency, so channels 1 and 2 each pre-roll by exactly that block.
    #[test]
    fn a_delay_after_a_convolver_adds_nothing_to_its_compensation() {
        let conv = mono_node::<f32, _>(Mono::new(&[1.0]), Samples::new(256));
        let latency = conv.latency_samples();
        let mut g = GraphBuilder::new(ChannelLayout::MONO, ChannelLayout::from_count(3));
        let (conv, _) = g.add_with_controls(conv);
        let (echo_a, _) = g.add_with_controls(DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(
                ChannelTopology::MONO,
                MaxDelay::of(Seconds::new(1.0_f64)),
            ))
            .controls(DelayControls {
                time: Seconds::new(0.5_f64),
                feedback: Feedback::new(0.0_f64),
                ..DelayControls::DEFAULT
            }),
        ));
        let (echo_b, _) = g.add_with_controls(DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(
                ChannelTopology::MONO,
                MaxDelay::of(Seconds::new(1.0_f64)),
            ))
            .controls(DelayControls {
                time: Seconds::new(0.5_f64),
                feedback: Feedback::new(0.0_f64),
                ..DelayControls::DEFAULT
            }),
        ));
        let dry = g.add(Through::mono());
        g.connect_input(0, conv, 0)
            .connect(conv, 0, echo_a, 0)
            .connect_input(0, echo_b, 0)
            .connect_input(0, dry, 0)
            .connect_output(echo_a, 0, 0)
            .connect_output(echo_b, 0, 1)
            .connect_output(dry, 0, 2);
        let (_editor, exec) = g
            .build(Prepare::new(SR, MaxBlock::of(Samples::new(BLOCK))))
            .expect("the graph builds");
        let plan = exec.plan().expect("committed");
        assert_eq!(plan.total_latency(), Latency::new(latency));
        assert_eq!(plan.compensation(), &[Samples::new(0), latency, latency]);
    }
}

fn unassigned_bus(
    width: impl Into<tutti_buffers::ChannelLayout>,
) -> tutti_buffers::ChannelTopology {
    tutti_buffers::ChannelTopology::unassigned(width.into()).expect("a test width fits a bus")
}

/// A one-channel convolver over `ir`.
fn mono_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    ir: tutti_buffers::Mono<'_, S>,
    block_size: tutti_units::Samples,
) -> tutti_nodes::ConvolverNode<F> {
    tutti_nodes::ConvolverNode::from(
        tutti_nodes::ConvolverConfig::new(
            tutti_nodes::ConvolverPaths::new(
                tutti_buffers::ChannelTopology::MONO,
                tutti_nodes::IrLayout::PerChannel,
                std::sync::Arc::new(tutti_nodes::ImpulseResponses::new(&[ir])),
            )
            .expect("one response on a mono bus"),
        )
        .block_size(block_size),
    )
}

/// `width` unassigned channels sharing the response `ir`.
fn shared_ir_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    width: impl Into<tutti_buffers::ChannelLayout>,
    ir: tutti_buffers::Mono<'_, S>,
    block_size: tutti_units::Samples,
) -> Result<tutti_nodes::ConvolverNode<F>, tutti_nodes::ConvolverError> {
    tutti_nodes::ConvolverPaths::new(
        unassigned_bus(width),
        tutti_nodes::IrLayout::PerChannel,
        std::sync::Arc::new(tutti_nodes::ImpulseResponses::new(&[ir])),
    )
    .map(|paths| {
        tutti_nodes::ConvolverNode::from(
            tutti_nodes::ConvolverConfig::new(paths).block_size(block_size),
        )
    })
}

/// One response per channel, at as many unassigned channels as responses.
fn per_channel_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    irs: &[tutti_buffers::Mono<'_, S>],
    block_size: tutti_units::Samples,
) -> Result<tutti_nodes::ConvolverNode<F>, tutti_nodes::ConvolverError> {
    let width = tutti_buffers::ChannelLayout::try_from(irs.len()).expect("a test width fits");
    tutti_nodes::ConvolverPaths::new(
        unassigned_bus(width),
        tutti_nodes::IrLayout::PerChannel,
        std::sync::Arc::new(tutti_nodes::ImpulseResponses::new(irs)),
    )
    .map(|paths| {
        tutti_nodes::ConvolverNode::from(
            tutti_nodes::ConvolverConfig::new(paths).block_size(block_size),
        )
    })
}

/// Every input folded to mono, then one response per output, at the engine's placement of
/// that many channels.
fn folded_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    irs: &[tutti_buffers::Mono<'_, S>],
    block_size: tutti_units::Samples,
) -> Result<tutti_nodes::ConvolverNode<F>, tutti_nodes::ConvolverError> {
    let width = tutti_buffers::ChannelLayout::try_from(irs.len()).expect("a test width fits");
    let bus = tutti_buffers::ChannelTopology::default_for(width).expect("a test width fits a bus");
    tutti_nodes::ConvolverPaths::new(
        bus,
        tutti_nodes::IrLayout::Folded,
        std::sync::Arc::new(tutti_nodes::ImpulseResponses::new(irs)),
    )
    .map(|paths| {
        tutti_nodes::ConvolverNode::from(
            tutti_nodes::ConvolverConfig::new(paths).block_size(block_size),
        )
    })
}

/// True stereo from `[LL, LR, RL, RR]`.
fn true_stereo_node<F: tutti_dsp::FftFloat + tutti_dsp::Lerp, S: tutti_buffers::Sample>(
    ll: tutti_buffers::Mono<'_, S>,
    lr: tutti_buffers::Mono<'_, S>,
    rl: tutti_buffers::Mono<'_, S>,
    rr: tutti_buffers::Mono<'_, S>,
    block_size: tutti_units::Samples,
) -> tutti_nodes::ConvolverNode<F> {
    tutti_nodes::ConvolverNode::from(
        tutti_nodes::ConvolverConfig::new(
            tutti_nodes::ConvolverPaths::matrix(
                tutti_buffers::ChannelTopology::STEREO,
                tutti_nodes::MatrixLayout::TrueStereo,
                std::sync::Arc::new(
                    tutti_dsp::MatrixResponses::new(
                        tutti_buffers::ChannelLayout::STEREO,
                        tutti_buffers::ChannelLayout::STEREO,
                        &[ll, lr, rl, rr],
                    )
                    .expect("four responses"),
                ),
            )
            .expect("four responses on a stereo pair"),
        )
        .block_size(block_size),
    )
}
