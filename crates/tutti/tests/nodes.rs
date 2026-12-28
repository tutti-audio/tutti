//! An app needs no other crate than `tutti` to build the nodes, wire them and set their parameters.

#![cfg(feature = "nodes")]

use std::any::Any;

use tutti::buffers::{ChannelMap, Planes};
use tutti::graph::{Node, Samples};
use tutti::midi::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti::midi::midi2::{ChannelVoice, Velocity};
use tutti::nodes::{
    convolution, delay, distortion, dynamics, filter, gain, instrument, metronome, midi,
    modulation, modulator, oscillator, resonator, reverb, spatial, spectral, synthesis,
};
use tutti::param::Controls;
use tutti::session::Offline;
use tutti::timeline::At;
use tutti::units::{
    Amplitude, Bipolar, Db, Feedback, Hz, Mix, Pan, SampleRate, Seconds, Semitones,
};
use tutti::{Key, NotesControls, Patch, Session, Speakers, Uncompared, node, notes, wire};

const MONO: ChannelMap = ChannelMap::MONO;

const TONE: Key<oscillator::OscillatorControls> = Key::new(1);

fn tone() -> Patch {
    node(TONE, oscillator::OscillatorWave::Saw, |wave| {
        oscillator::Oscillator::new(*wave, Hz::new(440.0), Amplitude::UNITY)
    })
}

/// Renders a tenth of a second and returns its loudest sample.
fn peak<Id>(offline: &mut Offline<Id>) -> f32
where
    Id: Clone + Ord + std::fmt::Debug + Send + Sync + 'static,
{
    let mut peak = 0.0_f32;
    offline.render(Samples::new(4_800), |block| {
        for value in block.plane(0) {
            assert!(value.is_finite());
            peak = peak.max(value.abs());
        }
    });
    peak
}

/// Checks that `effect`, which gets a tone, is heard.
fn check_effect<N, C, F>(effect: F)
where
    F: Fn(&()) -> (N, C) + Send + 'static,
    N: Node<f32> + 'static,
    C: Controls + Any + Send + Sync,
{
    let key: Key<C> = Key::new(2);
    let (session, mut offline) = Session::builder().offline().unwrap();
    let effect = node(key, (), effect);
    session
        .patch((tone(), effect, wire(TONE, key), wire(key, Speakers)))
        .unwrap();
    let name = std::any::type_name::<N>();
    assert!(peak(&mut offline) > 0.001, "{name} is silent");
}

#[test]
fn an_app_builds_the_effects() {
    check_effect(|()| {
        let longest = delay::DelayTime::new(Seconds::new(1.0)).unwrap();
        delay::FeedbackDelay::new(MONO, longest, Seconds::new(0.01), Feedback::clamped(0.5))
            .unwrap()
    });
    check_effect(|()| distortion::TubeStage::new(MONO, None));
    check_effect(|()| dynamics::Compressor::new(MONO, dynamics::Key::Own));
    check_effect(|()| filter::Tilt::new(MONO, Hz::new(1_000.0), Db::new(3.0)));
    check_effect(|()| gain::Gain::new(MONO, Db::new(-6.0)));
    check_effect(|()| {
        let depth = Bipolar::clamped(0.5);
        modulator::Tremolo::new(MONO, modulator::LfoWave::Sine, Hz::new(5.0), depth)
    });
    check_effect(|()| {
        let (voice, vowel) = (resonator::Voice::Bass, resonator::Vowel::A);
        resonator::FormantFilter::new(MONO, voice, vowel)
    });
    check_effect(|()| reverb::Freeverb::new(MONO));
    check_effect(|()| spatial::Panner::new(spatial::PanLaw::Sine, Pan::clamped(0.0)));
}

#[test]
fn an_app_builds_the_effects_that_can_fail() {
    const ROOM: Key<convolution::ConvolverControls> = Key::new(3);
    const SHIFT: Key<spectral::PitchShifterControls> = Key::new(4);

    let (session, mut offline) = Session::builder().offline().unwrap();
    let room = node(ROOM, (), |()| {
        let response = convolution::ImpulseResponse::new(
            &Planes::mono(&[0.5_f32]),
            SampleRate::HZ_48000,
            convolution::Partitioning::default(),
        );
        let swap = convolution::SwapSettings::default();
        convolution::Convolver::new(MONO, response.unwrap(), swap).unwrap()
    });
    let shift = node(SHIFT, (), |()| {
        let window = spectral::WindowLength::new(Samples::new(2_048)).unwrap();
        let hop = spectral::HopSize::new(Samples::new(512)).unwrap();
        spectral::PitchShifter::new(MONO, window, hop, Semitones::new(12.0), Mix::WET).unwrap()
    });
    let wires = [wire(TONE, ROOM), wire(ROOM, SHIFT), wire(SHIFT, Speakers)];
    session.patch((tone(), room, shift, wires)).unwrap();
    assert!(peak(&mut offline) > 0.001);
}

