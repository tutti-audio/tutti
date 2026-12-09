//! Every forkable node in this crate forks to a **snapshot** of its controls:
//! no live control move reaches the fork. One row per node, one control per
//! cell the node reads; `tutti_node_contract::IsolateRow` runs each control
//! through fork → render → move live → render again (must be unchanged) → fork
//! again → render (must differ, so the control is audible and the row can
//! fail). A node's fork is `fork_fresh` (`tutti_graph_node::param_parts`), so every
//! cell a control writes is checked — addressed by its `ParamSet` or not (a
//! gate's hold) — with the fork taken as the graph takes
//! it.
//!
//! Units with no live cell are not rows — there is nothing to move:
//! `EarlyReflectionsNode` and `DecorrelatorNode` (their taps are fixed at construction),
//! `AutomationLaneNode` (its `Arc<dyn Curve>`
//! is read-only, or frozen by its fork when it is not — its own unit test
//! `a_fork_freezes_a_live_curve`) and the `testing` stimulus nodes.

use std::sync::Arc;
use tutti_buffers::Mono;
use tutti_buffers::{AmbisonicOrder, ChannelLayout, ChannelTopology};
use tutti_buffers::{Interleaved, Wave};
use tutti_dsp::CombDelay;
use tutti_dsp::HarmonicNormalization;
use tutti_dsp::Wavetable;
use tutti_dsp::{
    Algorithm, FmPatch, Operator, OperatorCount, OperatorFrequency, OperatorSpec, Partial,
    Partials, Route,
};
use tutti_graph_node::ParamNode;
use tutti_node_contract::IsolateRow;
use tutti_nodes::{AdditiveConfig, AdditiveNode, FmConfig, FmNode};
use tutti_nodes::{
    AmbisonicEncoderConfig, AmbisonicEncoderNode, AmbisonicRotatorConfig, AmbisonicRotatorNode,
    AutoPanConfig, AutoPanNode, BrickwallLimiterConfig, BrickwallLimiterNode, BusStripConfig,
    BusStripNode, ChannelTimes, CombFilterConfig, CombFilterNode, CombForm, CompressorConfig,
    CompressorControls, CompressorNode, ConvolverNode, DelayConfig, DelayControls, DelayLayout,
    DelayNode, DiodeClipperConfig, DiodeClipperNode, DistanceConfig, DistanceNode,
    DistortionConfig, DistortionNode, DynamicEqConfig, DynamicEqNode, EqBandConfig, EqBandNode,
    FrequencyShifterConfig, FrequencyShifterNode, GateConfig, GateControls, GateNode,
    HysteresisConfig, HysteresisNode, KeySource, LadderFilterConfig, LadderFilterNode, LadderType,
    LfoConfig, LfoNode, LfoShape, LimiterConfig, LimiterControls, LimiterNode, MaxDelay,
    ModDelayConfig, ModDelayNode, PhaserConfig, PhaserControls, PhaserNode, PitchShifterConfig,
    PitchShifterNode, RingModConfig, RingModNode, ShapeKind, ShimmerConfig, ShimmerNode, Stages,
    Stagger, SvfFilterConfig, SvfFilterNode, SvfType, TremoloConfig, TremoloNode, TubeStageConfig,
    TubeStageNode, Waveshape, WavetableConfig, WavetableNode,
};
use tutti_nodes::{
    BellFilterConfig, BellFilterNode, BitCrusherConfig, BitCrusherNode, ButterworthOrder,
    CutAlignment, CutFilterConfig, CutFilterNode, CutResponse, DcBlockerConfig, DcBlockerNode,
    EnvelopeFilterConfig, EnvelopeFilterNode, LevellerConfig, LevellerNode, TransientShaperConfig,
    TransientShaperNode,
};
use tutti_nodes::{GranularConfig, GranularNode, GranularSource};
use tutti_nodes::{
    GraphicBands, GraphicEqConfig, GraphicEqNode, PlateReverbConfig, PlateReverbNode,
    SpringReverbConfig, SpringReverbNode, StereoWidthConfig, StereoWidthNode, TiltFilterConfig,
    TiltFilterNode,
};
use tutti_nodes::{
    KarplusStrongConfig, KarplusStrongNode, WaveguideStringConfig, WaveguideStringNode,
};
use tutti_nodes::{ModalBankConfig, ModalBankNode, Mode, Modes};
use tutti_units::{
    Amplitude, Bipolar, Cents, CompressionRatio, Db, Drive, Feedback, FrequencyRatio, Gain, Hz,
    Metres, Normalized, Q, Resonance, SampleRate, Samples, Seconds, Semitones, StereoWidth,
    UnitAddr, UnitParam,
};

