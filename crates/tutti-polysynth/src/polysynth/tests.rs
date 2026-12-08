use super::*;
use crate::UnisonVoices;
use crate::synth_voice::SynthVoice;
use crate::{
    Adsr, FilterType, OscillatorType, PortamentoConfig, PortamentoMode, SynthConfig, UnisonConfig,
    VoiceMode,
};
use std::num::NonZeroUsize;
use tutti_buffers::Planes;
use tutti_curve::Law;
use tutti_fixtures::midi;

use tutti_ump::{
    Address, Attribute, BendValue, CCNumber, ControlValue, Message, MidiChannel, MidiGroup,
    NoteNumber, NoteVelocity, PerNoteManagement, Pitch, U7, U14, Ump, Voice1, Voice2,
};

use tutti_units::{Amplitude, Hz, Normalized, Resonance, Seconds, Spread};

/// The synth at `f32`, the width these tests run at unless they name another.
type PolySynth = super::PolySynth<f32>;

/// A synth driven by hand the way a graph drives it
/// (`tutti_node_contract::drive_input`): what these tests queue with
/// [`queue_midi`] is the next block's event input. It derefs to the synth.
///
/// - [`tick`](Hand::tick) is a one-frame block: every queued event lands
///   on its frame.
/// - [`render_planar`](Hand::render_planar) is one block of `left.len()`
///   frames: each queued event on its offset, and one past the
///   block applied after it (as the renderer applies an event at or past
///   the block's end).
struct Hand {
    synth: PolySynth,
    /// Each event with its frame offset into the block it is driven in: a
    /// raw index, because only `drive` knows the block length.
    queued: Vec<(usize, Ump)>,
}

impl std::ops::Deref for Hand {
    type Target = PolySynth;
    fn deref(&self) -> &PolySynth {
        &self.synth
    }
}

impl std::ops::DerefMut for Hand {
    fn deref_mut(&mut self) -> &mut PolySynth {
        &mut self.synth
    }
}

impl Hand {
    fn new(synth: PolySynth) -> Self {
        Self {
            synth,
            queued: Vec::new(),
        }
    }

    fn tick(&mut self, _input: &[f32], output: &mut [f32]) {
        let mut queued = std::mem::take(&mut self.queued);
        for e in &mut queued {
            e.0 = 0;
        }
        let [l, r] = self.drive(1, queued);
        output[0] = l[0];
        if output.len() > 1 {
            output[1] = r[0];
        }
    }

    fn render_planar(&mut self, left: &mut [f32], right: &mut [f32]) {
        assert_eq!(left.len(), right.len());
        let queued = std::mem::take(&mut self.queued);
        let [l, r] = self.drive(left.len(), queued);
        left.copy_from_slice(&l);
        right.copy_from_slice(&r);
    }

    /// One block of `frames` under `queued` (stable-sorted by offset),
    /// through `Node::process`.
    fn drive(&mut self, frames: usize, mut queued: Vec<(usize, Ump)>) -> [Vec<f32>; 2] {
        queued.sort_by_key(|e| e.0);
        let block = tutti_units::Samples::new(frames);
        let (inside, past): (Vec<(usize, Ump)>, Vec<(usize, Ump)>) =
            queued.into_iter().partition(|e| e.0 < frames);
        let events: Vec<tutti_graph_node::Event> = inside
            .iter()
            .map(|&(index, ump)| {
                let at = tutti_graph_node::Offset::of(tutti_units::Samples::new(index), block);
                tutti_graph_node::Event::midi(at, ump)
            })
            .collect();
        let env = tutti_graph_node::Env {
            frame: tutti_units::Frame::new(0),
            sample_rate: self.synth.sample_rate,
            block_len: block,
            transport: tutti_graph_node::TransportPosition::default(),
            changes: tutti_graph_node::TransportChanges::NONE,
            play: tutti_graph_node::PlayClock::ZERO,
        };
        let out = tutti_node_contract::drive_input(
            &mut self.synth,
            &env,
            Planes::default(),
            &[],
            &[&events],
        )
        .audio;
        for &(_, ump) in &past {
            self.synth.apply_midi(ump);
        }
        out.try_into().expect("stereo")
    }
}

/// Build a hand-driven synth from a config, unwrapping the result.
fn synth(config: SynthConfig) -> Hand {
    Hand::new(PolySynth::from(config))
}

/// Four poly sine voices with a 1 ms attack, full sustain and a 100 ms release.
fn sine_synth() -> Hand {
    synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    )
}

/// A long block renders every frame it was asked for.
///
/// A graph block is as long as the graph was prepared for, so this renders
/// four 512-frame blocks, each read in full.
/// `a_long_block_renders_every_frame_like_short_blocks` covers longer.
#[test]
fn a_full_block_renders_every_frame() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            // Near-instant attack, so the note is audible within the first block
            // rather than still ramping up from silence.
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.5),
            }),
    );
    queue_midi(&mut synth, &[ev_note_on(0, 69, 100)]);

    // Several blocks, not one: the voice's own smoothing ramps mean the
    // first frames after a note-on are legitimately near-silent.
    let mut peak = 0.0f32;
    let (mut left, mut right) = (vec![0.0f32; 512], vec![0.0f32; 512]);
    for _ in 0..4 {
        synth.render_planar(&mut left, &mut right);
        peak = left.iter().fold(peak, |a, s| a.max(s.abs()));
    }
    assert!(
        left[448..].iter().any(|&s| s != 0.0),
        "the block's last frames were rendered"
    );

    assert!(
        peak > 0.0,
        "a held note must produce audio across the blocks"
    );
    assert_eq!(
        synth.active_voice_count(),
        1,
        "the note is still held after rendering"
    );
}

/// Queue events for the synth's next hand-driven block ([`Hand`]).
fn queue_midi(synth: &mut Hand, events: &[Ump]) {
    synth.queued.extend(events.iter().map(|&e| (0, e)));
}

/// Queue events on their own frame offsets in the next hand-driven block.
fn queue_midi_at(synth: &mut Hand, events: &[(usize, Ump)]) {
    synth.queued.extend_from_slice(events);
}

// --- Test event builders (MIDI 1.0 7-bit values upconverted to UMP CV2) ---

fn ev_note_on(channel: u8, note: u8, vel: u8) -> Ump {
    midi::note_on(
        MidiChannel::of(channel),
        note,
        NoteVelocity::from(U7::of(vel)).get(),
    )
}

fn ev_note_off(channel: u8, note: u8) -> Ump {
    midi::note_off(MidiChannel::of(channel), note, 0)
}

fn ev_cc(channel: u8, cc_num: CCNumber, value: u8) -> Ump {
    midi::cc(
        MidiChannel::of(channel),
        cc_num,
        ControlValue::from(U7::of(value)).get(),
    )
}

fn ev_bend(channel: u8, bend14: u16) -> Ump {
    midi::pitch_bend(
        MidiChannel::of(channel),
        BendValue::from(U14::of(bend14)).get(),
    )
}

fn ev_per_note_management(channel: u8, note: u8, management: PerNoteManagement) -> Ump {
    Ump::from(Message::midi2(
        MidiChannel::of(channel),
        Voice2::PerNoteManagement {
            note: NoteNumber::of(note),
            management,
        },
    ))
}

fn ev_aftertouch(channel: u8, pressure: u8) -> Ump {
    midi::channel_pressure(
        MidiChannel::of(channel),
        ControlValue::from(U7::of(pressure)).get(),
    )
}

/// **A fresh config is the documented starting synth**: 8 poly saws with no filter, glide
/// or unison, the oldest voice stolen first, equal temperament, a whole-tone bend, no
/// filter modulation, the first Group, the default device id and unity volume, and no
/// detune or spread row.
#[test]
fn new_configs_are_the_documented_starting_synth() {
    let c = SynthConfig::new();
    assert_eq!(c.polyphony, SynthConfig::DEFAULT_POLYPHONY);
    assert_eq!(c.polyphony.get(), 8);
    assert_eq!(c.voice_mode, VoiceMode::Poly);
    assert_eq!(c.oscillator, OscillatorType::Saw);
    assert_eq!(c.filter, FilterType::None);
    assert_eq!(c.envelope, Adsr::default());
    assert_eq!(c.portamento, None);
    assert_eq!(c.unison, None);
    assert_eq!(
        c.steal,
        tutti_voicing::Steal::By(tutti_voicing::Order::Oldest)
    );
    assert_eq!(c.tuning, crate::Tuning::equal_temperament());
    assert_eq!(c.pitch_bend_range, tutti_units::Semitones::new(2.0));
    assert_eq!(c.filter_mod, crate::FilterModConfig::new());
    assert_eq!(c.group, MidiGroup::FIRST);
    assert_eq!(c.device, tutti_midi_protocol::SysexDeviceId::DEFAULT);
    assert_eq!(c.volume, Amplitude::UNITY);
    assert_eq!(c.detune, None);
    assert_eq!(c.stereo_spread, None);
}

/// A synth built at master volume `volume` reads zero and renders a held note as zeros.
fn assert_built_silent_at(volume: f64) {
    let mut s = synth(
        SynthConfig::new()
            .oscillator(OscillatorType::Sine)
            .volume(Amplitude::new(volume)),
    );
    assert_eq!(s.volume(), Amplitude::SILENT, "{volume}");
    queue_midi(&mut s, &[ev_note_on(0, 60, 100)]);
    let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    s.render_planar(&mut l, &mut r);
    assert_eq!(s.active_voice_count(), 1, "the note sounds in the bank");
    assert!(
        l.iter().chain(&r).all(|&x| x == 0.0),
        "{volume} renders finite zeros"
    );
}

/// **A gain below zero is floored at the read**: a synth built at volume -1 renders silence
/// and reports volume 0, not -1.
#[test]
fn a_negative_volume_renders_silence_and_reads_zero() {
    assert_built_silent_at(-1.0);
}

/// **A synth built from a volume that is not finite starts silent**: it reads zero and a
/// held note renders only finite zeros, whichever way the volume is not finite.
#[test]
fn a_non_finite_starting_volume_renders_finite_silence() {
    for volume in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        assert_built_silent_at(volume);
    }
}

/// **A fork carries no sounding note**: a note playing on the live synth
/// is not in its fork, which plays only what its own event input brings.
#[test]
fn a_fork_carries_no_sounding_note() {
    let mut live = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine),
    );
    queue_midi(&mut live, &[ev_note_on(0, 60, 100)]);
    let mut out = [0.0f32; 2];
    live.tick(&[], &mut out);
    assert_eq!(live.active_voice_count(), 1, "the original played its note");

    let mut render = Hand::new(tutti_graph_node::ParamNode::fork_fresh(&live.synth));
    assert_eq!(render.active_voice_count(), 0, "the fork holds no voice");
    let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    render.render_planar(&mut l, &mut r);
    assert!(l.iter().all(|&s| s == 0.0), "and sounds nothing");
}

/// A clone's voice state is its own. If a voice held its gate, pitch or
/// filter state in shared cells, `clone()` would alias them, and a worker
/// rendering the clone would overwrite what the live voice reads. Driving
/// the clone's voice must leave the live voice's gate untouched.
#[test]
fn a_clone_unaliases_voice_state() {
    let mut live = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine),
    );

    // Activate a voice on the live synth and tick so its gate Shared = 1.0.
    queue_midi(&mut live, &[ev_note_on(0, 60, 100)]);
    let mut out = [0.0f32; 2];
    live.tick(&[], &mut out);
    assert_eq!(live.active_voice_count(), 1);
    let live_gate_before = live.voices[0].gate_value();
    assert_eq!(live_gate_before, 1.0, "live voice gate should be open");

    // A clone (a fork's template), then a note-off driven through the
    // clone's *own* machinery: gate the clone's voice shut.
    let mut render = Hand::new(live.clone());
    // A clone that still ALIASED the voice Shared would, by note_off on its
    // voice, also slam the live voice's gate to 0.0.
    if let Some(v) = render.voices.get_mut(0) {
        v.note_off();
    }
    render.tick(&[], &mut out);

    // The live voice's gate must be untouched by the clone's note_off.
    assert_eq!(
        live.voices[0].gate_value(),
        1.0,
        "live voice gate must stay open — clone's voice Shared is unaliased"
    );
}

#[test]
fn unison_gives_each_voice_its_sub_voices() {
    // Create synth with 3-voice unison
    let synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Saw)
            .unison(
                UnisonConfig::new()
                    .voice_count(UnisonVoices::of(3))
                    .detune(tutti_units::CentsSpan::of(15.0))
                    .spread(Spread::new(0.5))
                    .phase_randomize(false),
            ),
    );

    // Each voice should have 3 sub-voices
    assert_eq!(synth.voices[0].sub_voice_count(), 3);
    assert_eq!(synth.voices[1].sub_voice_count(), 3);

    // Unison engine should be present
    assert!(synth.unison.is_some());
}

/// `synth`'s param `p` set through its `ParamSet`, as a host writes a
/// knob (`AudioParam`, `write_param`) and as a control lane's knob is
/// the same cell: an error for a param the set lacks.
fn set(
    synth: &PolySynth,
    p: tutti_units::UnitParam,
    value: f32,
) -> Result<(), tutti_graph_node::SetError> {
    tutti_graph_node::ParamNode::param_set(synth).set(p, f64::from(value))
}

#[test]
fn a_volume_write_moves_the_master_volume() {
    use tutti_units::UnitParam;

    let synth = synth(SynthConfig::new().polyphony(NonZeroUsize::new(2).unwrap()));
    assert_eq!(
        set(&synth, UnitParam::Volume, 0.6),
        Ok(()),
        "volume is addressable"
    );
    // The param word is `f32`: the write widens exactly.
    assert_eq!(
        synth.volume(),
        tutti_units::Amplitude::new(f64::from(0.6_f32)),
        "the synth's master volume reflects the write"
    );
    // (A foreign `ParamAddr::Id` is not expressible: a `ParamSet` is
    // addressed by `UnitParam`.)
}

#[test]
fn detune_is_addressable_with_unison_absent_without() {
    use tutti_units::UnitParam;

    let with_unison = synth(
        SynthConfig::new().unison(
            UnisonConfig::new()
                .voice_count(UnisonVoices::of(3))
                .detune(tutti_units::CentsSpan::of(10.0))
                .spread(Spread::new(0.5))
                .phase_randomize(false),
        ),
    );
    assert_eq!(set(&with_unison, UnitParam::Detune, 10.0), Ok(()));
    assert_eq!(set(&with_unison, UnitParam::StereoSpread, 0.5), Ok(()));

    let no_unison = synth(SynthConfig::new());
    assert_eq!(
        set(&no_unison, UnitParam::Detune, 0.0),
        Err(tutti_graph_node::SetError::NoSuchParam(
            UnitParam::Detune.into()
        ))
    );
}

