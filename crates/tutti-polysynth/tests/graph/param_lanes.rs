//! The synth's params under a control lane, as an engine wires one: a `ControlLaneNode` whose
//! knob is the synth's own cell, sending into the synth's param port. The master volume, unison
//! detune and stereo spread are ports.
//!
//! A note at frame 0 into a saw synth, 120 BPM at 48 kHz.

use tutti_graph::testing::param_in;
use tutti_graph::{
    Editor, EventEdge, EventInputPort, EventOutputPort, OutputPort, PortSource, Renderer,
    testing::WireDeclared,
};

use tutti_buffers::MaxBlock;

use tutti_graph_node::{NodeKey, Prepare, TransportPosition};
use tutti_midi_runtime::{ClipEvents, MidiClipConfig, MidiClipNode, TimedMidiEvent};
use tutti_modulation::{
    Amount, ControlProgram, ControlProgramBuilder, Law, Layer, LayerClock, LayerId, Polarity,
    Waveform,
};
use tutti_nodes::automation::{ControlLaneNode, UnitLaneConfig};
use tutti_polysynth::{Adsr, OscillatorType, PolySynth, SynthConfig, UnisonConfig, UnisonVoices};
use tutti_ump::{Message, MidiChannel, NoteNumber, NoteVelocity, Voice2};
use tutti_units::ParamRange;
use tutti_units::{
    Beat, BeatsPerCycle, Bipolar, Bpm, CentsSpan, PhaseIncrement, SampleRate, Samples, Seconds,
    Spread, UnitParam,
};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 256;
const FRAMES: usize = 4_096;
const SYNTH: NodeKey = NodeKey(2);
const LANE: NodeKey = NodeKey(3);

/// A saw synth with no attack; with `unison`, three sub-voices at
/// `detune` cents and no spread.
fn synth(unison: bool, detune: f64) -> PolySynth<f32> {
    synth_at(unison, detune, tutti_units::Amplitude::UNITY)
}

/// [`synth`] starting at master volume `volume`.
fn synth_at(unison: bool, detune: f64, volume: tutti_units::Amplitude) -> PolySynth<f32> {
    let config = SynthConfig::new()
        .volume(volume)
        .oscillator(OscillatorType::Saw)
        .envelope(Adsr {
            attack: Seconds::new(0.0),
            ..Default::default()
        });
    PolySynth::<f32>::from(if unison {
        config.unison(
            UnisonConfig::new()
                .voice_count(UnisonVoices::of(3))
                .detune(CentsSpan::of(detune))
                .spread(Spread::POINT)
                .phase_randomize(false),
        )
    } else {
        config
    })
}

/// A lane over `span` adding a constant `depth` of it.
fn constant(depth: f64) -> ControlProgram {
    let layer = Layer {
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
    };
    ControlProgramBuilder::new()
        .layers(vec![layer])
        .build()
        .expect("valid")
}

/// A lane on one of the synth's params: which, its range, and the constant
/// depth of the range the lane adds. Its knob is the synth's own cell, which
/// the synth's `ParamSet` hands out.
struct Drive {
    param: UnitParam,
    range: ParamRange,
    depth: f64,
}

/// Renders `synth` playing a note at frame 0, both channels, with `drive`'s
/// lane on its port when given (wired before the first block, so it drives
/// the port from frame 0: a unit's first block is not declicked).
fn render(synth: PolySynth<f32>, drive: Option<Drive>) -> [Vec<f32>; 2] {
    render_with_knob(synth, drive).0
}

/// [`render`], and the driven param's knob as the synth's `ParamSet` holds it
/// after the render (`None` without a lane).
fn render_with_knob(synth: PolySynth<f32>, drive: Option<Drive>) -> ([Vec<f32>; 2], Option<f64>) {
    let (mut ed, exec) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(BLOCK)),
    ));
    let note = TimedMidiEvent::new(
        Beat::new(0.0),
        Message::midi2(
            MidiChannel::FIRST,
            Voice2::note_on(NoteNumber::of(60), NoteVelocity::MAX),
        ),
    )
    .unwrap();
    ed.insert(
        NodeKey(1),
        "clip",
        MidiClipNode::from(MidiClipConfig::default().events(ClipEvents::from_iter([note]))),
    );
    let params = ed.insert(SYNTH, "synth", synth).controls;
    ed.connect_events(
        EventInputPort::new(SYNTH, 0),
        EventEdge::Direct(EventOutputPort::new(NodeKey(1), 0)),
    )
    .unwrap();
    ed.wire_declared_outputs((0..2).map(|port| PortSource::Node(OutputPort::new(SYNTH, port))))
        .unwrap();
    ed.commit().expect("commits");
    let driven = drive.as_ref().map(|d| d.param);
    if let Some(d) = drive {
        let at = param_in(SYNTH, d.param);
        ed.set_param_range(at, d.range)
            .expect("the synth is placed");
        let range = ed
            .param_range_cell(at)
            .expect("the synth declares the param as a port");
        let mut config = UnitLaneConfig::new(d.param, constant(d.depth)).range(range);
        if let Some(knob) = params.cell(d.param) {
            config = config.knob(knob);
        }
        let lane = ControlLaneNode::from(config);
        ed.insert(LANE, "lane", lane);
        ed.connect_param(at, EventOutputPort::new(LANE, 0)).unwrap();
        ed.commit().expect("the lane commits");
    }
    let mut r = Renderer::new(ed, exec);
    r.set_transport_fn(|f| {
        TransportPosition::new(
            true,
            Bpm::of(120.0),
            Beat::new(f.get() as f64 / 24_000.0),
            None,
        )
    });
    let mut out = r.render(FRAMES);
    let right = out.swap_remove(1);
    let left = out.swap_remove(0);
    ([left, right], driven.and_then(|p| params.get(p)))
}