fn compressor() {
    IsolateRow::new("CompressorNode (stereo)", || {
        CompressorNode::<f32>::from(
            CompressorConfig::new(ChannelTopology::STEREO)
                .key(KeySource::Sidechain)
                .controls(CompressorControls {
                    threshold: Db::new(-20.0),
                    knee: Db::new(3.0),
                    ratio: CompressionRatio::new(4.0),
                    attack: Seconds::new(0.005),
                    release: Seconds::new(0.05),
                    makeup: Db::new(2.0),
                    ..CompressorControls::DEFAULT
                }),
        )
    })
    .control("threshold", |c| {
        assert_eq!(c.param_set().set(UnitParam::Threshold, -30.0), Ok(()));
    })
    .control("ratio", |c| {
        assert_eq!(c.param_set().set(UnitParam::Ratio, 10.0), Ok(()));
    })
    .control("attack", |c| {
        assert_eq!(c.param_set().set(UnitParam::Attack, 0.02), Ok(()));
    })
    .control("release", |c| {
        assert_eq!(c.param_set().set(UnitParam::Release, 0.2), Ok(()));
    })
    .control("makeup", |c| {
        assert_eq!(c.param_set().set(UnitParam::GainDb, 6.0), Ok(()));
    })
    .control("knee", |c| {
        assert_eq!(c.param_set().set(UnitParam::Knee, 9.0), Ok(()));
    })
    .check();
}

fn gate() {
    IsolateRow::new("GateNode (stereo)", || {
        GateNode::<f32>::from(
            GateConfig::new(ChannelTopology::STEREO)
                .key(KeySource::Sidechain)
                .controls(GateControls {
                    threshold: Db::new(-15.0),
                    attack: Seconds::new(0.001),
                    hold: Seconds::new(0.005),
                    release: Seconds::new(0.02),
                    range: Db::new(-40.0),
                    ..GateControls::DEFAULT
                }),
        )
    })
    .control("threshold", |g| {
        assert_eq!(g.param_set().set(UnitParam::Threshold, -35.0), Ok(()));
    })
    .control("attack", |g| {
        assert_eq!(g.param_set().set(UnitParam::Attack, 0.01), Ok(()));
    })
    .control("hold", |g| {
        assert_eq!(g.param_set().set(UnitParam::Hold, 0.05), Ok(()));
    })
    .control("release", |g| {
        assert_eq!(g.param_set().set(UnitParam::Release, 0.1), Ok(()));
    })
    .control("range", |g| {
        assert_eq!(g.param_set().set(UnitParam::Range, -10.0), Ok(()));
    })
    .check();
}

fn limiter() {
    IsolateRow::new("LimiterNode (stereo)", || {
        LimiterNode::<f32>::from(LimiterConfig::new(ChannelTopology::STEREO).controls(
            LimiterControls {
                threshold: Db::new(-6.0),
                ceiling: Db::new(-3.0),
                ..LimiterControls::DEFAULT
            },
        ))
    })
    .control("threshold", |l| {
        assert_eq!(l.param_set().set(UnitParam::Threshold, -12.0), Ok(()));
    })
    .control("ceiling", |l| {
        assert_eq!(l.param_set().set(UnitParam::Ceiling, -9.0), Ok(()));
    })
    .control("release", |l| {
        assert_eq!(l.param_set().set(UnitParam::Release, 0.3), Ok(()));
    })
    .check();
}

fn brickwall_limiter() {
    IsolateRow::new("BrickwallLimiterNode (stereo)", || {
        BrickwallLimiterNode::<f32>::from(BrickwallLimiterConfig::new(
            ChannelTopology::STEREO,
            Db::new(-3.0),
        ))
    })
    .control("ceiling", |l| {
        assert_eq!(l.param_set().set(UnitParam::Ceiling, -9.0), Ok(()));
    })
    .check();
}

fn delay_line() {
    IsolateRow::new("DelayNode (stereo, ping-pong)", || {
        let layout = DelayLayout::builder(ChannelTopology::STEREO, MaxDelay::of(Seconds::new(1.0)))
            .times(ChannelTimes::try_from(&[Seconds::new(0.07)][..]).unwrap())
            .build()
            .unwrap();
        DelayNode::<f32>::from(DelayConfig::new(layout).controls(DelayControls {
            sync: tutti_units::DelaySync::Free,
            time: Seconds::new(0.05),
            feedback: Feedback::new(0.5_f64),
            cross_feedback: Feedback::new(0.3_f64),
        }))
    })
    .control("delay time", |d| {
        assert_eq!(d.param_set().set(UnitParam::DelayTime, 0.08), Ok(()));
    })
    .control("feedback", |d| {
        assert_eq!(d.param_set().set(UnitParam::Feedback, 0.1), Ok(()));
    })
    .control("cross feedback", |d| {
        assert_eq!(d.param_set().set(UnitParam::CrossFeedback, 0.0), Ok(()));
    })
    .check();
}