#[test]
fn a_detune_write_recomputes_unison_on_process() {
    use tutti_units::UnitParam;

    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .oscillator(OscillatorType::Saw)
            .unison(
                UnisonConfig::new()
                    .voice_count(UnisonVoices::of(3))
                    .detune(tutti_units::CentsSpan::of(0.0))
                    .spread(Spread::new(0.0))
                    .phase_randomize(false),
            ),
    );

    // Detune starts at 0 → all sub-voices at unity freq ratio.
    // Index 0 is an edge sub-voice (position -1), so detune actually moves it
    // (the center voice at index 1 stays at unity by construction).
    let ratio_before = synth.unison.as_ref().unwrap().voice_params(0).freq_ratio;
    assert_eq!(ratio_before, 1.0, "no detune yet");

    // Write the detune cell, then run a block: `sync` must
    // fold it into a recompute.
    assert_eq!(
        set(&synth, UnitParam::Detune, 30.0),
        Ok(()),
        "detune addressable"
    );

    let mut out = [0.0f32; 64];
    synth.tick(&[], &mut out);

    let ratio_after = synth.unison.as_ref().unwrap().voice_params(0).freq_ratio;
    assert_ne!(
        ratio_after, 1.0,
        "the detune write reached the unison voice params after a block \
         (before={ratio_before}, after={ratio_after})"
    );
}

#[test]
fn a_full_spread_unison_carries_both_channels() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Saw)
            // Fast attack to get output quickly
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.1),
                sustain: Amplitude::new(0.8),
                release: Seconds::new(0.1),
            })
            .unison(
                UnisonConfig::new()
                    .voice_count(UnisonVoices::of(3))
                    .detune(tutti_units::CentsSpan::of(15.0))
                    // Full stereo spread
                    .spread(Spread::new(1.0))
                    .phase_randomize(false),
            ),
    );

    // Verify unison is set up
    assert!(synth.unison.is_some());
    assert_eq!(synth.voices[0].sub_voice_count(), 3);

    // Trigger a note via registry
    let note_on = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note_on]);

    // Process samples and accumulate max output
    // Note: the envelope is evaluated once per control step (at most
    // `CONTROL_BLOCK` frames) and ramps from zero on its attack, so several
    // hundred samples are rendered before the output is judged
    let mut output = [0.0f32; 2];
    let mut max_left = 0.0f32;
    let mut max_right = 0.0f32;

    for _ in 0..2000 {
        synth.tick(&[], &mut output);
        max_left = max_left.max(output[0].abs());
        max_right = max_right.max(output[1].abs());
    }

    // With full stereo spread, both channels should carry output
    // (the left/right sub-voices should be panned to opposite sides)
    assert!(
        max_left > 0.0,
        "Expected non-zero left channel output, got {}",
        max_left
    );
    assert!(
        max_right > 0.0,
        "Expected non-zero right channel output, got {}",
        max_right
    );
}

#[test]
fn without_unison_each_voice_has_one_sub_voice() {
    // Create synth without unison
    let synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine),
    );

    // Each voice should have 1 sub-voice (no unison)
    assert_eq!(synth.voices[0].sub_voice_count(), 1);

    // Unison engine should be None
    assert!(synth.unison.is_none());
}

/// One sub-voice's chain — oscillator, envelope, gains — is silent while
/// its gate is closed and sounds once it opens.
#[test]
fn a_sub_voice_is_silent_while_gated_off_and_sounds_once_on() {
    use crate::bank::VoiceBank;
    use tutti_units::Phase;

    let mut bank = VoiceBank::<f32>::new(
        OscillatorType::Saw,
        &FilterType::None,
        &Adsr::new(
            Seconds::new(0.001),
            Seconds::new(0.1),
            Amplitude::new(0.8),
            Seconds::new(0.1),
        ),
        tutti_units::SampleRate::SR_44K1,
        1,
        crate::UnisonVoices::ONE,
    );
    bank.set_pitch(0, Hz::new(440.0));
    bank.set_gains(0, Amplitude::UNITY, Amplitude::UNITY);
    bank.snap_gain(0);
    bank.start(0, Phase::new(0.3));

    // Gate closed: the oscillator runs, the envelope holds it at zero.
    let mut closed = 0.0f32;
    for _ in 0..32 {
        bank.mark_live(0);
        let (l, _) = bank.render(16);
        closed = l.iter().fold(closed, |a, s| a.max(s.abs()));
    }
    assert_eq!(closed, 0.0, "a closed gate must be exact silence");

    bank.gate_on(0);
    let mut max_out = 0.0f32;
    for _ in 0..32 {
        bank.mark_live(0);
        let (l, _) = bank.render(16);
        max_out = l.iter().fold(max_out, |a, s| a.max(s.abs()));
    }
    assert!(
        max_out > 0.1,
        "Chain should produce output after triggering gate, max={}",
        max_out
    );
}

#[test]
fn a_note_off_releases_only_its_channel() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.1),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    // Play same note (C4=60) on channel 0 and channel 1
    let note_on_ch0 = ev_note_on(0, 60, 100);
    let note_on_ch1 = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note_on_ch0, note_on_ch1]);

    // Process to trigger both notes
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2, "Should have 2 active voices");

    // Note off on channel 0 only
    let note_off_ch0 = ev_note_off(0, 60);
    queue_midi(&mut synth, &[note_off_ch0]);
    synth.tick(&[], &mut output);

    // Channel 1's voice should still be active (gate=1.0)
    // Channel 0's voice should be releasing (gate=0.0) but still active
    // until envelope finishes
    let mut ch1_still_gated = false;
    for voice in &synth.voices {
        if voice.is_active()
            && voice.channel() == MidiChannel::of(1)
            && voice.note() == NoteNumber::of(60)
        {
            assert!(
                voice.gate_value() > 0.0,
                "Channel 1 voice should still have gate open"
            );
            ch1_still_gated = true;
        }
    }
    assert!(
        ch1_still_gated,
        "Channel 1 voice should still be active and gated"
    );
}

#[test]
fn cc64_sustain_holds_released_notes() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.05),
            }),
    );

    // Play note
    let note_on = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note_on]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 1);

    // Press sustain pedal (CC64 >= 64 = on)
    let sustain_on = ev_cc(0, CCNumber::SUSTAIN, 127);
    queue_midi(&mut synth, &[sustain_on]);
    synth.tick(&[], &mut output);

    // Release note — voice should stay active (sustained)
    let note_off = ev_note_off(0, 60);
    queue_midi(&mut synth, &[note_off]);
    synth.tick(&[], &mut output);

    // Voice is still active due to sustain pedal
    assert!(
        synth.voices[0].gate_value() > 0.0 || synth.voices[0].is_active(),
        "Voice should still be held by sustain pedal"
    );

    // Release sustain pedal (CC64 < 64 = off)
    let sustain_off = ev_cc(0, CCNumber::SUSTAIN, 0);
    queue_midi(&mut synth, &[sustain_off]);
    synth.tick(&[], &mut output);

    // Voice should now be releasing (gate off)
    let voice = &synth.voices[0];
    assert!(
        voice.gate_value() == 0.0,
        "Voice should release after sustain pedal off"
    );
}

#[test]
fn cc66_sostenuto_holds_the_notes_down_when_pressed() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.05),
            }),
    );

    // Play note, then press sostenuto
    let note_on = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note_on]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    let sostenuto_on = ev_cc(0, CCNumber::SOSTENUTO, 127);
    queue_midi(&mut synth, &[sostenuto_on]);
    synth.tick(&[], &mut output);

    // Release note — should be held by sostenuto
    let note_off = ev_note_off(0, 60);
    queue_midi(&mut synth, &[note_off]);
    synth.tick(&[], &mut output);

    assert!(
        synth.voices[0].is_active(),
        "Voice should be held by sostenuto"
    );

    // Play a NEW note AFTER sostenuto — this should NOT be held
    let note_on2 = ev_note_on(0, 64, 100);
    queue_midi(&mut synth, &[note_on2]);
    synth.tick(&[], &mut output);
    let note_off2 = ev_note_off(0, 64);
    queue_midi(&mut synth, &[note_off2]);
    synth.tick(&[], &mut output);

    // Second note's voice should be releasing (gate off)
    let voice2 = &synth.voices[1];
    assert_eq!(
        voice2.gate_value(),
        0.0,
        "New note after sostenuto should release normally"
    );

    // Release sostenuto — original note should now release
    let sostenuto_off = ev_cc(0, CCNumber::SOSTENUTO, 0);
    queue_midi(&mut synth, &[sostenuto_off]);
    synth.tick(&[], &mut output);

    assert_eq!(
        synth.voices[0].gate_value(),
        0.0,
        "Original note should release after sostenuto off"
    );
}

#[test]
fn cc120_silences_every_voice() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            // Very long release
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(5.0),
            }),
    );

    // Play multiple notes
    let events: Vec<Ump> = (60..64).map(|n| ev_note_on(0, n, 100)).collect();
    queue_midi(&mut synth, &events);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 4);

    // CC120 = All Sound Off (immediate silence)
    let all_sound_off = ev_cc(0, CCNumber::ALL_SOUND_OFF, 0);
    queue_midi(&mut synth, &[all_sound_off]);
    synth.tick(&[], &mut output);

    // All voices should be immediately reset (not just releasing)
    assert_eq!(
        synth.active_voice_count(),
        0,
        "All Sound Off should immediately silence all voices"
    );
}

#[test]
fn cc123_releases_every_held_note() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            // Long release
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(5.0),
            }),
    );

    // Play multiple notes
    let events: Vec<Ump> = (60..64).map(|n| ev_note_on(0, n, 100)).collect();
    queue_midi(&mut synth, &events);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 4);

    // CC123 = All Notes Off (release with envelope tail)
    let all_notes_off = ev_cc(0, CCNumber::ALL_NOTES_OFF, 0);
    queue_midi(&mut synth, &[all_notes_off]);
    synth.tick(&[], &mut output);

    // Voices should still be active (releasing with long tail)
    // but gates should be off
    for voice in &synth.voices {
        if voice.is_active() {
            assert_eq!(
                voice.gate_value(),
                0.0,
                "All Notes Off should release (gate off), not silence"
            );
        }
    }
}

#[test]
fn cc123_releases_only_its_channel() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(5.0),
            }),
    );

    // Play notes on channel 0 and channel 1
    let note_ch0 = ev_note_on(0, 60, 100);
    let note_ch1 = ev_note_on(1, 64, 100);
    queue_midi(&mut synth, &[note_ch0, note_ch1]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2);

    // All Notes Off on channel 0 only
    let all_notes_off = ev_cc(0, CCNumber::ALL_NOTES_OFF, 0);
    queue_midi(&mut synth, &[all_notes_off]);
    synth.tick(&[], &mut output);

    // Channel 1 voice should still have gate open
    let ch1_voice = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1));
    assert!(
        ch1_voice.is_some(),
        "Channel 1 voice should still be active"
    );
    assert!(
        ch1_voice.unwrap().gate_value() > 0.0,
        "Channel 1 voice gate should still be open"
    );
}

#[test]
fn a_note_on_at_velocity_zero_is_a_note_off() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.05),
            }),
    );

    // Play note
    let note_on = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note_on]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 1);
    assert!(synth.voices[0].gate_value() > 0.0);

    // A MIDI 1.0 Note On at velocity 0 is a Note Off (M2-104 App. D.3.1).
    let vel0_off = Ump::from(Message::Midi1(
        address(0),
        Voice1::NoteOn {
            note: NoteNumber::of(60),
            velocity: U7::of(0),
        },
    ));
    queue_midi(&mut synth, &[vel0_off]);
    synth.tick(&[], &mut output);

    assert_eq!(
        synth.voices[0].gate_value(),
        0.0,
        "a MIDI 1.0 Note On at velocity 0 is a Note Off"
    );
}

#[test]
fn legato_mode_does_not_retrigger_the_envelope() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .voice_mode(VoiceMode::Legato)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    assert_eq!(synth.config.voice_mode, VoiceMode::Legato);

    // First note triggers normally
    let note1 = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note1]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 1);
    assert_eq!(synth.voices[0].note(), NoteNumber::of(60));

    // Second note should legato (update pitch, no retrigger)
    let note2 = ev_note_on(0, 64, 100);
    queue_midi(&mut synth, &[note2]);
    synth.tick(&[], &mut output);

    assert_eq!(
        synth.active_voice_count(),
        1,
        "Legato should use same voice"
    );
    assert_eq!(
        synth.voices[0].note(),
        NoteNumber::of(64),
        "Voice should have new note"
    );
    assert!(
        synth.voices[0].gate_value() > 0.0,
        "Gate should stay open (no retrigger)"
    );
}

#[test]
fn mono_mode_retriggers_the_envelope() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .voice_mode(VoiceMode::Mono)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    assert_eq!(synth.config.voice_mode, VoiceMode::Mono);

    // First note
    let note1 = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note1]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.voices[0].note(), NoteNumber::of(60));

    // Second note should retrigger (new allocation, not legato)
    let note2 = ev_note_on(0, 64, 100);
    queue_midi(&mut synth, &[note2]);
    synth.tick(&[], &mut output);
    assert_eq!(synth.voices[0].note(), NoteNumber::of(64));
}

/// One wheel position means one pitch, whether the note was already
/// sounding or is struck after the bend.
#[test]
fn a_bend_lands_on_the_same_pitch_whether_the_note_was_already_sounding() {
    let config = || {
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            // An unequal table is the whole point: on equal temperament the two
            // derivations coincide and this test cannot fail.
            .tuning(crate::Tuning::just_intonation())
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            })
    };
    // Full up-bend: +1 semitone at the default 2-semitone range.
    let bend_up = ev_bend(0, 16383);

    // Held: sound the note, then bend it.
    let mut held = synth(config());
    let mut out = [0.0f32; 2];
    queue_midi(&mut held, &[ev_note_on(0, 60, 100)]);
    held.tick(&[], &mut out);
    queue_midi(&mut held, &[bend_up]);
    held.tick(&[], &mut out);
    let held_freq = held.voices[0].sounding_freq();

    // Struck: bend first, then sound the note.
    let mut struck = synth(config());
    queue_midi(&mut struck, &[bend_up]);
    struck.tick(&[], &mut out);
    queue_midi(&mut struck, &[ev_note_on(0, 60, 100)]);
    struck.tick(&[], &mut out);
    let struck_freq = struck.voices[0].sounding_freq();

    let delta = tutti_units::Cents::from_pitch_ratio(ratio(held_freq.get() / struck_freq.get()));
    assert!(
        delta.get().abs() < 0.5,
        "same wheel position, two pitches: held {held_freq:?} vs struck {struck_freq:?} \
         ({delta:?} apart)"
    );
}

#[test]
fn a_bend_during_a_glide_neither_silences_nor_crashes_it() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            })
            .portamento(Some(
                PortamentoConfig::new()
                    .mode(PortamentoMode::Always)
                    .curve(Law::Linear)
                    // 50ms glide
                    .time(crate::GlideTime::of(tutti_units::Seconds::new(0.05)))
                    .constant_time(true),
            )),
    );

    // Play first note to initialize portamento
    let note1 = ev_note_on(0, 60, 100);
    queue_midi(&mut synth, &[note1]);
    let mut output = [0.0f32; 2];
    for _ in 0..4410 {
        synth.tick(&[], &mut output);
    }

    // Play second note — triggers portamento glide
    let note2 = ev_note_on(0, 72, 100);
    queue_midi(&mut synth, &[note2]);
    synth.tick(&[], &mut output);

    // Apply pitch bend while portamento is gliding
    let bend_up = ev_bend(0, 16383);
    queue_midi(&mut synth, &[bend_up]);

    // Process samples during glide — should not crash or produce silence
    let mut max_out = 0.0f32;
    for _ in 0..2205 {
        synth.tick(&[], &mut output);
        max_out = max_out.max(output[0].abs().max(output[1].abs()));
    }

    assert!(
        max_out > 0.0,
        "Should produce audio during portamento+bend, got max={}",
        max_out
    );
}