#[test]
fn a_slow_wave_moves_the_volume_of_a_voice() {
    const VOICE: Key<synthesis::FofControls> = Key::new(1);
    const LFO: Key<modulation::LfoControls> = Key::new(2);
    const VOLUME: Key<gain::GainControls> = Key::new(3);

    let voice = node(VOICE, (), |()| {
        let grains = synthesis::MaxGrains::new(32).unwrap();
        synthesis::Fof::new(grains, Hz::new(110.0), Hz::new(600.0))
    });
    let lfo = node(LFO, (), |()| {
        modulation::Lfo::new(modulation::LfoWave::Sine, Hz::new(1.0))
    });
    let volume = node(VOLUME, (), |()| gain::Gain::new(MONO, Db::UNITY));
    let wires = [
        wire(VOICE, VOLUME),
        wire(LFO, VOLUME.param(|volume| &volume.gain)),
        wire(VOLUME, Speakers),
    ];
    let (session, mut offline) = Session::builder().offline().unwrap();
    session.patch((voice, lfo, volume, wires)).unwrap();

    // The wave takes a second. It adds a decibel and then takes one away.
    let peaks: Vec<f32> = (0..10).map(|_| peak(&mut offline)).collect();
    let loudest = peaks.iter().copied().fold(0.0, f32::max);
    let quietest = peaks.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(quietest > 0.001 && loudest > 1.15 * quietest, "{peaks:?}");
}

#[test]
fn a_metronome_follows_the_transport() {
    const CLICK: Key<metronome::MetronomeControls> = Key::new(1);

    let (session, mut offline) = Session::builder().offline().unwrap();
    let transport = Uncompared(session.transport().source());
    let click = node(CLICK, transport, |transport| {
        metronome::Metronome::new(transport.0.clone())
    });
    session.patch((click, wire(CLICK, Speakers))).unwrap();
    assert!(peak(&mut offline) < 0.001);
    let _ = session.transport().play(At::NextBlock);
    assert!(peak(&mut offline) > 0.001);
}

#[test]
fn an_app_plays_a_synthesizer_an_octave_higher() {
    const KEYS: Key<NotesControls> = Key::new(1);
    const OCTAVE: Key<midi::TransposeControls> = Key::new(2);
    const SYNTH: Key<instrument::InstrumentControls> = Key::new(3);
    let (session, mut offline) = Session::builder().offline().unwrap();
    let synth = || {
        node(SYNTH, (), |()| {
            let (voice, _) = instrument::SynthVoice::new();
            let voices = instrument::tutti_voice_allocation::VoiceConfig::default();
            instrument::Instrument::new(voices, instrument::MelodicPatch, voice)
        })
    };
    let octave = node(OCTAVE, (), |()| midi::Transpose::new(Semitones::new(12.0)));
    let wires = [
        wire(KEYS, OCTAVE),
        wire(OCTAVE, SYNTH),
        wire(SYNTH, Speakers),
    ];
    session
        .patch((notes(KEYS), octave, synth(), wires))
        .unwrap();
    assert_eq!(peak(&mut offline), 0.0);

    // A synthesizer gives sound, and has no input for it.
    let error = session.patch((synth(), wire(SYNTH, SYNTH))).unwrap_err();
    assert_eq!(error.to_string(), "3 has no audio input 0");

    // The A of 220 Hz.
    let pressed = ChannelVoice::note_on(NoteNumber::new(57).unwrap(), Velocity::MAX);
    let message = tutti::midi::Message::midi2(MidiChannel::MIN, pressed);
    let keys = session.controls(KEYS).unwrap();
    keys.now().send(message).unwrap();
    let mut left = Vec::new();
    offline.render(Samples::new(48_000), |block| {
        left.extend_from_slice(block.plane(0));
    });
    let waves = left
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0);
    let count = waves.count();
    assert!((438..=442).contains(&count), "{count}");
}