fn diode_clipper() {
    IsolateRow::new("DiodeClipperNode (stereo)", || {
        DiodeClipperNode::<f32>::from(DiodeClipperConfig::new(ChannelLayout::STEREO))
    })
    .control("cutoff", |d| {
        assert_eq!(d.param_set().set(UnitParam::Cutoff, 900.0), Ok(()))
    })
    .control("drive", |d| {
        assert_eq!(d.param_set().set(UnitParam::GainDb, 30.0), Ok(()))
    })
    .check();
}

fn hysteresis() {
    IsolateRow::new("HysteresisNode (stereo)", || {
        HysteresisNode::<f32>::from(HysteresisConfig::new(ChannelLayout::STEREO))
    })
    .control("drive", |d| {
        assert_eq!(d.param_set().set(UnitParam::GainDb, 6.0), Ok(()))
    })
    .check();
}

fn distortion() {
    IsolateRow::new("DistortionNode (stereo)", || {
        DistortionNode::<f32>::from(
            DistortionConfig::new(ChannelLayout::STEREO, Waveshape::new(ShapeKind::Tanh))
                .drive(Drive::new(2.0)),
        )
    })
    .control("drive", |d| {
        assert_eq!(d.param_set().set(UnitParam::Drive, 8.0), Ok(()))
    })
    .check();
}

fn bit_crusher() {
    IsolateRow::new("BitCrusherNode (stereo)", || {
        BitCrusherNode::<f32>::from(BitCrusherConfig::new(ChannelLayout::STEREO))
    })
    .control("bits", |b| {
        assert_eq!(b.param_set().set(UnitParam::BitDepth, 3.0), Ok(()))
    })
    .control("hold", |b| {
        assert_eq!(b.param_set().set(UnitParam::HoldFactor, 5.0), Ok(()))
    })
    .check();
}

fn stereo_width() {
    IsolateRow::new("StereoWidthNode", || {
        StereoWidthNode::<f32>::from(StereoWidthConfig::new().width(StereoWidth::new(1.5)))
    })
    .control("width", |w| {
        assert_eq!(w.param_set().set(UnitParam::StereoWidth, 0.25), Ok(()))
    })
    .check();
}

fn tremolo() {
    IsolateRow::new("TremoloNode (stereo)", || {
        TremoloNode::from(TremoloConfig::new(ChannelLayout::STEREO))
    })
    .control("rate", |t| {
        assert_eq!(t.param_set().set(UnitParam::Rate, 40.0), Ok(()))
    })
    .control("depth", |t| {
        assert_eq!(t.param_set().set(UnitParam::Depth, 1.0), Ok(()))
    })
    .check();
}

fn dc_blocker() {
    IsolateRow::new("DcBlockerNode (stereo)", || {
        DcBlockerNode::<f32>::from(DcBlockerConfig::new(ChannelLayout::STEREO))
    })
    .control("corner", |d| {
        assert_eq!(d.param_set().set(UnitParam::Cutoff, 80.0), Ok(()))
    })
    .check();
}

fn bell_filter() {
    IsolateRow::new("BellFilterNode (stereo)", || {
        BellFilterNode::from(BellFilterConfig::new(
            ChannelLayout::STEREO,
            Hz::new(2_000.0),
            Q::new(2.0),
            Db::new(6.0),
        ))
    })
    .control("gain", |d| {
        assert_eq!(d.param_set().set(UnitParam::GainDb, -9.0), Ok(()))
    })
    .check();
}

fn tilt_filter() {
    IsolateRow::new("TiltFilterNode (stereo)", || {
        TiltFilterNode::from(TiltFilterConfig::new(
            ChannelLayout::STEREO,
            Hz::new(1_000.0),
            Db::new(6.0),
        ))
    })
    .control("gain", |d| {
        assert_eq!(d.param_set().set(UnitParam::GainDb, -9.0), Ok(()))
    })
    .check();
}

fn graphic_eq() {
    IsolateRow::new("GraphicEqNode (stereo, octave)", || {
        let node = GraphicEqNode::from(GraphicEqConfig::new(
            ChannelTopology::STEREO,
            GraphicBands::Octave,
        ));
        assert_eq!(
            node.param_set()
                .set(UnitAddr::new(UnitParam::GainDb, 4), 6.0),
            Ok(())
        );
        node
    })
    .control("band gain", |d| {
        assert_eq!(
            d.param_set().set(UnitAddr::new(UnitParam::GainDb, 4), -9.0),
            Ok(())
        )
    })
    .check();
}

fn dynamic_eq() {
    IsolateRow::new("DynamicEqNode<f32> (stereo, side-chain)", || {
        DynamicEqNode::<f32>::from(
            DynamicEqConfig::de_esser(ChannelLayout::STEREO, Hz::new(6_000.0))
                .key(KeySource::Sidechain),
        )
    })
    .control("threshold", |d| {
        assert_eq!(d.param_set().set(UnitParam::Threshold, -40.0), Ok(()))
    })
    .control("centre", |d| {
        assert_eq!(d.param_set().set(UnitParam::Cutoff, 3_000.0), Ok(()))
    })
    .check();
}