#[test]
fn reset_silences_every_voice_of_the_synth() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(5.0),
            }),
    );

    // Play notes
    let events: Vec<Ump> = (60..64).map(|n| ev_note_on(0, n, 100)).collect();
    queue_midi(&mut synth, &events);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 4);

    // Reset
    tutti_graph_node::Node::reset(&mut synth.synth);
    assert_eq!(
        synth.active_voice_count(),
        0,
        "Reset should clear all voices"
    );
}

#[test]
fn a_note_bend_reaches_only_its_voice() {
    let mut synth = sine_synth();

    // Play note on channel 1 (MPE member channel)
    let note_on = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note_on]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 1);

    // Play note on channel 2
    let note_on2 = ev_note_on(2, 64, 100);
    queue_midi(&mut synth, &[note_on2]);
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2);

    // A native per-note pitch bend addressed to the ch1 note (60) must affect
    // only that voice. Classic-MPE channel bends are rewritten to this native
    // form at the input edge (`MpeTranslator`); the synth is zone-agnostic and only
    // ever sees native per-note messages.
    let bend = midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX);
    queue_midi(&mut synth, &[bend]);
    synth.tick(&[], &mut output);

    let voice_ch1 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    let voice_ch2 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(2))
        .unwrap();

    assert!(
        voice_ch1.per_note_bend().get() > 40.0,
        "the addressed note should have a large pitch bend, got {}",
        voice_ch1.per_note_bend()
    );
    assert!(
        voice_ch2.per_note_bend().get().abs() < 0.01,
        "the other note should be untouched, got {}",
        voice_ch2.per_note_bend()
    );
}

/// The per-note range is the MPE convention, 48 semitones, until a channel's
/// RPN 0/7 says otherwise.
#[test]
fn the_per_note_bend_range_is_48_semitones() {
    let mut synth = synth(SynthConfig::new().oscillator(OscillatorType::Sine));
    queue_midi(&mut synth, &[ev_note_on(1, 60, 100)]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    let bend = midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX);
    queue_midi(&mut synth, &[bend]);
    synth.tick(&[], &mut output);
    let bent = synth
        .voices
        .iter()
        .find(|v| v.is_active())
        .unwrap()
        .per_note_bend();
    assert!((bent.get() - 48.0).abs() < 0.01, "{bent}");
}

#[test]
fn a_per_note_pitch_bend_addresses_one_voice() {
    // MIDI 2.0 native per-note pitch bend carries the note number on the
    // wire, so it must move ONLY the addressed voice — even when both notes
    // sound on the same channel (where the classic per-channel MPE handler
    // would have bent both). This is the per-note-addressing proof.
    let mut synth = sine_synth();

    // Two notes, same channel, different pitches.
    queue_midi(
        &mut synth,
        &[ev_note_on(1, 60, 100), ev_note_on(1, 64, 100)],
    );
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2);

    // Native per-note pitch bend addressed to note 60 only (full positive).
    let bend = midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX);
    queue_midi(&mut synth, &[bend]);
    synth.tick(&[], &mut output);

    let voice_60 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.note() == NoteNumber::of(60))
        .unwrap();
    let voice_64 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.note() == NoteNumber::of(64))
        .unwrap();

    assert!(
        voice_60.per_note_bend().get() > 40.0,
        "note 60 should be bent, got {}",
        voice_60.per_note_bend()
    );
    assert!(
        voice_64.per_note_bend().get().abs() < 0.01,
        "note 64 (same channel) must be untouched, got {}",
        voice_64.per_note_bend()
    );
}

#[test]
fn per_note_reset_zeroes_only_the_addressed_voice() {
    // MIDI 2.0 Per-Note Management {reset:true} must reset ONLY the addressed
    // note's per-note expression, leaving another sounding voice's bend intact.
    let mut synth = sine_synth();

    // Two notes on the same channel.
    queue_midi(
        &mut synth,
        &[ev_note_on(1, 60, 100), ev_note_on(1, 64, 100)],
    );
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2);

    // Bend BOTH notes fully (per-note, so each is addressed independently).
    queue_midi(
        &mut synth,
        &[
            midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX),
            midi::per_note_pitch_bend(MidiChannel::of(1), 64, u32::MAX),
        ],
    );
    synth.tick(&[], &mut output);

    let bent = |synth: &PolySynth, note: u8| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(note))
            .unwrap()
            .per_note_bend()
            .get()
    };
    assert!(bent(&synth, 60) > 40.0, "note 60 should start bent");
    assert!(bent(&synth, 64) > 40.0, "note 64 should start bent");

    // Per-Note Management Reset addressed to note 60 only.
    queue_midi(
        &mut synth,
        &[ev_per_note_management(1, 60, PerNoteManagement::Reset)],
    );
    synth.tick(&[], &mut output);

    assert!(
        bent(&synth, 60).abs() < 0.01,
        "note 60 per-note expression must be reset to 0, got {}",
        bent(&synth, 60)
    );
    assert!(
        bent(&synth, 64) > 40.0,
        "note 64 (unaddressed) must keep its bend, got {}",
        bent(&synth, 64)
    );
}

#[test]
fn a_note_pitch_retunes_only_the_addressed_note() {
    // Registered Per-Note Controller #3: Pitch 7.25 (M2-104 §7.4.15.2) sets an
    // absolute pitch for the addressed note. Note 60 retuned to note 69.0
    // (A440) should sound at 440 Hz; another note is untouched.
    let mut synth = sine_synth();

    queue_midi(
        &mut synth,
        &[ev_note_on(1, 60, 100), ev_note_on(1, 64, 100)],
    );
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Pitch 7.25 for note 60 = 69.0 (A440). Q7.25: 69 << 25. Registered
    // per-note controller index 3 (Pitch 7.25).
    // M2-115 §3: 69 as a 7-bit value, left-justified (shift 25).
    let value = ControlValue::new(69u32 << 25);
    let pitch = Ump::from(Message::midi2(
        MidiChannel::of(1),
        Voice2::RegisteredPerNote {
            note: NoteNumber::of(60),
            controller: RegisteredPerNoteController::Pitch,
            value,
        },
    ));
    queue_midi(&mut synth, &[pitch]);
    synth.tick(&[], &mut output);

    let freq = |synth: &PolySynth, note: u8| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(note))
            .unwrap()
            .base_note_freq()
            .get()
    };
    assert!(
        (freq(&synth, 60) - 440.0).abs() < 1.0,
        "note 60 retuned to A440, got {}",
        freq(&synth, 60)
    );
    // Note 64's default pitch (~329.6 Hz) must be untouched.
    assert!(
        (freq(&synth, 64) - 329.6).abs() < 2.0,
        "note 64 must keep its default pitch, got {}",
        freq(&synth, 64)
    );
}

#[test]
fn detach_freezes_the_note_against_channel_bends() {
    // Detach (D=1): the addressed voice keeps its current per-note bend but
    // stops responding to further per-note controllers (M2-104 §7.4.5).
    let mut synth = sine_synth();

    queue_midi(&mut synth, &[ev_note_on(1, 60, 100)]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Bend fully, then Detach.
    queue_midi(
        &mut synth,
        &[midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX)],
    );
    synth.tick(&[], &mut output);
    let bent = |synth: &PolySynth| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(60))
            .unwrap()
            .per_note_bend()
            .get()
    };
    let frozen_at = bent(&synth);
    assert!(frozen_at > 40.0, "note should be bent before detach");

    // Detach (D=1, S=0).
    queue_midi(
        &mut synth,
        &[ev_per_note_management(1, 60, PerNoteManagement::Detach)],
    );
    synth.tick(&[], &mut output);

    // A further per-note bend to zero must be IGNORED — the note holds its value.
    queue_midi(
        &mut synth,
        &[midi::per_note_pitch_bend(
            MidiChannel::of(1),
            60,
            0x8000_0000,
        )],
    );
    synth.tick(&[], &mut output);
    assert!(
        (bent(&synth) - frozen_at).abs() < 0.01,
        "detached note must ignore further per-note bend (held {frozen_at}, got {})",
        bent(&synth)
    );
}

#[test]
fn the_per_note_bend_sensitivity_rpn_sets_the_range() {
    // RPN #00/07 sets the per-note pitch-bend range (M2-104 §7.4.13). After a
    // 12-semitone sensitivity, a full per-note bend should reach ~12 semitones
    // (not the default 48).
    let mut synth = sine_synth();

    // Sensitivity RPN: 12 semitones (7.25 fixed-point).
    let sens = tutti_midi_protocol::PitchBendSensitivity::from_semitones(U7::of(12));
    let rpn = midi::registered(
        MidiChannel::of(1),
        tutti_ump::Rpn::PER_NOTE_PITCH_BEND_SENSITIVITY,
        sens.to_rpn_bits(),
    );
    queue_midi(&mut synth, &[ev_note_on(1, 60, 100), rpn]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Full per-note bend up — now clamped to the 12-semitone range.
    queue_midi(
        &mut synth,
        &[midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX)],
    );
    synth.tick(&[], &mut output);
    let bend = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.note() == NoteNumber::of(60))
        .unwrap()
        .per_note_bend()
        .get();
    assert!(
        (bend - 12.0).abs() < 0.5,
        "per-note bend should clamp to the 12-semitone sensitivity, got {bend}"
    );
}

/// A voice's sounding base frequency for a note number, plus whether it is the
/// freshest voice on it (the last one started).
fn hand_mpe() -> Hand {
    synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine),
    )
}

fn note_freqs(synth: &PolySynth, note: u8) -> Vec<f64> {
    synth
        .voices
        .iter()
        .filter(|v| v.is_active() && v.note() == NoteNumber::of(note))
        .map(|v| v.base_note_freq().get())
        .collect()
}

fn pitch_60(channel: u8, note: u8) -> Ump {
    pitch_of(channel, note, 60)
}

fn pitch_of(channel: u8, note: u8, hcu: u32) -> Ump {
    Ump::from(Message::midi2(
        MidiChannel::of(channel),
        Voice2::RegisteredPerNote {
            note: NoteNumber::of(note),
            controller: RegisteredPerNoteController::Pitch,
            value: ControlValue::new(hcu << 25),
        },
    ))
}

/// M2-104 Appendix C.3, Method 1: Per-Note Management sets Pitch 60.0 before Note
/// On #0, and the note sounds at 60.0. The Pitch arrives while no voice holds
/// Note Number 0, and the note that starts on it sounds at 60.0 (middle C,
/// about 261.6 Hz), where Note Number 0 alone would be about 8.2 Hz.
#[test]
fn a_pitch_sent_before_the_note_on_is_the_pitch_it_sounds_at() {
    let mut synth = hand_mpe();
    queue_midi(
        &mut synth,
        &[
            ev_per_note_management(1, 0, PerNoteManagement::DetachAndReset),
            pitch_60(1, 0),
        ],
    );
    let mut out = [0.0f32; 2];
    synth.tick(&[], &mut out);
    queue_midi(&mut synth, &[ev_note_on(1, 0, 100)]);
    synth.tick(&[], &mut out);
    let freqs = note_freqs(&synth, 0);
    assert_eq!(freqs.len(), 1);
    assert!((freqs[0] - 261.63).abs() < 0.5, "{freqs:?}");
}

/// M2-104 section 7.4.5: after Detach, the old note ignores Per-Note
/// Controllers and later changes apply to future notes only. Note 0 sounds as
/// 60.0; Detach, then Pitch 62.0, then a new Note On on the same Note Number:
/// the new note sounds 62.0 and the detached one stays at 60.0.
#[test]
fn a_pitch_after_a_detach_reaches_the_next_note_and_not_the_old_one() {
    let mut synth = hand_mpe();
    let mut out = [0.0f32; 2];
    queue_midi(&mut synth, &[pitch_60(1, 0), ev_note_on(1, 0, 100)]);
    synth.tick(&[], &mut out);
    queue_midi(
        &mut synth,
        &[
            ev_per_note_management(1, 0, PerNoteManagement::Detach),
            pitch_of(1, 0, 62),
        ],
    );
    synth.tick(&[], &mut out);
    assert!((note_freqs(&synth, 0)[0] - 261.63).abs() < 0.5);
    queue_midi(&mut synth, &[ev_note_on(1, 0, 100)]);
    synth.tick(&[], &mut out);
    let mut freqs = note_freqs(&synth, 0);
    freqs.sort_by(f64::total_cmp);
    assert!(
        (freqs[0] - 261.63).abs() < 0.5 && (freqs[1] - 293.66).abs() < 0.5,
        "{freqs:?}"
    );
}

/// M2-104 section 7.4.13: the Per-Note Pitch Bend sensitivity is common to the
/// Note Numbers of one channel. Channel 1 set to 12 semitones leaves channel
/// 2 at the default 48, so a full bend up reaches 12 on one and 48 on the
/// other.
#[test]
fn the_per_note_bend_sensitivity_is_one_channels() {
    let mut synth = hand_mpe();
    let mut out = [0.0f32; 2];
    let rpn = midi::registered(
        MidiChannel::of(1),
        tutti_ump::Rpn::PER_NOTE_PITCH_BEND_SENSITIVITY,
        tutti_midi_protocol::PitchBendSensitivity::from_semitones(U7::of(12)).to_rpn_bits(),
    );
    queue_midi(
        &mut synth,
        &[rpn, ev_note_on(1, 60, 100), ev_note_on(2, 60, 100)],
    );
    synth.tick(&[], &mut out);
    for channel in [1, 2] {
        queue_midi(
            &mut synth,
            &[midi::per_note_pitch_bend(
                MidiChannel::of(channel),
                60,
                u32::MAX,
            )],
        );
    }
    synth.tick(&[], &mut out);
    let bend = |channel: u8| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.channel() == MidiChannel::of(channel))
            .unwrap()
            .per_note_bend()
            .get()
    };
    assert!((bend(1) - 12.0).abs() < 0.5, "{}", bend(1));
    assert!((bend(2) - 48.0).abs() < 0.5, "{}", bend(2));
}

#[test]
fn reset_all_controllers_spares_per_note_state() {
    // Reset All Controllers (CC121) resets channel controllers + global pitch
    // bend but must NOT touch per-note controllers (M2-104 Appendix B.2).
    let mut synth = sine_synth();

    queue_midi(&mut synth, &[ev_note_on(1, 60, 100)]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    // Set a per-note bend.
    queue_midi(
        &mut synth,
        &[midi::per_note_pitch_bend(MidiChannel::of(1), 60, u32::MAX)],
    );
    synth.tick(&[], &mut output);

    // Reset All Controllers on channel 1.
    queue_midi(&mut synth, &[ev_cc(1, CCNumber::RESET_ALL, 0)]);
    synth.tick(&[], &mut output);

    let bend = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.note() == NoteNumber::of(60))
        .unwrap()
        .per_note_bend()
        .get();
    assert!(
        bend > 40.0,
        "Reset All Controllers must NOT clear per-note bend, got {bend}"
    );
}