/// **A lane drives the synth's master volume around its own cell.** The
/// knob at 0.5 plus a constant quarter of a 0..1 range plays at 0.75: every
/// sample is 1.5 times the undriven synth's at 0.5 (the volume is a plain
/// gain on the voices' sum), and the cell still holds the knob (the lane
/// sends to the port and never writes it).
#[test]
fn a_lane_drives_the_master_volume_around_its_cell() {
    let plain = synth_at(false, 0.0, tutti_units::Amplitude::new(0.5));
    let [undriven, _] = render(plain, None);

    let driven_synth = synth_at(false, 0.0, tutti_units::Amplitude::new(0.5));
    let ([driven, _], knob) = render_with_knob(
        driven_synth,
        Some(Drive {
            param: UnitParam::Volume,
            range: tutti_graph::testing::line(0.0, 1.0),
            depth: 0.25,
        }),
    );
    assert!(undriven.iter().any(|s| s.abs() > 0.05), "the note sounds");
    for (i, (&d, &u)) in driven.iter().zip(&undriven).enumerate() {
        assert!(
            (d - 1.5 * u).abs() <= 1e-6,
            "frame {i}: driven {d} vs 1.5 x {u}"
        );
    }
    assert_eq!(knob, Some(0.5), "the lane never writes the knob");
}

/// **A lane drives the unison spread.** Three sub-voices at a 10-cent
/// detune with no spread are all centred, so the two channels are equal;
/// the knob at 0 plus the whole of a 0..1 range spreads them hard left and
/// right, so the channels differ.
#[test]
fn a_lane_drives_the_unison_spread() {
    let [l, r] = render(synth(true, 10.0), None);
    assert!(l.iter().any(|s| s.abs() > 0.05), "the note sounds");
    assert_eq!(l, r, "no spread: the channels are equal");

    let ([l, r], knob) = render_with_knob(
        synth(true, 10.0),
        Some(Drive {
            param: UnitParam::StereoSpread,
            range: tutti_graph::testing::line(0.0, 1.0),
            depth: 1.0,
        }),
    );
    let apart = l
        .iter()
        .zip(&r)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(apart > 0.05, "spread: the channels differ by {apart}");
    assert_eq!(knob, Some(0.0), "the lane never writes the knob");
}

/// **A lane drives the unison detune.** Three in-phase sub-voices at 0
/// cents are one saw three times over; the knob at 0 plus 20 cents (a fifth
/// of a 0..100 range) beats, and sounds as the synth does with its own
/// detune at 20 cents.
#[test]
fn a_lane_drives_the_unison_detune() {
    let ([driven, _], knob) = render_with_knob(
        synth(true, 0.0),
        Some(Drive {
            param: UnitParam::Detune,
            range: tutti_graph::testing::line(0.0, 100.0),
            depth: 0.2,
        }),
    );
    let [at_20, _] = render(synth(true, 20.0), None);
    let [at_0, _] = render(synth(true, 0.0), None);
    for (i, (&d, &e)) in driven.iter().zip(&at_20).enumerate() {
        assert!(
            (d - e).abs() <= 1e-4,
            "frame {i}: driven {d} vs 20 cents {e}"
        );
    }
    assert!(
        driven.iter().zip(&at_0).any(|(d, e)| (d - e).abs() > 1e-2),
        "20 cents sounds unlike 0 cents"
    );
    assert_eq!(knob, Some(0.0), "the lane never writes the knob");
}

/// **A lane driving the detune below the span's floor plays at 0 cents.** Three sub-voices
/// starting at 10 cents, a lane adding -50 cents (a quarter of a -100..100 range, negated),
/// land below zero, inside the lane's own range; the node floors the sum at the span's minimum, so the render is the one of a synth
/// whose sub-voices all sit at the written pitch.
#[test]
fn a_lane_below_the_detune_span_plays_at_zero_cents() {
    let [driven, _] = render(
        synth(true, 10.0),
        Some(Drive {
            param: UnitParam::Detune,
            range: tutti_graph::testing::line(-100.0, 100.0),
            depth: -0.25,
        }),
    );
    let [at_0, _] = render(synth(true, 0.0), None);
    let [at_10, _] = render(synth(true, 10.0), None);
    assert!(
        driven.iter().zip(&at_10).any(|(d, e)| (d - e).abs() > 1e-2),
        "the lane moved the detune off its 10 cents"
    );
    for (i, (&d, &e)) in driven.iter().zip(&at_0).enumerate() {
        assert!(
            (d - e).abs() <= 1e-4,
            "frame {i}: driven {d} vs 0 cents {e}"
        );
    }
}

/// **A lane driving the spread past either end of its range plays at that end.** A lane of
/// +5 (a quarter of a -10..10 range) plays as one of 1 (the widest spread), and one of -5
/// as no spread.
#[test]
fn a_lane_beyond_the_spread_range_plays_at_the_nearest_end() {
    let drive = |span: f64, depth: f64| {
        render(
            synth(true, 10.0),
            Some(Drive {
                param: UnitParam::StereoSpread,
                range: tutti_graph::testing::line(-span, span),
                depth,
            }),
        )
    };
    let widest = drive(1.0, 1.0);
    assert_ne!(
        widest[0], widest[1],
        "the widest spread pans the channels apart"
    );
    assert_eq!(drive(10.0, 0.25), widest, "5 plays as the widest");

    let [l, r] = drive(10.0, -0.25);
    assert_eq!(l, r, "-5 plays as no spread: the channels are equal");
}