fn cut_filter() {
    IsolateRow::new("CutFilterNode (stereo)", || {
        CutFilterNode::from(CutFilterConfig::new(
            ChannelLayout::STEREO,
            CutResponse::HighPass,
            CutAlignment::Butterworth(ButterworthOrder::of(6)),
        ))
    })
    .control("cutoff", |d| {
        assert_eq!(d.param_set().set(UnitParam::Cutoff, 400.0), Ok(()))
    })
    .check();
}

fn envelope_filter() {
    IsolateRow::new("EnvelopeFilterNode<f32> (stereo)", || {
        EnvelopeFilterNode::<f32>::from(
            EnvelopeFilterConfig::new(ChannelLayout::STEREO, Hz::new(500.0), SvfType::LowPass)
                .depth(Semitones::new(24.0)),
        )
    })
    .control("base", |d| {
        assert_eq!(d.param_set().set(UnitParam::Cutoff, 900.0), Ok(()))
    })
    .control("q", |d| {
        assert_eq!(d.param_set().set(UnitParam::Q, 3.0), Ok(()))
    })
    .control("depth", |d| {
        assert_eq!(d.param_set().set(UnitParam::Semitones, 12.0), Ok(()))
    })
    .check();
}

fn transient_shaper() {
    IsolateRow::new("TransientShaperNode<f32> (stereo)", || {
        TransientShaperNode::<f32>::from(
            TransientShaperConfig::new(ChannelLayout::STEREO)
                .attack(Db::new(6.0))
                .sustain(Db::new(-3.0)),
        )
    })
    .control("attack", |d| {
        assert_eq!(
            d.param_set().set(UnitAddr::new(UnitParam::GainDb, 0), 12.0),
            Ok(())
        )
    })
    .control("sustain", |d| {
        assert_eq!(
            d.param_set().set(UnitAddr::new(UnitParam::GainDb, 1), 9.0),
            Ok(())
        )
    })
    .check();
}

/// A leveller at `target` with a 40 dB cut and a 9 dB boost, 50 ms times and no gate. The window
/// reads from its first 100 ms hop, so each row renders long enough for the gain to move.
fn leveller_at(target: f64) -> LevellerNode<f32> {
    LevellerNode::<f32>::from(
        LevellerConfig::new(ChannelTopology::STEREO)
            .unwrap()
            .target(Db::new(target))
            .max_boost(Db::new(9.0))
            .max_cut(Db::new(40.0))
            .gate(Db::new(-100.0))
            .attack(Seconds::new(0.05))
            .release(Seconds::new(0.05)),
    )
}

/// The stimulus is loud, so a target of -20 LUFS cuts: the target, the cut and both times show.
fn leveller_cutting() {
    IsolateRow::new("LevellerNode<f32> (stereo, cutting)", || leveller_at(-20.0))
        .frames(65_536)
        .control("target", |d| {
            assert_eq!(
                d.param_set()
                    .set(UnitAddr::new(UnitParam::Threshold, 0), -30.0),
                Ok(())
            )
        })
        .control("max cut", |d| {
            assert_eq!(
                d.param_set().set(UnitAddr::new(UnitParam::Range, 1), 3.0),
                Ok(())
            )
        })
        .control("attack", |d| {
            assert_eq!(d.param_set().set(UnitParam::Attack, 0.01), Ok(()))
        })
        .control("release", |d| {
            assert_eq!(d.param_set().set(UnitParam::Release, 0.01), Ok(()))
        })
        .check();
}

/// A target of 0 LUFS is above the stimulus, so the gain rises: the boost and the gate show
/// (a gate at 0 LUFS holds the gain).
fn leveller_boosting() {
    IsolateRow::new("LevellerNode<f32> (stereo, boosting)", || leveller_at(0.0))
        .frames(65_536)
        .control("max boost", |d| {
            assert_eq!(
                d.param_set().set(UnitAddr::new(UnitParam::Range, 0), 3.0),
                Ok(())
            )
        })
        .control("gate", |d| {
            assert_eq!(
                d.param_set()
                    .set(UnitAddr::new(UnitParam::Threshold, 1), 0.0),
                Ok(())
            )
        })
        .check();
}

fn auto_pan() {
    IsolateRow::new("AutoPanNode", || {
        AutoPanNode::from(AutoPanConfig::new().depth(Bipolar::of(0.2)))
    })
    .control("rate", |p| {
        assert_eq!(p.param_set().set(UnitParam::Rate, 40.0), Ok(()))
    })
    .control("depth", |p| {
        assert_eq!(p.param_set().set(UnitParam::Depth, 1.0), Ok(()))
    })
    .check();
}