#[test]
fn a_registered_brightness_controller_sets_only_the_addressed_slide() {
    // A Registered Per-Note Controller for Brightness (CC74 / SoundController
    // index 5) addressed to note X must set ONLY note X's slide.
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Saw)
            .filter(FilterType::Moog {
                cutoff: Hz::new(1000.0),
                resonance: Resonance::new(0.5),
                saturation: tutti_dsp::LadderSaturation::PerStage,
            })
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    // Two notes on the same channel.
    queue_midi(
        &mut synth,
        &[ev_note_on(1, 60, 100), ev_note_on(1, 64, 100)],
    );
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);
    assert_eq!(synth.active_voice_count(), 2);

    // Registered per-note Brightness (index 74) addressed to note 60, full value.
    queue_midi(
        &mut synth,
        &[Ump::from(Message::midi2(
            MidiChannel::of(1),
            Voice2::RegisteredPerNote {
                note: NoteNumber::of(60),
                controller: RegisteredPerNoteController::Brightness,
                value: ControlValue::MAX,
            },
        ))],
    );
    synth.tick(&[], &mut output);

    let slide = |synth: &PolySynth, note: u8| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(note))
            .unwrap()
            .mpe_state()
            .slide
    };
    assert_eq!(
        slide(&synth, 60),
        Normalized::of(1.0),
        "note 60 slide should be full"
    );
    // The unaddressed voice must keep its neutral default (center = no timbre
    // shift), not be dragged along with note 60.
    assert_eq!(
        slide(&synth, 64),
        crate::mpe::SLIDE_CENTER,
        "note 64 (unaddressed) slide must stay at center"
    );
}

#[test]
fn a_per_note_gain_addresses_only_one_voice() {
    // Per-note Volume (CC7) — as clip Gain lanes emit it (Assignable index 7)
    // and as a Registered Volume controller — must reach the addressed voice
    // as gain, and leave others at unity.
    let mut synth = sine_synth();

    queue_midi(
        &mut synth,
        &[ev_note_on(1, 60, 100), ev_note_on(1, 64, 100)],
    );
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    let gain = |synth: &PolySynth, note: u8| {
        synth
            .voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(note))
            .unwrap()
            .mpe_state()
            .gain
            .get()
    };
    // Fresh voices are at unity gain.
    assert!((gain(&synth, 60) - 1.0).abs() < 0.01);
    assert!((gain(&synth, 64) - 1.0).abs() < 0.01);

    // Assignable per-note CC7 (the clip Gain-lane encoding) → half gain on 60.
    queue_midi(
        &mut synth,
        &[Ump::from(Message::midi2(
            MidiChannel::of(1),
            Voice2::AssignablePerNote {
                note: NoteNumber::of(60),
                controller: 7,
                value: ControlValue::CENTER,
            },
        ))],
    );
    synth.tick(&[], &mut output);
    assert!(
        (gain(&synth, 60) - 0.5).abs() < 0.02,
        "note 60 gain should follow CC7, got {}",
        gain(&synth, 60)
    );
    assert!(
        (gain(&synth, 64) - 1.0).abs() < 0.01,
        "note 64 (unaddressed) gain must stay unity, got {}",
        gain(&synth, 64)
    );
}

#[test]
fn a_note_pressure_reaches_only_its_voice() {
    let mut synth = sine_synth();

    // Play notes on two different channels
    let note1 = ev_note_on(1, 60, 100);
    let note2 = ev_note_on(2, 64, 100);
    queue_midi(&mut synth, &[note1, note2]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Native per-note pressure addressed to the ch1 note (60) only. Classic-MPE
    // channel pressure is rewritten to this form at the input edge.
    let pressure = midi::poly_pressure(MidiChannel::of(1), 60, u32::MAX);
    queue_midi(&mut synth, &[pressure]);
    synth.tick(&[], &mut output);

    let voice_ch1 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    let voice_ch2 = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(2))
        .unwrap();

    assert_eq!(
        voice_ch1.mpe_state().pressure,
        Normalized::of(1.0),
        "the addressed note should have full pressure"
    );
    assert_eq!(
        voice_ch2.mpe_state().pressure,
        Normalized::of(0.0),
        "the other note should have no pressure"
    );
}

#[test]
fn a_note_slide_reaches_only_its_voice() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Saw)
            .filter(FilterType::Moog {
                cutoff: Hz::new(1000.0),
                resonance: Resonance::new(0.5),
                saturation: tutti_dsp::LadderSaturation::PerStage,
            })
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    // Play note on channel 1
    let note1 = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note1]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Native per-note CC74 (slide) addressed to the ch1 note (60). Classic-MPE
    // channel CC74 is rewritten to this form at the input edge.
    let slide = Ump::from(Message::midi2(
        MidiChannel::of(1),
        Voice2::AssignablePerNote {
            note: NoteNumber::of(60),
            controller: 74,
            value: ControlValue::MAX,
        },
    ));
    queue_midi(&mut synth, &[slide]);
    synth.tick(&[], &mut output);

    let voice = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    assert_eq!(
        voice.mpe_state().slide,
        Normalized::of(1.0),
        "the addressed note should have full slide"
    );
}

#[test]
fn a_channel_bend_is_the_channels_and_sets_no_per_note_pitch() {
    let mut synth = sine_synth();

    // A channel bend is the channel's: it moves every note on it.
    let note1 = ev_note_on(0, 60, 100);
    let note2 = ev_note_on(0, 64, 100);
    queue_midi(&mut synth, &[note1, note2]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    // Global pitch bend should NOT set MPE state
    let bend = ev_bend(0, 16383);
    queue_midi(&mut synth, &[bend]);
    synth.tick(&[], &mut output);

    // Both voices sound exactly the channel's bend from their keys: the
    // wheel is the channel's, and no per-note pitch comes of it.
    for voice in &synth.voices {
        if voice.is_active() {
            let wheel = 12.0 * synth.bend_ratio(voice.channel()).log2();
            assert!(wheel.abs() > 0.5, "precondition: the wheel moved");
            assert!(
                (voice.per_note_bend().get() - wheel).abs() < 0.01,
                "a channel bend should not set a per-note pitch bend"
            );
            assert!(voice.tuned().is_none());
        }
    }
}

#[test]
fn per_note_pressure_raises_the_amplitude() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.1),
            }),
    );

    // Play note
    let note = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note]);

    // Render baseline with no pressure
    let mut output = [0.0f32; 2];
    let mut max_no_pressure = 0.0f32;
    for _ in 0..2000 {
        synth.tick(&[], &mut output);
        max_no_pressure = max_no_pressure.max(output[0].abs().max(output[1].abs()));
    }

    // Apply full pressure as a native per-note pressure on the note (60).
    let pressure = midi::poly_pressure(MidiChannel::of(1), 60, u32::MAX);
    queue_midi(&mut synth, &[pressure]);

    let mut max_with_pressure = 0.0f32;
    for _ in 0..2000 {
        synth.tick(&[], &mut output);
        max_with_pressure = max_with_pressure.max(output[0].abs().max(output[1].abs()));
    }

    assert!(
        max_with_pressure > max_no_pressure * 1.1,
        "Pressure should increase amplitude: no_pressure={}, with_pressure={}",
        max_no_pressure,
        max_with_pressure
    );
}

#[test]
fn a_new_note_starts_with_default_expression() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr {
                attack: Seconds::new(0.001),
                decay: Seconds::new(0.0),
                sustain: Amplitude::new(1.0),
                release: Seconds::new(0.05),
            }),
    );

    // Play note, set pressure, release, play again
    let note_on = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note_on]);
    let mut output = [0.0f32; 2];
    synth.tick(&[], &mut output);

    let pressure = ev_aftertouch(1, 127);
    queue_midi(&mut synth, &[pressure]);
    synth.tick(&[], &mut output);

    // Release and wait for voice to finish
    let note_off = ev_note_off(1, 60);
    queue_midi(&mut synth, &[note_off]);
    for _ in 0..10000 {
        synth.tick(&[], &mut output);
    }

    // Play again on channel 1
    let note_on2 = ev_note_on(1, 60, 100);
    queue_midi(&mut synth, &[note_on2]);
    synth.tick(&[], &mut output);

    let voice = synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    assert_eq!(
        voice.mpe_state().pressure,
        Normalized::of(0.0),
        "New note should have reset MPE pressure"
    );
}

/// A block far longer than 64 frames renders every frame, with
/// MIDI landing inside it past frame 64 — and is sample-identical to the
/// same audio rendered as eight 64-frame blocks.
///
/// The renderer has no block-sized scratch; the identity with short
/// blocks is what shows the long block is not merely non-silent but
/// *right* — control steps, glides and event offsets all land where they
/// would have.
#[test]
fn a_long_block_renders_every_frame_like_short_blocks() {
    let config = || {
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .oscillator(OscillatorType::Saw)
            .filter(FilterType::Svf {
                cutoff: Hz::new(3_000.0),
                q: crate::SvfQ::of(tutti_units::Q::new(1.0)),
                mode: crate::SvfMode::Lowpass,
            })
            .portamento(Some(
                PortamentoConfig::new()
                    .mode(PortamentoMode::Always)
                    .curve(Law::Linear)
                    .time(crate::GlideTime::of(tutti_units::Seconds::new(0.004)))
                    .constant_time(true),
            ))
    };

    // One 512-frame block: a note at 0, a second note at 200 (gliding in),
    // the first released at 300.
    let mut long = synth(config());
    queue_midi_at(
        &mut long,
        &[
            (0, ev_note_on(0, 60, 100)),
            (200, ev_note_on(0, 67, 100)),
            (300, ev_note_off(0, 60)),
        ],
    );
    let (mut l_long, mut r_long) = (vec![0.0f32; 512], vec![0.0f32; 512]);
    long.render_planar(&mut l_long, &mut r_long);

    // The same events, rebased into eight 64-frame blocks.
    let mut short = synth(config());
    let (mut l_short, mut r_short) = (Vec::new(), Vec::new());
    for block in 0..8 {
        match block {
            0 => queue_midi(&mut short, &[ev_note_on(0, 60, 100)]),
            3 => queue_midi_at(&mut short, &[(8, ev_note_on(0, 67, 100))]),
            4 => queue_midi_at(&mut short, &[(44, ev_note_off(0, 60))]),
            _ => {}
        }
        let (mut l, mut r) = ([0.0f32; 64], [0.0f32; 64]);
        short.render_planar(&mut l, &mut r);
        l_short.extend_from_slice(&l);
        r_short.extend_from_slice(&r);
    }

    let tail_peak = l_long[448..].iter().fold(0.0f32, |a, s| a.max(s.abs()));
    assert!(
        tail_peak > 0.01,
        "the last 64 frames of the long block are silent"
    );
    assert_eq!(
        l_long, l_short,
        "left: one 512-frame block differs from eight 64-frame blocks"
    );
    assert_eq!(
        r_long, r_short,
        "right: one 512-frame block differs from eight 64-frame blocks"
    );
    assert_eq!(long.active_voice_count(), short.active_voice_count());
}

/// A portamento glide sounds the same through `process` as through `tick`.
///
/// Rendering a whole MIDI sub-block at the glide's final pitch would make
/// a staircase, one step per block, always ahead of the true glide; the
/// phase error that leaves accumulates, so the waveforms would drift apart
/// even though their pitch at any block boundary agrees. Both paths run
/// the same renderer, and inside a control step the pitch ramps per
/// sample.
///
/// Not asserted bit-identical: `tick` takes a control step every sample and
/// `process` every 16, and between them the pitch ramps linearly rather
/// than along the glide's exponential curve.
#[test]
fn process_and_tick_agree_through_a_glide() {
    let config = || {
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .voice_mode(VoiceMode::Mono)
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr::new(
                Seconds::new(0.001),
                Seconds::new(0.0),
                Amplitude::new(1.0),
                Seconds::new(0.1),
            ))
            .portamento(Some(
                PortamentoConfig::new()
                    .mode(PortamentoMode::Always)
                    .curve(Law::Linear)
                    .time(crate::GlideTime::of(tutti_units::Seconds::new(0.05)))
                    .constant_time(true),
            ))
    };
    const BLOCKS: usize = 60;

    let mut ticked = synth(config());
    let mut blocked = synth(config());
    let mut via_tick = Vec::new();
    let mut via_process = Vec::new();
    for block in 0..BLOCKS {
        let events: &[Ump] = match block {
            0 => &[ev_note_on(0, 48, 100)],
            // Three octaves up over 50 ms, well after the attack.
            10 => &[ev_note_on(0, 84, 100)],
            _ => &[],
        };
        queue_midi(&mut ticked, events);
        queue_midi(&mut blocked, events);

        let mut frame = [0.0f32; 2];
        for _ in 0..64 {
            ticked.tick(&[], &mut frame);
            via_tick.push(frame[0]);
        }
        let (mut l, mut r) = ([0.0f32; 64], [0.0f32; 64]);
        blocked.render_planar(&mut l, &mut r);
        via_process.extend_from_slice(&l);
    }

    let glide = 10 * 64..BLOCKS * 64;
    let worst = glide
        .clone()
        .map(|i| (via_tick[i] - via_process[i]).abs())
        .fold(0.0f32, f32::max);
    let level = via_tick[glide].iter().fold(0.0f32, |a, s| a.max(s.abs()));
    assert!(level > 0.1, "the glide is inaudible");
    assert!(
        worst < 0.01 * level,
        "tick and process diverge by {worst} (level {level}) during the glide"
    );
}

/// Each note of a chord struck together gets its own stack of random
/// start phases, and the lanes really start on them.
///
/// Phases drawn once per note-on into a shared table would make every
/// note of a chord read the last draw, so all stacks would start
/// identically: the transient spike `phase_randomize` exists to avoid,
/// summed across the chord.
///
/// Both notes are the same pitch (on two channels) with no detune, so all
/// six lanes run at one increment and their phases after the first block
/// differ exactly as their start phases did.
#[test]
fn a_chord_gets_a_distinct_phase_stack_per_voice() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .oscillator(OscillatorType::Saw)
            .unison(
                UnisonConfig::new()
                    .voice_count(UnisonVoices::of(3))
                    .detune(tutti_units::CentsSpan::of(0.0))
                    .spread(Spread::new(0.0))
                    .phase_randomize(true),
            ),
    );
    queue_midi(
        &mut synth,
        &[ev_note_on(0, 60, 100), ev_note_on(1, 60, 100)],
    );
    let (mut l, mut r) = ([0.0f32; 64], [0.0f32; 64]);
    synth.render_planar(&mut l, &mut r);

    let phases: Vec<Vec<f32>> = (0..2)
        .map(|v| {
            (0..3)
                .map(|s| synth.bank.phase(synth.bank.lane(v, s)))
                .collect()
        })
        .collect();
    assert!(
        synth.voices.iter().all(|v| v.is_active()),
        "both notes should be sounding"
    );
    assert_ne!(
        phases[0], phases[1],
        "both voices of the chord started in phase: {phases:?}"
    );
    for stack in &phases {
        assert!(
            stack.windows(2).all(|w| (w[0] - w[1]).abs() > 1e-4),
            "a stack's sub-voices share a phase: {stack:?}"
        );
    }
}

/// A stolen voice changes level without a click.
///
/// The new note's velocity differs from the old one's. The voice is still
/// sounding, so its gain must ramp to the new level; stepping it in one
/// sample puts a discontinuity of `x * (g_old - g_new)` in the output.
///
/// The steal is timed to land near a peak of a 110 Hz sine, where that step
/// is largest: the steady sine moves at most `2π·110/48000 ≈ 0.014` of its
/// peak per sample, and the step would be about 0.7 of it.
#[test]
fn a_steal_at_a_different_velocity_does_not_click() {
    let mut synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .steal(tutti_voicing::Steal::By(tutti_voicing::Order::Oldest))
            .oscillator(OscillatorType::Sine)
            .envelope(Adsr::new(
                Seconds::new(0.001),
                Seconds::new(0.0),
                Amplitude::new(1.0),
                Seconds::new(0.1),
            )),
    );
    queue_midi(&mut synth, &[ev_note_on(0, 45, 127)]);
    let mut frame = [0.0f32; 2];
    let mut peak = 0.0f32;
    for _ in 0..4800 {
        synth.tick(&[], &mut frame);
        peak = peak.max(frame[0].abs());
    }
    // Advance to near a peak, then steal on another channel at low velocity.
    let mut prev = frame[0];
    while frame[0].abs() < 0.8 * peak {
        synth.tick(&[], &mut frame);
        prev = frame[0];
    }
    queue_midi(&mut synth, &[ev_note_on(1, 45, 20)]);
    let mut worst = 0.0f32;
    for _ in 0..256 {
        synth.tick(&[], &mut frame);
        worst = worst.max((frame[0] - prev).abs());
        prev = frame[0];
    }
    assert_eq!(
        synth.active_voice_count(),
        1,
        "the steal should reuse the one voice"
    );
    assert!(
        worst < 0.2 * peak,
        "the steal stepped the output by {worst} (peak {peak})"
    );
}

/// Reset All Controllers leaves the cutoff where the patch put it.
///
/// Setting the CC74 position to 0.0 instead would read, through the
/// `4^(v - 0.5)` map, as half the cutoff.
#[test]
fn reset_all_controllers_leaves_the_cutoff_alone() {
    let config = || {
        SynthConfig::new()
            .polyphony(NonZeroUsize::MIN)
            .oscillator(OscillatorType::Saw)
            .filter(FilterType::Svf {
                cutoff: Hz::new(600.0),
                q: crate::SvfQ::BUTTERWORTH,
                mode: crate::SvfMode::Lowpass,
            })
    };
    let render = |reset: bool| {
        let mut s = synth(config());
        let mut events = vec![ev_note_on(0, 45, 100)];
        if reset {
            events.push(ev_cc(0, CCNumber::RESET_ALL, 0));
        }
        queue_midi(&mut s, &events);
        let (mut l, mut r) = ([0.0f32; 64], [0.0f32; 64]);
        let mut out = Vec::new();
        for _ in 0..60 {
            s.render_planar(&mut l, &mut r);
            out.extend_from_slice(&l);
        }
        out
    };
    let rms = |x: &[f32]| (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    let (plain, reset) = (render(false), render(true));
    let (a, b) = (rms(&plain[1024..]), rms(&reset[1024..]));
    assert!(
        (a - b).abs() / a < 0.01,
        "Reset All Controllers moved the level from {a} to {b}"
    );
}

/// The voices and the bank are sized to the unison count the config holds,
/// at the ceiling of 16 too.
#[test]
fn the_unison_ceiling_sizes_the_voices_and_the_bank() {
    let synth = synth(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(2).unwrap())
            .unison(UnisonConfig::new().voice_count(UnisonVoices::of(UnisonVoices::MAX))),
    );
    assert_eq!(synth.unison_voice_count(), UnisonVoices::of(16));
    assert_eq!(synth.voices[0].sub_voice_count(), 16);
    assert_eq!(
        synth.bank.lane(1, 0),
        16,
        "the bank's stride disagrees with the engine"
    );
}

/// A fork of the synth renders the master volume and unison it was taken
/// with, audibly: for each param, a move set through the synth's
/// `ParamSet` after a fork is not in that fork's render, and one before a
/// fork is (the `ParamNode` fork `param_parts` inserts). Each rendered fork is handed its own
/// chord, as its clip would.
#[test]
fn a_fork_renders_the_volume_and_unison_it_was_taken_with() {
    use tutti_graph_node::ParamFork;
    let live = || {
        let synth = synth(
            SynthConfig::new()
                .polyphony(NonZeroUsize::new(4).unwrap())
                .voice_mode(VoiceMode::Poly)
                .oscillator(OscillatorType::Saw)
                .unison(
                    UnisonConfig::new()
                        .voice_count(UnisonVoices::of(3))
                        .detune(tutti_units::CentsSpan::of(15.0))
                        .spread(Spread::new(0.5))
                        .phase_randomize(false),
                )
                .volume(tutti_units::Amplitude::new(0.5)),
        );
        synth.synth
    };
    let render = |fork: PolySynth| {
        let mut fork = Hand::new(fork);
        queue_midi(&mut fork, &[ev_note_on(0, 60, 100), ev_note_on(0, 64, 100)]);
        let (mut l, mut r) = (vec![0.0f32; 2_048], vec![0.0f32; 2_048]);
        fork.render_planar(&mut l, &mut r);
        (l, r)
    };
    for (param, value) in [
        (tutti_units::UnitParam::Volume, 0.9),
        (tutti_units::UnitParam::Detune, 40.0),
        (tutti_units::UnitParam::StereoSpread, 1.0),
    ] {
        let synth = live();
        let source = ParamFork::new(&synth);
        let baseline = render(source.fork_node());
        assert!(baseline.0.iter().any(|&s| s != 0.0), "the chord sounds");
        let taken = source.fork_node();
        assert_eq!(
            source.params().set(param, value),
            Ok(()),
            "{param:?} is addressable"
        );
        assert_eq!(
            render(taken),
            baseline,
            "{param:?}: a live move reached the fork"
        );
        assert_ne!(
            render(source.fork_node()),
            baseline,
            "{param:?}: a fork taken after the move does not hear it"
        );
    }
}

// --- One behaviour on either wire ---

fn ump(message: Message) -> Ump {
    Ump::from(message)
}

fn address(channel: u8) -> Address {
    Address {
        group: MidiGroup::FIRST,
        channel: MidiChannel::of(channel),
    }
}

/// Voices whose key is still held.
fn sounding(synth: &PolySynth) -> usize {
    (0..synth.allocator.slots().len())
        .filter(|&i| synth.allocator.holds_of(i).is_some_and(|h| h.key()))
        .count()
}

fn poly_synth() -> PolySynth {
    PolySynth::from(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly),
    )
}

/// A MIDI 1.0 Note On and the MIDI 2.0 Note On that translates it claim the same
/// voice: same note, channel and velocity, which is the figure translation
/// scales to.
#[test]
fn a_midi1_and_a_midi2_note_on_claim_the_same_voice() {
    let wide = NoteVelocity::from(U7::of(100)).get();
    let m1 = Message::Midi1(
        address(3),
        Voice1::NoteOn {
            note: NoteNumber::of(64),
            velocity: U7::of(100),
        },
    );
    let m2 = Message::Midi2(
        address(3),
        Voice2::NoteOn {
            note: NoteNumber::of(64),
            velocity: NoteVelocity::new(wide),
            attribute: Attribute::None,
        },
    );
    for message in [m1, m2] {
        let mut synth = poly_synth();
        synth.apply_midi(ump(message));
        assert_eq!(synth.active_voice_count(), 1, "{message:?}");
        let slot = &synth.allocator.slots()[0];
        assert_eq!(slot.note(), NoteNumber::of(64), "{message:?}");
        assert_eq!(slot.channel(), MidiChannel::of(3), "{message:?}");
        assert_eq!(
            slot.velocity(),
            NoteVelocity::new(wide).velocity(),
            "{message:?} sounds at the translated velocity"
        );
    }
}

/// Every way to end a note ends it: a Note Off on either wire, and a MIDI 1.0
/// Note On at velocity 0 (M2-104 App. D.3.1).
#[test]
fn every_note_off_form_releases_the_note() {
    let note = NoteNumber::of(60);
    let on = Message::Midi1(
        address(0),
        Voice1::NoteOn {
            note,
            velocity: U7::of(90),
        },
    );
    let offs = [
        Message::Midi1(
            address(0),
            Voice1::NoteOff {
                note,
                velocity: U7::of(0),
            },
        ),
        Message::Midi1(
            address(0),
            Voice1::NoteOn {
                note,
                velocity: U7::of(0),
            },
        ),
        Message::Midi2(
            address(0),
            Voice2::NoteOff {
                note,
                velocity: NoteVelocity::MIN,
                attribute: Attribute::None,
            },
        ),
    ];
    for off in offs {
        let mut synth = poly_synth();
        synth.apply_midi(ump(on));
        assert_eq!(sounding(&synth), 1, "{off:?}");
        synth.apply_midi(ump(off));
        assert_eq!(sounding(&synth), 0, "{off:?}");
    }
}

/// A MIDI 2.0 Note On at velocity 0 is a Note On (M2-104 §7.4.2): it holds a
/// key until its Note Off, unlike the MIDI 1.0 one, which is a Note Off.
#[test]
fn a_midi_2_note_on_at_velocity_0_holds_its_key() {
    let note = NoteNumber::of(60);
    let mut synth = poly_synth();
    synth.apply_midi(ump(Message::Midi2(
        address(0),
        Voice2::NoteOn {
            note,
            velocity: NoteVelocity::MIN,
            attribute: Attribute::None,
        },
    )));
    assert_eq!(sounding(&synth), 1, "the key is held");
    synth.apply_midi(ump(Message::Midi2(
        address(0),
        Voice2::NoteOff {
            note,
            velocity: NoteVelocity::MIN,
            attribute: Attribute::None,
        },
    )));
    assert_eq!(sounding(&synth), 0, "its Note Off releases it");
}

/// Pitch bend and the sustain pedal act alike from either wire.
#[test]
fn midi1_and_midi2_controllers_reach_the_same_state() {
    let bend14 = 12_288u16;
    let wide_bend = BendValue::from(U14::of(bend14)).get();
    let expected = BendValue::new(wide_bend).bipolar();
    for message in [
        Message::Midi1(address(0), Voice1::PitchBend(U14::of(bend14))),
        Message::Midi2(address(0), Voice2::PitchBend(BendValue::new(wide_bend))),
    ] {
        let mut synth = poly_synth();
        synth.apply_midi(ump(message));
        // The synth keeps where the pitch stands: the wheel times the range.
        assert_eq!(
            synth.bends[MidiChannel::FIRST.index()],
            synth.config.pitch_bend_range * expected.get(),
            "{message:?}"
        );
    }

    let sustain = |message: Message| {
        let mut synth = poly_synth();
        let note = NoteNumber::of(60);
        synth.apply_midi(ump(Message::Midi1(
            address(0),
            Voice1::NoteOn {
                note,
                velocity: U7::of(90),
            },
        )));
        synth.apply_midi(ump(message));
        synth.apply_midi(ump(Message::Midi1(
            address(0),
            Voice1::NoteOff {
                note,
                velocity: U7::of(0),
            },
        )));
        synth.allocator.holds_of(0).is_some_and(|h| h.sustained())
    };
    let pedal = CCNumber::SUSTAIN;
    assert!(sustain(Message::Midi1(
        address(0),
        Voice1::ControlChange {
            controller: pedal,
            value: U7::of(127)
        }
    )));
    assert!(sustain(Message::Midi2(
        address(0),
        Voice2::ControlChange {
            controller: pedal,
            value: ControlValue::from(U7::of(127))
        }
    )));
    assert!(!sustain(Message::Midi1(
        address(0),
        Voice1::ControlChange {
            controller: pedal,
            value: U7::of(0)
        }
    )));
}

fn mpe_synth() -> PolySynth {
    PolySynth::from(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Poly),
    )
}

/// What a voice sounds, as an offset from its key's equal-tempered frequency
/// (A4 = 440 Hz) in semitones: the analytic figure of the per-note pitch
/// (channel bend not removed: these tests leave the channel's wheel centred).
trait SoundsAt {
    fn per_note_bend(&self) -> tutti_units::Semitones;
}

impl SoundsAt for SynthVoice {
    fn per_note_bend(&self) -> tutti_units::Semitones {
        let key = 440.0_f64 * 2.0_f64.powf((f64::from(self.note().get()) - 69.0) / 12.0);
        tutti_units::Semitones::new(12.0 * (self.sounding_freq().get() / key).log2())
    }
}

fn voice_of(synth: &PolySynth, note: u8) -> &SynthVoice {
    synth
        .voices
        .iter()
        .find(|v| v.is_active() && v.note() == NoteNumber::of(note))
        .expect("the note sounds")
}

/// Per-Note Management read from literal words (M2-104 Figure 51: D is bit 1
/// and S bit 0), so neither the encoder nor the decoder can be wrong in step
/// with the other.
#[test]
fn per_note_management_flags_are_read_from_the_spec_bits() {
    let on = ump(Message::Midi2(
        address(1),
        Voice2::NoteOn {
            note: NoteNumber::of(60),
            velocity: NoteVelocity::new(0xC000),
            attribute: Attribute::None,
        },
    ));
    let bend = |value: u32| {
        ump(Message::Midi2(
            address(1),
            Voice2::PerNotePitchBend {
                note: NoteNumber::of(60),
                value: BendValue::new(value),
            },
        ))
    };

    // D = 1: the bend freezes.
    let mut synth = mpe_synth();
    synth.apply_midi(on);
    synth.apply_midi(bend(0xFFFF_FFFF));
    let held = voice_of(&synth, 60).per_note_bend().get();
    assert!(held > 0.0);
    synth.apply_midi(Ump([0x40F1_3C02, 0, 0, 0]));
    synth.apply_midi(bend(0x8000_0000));
    assert_eq!(voice_of(&synth, 60).per_note_bend().get(), held);

    // S = 1: the bend resets, and the note keeps responding.
    let mut synth = mpe_synth();
    synth.apply_midi(on);
    synth.apply_midi(bend(0xFFFF_FFFF));
    synth.apply_midi(Ump([0x40F1_3C01, 0, 0, 0]));
    assert_eq!(voice_of(&synth, 60).per_note_bend().get(), 0.0);
    synth.apply_midi(bend(0xFFFF_FFFF));
    assert_eq!(voice_of(&synth, 60).per_note_bend().get(), held);
}

/// A note with a reserved attribute type (4 and up) sounds and ends: Table 8
/// (M2-104 §7.4.14) reserves the types for senders and gives a receiver no rule
/// for them, so the attribute is not read. `midi2` refused the packet, so the note was dropped and an off for it left the voice stuck.
#[test]
fn a_reserved_attribute_type_does_not_stop_a_note() {
    let reserved = midi::reserved_attribute(5, 0x1234);
    let mut synth = poly_synth();
    synth.apply_midi(ump(Message::Midi2(
        address(0),
        Voice2::NoteOn {
            note: NoteNumber::of(60),
            velocity: NoteVelocity::CENTER,
            attribute: reserved,
        },
    )));
    assert_eq!(sounding(&synth), 1);
    synth.apply_midi(ump(Message::Midi2(
        address(0),
        Voice2::NoteOff {
            note: NoteNumber::of(60),
            velocity: NoteVelocity::MIN,
            attribute: reserved,
        },
    )));
    assert_eq!(sounding(&synth), 0);
}