fn ambisonic_encoder() {
    IsolateRow::new("AmbisonicEncoderNode", || {
        AmbisonicEncoderNode::<f32>::from(AmbisonicEncoderConfig::new(
            AmbisonicOrder::MAX,
            HarmonicNormalization::Sn3d,
        ))
    })
    .control("azimuth", |p| {
        assert_eq!(p.param_set().set(UnitParam::Azimuth, 70.0), Ok(()))
    })
    .control("elevation", |p| {
        assert_eq!(p.param_set().set(UnitParam::Elevation, 40.0), Ok(()))
    })
    .check();
}

fn ambisonic_rotator() {
    IsolateRow::new("AmbisonicRotatorNode", || {
        AmbisonicRotatorNode::<f32>::from(AmbisonicRotatorConfig::new(
            AmbisonicOrder::MAX,
            HarmonicNormalization::Sn3d,
        ))
    })
    .control("azimuth", |p| {
        assert_eq!(p.param_set().set(UnitParam::Azimuth, 70.0), Ok(()))
    })
    .control("elevation", |p| {
        assert_eq!(p.param_set().set(UnitParam::Elevation, 40.0), Ok(()))
    })
    .check();
}

fn comb_filter() {
    for form in [CombForm::Feedforward, CombForm::Feedback] {
        IsolateRow::new("CombFilterNode (stereo)", move || {
            CombFilterNode::from(CombFilterConfig::new(
                ChannelLayout::STEREO,
                form,
                CombDelay::of(Seconds::new(0.004)),
            ))
        })
        .control("coefficient", |r| {
            assert_eq!(r.param_set().set(UnitParam::Feedback, 0.8), Ok(()))
        })
        .check();
    }
}

fn karplus_strong() {
    IsolateRow::new("KarplusStrongNode (stereo)", || {
        KarplusStrongNode::from(KarplusStrongConfig::new(ChannelLayout::STEREO))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 330.0), Ok(()))
    })
    .control("decay", |r| {
        assert_eq!(r.param_set().set(UnitParam::Decay, 0.3), Ok(()))
    })
    .check();
}

fn waveguide_string() {
    IsolateRow::new("WaveguideStringNode (stereo)", || {
        WaveguideStringNode::from(WaveguideStringConfig::new(ChannelLayout::STEREO))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 330.0), Ok(()))
    })
    .control("decay", |r| {
        assert_eq!(r.param_set().set(UnitParam::Decay, 0.3), Ok(()))
    })
    .check();
}

fn modal_bank() {
    let modes = [(440.0, 0.4), (1_130.0, 0.2)].map(|(f, t)| Mode {
        frequency: Hz::new(f),
        decay: Seconds::new(t),
        gain: Gain::new(1.0),
    });
    IsolateRow::new("ModalBankNode (stereo)", move || {
        ModalBankNode::from(ModalBankConfig::new(
            ChannelLayout::STEREO,
            Modes::try_from(&modes[..]).unwrap(),
        ))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 660.0), Ok(()))
    })
    .control("decay", |r| {
        assert_eq!(r.param_set().set(UnitParam::Decay, 0.1), Ok(()))
    })
    .check();
}

fn frequency_shifter() {
    IsolateRow::new("FrequencyShifterNode (stereo)", || {
        FrequencyShifterNode::from(
            FrequencyShifterConfig::new(ChannelLayout::STEREO).shift(Hz::new(200.0)),
        )
    })
    .control("shift", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, -90.0), Ok(()))
    })
    .check();
}

fn pitch_shifter() {
    IsolateRow::new("PitchShifterNode (stereo)", || {
        PitchShifterNode::<f32>::from(
            PitchShifterConfig::new(ChannelLayout::STEREO).pitch(Cents::new(200.0)),
        )
    })
    .control("pitch", |r| {
        assert_eq!(r.param_set().set(UnitParam::Pitch, -900.0), Ok(()))
    })
    .check();
}

fn distance() {
    IsolateRow::new("DistanceNode (stereo)", || {
        DistanceNode::<f32>::from(
            DistanceConfig::new(ChannelLayout::STEREO, Metres::of(50.0))
                .air_absorption(Hz::new(8000.0))
                .distance(Metres::of(2.0)),
        )
    })
    .control("distance", |r| {
        assert_eq!(r.param_set().set(UnitParam::Distance, 30.0), Ok(()))
    })
    .check();
}

fn fm() {
    let operator = Operator::of(0);
    let route = Route {
        modulator: operator,
        target: operator,
    };
    let algorithm =
        Algorithm::try_from((OperatorCount::of(1), &[route][..], &[operator][..])).unwrap();
    let ratio = OperatorFrequency::Ratio(FrequencyRatio::UNISON);
    let patch = FmPatch::new(algorithm).operators(&[OperatorSpec::new(ratio)]);
    IsolateRow::new("FmNode", move || {
        FmNode::<f32>::from(FmConfig::new(patch).frequency(Hz::new(300.0)))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 900.0), Ok(()))
    })
    .control("level", |r| {
        assert_eq!(r.param_set().set(UnitParam::Volume, 0.5), Ok(()))
    })
    .control("feedback", |r| {
        assert_eq!(
            r.param_set().set(UnitAddr::new(UnitParam::Index, 1), 1.5),
            Ok(())
        )
    })
    .check();
}

fn additive() {
    let partial = |ratio: f64, amplitude: f64| {
        Partial::new(
            FrequencyRatio::new(ratio).unwrap(),
            Amplitude::new(amplitude),
        )
    };
    let partials = Partials::try_from(&[partial(1.0, 0.5), partial(2.5, 0.25)][..]).unwrap();
    IsolateRow::new("AdditiveNode", move || {
        AdditiveNode::<f32>::from(AdditiveConfig::new(partials.clone()).frequency(Hz::new(300.0)))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 900.0), Ok(()))
    })
    .control("level", |r| {
        assert_eq!(r.param_set().set(UnitParam::Volume, 0.5), Ok(()))
    })
    .check();
}

fn granular() {
    IsolateRow::new("GranularNode (stereo)", || {
        let mut wave = Wave::<f32>::new(2, SampleRate::SR_48K);
        let frames: Vec<f32> = (0..2 * 4_800).map(|i| (i as f32 * 0.05).sin()).collect();
        wave.append(Interleaved::new(&frames, ChannelLayout::STEREO).unwrap())
            .unwrap();
        GranularNode::<f32>::from(
            GranularConfig::new(
                GranularSource::new(ChannelLayout::STEREO, Arc::new(wave)).unwrap(),
            )
            .density(Hz::new(80.0))
            .jitter([Normalized::of(0.2), Normalized::of(0.3)])
            .seed(5),
        )
    })
    .control("density", |r| {
        assert_eq!(r.param_set().set(UnitParam::Rate, 300.0), Ok(()))
    })
    .check();
}

fn shimmer() {
    IsolateRow::new("ShimmerNode", || {
        ShimmerNode::<f32>::from(
            ShimmerConfig::new()
                .pitch(Cents::new(1200.0))
                .send(Feedback::new_clamped(0.6)),
        )
    })
    .control("pitch", |r| {
        assert_eq!(r.param_set().set(UnitParam::Pitch, 700.0), Ok(()))
    })
    .control("send", |r| {
        assert_eq!(r.param_set().set(UnitParam::Feedback, 0.2), Ok(()))
    })
    .check();
}

fn ring_mod() {
    IsolateRow::new("RingModNode (stereo)", || {
        RingModNode::from(RingModConfig::new(ChannelLayout::STEREO))
    })
    .control("frequency", |r| {
        assert_eq!(r.param_set().set(UnitParam::Frequency, 900.0), Ok(()))
    })
    .check();
}

fn wavetable() {
    let one: Vec<f32> = (0..64).map(|i| (i as f32 / 64.0) * 2.0 - 1.0).collect();
    let two: Vec<f32> = (0..64).map(|i| 1.0 - (i as f32 / 64.0) * 2.0).collect();
    let table = Wavetable::new(&[Mono::new(&one), Mono::new(&two)]).expect("two frames");
    IsolateRow::new("WavetableNode (two frames, 3 channels)", move || {
        WavetableNode::<f32>::from(
            WavetableConfig::new(ChannelLayout::from(3u16), std::sync::Arc::clone(&table))
                .frequency(Hz::new(300.0))
                .level(Amplitude::new(0.8)),
        )
    })
    .control("frequency", |w| {
        assert_eq!(
            ParamNode::<f32>::param_set(w).set(UnitParam::Frequency, 700.0),
            Ok(())
        )
    })
    .control("level", |w| {
        assert_eq!(
            ParamNode::<f32>::param_set(w).set(UnitParam::Volume, 0.2),
            Ok(())
        )
    })
    .control("position", |w| {
        assert_eq!(
            ParamNode::<f32>::param_set(w).set(UnitParam::Position, 1.0),
            Ok(())
        )
    })
    .check();
}

fn lfo() {
    IsolateRow::new("LfoNode (sine, 3 Hz)", || {
        LfoNode::from(
            LfoConfig::new(LfoShape::Sine)
                .rate(Hz::new(3.0))
                .depth(Bipolar::clamped(0.8)),
        )
    })
    .control("rate", |l| {
        assert_eq!(
            ParamNode::<f32>::param_set(l).set(UnitParam::Rate, 5.0),
            Ok(())
        )
    })
    .control("depth", |l| {
        assert_eq!(
            ParamNode::<f32>::param_set(l).set(UnitParam::Depth, 0.3),
            Ok(())
        )
    })
    .check();
}