/// An Assignable Per-Note Controller whose index byte has the high bit set is
/// not CC74 or CC7.
#[test]
fn an_assignable_per_note_index_is_a_whole_byte() {
    let drive = |controller: u8| {
        let mut synth = mpe_synth();
        synth.apply_midi(ump(Message::Midi2(
            address(1),
            Voice2::NoteOn {
                note: NoteNumber::of(60),
                velocity: NoteVelocity::CENTER,
                attribute: Attribute::None,
            },
        )));
        let before = voice_of(&synth, 60).mpe_state().slide.get();
        synth.apply_midi(ump(Message::Midi2(
            address(1),
            Voice2::AssignablePerNote {
                note: NoteNumber::of(60),
                controller,
                value: ControlValue::MAX,
            },
        )));
        (before, voice_of(&synth, 60).mpe_state().slide.get())
    };
    let (before, after) = drive(74);
    assert_ne!(before, after, "index 74 is slide");
    let (before, after) = drive(0xCA);
    assert_eq!(before, after, "index 0xCA is not");
}

/// MIDI 1.0 controller and pressure values are translated by translation's
/// scaler, to exact figures: 64 is the centre, 127 is full. A Control Change 1
/// is the MSB of a 14-bit controller (M1 p.12: its LSB is 0 until a CC 33
/// says), so the wheel reads the MSB's 14-bit position: `value * 128 / 16383`.
#[test]
fn midi1_values_scale_to_exact_figures() {
    let mut synth = mpe_synth();
    let note = NoteNumber::of(60);
    synth.apply_midi(ump(Message::Midi1(
        address(1),
        Voice1::NoteOn {
            note,
            velocity: U7::of(100),
        },
    )));
    // M2-115 section 3 upscales 0, 64 and 127 to the minimum, centre and maximum words.
    for (value, word) in [(0, 0), (64, 0x8000_0000_u32), (127, u32::MAX)] {
        synth.apply_midi(ump(Message::Midi1(
            address(1),
            Voice1::ControlChange {
                controller: CCNumber::MOD_WHEEL,
                value: U7::of(value),
            },
        )));
        assert_eq!(
            synth
                .allocator
                .channel_state(MidiChannel::of(1))
                .modulation(),
            Normalized::clamped(f64::from(value) * 128.0 / 16383.0),
            "CC1 = {value}"
        );
        synth.apply_midi(ump(Message::Midi1(
            address(1),
            Voice1::PolyPressure {
                note,
                pressure: U7::of(value),
            },
        )));
        assert_eq!(
            voice_of(&synth, 60).mpe_state().pressure.get(),
            f64::from(word) / f64::from(u32::MAX),
            "pressure = {value}"
        );
    }
}

/// Reset All Controllers (RP-015) returns the modulation wheel to 0 and does
/// not reset the sound controllers (CC 70-79), so CC 71 and CC 74 keep their
/// positions.
#[test]
fn reset_all_controllers_keeps_the_sound_controllers() {
    let mut s = synth(SynthConfig::new().polyphony(NonZeroUsize::new(2).unwrap()));
    queue_midi(
        &mut s,
        &[
            ev_note_on(0, 60, 100),
            ev_cc(0, CCNumber::MOD_WHEEL, 100),
            ev_cc(0, CCNumber::BRIGHTNESS, 0),
            ev_cc(0, CCNumber::RESONANCE, 127),
        ],
    );
    let mut out = [0.0f32; 2];
    s.tick(&[], &mut out);
    let (cutoff, resonance) = s.voices[0].sound_controllers();
    assert_eq!(
        (cutoff, resonance),
        (Normalized::of(0.0), Normalized::of(1.0)),
        "the controllers were set"
    );
    let wheel = |s: &PolySynth| s.allocator.channel_state(MidiChannel::of(0)).modulation();
    assert!(wheel(&s).get() > 0.5);

    queue_midi(&mut s, &[ev_cc(0, CCNumber::RESET_ALL, 0)]);
    s.tick(&[], &mut out);
    assert_eq!(s.voices[0].sound_controllers(), (cutoff, resonance));
    assert_eq!(wheel(&s), Normalized::of(0.0));
}

/// A channel's bend is its own: the synth holds no MPE zone, so a bend on
/// channel 0 reaches no other channel (the MPE transform copies a manager's
/// bend onto each member channel, as that channel's own message).
#[test]
fn a_channels_bend_reaches_no_other_channel() {
    let mut synth = poly_synth();
    synth.apply_midi(ump(Message::Midi2(
        address(0),
        Voice2::PitchBend(BendValue::MIN),
    )));
    assert_ne!(synth.bends[0].get(), 0.0, "channel 0 moved");
    assert_eq!(synth.bends[5].get(), 0.0, "channel 5 did not");
}

/// Letting go of the sounding key in a mono synth returns to the most recent
/// key still held (tutti's rule), and the voice then plays that key: the
/// return starts from the note-off, so the synth must carry it out.
#[test]
fn a_mono_synth_returns_to_the_held_key_and_sounds_it() {
    let on = |k, v| {
        ump(Message::Midi1(
            address(0),
            Voice1::NoteOn {
                note: NoteNumber::of(k),
                velocity: U7::of(v),
            },
        ))
    };
    let off = |k| {
        ump(Message::Midi1(
            address(0),
            Voice1::NoteOff {
                note: NoteNumber::of(k),
                velocity: U7::of(0),
            },
        ))
    };
    let mut synth = PolySynth::from(
        SynthConfig::new()
            .polyphony(NonZeroUsize::new(4).unwrap())
            .voice_mode(VoiceMode::Mono),
    );
    synth.apply_midi(on(60, 100));
    synth.apply_midi(on(64, 90));
    assert_eq!(synth.voices[0].note(), NoteNumber::of(64));
    synth.apply_midi(off(64));
    assert_eq!(synth.active_voice_count(), 1);
    assert_eq!(
        synth.voices[0].note(),
        NoteNumber::of(60),
        "back to the held key"
    );
    assert_eq!(synth.allocator.slots()[0].note(), NoteNumber::of(60));
    synth.apply_midi(off(60));
    assert!(
        synth.allocator.slots()[0].is_releasing(),
        "the last key released it"
    );
}

/// **A synth plays one Group's channels** (M2-104 section 2.1.2, Appendix
/// B.1: a Group is a channel space of its own): a note in Group 2 is not
/// played by a synth of Group 1, whichever channel it names, and a synth built
/// for Group 2 plays it and not Group 1's.
#[test]
fn a_synth_plays_its_own_groups_channels_only() {
    let group2 = MidiGroup::of(1);
    let note = |group: MidiGroup| {
        midi::note_on(
            Address::new(group, MidiChannel::FIRST),
            60,
            NoteVelocity::from(U7::of(100)).get(),
        )
    };
    let mut first = synth(SynthConfig::new());
    first.apply_midi(note(group2));
    assert_eq!(first.active_voice_count(), 0, "Group 2 is not Group 1's");
    first.apply_midi(note(MidiGroup::FIRST));
    assert_eq!(first.active_voice_count(), 1);

    let mut second = synth(SynthConfig::new().group(group2));
    second.apply_midi(note(MidiGroup::FIRST));
    assert_eq!(second.active_voice_count(), 0, "Group 1 is not Group 2's");
    second.apply_midi(note(group2));
    assert_eq!(second.active_voice_count(), 1);
}

// ---- channel controllers, glide and Reset All Controllers (MIDI L4c) ----

/// A steady sine voice per note, no filter, so the level of a note is its own.
fn steady(extra: impl FnOnce(&mut SynthConfig)) -> Hand {
    let mut config = SynthConfig::new()
        .polyphony(NonZeroUsize::new(4).unwrap())
        .voice_mode(VoiceMode::Poly)
        .oscillator(OscillatorType::Sine)
        .filter(FilterType::None)
        .envelope(Adsr {
            attack: Seconds::new(0.001),
            decay: Seconds::new(0.0),
            sustain: Amplitude::new(1.0),
            release: Seconds::new(0.1),
        });
    extra(&mut config);
    synth(config)
}

fn registered(channel: u8, index: u8, value: u32) -> Ump {
    ump(Message::Midi2(
        address(channel),
        Voice2::Registered {
            bank: U7::of(0),
            index: U7::of(index),
            value: ControlValue::new(value),
        },
    ))
}

/// The peak of each output channel over four blocks of 512 frames after `events`,
/// read on the last block (the note has long reached its sustain).
fn peaks(synth: &mut Hand, events: &[Ump]) -> (f32, f32) {
    queue_midi(synth, events);
    let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
    for _ in 0..4 {
        synth.render_planar(&mut left, &mut right);
    }
    let peak = |p: &[f32]| p.iter().fold(0.0f32, |a, s| a.max(s.abs()));
    (peak(&left), peak(&right))
}

fn key_freq(key: u8) -> f64 {
    440.0 * 2.0_f64.powf((f64::from(key) - 69.0) / 12.0)
}

/// RP-015: Reset All Controllers sets Modulation (#1) to 0 per channel: a reset
/// on one channel leaves every other's wheel.
#[test]
fn a_reset_on_one_channel_leaves_the_other_channels_wheel() {
    let mut s = steady(|_| {});
    queue_midi(
        &mut s,
        &[
            ev_cc(0, CCNumber::MOD_WHEEL, 100),
            ev_cc(1, CCNumber::MOD_WHEEL, 50),
            ev_cc(1, CCNumber::RESET_ALL, 0),
        ],
    );
    let mut out = [0.0f32; 2];
    s.tick(&[], &mut out);
    let wheel = |s: &PolySynth, c: u8| s.allocator.channel_state(MidiChannel::of(c)).modulation();
    assert_eq!(wheel(&s, 1), Normalized::of(0.0));
    assert_eq!(wheel(&s, 0), Normalized::clamped(100.0 * 128.0 / 16383.0));
}

/// RP-022: RPN 01 is Channel Fine Tuning and RPN 02 Channel Coarse Tuning: the
/// channel's notes sound that far from their keys (the MSB of 02 is semitones
/// centred at 64; 01 is 14 bits centred at 2000H over 100 cents), and no other
/// channel's do.
#[test]
fn channel_tuning_moves_the_channels_notes() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(
        &mut s,
        &[
            ev_note_on(0, 69, 100),
            ev_note_on(1, 69, 100),
            registered(0, 2, 76 << 25),
        ],
    );
    s.tick(&[], &mut out);
    let freq = |s: &PolySynth, c: u8| {
        s.voices
            .iter()
            .find(|v| v.is_active() && v.channel() == MidiChannel::of(c))
            .unwrap()
            .sounding_freq()
            .get()
    };
    assert!((freq(&s, 0) / 880.0 - 1.0).abs() < 1e-12, "{}", freq(&s, 0));
    assert!((freq(&s, 1) / 440.0 - 1.0).abs() < 1e-12);
    // Fine: 0x3000 is 50 cents up, on top.
    queue_midi(&mut s, &[registered(0, 1, 0x3000 << 18)]);
    s.tick(&[], &mut out);
    let expected = 880.0 * 2.0_f64.powf(0.5 / 12.0);
    assert!(
        (freq(&s, 0) / expected - 1.0).abs() < 1e-12,
        "{}",
        freq(&s, 0)
    );
}

/// GM2 section 3.3.4: Channel Volume's gain follows `40 * log10(cc7/127)` dB, the
/// square of the value: CC 7 at half the default 100 is 12 dB down, a quarter of
/// the amplitude. It is the channel's own.
#[test]
fn channel_volume_is_a_square_law_per_channel() {
    let mut s = steady(|_| {});
    let (base, _) = peaks(&mut s, &[ev_note_on(0, 69, 100)]);
    let mut half = steady(|_| {});
    let (quarter, _) = peaks(
        &mut half,
        &[ev_cc(0, CCNumber::VOLUME, 50), ev_note_on(0, 69, 100)],
    );
    assert!(
        (quarter / base - 0.25).abs() < 0.02,
        "{quarter} against {base}"
    );
    let mut silent = steady(|_| {});
    let (none, _) = peaks(
        &mut silent,
        &[ev_cc(0, CCNumber::VOLUME, 0), ev_note_on(0, 69, 100)],
    );
    assert_eq!(none, 0.0);
    // Expression is the same law, and a channel apart.
    let mut expr = steady(|_| {});
    let (quarter, _) = peaks(
        &mut expr,
        &[ev_cc(1, CCNumber::EXPRESSION, 64), ev_note_on(0, 69, 100)],
    );
    assert!(
        (quarter / base - 1.0).abs() < 0.02,
        "channel 1's expression"
    );
}

/// RP-036: Left gain `cos (Pi/2 * max(0,CC#10 - 1)/126)`, Right `sin` of it:
/// 64 is true centre, 0 and 1 hard left, 127 hard right. A mono voice at the
/// channel's centre keeps its own level (the sine's `sqrt(0.5)` each side).
#[test]
fn channel_pan_follows_rp_036() {
    let level = |pan: Option<u8>| {
        let mut s = steady(|_| {});
        let mut events = vec![ev_note_on(0, 69, 100)];
        if let Some(pan) = pan {
            events.insert(0, ev_cc(0, CCNumber::PAN, pan));
        }
        peaks(&mut s, &events)
    };
    let (default_l, default_r) = level(None);
    let (centre_l, centre_r) = level(Some(64));
    assert!((default_l - default_r).abs() < 1e-3 * default_l, "default");
    assert_eq!(
        (default_l, default_r),
        (centre_l, centre_r),
        "64 is the default"
    );
    for hard_left in [0, 1] {
        let (l, r) = level(Some(hard_left));
        assert_eq!(
            r, 0.0,
            "{hard_left}: the dead side is silent, the live one {l}"
        );
        // RP-036's left gain is 1 at hard left against cos(Pi/4) at centre.
        assert!(
            (l / default_l - std::f32::consts::SQRT_2).abs() < 0.01,
            "{l}"
        );
    }
    let (l, r) = level(Some(127));
    assert_eq!(l, 0.0, "the dead side is silent, the live one {r}");
    // CC 32: tan (Pi/2 * 31/126) is the right over the left.
    let (l, r) = level(Some(32));
    let expected = (std::f32::consts::FRAC_PI_2 * 31.0 / 126.0).tan();
    assert!((r / l / expected - 1.0).abs() < 0.01, "{}", r / l);
}

/// Channel Pressure (a MIDI 1.0 message of its own) is a channel's: at full it
/// raises that channel's notes by the factor the synth gives pressure (`1 + p /
/// 2`, 1.5), leaves another channel's, and Reset All Controllers sets it back to
/// 0 (RP-015).
#[test]
fn channel_pressure_is_per_channel_and_reset_returns_it() {
    let lone = |events: &[Ump]| peaks(&mut steady(|_| {}), events).0;
    let base = lone(&[ev_note_on(0, 69, 100)]);
    let pressed = lone(&[ev_aftertouch(0, 127), ev_note_on(0, 69, 100)]);
    let elsewhere = lone(&[ev_aftertouch(0, 127), ev_note_on(1, 69, 100)]);
    let reset = lone(&[
        ev_aftertouch(0, 127),
        ev_cc(0, CCNumber::RESET_ALL, 0),
        ev_note_on(0, 69, 100),
    ]);
    assert!(
        (pressed / base - 1.5).abs() < 0.02,
        "{pressed} against {base}"
    );
    assert_eq!(elsewhere, base, "channel 1 heard none of it");
    assert_eq!(reset, base, "the reset returned it to 0");
}