fn chorus() {
    IsolateRow::new("ModDelayNode (stereo chorus)", || {
        ModDelayNode::<f32>::from(ModDelayConfig::chorus(ChannelTopology::STEREO))
    })
    .control("rate", |c| {
        assert_eq!(c.param_set().set(UnitParam::Rate, 3.0), Ok(()))
    })
    .control("depth", |c| {
        assert_eq!(c.param_set().set(UnitParam::Depth, 0.001), Ok(()))
    })
    .control("feedback", |c| {
        assert_eq!(c.param_set().set(UnitParam::Feedback, 0.6), Ok(()));
    })
    .check();
}

fn phaser() {
    IsolateRow::new("PhaserNode (stereo, 4 stages)", || {
        PhaserNode::<f32>::from(
            PhaserConfig::new(ChannelTopology::STEREO, Stages::of(4), Stagger::NONE)
                .unwrap()
                .controls(PhaserControls {
                    feedback: Feedback::new(0.3_f64),
                    ..PhaserControls::DEFAULT
                }),
        )
    })
    .control("rate", |p| {
        assert_eq!(p.param_set().set(UnitParam::Rate, 3.0), Ok(()))
    })
    .control("depth", |p| {
        assert_eq!(p.param_set().set(UnitParam::Depth, 0.2), Ok(()))
    })
    .control("feedback", |p| {
        assert_eq!(p.param_set().set(UnitParam::Feedback, 0.7), Ok(()));
    })
    .check();
}

fn plate_reverb() {
    IsolateRow::new("PlateReverbNode", || {
        PlateReverbNode::<f32>::from(PlateReverbConfig::new().decay(Seconds::new(1.0)))
    })
    .control("decay", |p| {
        assert_eq!(p.param_set().set(UnitParam::Decay, 6.0), Ok(()))
    })
    .control("damping", |p| {
        assert_eq!(p.param_set().set(UnitParam::Damping, 0.8), Ok(()))
    })
    .control("predelay", |p| {
        assert_eq!(p.param_set().set(UnitParam::DelayTime, 0.01), Ok(()))
    })
    .control("bandwidth", |p| {
        assert_eq!(p.param_set().set(UnitParam::Cutoff, 500.0), Ok(()))
    })
    .control("modulation", |p| {
        assert_eq!(p.param_set().set(UnitParam::Depth, 1.0), Ok(()))
    })
    .control("diffusion", |p| {
        assert_eq!(p.param_set().set(UnitParam::Diffusion, 0.2), Ok(()))
    })
    .check();
}

fn spring_reverb() {
    IsolateRow::new("SpringReverbNode", || {
        SpringReverbNode::<f32>::from(
            SpringReverbConfig::new(ChannelLayout::STEREO).decay(Seconds::new(1.0)),
        )
    })
    .control("decay", |p| {
        assert_eq!(p.param_set().set(UnitParam::Decay, 4.0), Ok(()))
    })
    .control("tone", |p| {
        assert_eq!(p.param_set().set(UnitParam::Cutoff, 500.0), Ok(()))
    })
    .control("dispersion", |p| {
        assert_eq!(p.param_set().set(UnitParam::Diffusion, 0.2), Ok(()))
    })
    .check();
}

fn ladder() {
    IsolateRow::new("LadderFilterNode (LP12)", || {
        LadderFilterNode::<f32>::from(
            LadderFilterConfig::new(ChannelLayout::MONO, LadderType::LP12)
                .freq(Hz::new(1_000.0))
                .res(Resonance::new_clamped(0.3)),
        )
    })
    .control("cutoff", |l| {
        assert_eq!(l.param_set().set(UnitParam::Cutoff, 3_000.0), Ok(()));
    })
    .control("resonance", |l| {
        assert_eq!(l.param_set().set(UnitParam::Q, 0.8), Ok(()));
    })
    .control("drive", |l| {
        assert_eq!(l.param_set().set(UnitParam::Drive, 4.0), Ok(()));
    })
    .check();
}

/// The SVF and the EQ band are graph nodes: their fork is
/// `tutti_graph_node::param_parts`', from the values set through their
/// `ParamSet`, and `assert_param_fork` is its snapshot check (their own
/// unit tests run it).
fn svf() {
    tutti_node_contract::assert_param_fork(SvfFilterNode::<f32>::from(
        SvfFilterConfig::new(ChannelLayout::MONO, SvfType::Bell)
            .freq(Hz::new(1_000.0))
            .q(Q::new(0.7))
            .gain(Db::new(6.0)),
    ));
}

fn eq_band() {
    tutti_node_contract::assert_param_fork(EqBandNode::<f32>::from(
        EqBandConfig::new(SvfType::Bell)
            .freq(Hz::new(1_000.0))
            .q(Q::new(0.7))
            .gain(Db::new(6.0)),
    ));
}