/// M1 p.16, Example 2 through the synth: `B0 54 3C`, `90 40 40` is note 64
/// gliding from note 60, at the rate of Portamento Time: at CC 5 = 0, the figure's
/// fastest (1,000 cent/msec), the glide is over in 4 ms; at 127 (0.01
/// cent/msec), after a second the pitch has left its source by 10 cents. The
/// next note has none.
#[test]
fn a_portamento_control_glides_one_voice_at_the_rate_of_cc_5() {
    let after = |time: u8, frames: usize| {
        let mut s = steady(|_| {});
        let mut out = [0.0f32; 2];
        queue_midi(
            &mut s,
            &[
                ev_cc(0, CCNumber::PORTAMENTO_TIME, time),
                ev_cc(0, CCNumber::PORTAMENTO_CONTROL, 60),
                ev_note_on(0, 64, 100),
            ],
        );
        for _ in 0..frames {
            s.tick(&[], &mut out);
        }
        s.voices
            .iter()
            .find(|v| v.is_active())
            .unwrap()
            .sounding_freq()
            .get()
    };
    assert!((after(0, 1000) / key_freq(64) - 1.0).abs() < 1e-12);
    let slow = after(127, 44_100);
    // The 400 cents up from 60 take 40,000 ms: 10 cents in the first second.
    let expected = key_freq(60) * 2.0_f64.powf(10.0 / 1200.0);
    assert!(
        // The glide curve is evaluated in `Law`'s `f32`.
        (slow / expected - 1.0).abs() < 5e-4,
        "{slow} against {expected}"
    );

    // A voice that sounds is moved, and no other is: 60 and 67 sound, the
    // Portamento Control names 60, and 72 sounds as the same voice.
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 60, 100), ev_note_on(0, 67, 100)]);
    s.tick(&[], &mut out);
    queue_midi(
        &mut s,
        &[
            ev_cc(0, CCNumber::PORTAMENTO_CONTROL, 60),
            ev_note_on(0, 72, 100),
        ],
    );
    for _ in 0..1000 {
        s.tick(&[], &mut out);
    }
    let mut freqs: Vec<f64> = s
        .voices
        .iter()
        .filter(|v| v.is_active())
        .map(|v| v.sounding_freq().get())
        .collect();
    freqs.sort_by(f64::total_cmp);
    assert_eq!(freqs.len(), 2, "no new voice");
    assert!((freqs[0] / key_freq(67) - 1.0).abs() < 1e-12, "{freqs:?}");
    assert!((freqs[1] / key_freq(72) - 1.0).abs() < 1e-12, "{freqs:?}");
}

/// GM2 section 3.3.8: Portamento On at 64 to 127: a note glides from
/// the key struck before it, in a straight line in cents (the rate is in cents a
/// millisecond), and with Portamento Time at its slowest the voice has barely
/// left the old pitch after a second.
#[test]
fn portamento_on_glides_from_the_previous_key() {
    let mut s = steady(|c| c.voice_mode = VoiceMode::Legato);
    let mut out = [0.0f32; 2];
    queue_midi(
        &mut s,
        &[
            ev_cc(0, CCNumber::PORTAMENTO_SWITCH, 127),
            ev_cc(0, CCNumber::PORTAMENTO_TIME, 127),
            ev_note_on(0, 60, 100),
        ],
    );
    s.tick(&[], &mut out);
    queue_midi(&mut s, &[ev_note_on(0, 72, 100)]);
    for _ in 0..44_100 {
        s.tick(&[], &mut out);
    }
    let f = s
        .voices
        .iter()
        .find(|v| v.is_active())
        .unwrap()
        .sounding_freq()
        .get();
    let expected = key_freq(60) * 2.0_f64.powf(10.0 / 1200.0);
    // The glide curve is evaluated in `Law`'s `f32`.
    assert!((f / expected - 1.0).abs() < 5e-4, "{f} against {expected}");
}

/// A per-note sounding pitch survives a glide: the voice's pitch is its note's
/// own (here told by Registered Per-Note Controller #3) under the glide's factor
/// and the channel's bend, and when the glide ends it is exactly the note's pitch
/// with the bend. (Before, `control_step` overwrote the pitch each step with the
/// glide's key frequency, and the told pitch was lost for as long as it ran.)
#[test]
fn a_per_note_pitch_survives_a_glide() {
    let mut s = steady(|c| {
        c.portamento = Some(
            PortamentoConfig::new()
                .mode(PortamentoMode::Always)
                .curve(Law::Linear)
                .time(crate::GlideTime::of(tutti_units::Seconds::new(0.05)))
                .constant_time(true),
        );
    });
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(1, 60, 100)]);
    for _ in 0..2000 {
        s.tick(&[], &mut out);
    }
    queue_midi(&mut s, &[ev_note_on(2, 72, 100)]);
    s.tick(&[], &mut out);
    // Mid-glide the second note is told its pitch, 74.
    let pitch = Ump::from(Message::midi2(
        MidiChannel::of(2),
        Voice2::RegisteredPerNote {
            note: NoteNumber::of(72),
            controller: RegisteredPerNoteController::Pitch,
            value: ControlValue::new(74u32 << 25),
        },
    ));
    queue_midi(&mut s, &[pitch]);
    for _ in 0..4000 {
        s.tick(&[], &mut out);
    }
    let f = s
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(2))
        .unwrap()
        .sounding_freq()
        .get();
    assert!(
        (f / key_freq(74) - 1.0).abs() < 1e-12,
        "{f} against {}",
        key_freq(74)
    );
}

/// M1 p.14, Legato Footswitch: the second note moves the voice without a new
/// attack, and the pitch it moves to is the new key's: the pitch a
/// per-note controller told the first note is that note's, not the new one's.
#[test]
fn a_legato_move_returns_the_voice_to_the_new_keys_own_pitch() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(
        &mut s,
        &[ev_cc(1, CCNumber::LEGATO, 127), ev_note_on(1, 60, 100)],
    );
    s.tick(&[], &mut out);
    let pitch = Ump::from(Message::midi2(
        MidiChannel::of(1),
        Voice2::RegisteredPerNote {
            note: NoteNumber::of(60),
            controller: RegisteredPerNoteController::Pitch,
            value: ControlValue::new(70u32 << 25),
        },
    ));
    queue_midi(&mut s, &[pitch]);
    s.tick(&[], &mut out);
    let freq = |s: &PolySynth| {
        s.voices
            .iter()
            .find(|v| v.is_active())
            .unwrap()
            .sounding_freq()
            .get()
    };
    assert!((freq(&s) / key_freq(70) - 1.0).abs() < 1e-12);
    queue_midi(&mut s, &[ev_note_on(1, 64, 100)]);
    s.tick(&[], &mut out);
    assert_eq!(s.active_voice_count(), 1, "one voice moved");
    assert!(
        (freq(&s) / key_freq(64) - 1.0).abs() < 1e-12,
        "{}",
        freq(&s)
    );
    // A bend recomputes the pitch from the voice's note: the new key's, a
    // whole tone (the default range) up.
    queue_midi(&mut s, &[ev_bend(1, 16383)]);
    s.tick(&[], &mut out);
    assert!(
        (freq(&s) / key_freq(66) - 1.0).abs() < 1e-12,
        "{}",
        freq(&s)
    );
}

// ---- Universal System Exclusive (MIDI L7b) ----

/// A Universal Real Time Device Control message to `device`.
fn device_control(device: u8, sub_id: u8, lsb: u8, msb: u8) -> Vec<u8> {
    vec![0xF0, 0x7F, device, 0x04, sub_id, lsb, msb, 0xF7]
}

/// The RMS of each output channel over the last of two blocks of 4410 frames
/// (a tenth of a second: a whole number of cycles of a 440 Hz sine) after
/// `events`, the note being at its sustain.
fn rms_after(synth: &mut Hand, events: &[Ump]) -> (f64, f64) {
    queue_midi(synth, events);
    let (mut left, mut right) = (vec![0.0; 4410], vec![0.0; 4410]);
    for _ in 0..2 {
        synth.render_planar(&mut left, &mut right);
    }
    (
        tutti_fixtures::signal::rms(&left),
        tutti_fixtures::signal::rms(&right),
    )
}

/// M1 p.57 and GM2 section 4.1: Master Volume `00 40` (8192 of 16383) is a
/// device-wide gain of its square, a quarter, on the sound of a note already
/// sounding; the all-call reaches the synth whatever its own id.
#[test]
fn master_volume_scales_the_output_by_the_square_of_the_value() {
    let mut s = steady(|c| c.device = tutti_midi_protocol::SysexDeviceId::of(5));
    let (before, _) = rms_after(&mut s, &[ev_note_on(0, 69, 100)]);
    assert!(before > 0.01);
    let (after, _) = rms_after(
        &mut s,
        &midi::sysex_packets(0, &device_control(0x7F, 0x01, 0x00, 0x40)),
    );
    let expected = (8192.0_f64 / 16383.0).powi(2);
    assert!(
        (after / before - expected).abs() < 0.01,
        "{} against {expected}",
        after / before
    );
}

/// M1 p.40: a message for another device id is not this synth's, and one for its
/// own is.
#[test]
fn a_message_for_another_device_id_is_not_heard() {
    let mut s = steady(|c| c.device = tutti_midi_protocol::SysexDeviceId::of(5));
    let (before, _) = rms_after(&mut s, &[ev_note_on(0, 69, 100)]);
    let (same, _) = rms_after(
        &mut s,
        &midi::sysex_packets(0, &device_control(6, 0x01, 0x00, 0x00)),
    );
    assert!((same / before - 1.0).abs() < 0.01, "device 6 is not 5");
    let (off, _) = rms_after(
        &mut s,
        &midi::sysex_packets(0, &device_control(5, 0x01, 0x00, 0x00)),
    );
    assert!(off < before * 0.001, "its own id turns the volume off");
}

/// M1 p.57: Master Balance `00 00` is hard left: the right side is gone and the
/// left is as it was.
#[test]
fn master_balance_hard_left_silences_the_right_side_only() {
    let mut s = steady(|_| {});
    let (l0, r0) = rms_after(&mut s, &[ev_note_on(0, 69, 100)]);
    assert!(
        l0 > 0.01 && r0 > 0.01,
        "a centred note sounds on both sides"
    );
    let (l, r) = rms_after(
        &mut s,
        &midi::sysex_packets(0, &device_control(0x7F, 0x02, 0x00, 0x00)),
    );
    assert!((l / l0 - 1.0).abs() < 0.01);
    assert!(r < r0 * 0.001);
}

/// A volume that changes while a note sounds does not step the output: the
/// largest sample-to-sample change is no more than the sine's own slope.
#[test]
fn a_master_volume_change_ramps_and_does_not_click() {
    let mut s = steady(|_| {});
    let (before, _) = rms_after(&mut s, &[ev_note_on(0, 69, 100)]);
    let (mut left, mut right) = (vec![0.0; 256], vec![0.0; 256]);
    s.render_planar(&mut left, &mut right);
    // The sample before the message, then the block that carries it.
    let mut heard = vec![*left.last().unwrap()];
    queue_midi(
        &mut s,
        &midi::sysex_packets(0, &device_control(0x7F, 0x01, 0x00, 0x00)),
    );
    s.render_planar(&mut left, &mut right);
    heard.extend_from_slice(&left);
    let step = heard
        .windows(2)
        .map(|w| f64::from((w[1] - w[0]).abs()))
        .fold(0.0, f64::max);
    // A 440 Hz sine of peak `before * sqrt 2` at 44.1 kHz moves at most
    // 2 pi 440 / 44100 of its peak a frame.
    let slope = 2.0 * std::f64::consts::PI * 440.0 / 44_100.0 * before * 2.0_f64.sqrt();
    assert!(step < slope * 1.5, "{step} against {slope}");
    assert!(
        heard.iter().take(16).any(|s| s.abs() > 0.0) && heard.last().unwrap().abs() < 1e-3,
        "and the volume did go to off"
    );
}

/// CA-025: Master Coarse Tuning `00 4C` is +12 semitones: a note sounding
/// moves an octave, and one struck afterwards starts there.
#[test]
fn master_coarse_tuning_moves_sounding_and_later_notes() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 69, 100)]);
    s.tick(&[], &mut out);
    assert!((s.voices[0].sounding_freq().get() - 440.0).abs() < 0.01);
    queue_midi(
        &mut s,
        &midi::sysex_packets(0, &device_control(0x7F, 0x04, 0x00, 0x4C)),
    );
    s.tick(&[], &mut out);
    assert!((s.voices[0].sounding_freq().get() - 880.0).abs() < 0.05);
    queue_midi(&mut s, &[ev_note_on(1, 57, 100)]);
    s.tick(&[], &mut out);
    let struck = s
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1));
    assert!((struck.unwrap().sounding_freq().get() - 440.0).abs() < 0.05);
}

/// CA-025: Master Fine Tuning `00 00` is -100 cents.
#[test]
fn master_fine_tuning_is_a_hundred_over_8192_cents_a_step() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(
        &mut s,
        &[ev_note_on(0, 69, 100)]
            .into_iter()
            .chain(midi::sysex_packets(
                0,
                &device_control(0x7F, 0x03, 0x00, 0x00),
            ))
            .collect::<Vec<_>>(),
    );
    s.tick(&[], &mut out);
    let cents =
        tutti_units::Cents::from_pitch_ratio(ratio(s.voices[0].sounding_freq().get() / 440.0));
    assert!((cents.get() + 100.0).abs() < 0.5, "{cents:?}");
}

/// M1 p.52 and GM2 section 4.9: General MIDI System On mutes every sounding
/// note and returns the channels to the General MIDI defaults, including the
/// master tuning.
#[test]
fn general_midi_on_cuts_the_voices_and_resets_the_tuning() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(
        &mut s,
        &midi::sysex_packets(0, &device_control(0x7F, 0x04, 0x00, 0x4C)),
    );
    queue_midi(&mut s, &[ev_note_on(0, 60, 100), ev_note_on(1, 62, 100)]);
    s.tick(&[], &mut out);
    assert_eq!(s.active_voice_count(), 2);
    queue_midi(
        &mut s,
        &midi::sysex_packets(0, &[0xF0, 0x7E, 0x7F, 0x09, 0x01, 0xF7]),
    );
    s.tick(&[], &mut out);
    assert_eq!(s.active_voice_count(), 0, "every note is muted");
    queue_midi(&mut s, &[ev_note_on(0, 69, 100)]);
    s.tick(&[], &mut out);
    assert!(
        (s.voices[0].sounding_freq().get() - 440.0).abs() < 0.05,
        "the master tuning is back at A440"
    );
}

/// A message on another Group is that Group's: this synth plays the first.
#[test]
fn another_groups_sysex_is_not_this_synths() {
    let mut s = steady(|_| {});
    let (before, _) = rms_after(&mut s, &[ev_note_on(0, 69, 100)]);
    let (same, _) = rms_after(
        &mut s,
        &midi::sysex_packets(1, &device_control(0x7F, 0x01, 0x00, 0x00)),
    );
    assert!((same / before - 1.0).abs() < 0.01);
}

// ---- MIDI Tuning Standard (MIDI L7b part 2) ----

/// A MIDI Tuning Single Note Tuning Change (`08 02` real time, or the bank form
/// `08 07`) setting `key` to the frequency data `word`, for program 0.
fn note_change(realtime: bool, key: u8, word: [u8; 3]) -> Vec<Ump> {
    let mut bytes = vec![0xF0, if realtime { 0x7F } else { 0x7E }, 0x7F, 0x08];
    if realtime {
        bytes.extend([0x02, 0x00]);
    } else {
        bytes.extend([0x07, 0x00, 0x00]);
    }
    bytes.extend([0x01, key]);
    bytes.extend(word);
    bytes.push(0xF7);
    midi::sysex_packets(0, &bytes)
}

/// Tuning Program Select (RPN 3) on `channel`.
fn ev_tuning_program(channel: u8, program: u8) -> Ump {
    Ump::from(tutti_ump::Message::Midi2(
        tutti_ump::Address {
            group: MidiGroup::FIRST,
            channel: MidiChannel::of(channel),
        },
        Voice2::Registered {
            bank: tutti_ump::Rpn::TUNING_PROGRAM_SELECT.bank(),
            index: tutti_ump::Rpn::TUNING_PROGRAM_SELECT.index(),
            value: ControlValue::new(u32::from(program) << 25),
        },
    ))
}

fn cents_above(freq: Hz, reference: f64) -> f64 {
    tutti_units::Cents::from_pitch_ratio(ratio(freq.get() / reference)).get()
}

fn ratio(raw: f64) -> tutti_units::FrequencyRatio {
    tutti_units::FrequencyRatio::new(raw).expect("a positive finite ratio")
}

/// The synth's construction-time scale is its tuning program 0 of bank 0: with
/// just intonation (rooted on C, pinned at A4 = 440 Hz), the major third over C
/// is 5/4, 386.31 cents, to the 0.0061 cents of the frequency data it travels as.
#[test]
fn the_construction_time_scale_is_the_initial_mts_table() {
    let mut s = steady(|c| c.tuning = crate::Tuning::just_intonation());
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 60, 100), ev_note_on(0, 64, 100)]);
    s.tick(&[], &mut out);
    let c = s.voices[0].sounding_freq();
    let e = s.voices[1].sounding_freq();
    assert!((cents_above(e, c.get()) - 386.3137).abs() < 0.02);
    // A4 is the pin.
    queue_midi(&mut s, &[ev_note_on(0, 69, 100)]);
    s.tick(&[], &mut out);
    assert!((s.voices[2].sounding_freq().get() - 440.0).abs() < 0.01);
}

/// The integer part of a Pitch 7.9 attribute and of a Pitch 7.25 per-note
/// value is the 12-tone equal-tempered pitch with note 69 at A = 440 Hz, and
/// the note number of an attribute pitch is only an index (M2-104 sections
/// 7.4.15.2 and 7.4.15.3).
/// Spec: m2-104/7.4.15.2#1, m2-104/7.4.15.3#2
#[test]
fn pitch_7_9_and_7_25_put_note_69_at_a440() {
    let mut out = [0.0f32; 2];
    // Attribute Pitch 7.9 on note index 0: the pitch is 69 at fraction 0,
    // then 69 and a half semitone.
    for (q7_9, want) in [
        (69 << 9, 440.0),
        ((69 << 9) + 256, 440.0 * 2f64.powf(0.5 / 12.0)),
    ] {
        let mut s = steady(|_| {});
        queue_midi(
            &mut s,
            &[ump(Message::Midi2(
                address(0),
                Voice2::NoteOn {
                    note: NoteNumber::of(0),
                    velocity: NoteVelocity::CENTER,
                    attribute: Attribute::Pitch(Pitch::from_q7_9(q7_9)),
                },
            ))],
        );
        s.tick(&[], &mut out);
        let got = s.voices[0].sounding_freq().get();
        assert!(
            (got - want).abs() < 0.01,
            "{q7_9:#x}: {got} Hz, want {want}"
        );
    }
    // Registered Per-Note Controller 3, Pitch 7.25, on a note at key 0.
    let mut s = steady(|_| {});
    queue_midi(
        &mut s,
        &[
            ev_note_on(0, 0, 100),
            ump(Message::Midi2(
                address(0),
                Voice2::RegisteredPerNote {
                    note: NoteNumber::of(0),
                    controller: tutti_ump::RegisteredPerNoteController::Pitch,
                    value: ControlValue::new(69 << 25),
                },
            )),
        ],
    );
    s.tick(&[], &mut out);
    let got = s.voices[0].sounding_freq().get();
    assert!((got - 440.0).abs() < 0.01, "{got} Hz");
}

/// MTS: a real-time Single Note Tuning Change retunes a sounding note with no
/// new attack; the same key struck after has it too.
/// `3D 00 00` for key 60 is note 61's pitch.
#[test]
fn a_real_time_single_note_change_retunes_a_sounding_note() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 60, 100)]);
    s.tick(&[], &mut out);
    let before = s.voices[0].sounding_freq();
    assert!((before.get() - 261.6256).abs() < 0.01);
    queue_midi(&mut s, &note_change(true, 60, [0x3D, 0x00, 0x00]));
    s.tick(&[], &mut out);
    assert_eq!(s.active_voice_count(), 1, "no new voice, no cut");
    assert!((cents_above(s.voices[0].sounding_freq(), before.get()) - 100.0).abs() < 0.1);
    queue_midi(&mut s, &[ev_note_on(1, 60, 100)]);
    s.tick(&[], &mut out);
    let struck = s
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    assert!((cents_above(struck.sounding_freq(), before.get()) - 100.0).abs() < 0.1);
}

/// CA-020: the non-real-time bank form leaves the sounding notes alone; the next
/// note has it.
#[test]
fn a_non_real_time_change_waits_for_the_next_note_on() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 60, 100)]);
    s.tick(&[], &mut out);
    let before = s.voices[0].sounding_freq();
    queue_midi(&mut s, &note_change(false, 60, [0x3E, 0x00, 0x00]));
    s.tick(&[], &mut out);
    assert_eq!(s.voices[0].sounding_freq(), before, "sounding note left");
    queue_midi(&mut s, &[ev_note_on(1, 60, 100)]);
    s.tick(&[], &mut out);
    let struck = s
        .voices
        .iter()
        .find(|v| v.is_active() && v.channel() == MidiChannel::of(1))
        .unwrap();
    assert!((cents_above(struck.sounding_freq(), before.get()) - 200.0).abs() < 0.1);
}

/// MTS: Tuning Program Select (RPN 3) moves the channel to another stored
/// tuning, instantly, on its sounding notes, and only that channel's.
#[test]
fn a_tuning_program_select_retunes_the_channels_sounding_note() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    // Program 1 of bank 0 (the bank form, `08 07 00 01`): key 60 a quarter tone up.
    let bytes = [
        0xF0, 0x7E, 0x7F, 0x08, 0x07, 0x00, 0x01, 0x01, 60, 60, 0x40, 0x00, 0xF7,
    ];
    queue_midi(&mut s, &midi::sysex_packets(0, &bytes));
    queue_midi(&mut s, &[ev_note_on(0, 60, 100), ev_note_on(1, 60, 100)]);
    s.tick(&[], &mut out);
    let base = s.voices[0].sounding_freq();
    queue_midi(&mut s, &[ev_tuning_program(0, 1)]);
    s.tick(&[], &mut out);
    assert!((cents_above(s.voices[0].sounding_freq(), base.get()) - 50.0).abs() < 0.1);
    assert_eq!(
        s.voices[1].sounding_freq(),
        base,
        "channel 1 plays program 0"
    );
}

/// A Portamento Control glide leaves the pitch of its source key as the channel
/// tunes it: key 60 tuned a semitone up by MTS, a note on key 64 glides from the
/// tuned pitch (note 61's, 277.18 Hz), not from 60's equal-tempered one, over a
/// glide too slow to move in a block.
#[test]
fn a_glide_leaves_its_source_keys_tuned_pitch() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &note_change(true, 60, [0x3D, 0x00, 0x00]));
    queue_midi(
        &mut s,
        &[
            ev_cc(0, CCNumber::PORTAMENTO_TIME, 127),
            ev_cc(0, CCNumber::PORTAMENTO_CONTROL, 60),
            ev_note_on(0, 64, 100),
        ],
    );
    s.tick(&[], &mut out);
    let freq = s.voices[0].sounding_freq().get();
    assert!((freq - 277.1826).abs() < 0.3, "{freq}");
}

/// A Moog filter's `saturation` reaches the voice bank: a unit sine
/// at 100 Hz through the ladder at 18 kHz with no resonance is quasi-static, so its peak is
/// `tanh` of the unit peak applied once by `Input` and four times by `PerStage`.
/// The oscillators carry no constant, so the sine's peak stands for the wide constant.
#[test]
fn a_moog_filters_saturation_reaches_the_voice_bank() {
    use crate::bank::CONTROL_BLOCK;
    use tutti_dsp::LadderSaturation;
    use tutti_units::{Phase, SampleRate};
    let rate = SampleRate::of(48_000.0);
    let base = SynthConfig::new()
        .oscillator(OscillatorType::Sine)
        .envelope(Adsr::new(
            Seconds::new(0.0),
            Seconds::new(0.0),
            Amplitude::new(1.0),
            Seconds::new(0.1),
        ));
    for (saturation, times) in [
        (LadderSaturation::Input, 1),
        (LadderSaturation::PerStage, 4),
    ] {
        let config = base.clone().filter(FilterType::Moog {
            cutoff: Hz::new(18_000.0),
            resonance: Resonance::NONE,
            saturation,
        });
        let mut bank = PolySynth::build_bank(&config, rate, UnisonVoices::ONE);
        bank.set_pitch(0, Hz::new(100.0));
        bank.set_filter(0, 1, Hz::new(18_000.0), Resonance::NONE);
        bank.set_gains(0, Amplitude::UNITY, Amplitude::UNITY);
        bank.snap_tone(0);
        bank.snap_gain(0);
        bank.start(0, Phase::START);
        bank.gate_on(0);
        let mut peak = 0.0f32;
        for _ in 0..4_800 / CONTROL_BLOCK {
            bank.mark_live(0);
            peak = bank
                .render(CONTROL_BLOCK)
                .0
                .iter()
                .fold(peak, |p, &y| p.max(y));
        }
        let want = (0..times).fold(1.0f32, |x, _| x.tanh());
        assert!(
            (peak - want).abs() < 0.01 * want,
            "{saturation:?}: peak {peak}, want {want}"
        );
    }
}

mod fork {
    use super::*;
    use tutti_graph_node::{Event, Offset, ParamFork};
    use tutti_node_contract::{Direct, assert_param_fork};
    use tutti_units::{SampleRate, UnitParam};
    const RATE: SampleRate = SampleRate::SR_48K;

    /// A saw with an instant attack, so a note sounds from its own frame.
    fn saw() -> PolySynth {
        PolySynth::from(
            SynthConfig::new()
                .oscillator(OscillatorType::Saw)
                .envelope(Adsr {
                    attack: Seconds::new(0.0),
                    ..Default::default()
                })
                .unison(UnisonConfig::new()),
        )
    }

    fn note_on() -> Ump {
        midi::note_on(MidiChannel::FIRST, 60, 0xFFFF)
    }

    /// The peak of channel 0 over `frames` of `synth` with a note on at
    /// frame 0, in 64-frame blocks.
    fn peak(synth: PolySynth, frames: usize) -> f32 {
        let mut hand = Direct::new(synth, RATE, 64);
        let on = Offset::of(tutti_units::Samples::new(0), tutti_units::Samples::new(64));
        let input = tutti_graph_node::Node::shape(&*hand.node)
            .event_input(0)
            .expect("an event input");
        hand.events(input, &[Event::midi(on, note_on())]);
        let mut peak = 0.0f32;
        for _ in 0..frames / 64 {
            hand.block();
            peak = hand
                .output()
                .plane(0)
                .samples()
                .iter()
                .fold(peak, |a, s| a.max(s.abs()));
        }
        peak
    }

    /// The synth's params by address fork as a `ParamNode`'s must: every one
    /// in its `ParamSet` (volume, and with unison the detune and spread), a
    /// fork starting from the authored value, and no cell shared either way.
    #[test]
    fn the_synth_forks_as_a_param_node() {
        let synth = saw();
        let params: Vec<_> = tutti_graph_node::ParamNode::param_set(&synth)
            .params()
            .collect();
        assert_eq!(
            params,
            [
                UnitParam::Volume,
                UnitParam::Detune,
                UnitParam::StereoSpread
            ]
        );
        assert_param_fork(synth);
    }

    /// **A fork renders the volume last set through the synth's params**: a
    /// volume set before the fork is the fork's, one set after is not, and
    /// what a modulation driver left in the live cell is not either.
    #[test]
    fn a_fork_takes_the_authored_volume_at_the_fork() {
        let at = |before: f32, after: f32| {
            let live = saw();
            let source = ParamFork::new(&live);
            let set = source.params().clone();
            assert_eq!(set.set(UnitParam::Volume, f64::from(before)), Ok(()));
            // A modulation driver's composite in the live cell: not authored.
            assert_eq!(set.set(UnitParam::Volume, f64::from(before) * 3.0), Ok(()));
            let fork = source.fork_node();
            assert_eq!(set.set(UnitParam::Volume, f64::from(after)), Ok(()));
            peak(fork, 4_096)
        };
        let half = at(0.5, 0.5);
        assert!(half > 0.0, "the note sounds");
        assert_eq!(at(0.5, 1.0), half, "a move after the fork reached it");
        let full = at(1.0, 1.0);
        assert!(
            (full - 2.0 * half).abs() < 1e-5,
            "the volume set before the fork is the fork's: {full} vs 2 × {half}"
        );
    }
}

/// **A Tune gate retunes its own voice alone**: a note change for key 60 moves the
/// sounding key 60 to its tuned pitch (a semitone up here) and leaves key 64's pitch
/// bit for bit.
#[test]
fn a_tune_gate_moves_its_own_voice_and_leaves_another_voices_pitch_bit_identical() {
    let mut s = steady(|_| {});
    let mut out = [0.0f32; 2];
    queue_midi(&mut s, &[ev_note_on(0, 60, 100), ev_note_on(0, 64, 100)]);
    s.tick(&[], &mut out);
    let freq = |s: &PolySynth, key: u8| {
        s.voices
            .iter()
            .find(|v| v.is_active() && v.note() == NoteNumber::of(key))
            .unwrap()
            .sounding_freq()
    };
    let other = freq(&s, 64).get().to_bits();
    queue_midi(&mut s, &note_change(true, 60, [0x3D, 0x00, 0x00]));
    s.tick(&[], &mut out);
    assert_eq!(freq(&s, 64).get().to_bits(), other);
    assert!((freq(&s, 60).get() / key_freq(61) - 1.0).abs() < 1e-12);
}

/// **A Tune and a Retune in one batch give the tuned key under the new channel bend**,
/// in either order: `key_freq(tuned key) x bend ratio`.
#[test]
fn a_tune_and_a_bend_in_one_batch_give_the_tuned_key_under_the_new_bend_in_either_order() {
    for bend_first in [true, false] {
        let mut s = steady(|_| {});
        let mut out = [0.0f32; 2];
        queue_midi(&mut s, &[ev_note_on(0, 60, 100)]);
        s.tick(&[], &mut out);
        let mut batch = note_change(true, 60, [0x3D, 0x00, 0x00]);
        if bend_first {
            batch.insert(0, ev_bend(0, 16383));
        } else {
            batch.push(ev_bend(0, 16383));
        }
        queue_midi(&mut s, &batch);
        s.tick(&[], &mut out);
        // The default bend range is a whole tone: the full bend is two semitones.
        let bend = tutti_units::Semitones::new(2.0).to_pitch_ratio();
        let got = s.voices[0].sounding_freq().get();
        assert!(
            (got / (key_freq(61) * bend) - 1.0).abs() < 1e-9,
            "bend_first {bend_first}: {got}"
        );
    }
}