fn bus_strip() {
    IsolateRow::new("BusStripNode (stereo)", || {
        BusStripNode::from(BusStripConfig::new(ChannelTopology::STEREO))
    })
    .control("volume", |s| s.volume().store(Amplitude::new(0.5)))
    .control("balance", |s| {
        assert_eq!(
            ParamNode::<f32>::param_set(s).set(UnitParam::Balance, -0.7),
            Ok(())
        )
    })
    .check();
}
fn fir_convolver() {
    use tutti_dsp::{LinearPhaseDesign, Tilt};
    use tutti_nodes::{ConvolverConfig, ConvolverPaths};
    use tutti_units::{Db, Hz, SampleRate};

    let tilt = Tilt::new(Db::new(6.0))
        .design(Hz::new(2_000.0), SampleRate::SR_48K)
        .unwrap();
    let fir = LinearPhaseDesign::new(Hz::new(200.0))
        .design(SampleRate::SR_48K, &[tilt])
        .unwrap();
    IsolateRow::new("ConvolverNode (ConvolverPaths::fir)", move || {
        ConvolverNode::<f32>::from(
            ConvolverConfig::new(
                ConvolverPaths::fir(
                    tutti_buffers::ChannelTopology::MONO,
                    std::sync::Arc::new(fir.clone()),
                )
                .unwrap(),
            )
            .block_size(Samples::new(64)),
        )
    })
    .control("gain", |c| {
        let set = ParamNode::<f32>::param_set(c);
        assert_eq!(set.set(UnitParam::Volume, 0.3), Ok(()));
    })
    .check();
}
fn convolver() {
    // A short decaying tail: a fixed LCG, so the IR is the same every run.
    let ir: Vec<f32> = (0..512u32)
        .map(|n| {
            let r = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) >> 8;
            let white = r as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
            white * (-(n as f32) / 128.0).exp()
        })
        .collect();
    IsolateRow::new("ConvolverNode (mono)", move || {
        mono_node(Mono::new(&ir), Samples::new(64))
    })
    .control("gain", |c| {
        let set = ParamNode::<f32>::param_set(c);
        assert_eq!(set.set(UnitParam::Volume, 0.3), Ok(()));
    })
    .check();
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

fn tube_stage() {
    IsolateRow::new("TubeStageNode (stereo)", || {
        TubeStageNode::<f32>::from(TubeStageConfig::new(ChannelLayout::STEREO))
    })
    .control("drive", |d| {
        assert_eq!(d.param_set().set(UnitParam::GainDb, 24.0), Ok(()))
    })
    .check();
}

/// Every row: a live control move reaches no fork. A failing row is named, and the others still
/// run.
#[test]
fn a_fork_is_a_snapshot_of_every_nodes_controls() {
    let rows: &[(&str, fn())] = &[
        ("compressor", compressor),
        ("gate", gate),
        ("limiter", limiter),
        ("brickwall_limiter", brickwall_limiter),
        ("delay_line", delay_line),
        ("diode_clipper", diode_clipper),
        ("hysteresis", hysteresis),
        ("distortion", distortion),
        ("bit_crusher", bit_crusher),
        ("stereo_width", stereo_width),
        ("tremolo", tremolo),
        ("dc_blocker", dc_blocker),
        ("bell_filter", bell_filter),
        ("tilt_filter", tilt_filter),
        ("graphic_eq", graphic_eq),
        ("dynamic_eq", dynamic_eq),
        ("cut_filter", cut_filter),
        ("envelope_filter", envelope_filter),
        ("transient_shaper", transient_shaper),
        ("leveller_cutting", leveller_cutting),
        ("leveller_boosting", leveller_boosting),
        ("auto_pan", auto_pan),
        ("ambisonic_encoder", ambisonic_encoder),
        ("ambisonic_rotator", ambisonic_rotator),
        ("comb_filter", comb_filter),
        ("karplus_strong", karplus_strong),
        ("waveguide_string", waveguide_string),
        ("modal_bank", modal_bank),
        ("frequency_shifter", frequency_shifter),
        ("pitch_shifter", pitch_shifter),
        ("distance", distance),
        ("fm", fm),
        ("additive", additive),
        ("granular", granular),
        ("shimmer", shimmer),
        ("ring_mod", ring_mod),
        ("wavetable", wavetable),
        ("lfo", lfo),
        ("chorus", chorus),
        ("phaser", phaser),
        ("plate_reverb", plate_reverb),
        ("spring_reverb", spring_reverb),
        ("ladder", ladder),
        ("svf", svf),
        ("eq_band", eq_band),
        ("bus_strip", bus_strip),
        ("fir_convolver", fir_convolver),
        ("convolver", convolver),
        ("tube_stage", tube_stage),
    ];
    tutti_fixtures::for_each_row(rows.iter().copied(), |row| row());
}
