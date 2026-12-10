//! One sounding note's *control* state: what it is playing, its per-note MPE
//! expression, and the modulation that turns both into per-lane targets.
//!
//! Separate from `crate::voice` because that module decides *which* slot a note
//! gets and this one decides what the slot sounds like. Separate from
//! `crate::bank` because this holds no DSP state at all: the oscillator, filter
//! and envelope of every sub-voice live in the bank's SIMD lanes, and a
//! [`SynthVoice`] reaches them only through [`SynthVoice::drive`], once per
//! control step.
//!
//! Pitch, gate, cutoff and resonance are plain fields, derived at the point of
//! use each control step, so there is nothing a clone could alias.
//!
//! Nothing here allocates. The gate edges `note_on`/`note_off` record are
//! applied to the lanes by the next `drive`, which the render calls before the
//! first frame after the MIDI event that caused them — so an edge still lands
//! on the event's frame.

use crate::Portamento;
use crate::bank::VoiceBank;
use crate::lane::SynthFloat;
use crate::mpe::{MpeControl, SLIDE_CENTER};
use crate::tuning::key_freq;
use crate::unison::MAX_UNISON_VOICES;
use crate::{FilterModConfig, FilterType, PortamentoConfig};
use crate::{MpeVoiceState, UnisonEngine, UnisonVoiceParams, UnisonVoices};
use tutti_dsp::{Lfo, LfoWave, PanLaw, pan_gains};
use tutti_music::Note;
use tutti_ump::{CCNumber, MidiChannel, NoteNumber};
use tutti_units::{
    Amplitude, Bipolar, Hz, Normalized, Pan, Phase, Resonance, SampleRate, Samples, Seconds,
    Semitones, Velocity,
};
use tutti_voicing::{ChannelState, DEFAULT_MODULATION_RANGE};

/// A gate edge waiting for the next control step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateEdge {
    None,
    /// Note-on. `fresh` when the voice was silent, so its oscillators may be
    /// reset to their start phases without a click.
    On {
        fresh: bool,
    },
    Off,
}

#[derive(Clone, Debug)]
pub(crate) struct SynthVoice {
    note: NoteNumber,
    channel: MidiChannel,
    velocity: Velocity,
    gate: bool,
    edge: GateEdge,
    /// Jump the lanes' pitch and filter to their targets at the next control
    /// step instead of ramping — set by a note-on, so a new note does not
    /// glide in from the previous one's pitch. A glide is portamento's job.
    snap_tone: bool,
    /// Jump the lanes' output gains too. Only for a voice starting from
    /// silence: a stolen or retriggered voice is still sounding, and stepping
    /// its gain from the old velocity to the new one is a click, so it ramps.
    snap_gain: bool,
    /// Each sub-voice's start phase for the next fresh start, drawn per voice
    /// at its note-on. Held here rather than read from the shared unison table
    /// at start time, where the notes of a chord would all read the last draw.
    start_phases: [Phase; MAX_UNISON_VOICES],
    /// The pitch the voice sounds before per-note bend and unison detune: the
    /// note (or its tuning override) under the global bend and any glide.
    pitch: Hz,
    /// The authored corner frequency; every modulation source multiplies it.
    base_filter_cutoff: Hz,
    /// The authored ladder resonance. Only the ladder reads a resonance per
    /// lane: the SVF's `Q` is fixed for the synth, so CC71 reaches only
    /// [`FilterType::Moog`], as it always has.
    base_filter_resonance: Resonance,
    velocity_mod_value: Velocity,
    /// Normalized CC74 (Brightness) position, `0..1` centered at `0.5` — a
    /// controller value, not a frequency. Mapped onto `base_filter_cutoff` as
    /// a `4^(v - 0.5)` factor in `modulated_cutoff`.
    cc_cutoff_value: Normalized,
    /// Normalized CC71 (Resonance) position, `0..1` with `0.0` inactive — a
    /// controller value, not a `Resonance`. Blends `base_filter_resonance`
    /// toward the 0.95 ceiling in `modulated_resonance`.
    cc_resonance_value: Normalized,
    filter_mod: FilterModConfig,
    /// The filter LFO: a sine at the rate the config states, re-aimed each control step.
    lfo: Lfo,
    active: bool,
    mpe: MpeVoiceState,
    base_note_freq: Hz,
    /// The sounding pitch a per-note controller gave the note (the told pitch
    /// with its per-note bend, before the channel's bend), if any: else the
    /// key's.
    tuned: Option<Hz>,
    /// How far its key sounds from equal temperament (what the note logic last
    /// told it: the channel's tuning program and Scale/Octave offset).
    tune: Semitones,
    /// This voice's glide: its pitch over the pitch it glides to is a factor on
    /// the sounding pitch ([`glide_ratio`](Self::glide_ratio)), so a glide, a
    /// per-note pitch and the channel's bend are three factors on one pitch and
    /// none overwrites another. Only this voice glides.
    glide: Portamento,
    sub_voices: UnisonVoices,
}

/// What the channel's Volume and Expression do to a voice's gain: General MIDI
/// 2 section 3.3.4's square law (`gain in dB = 40 * log10(cc7/127)`) on their
/// product, relative to the defaults (Volume 100, Expression 127), so a channel
/// that has been told nothing sounds at the voice's own level.
fn channel_level(channel: &ChannelState) -> Amplitude {
    let relative =
        channel.volume().get() * channel.expression().get() / ChannelState::DEFAULT_LEVEL.get();
    Amplitude::new(relative * relative)
}

/// The cutoff factor of a control `x` off its centre: `4^x`, two octaves per unit.
fn two_octave_factor(x: f64) -> f64 {
    (Semitones::OCTAVE * (2.0 * x)).to_pitch_ratio()
}

/// The channel's pan (CC 10) as a pair of gains on a voice's own: RP-036's
/// `cos` and `sin` of `Pi/2` along the pan, scaled by `sqrt(2)` so that the
/// centre leaves the voice's own placement alone (its constant-power pan law
/// puts `sqrt(0.5)` in each channel at its centre, which a mono voice at the
/// channel's centre keeps: RP-036's `cos (Pi/4)`). A mono voice panned by the
/// channel alone thus has RP-036's gains exactly; a unison stack, whose
/// sub-voices spread about the centre, is balanced by it. A pan at an end puts
/// exactly 0 in the far channel; a NaN pan is the centre.
fn channel_pan(channel: &ChannelState) -> (Amplitude, Amplitude) {
    unity_centre_pan(channel.pan())
}

/// [`channel_pan`] of a pan position.
fn unity_centre_pan(pan: Pan) -> (Amplitude, Amplitude) {
    let p = pan.get();
    let p = if p.is_nan() { 0.0 } else { p.clamp(-1.0, 1.0) };
    if p <= -1.0 {
        return (Amplitude::new(std::f64::consts::SQRT_2), Amplitude::SILENT);
    }
    if p >= 1.0 {
        return (Amplitude::SILENT, Amplitude::new(std::f64::consts::SQRT_2));
    }
    // `sqrt(2) cos(Pi/4 + d)` is `cos d - sin d` and `sqrt(2) sin(Pi/4 + d)` is
    // `cos d + sin d`, with `d` the angle off the centre: written so, the centre
    // is 1 exactly, where `SQRT_2 * FRAC_PI_4.cos()` is one ulp off.
    let (sin, cos) = (std::f64::consts::FRAC_PI_4 * p).sin_cos();
    (Amplitude::new(cos - sin), Amplitude::new(cos + sin))
}

impl SynthVoice {
    #[cfg(test)]
    pub(crate) fn note(&self) -> NoteNumber {
        self.note
    }
    pub(crate) fn channel(&self) -> MidiChannel {
        self.channel
    }
    /// The voice's base (pre-bend) frequency — reflects any Pitch 7.25 / 7.9
    /// tuning override. Observability for tests.
    #[cfg(test)]
    pub(crate) fn base_note_freq(&self) -> Hz {
        self.base_note_freq
    }
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
    /// `1.0` while the key (or a pedal) holds the gate open, `0.0` after.
    #[cfg(test)]
    pub(crate) fn gate_value(&self) -> f64 {
        if self.gate { 1.0 } else { 0.0 }
    }
    #[cfg(test)]
    pub(crate) fn mpe_state(&self) -> &MpeVoiceState {
        &self.mpe
    }

    /// The voice's amplitude right now: its envelope times its gain. What the
    /// allocator compares when it steals the quietest voice.
    pub(crate) fn output_level<F: SynthFloat>(
        &self,
        bank: &VoiceBank<F>,
        index: usize,
        channel: &ChannelState,
    ) -> Amplitude {
        Amplitude::new(bank.envelope(bank.lane(index, 0)).get() * self.voice_gain(channel).get())
    }

    /// Whether this voice is silent, so a note-on would start it fresh.
    pub(crate) fn is_fresh(&self) -> bool {
        !self.active
    }

    /// Take the start phases for this voice's next fresh start.
    pub(crate) fn set_start_phases(&mut self, params: &[UnisonVoiceParams]) {
        for (slot, p) in self.start_phases.iter_mut().zip(params) {
            *slot = p.phase_offset;
        }
    }
    pub(crate) fn deactivate(&mut self) {
        self.active = false;
    }

    /// Whether the voice has finished: gate closed, no edge pending, and the
    /// envelope's release run out on its lanes.
    pub(crate) fn is_finished<F: SynthFloat>(&self, bank: &VoiceBank<F>, index: usize) -> bool {
        !self.gate && self.edge == GateEdge::None && bank.is_idle(bank.lane(index, 0))
    }

    /// Moves the voice to a new key without re-gating it (legato): the gain
    /// keeps the velocity it was struck with, the filter takes the new one, and
    /// the new key sounds at its own pitch, not the one a per-note controller
    /// told the old key.
    pub(crate) fn legato(
        &mut self,
        note: NoteNumber,
        channel: MidiChannel,
        velocity: Velocity,
        tune: Semitones,
    ) {
        self.note = note;
        self.channel = channel;
        self.velocity_mod_value = velocity;
        self.tune = tune;
        self.clear_tuning();
    }

    pub(crate) fn from_parts(
        filter: FilterType,
        filter_mod: FilterModConfig,
        portamento: Option<PortamentoConfig>,
        sample_rate: SampleRate,
        unison_count: UnisonVoices,
    ) -> Self {
        let (base_filter_cutoff, base_filter_resonance) = match filter {
            FilterType::Moog {
                cutoff, resonance, ..
            } => (cutoff, resonance),
            FilterType::Svf { cutoff, .. } => (cutoff, Resonance::NONE),
            FilterType::None => (Hz::new(20000.0), Resonance::NONE),
        };

        Self {
            note: NoteNumber::default(),
            channel: MidiChannel::FIRST,
            velocity: Velocity::SILENT,
            gate: false,
            edge: GateEdge::None,
            snap_tone: false,
            snap_gain: false,
            start_phases: [Phase::START; MAX_UNISON_VOICES],
            pitch: Note::A4_HZ,
            base_filter_cutoff,
            base_filter_resonance,
            velocity_mod_value: Velocity::MAX,
            cc_cutoff_value: Normalized::of(0.5),
            cc_resonance_value: Normalized::of(0.0),
            filter_mod,
            lfo: Lfo::new(
                LfoWave::Sine,
                filter_mod.lfo_rate.unwrap_or(Hz::new(0.0)),
                sample_rate,
            ),
            active: false,
            mpe: MpeVoiceState::new(),
            base_note_freq: Note::A4_HZ,
            tuned: None,
            tune: Semitones::UNISON,
            glide: Portamento::new(portamento.unwrap_or_default(), sample_rate, Note::A4_HZ),
            sub_voices: unison_count,
        }
    }

    pub(crate) fn note_on(
        &mut self,
        note: NoteNumber,
        channel: MidiChannel,
        velocity: Velocity,
        tune: Semitones,
    ) {
        let base_freq = key_freq(f64::from(note.get()), tune);
        let fresh = !self.active;
        self.note = note;
        self.channel = channel;
        self.velocity = velocity;
        self.velocity_mod_value = velocity;
        self.tune = tune;
        self.gate = true;
        self.edge = GateEdge::On { fresh };
        self.snap_tone = true;
        self.snap_gain = fresh;
        self.active = true;
        self.lfo.reset();
        self.base_note_freq = base_freq;
        self.pitch = base_freq;
        self.tuned = None;
        self.mpe.reset();
    }

    pub(crate) fn note_off(&mut self) {
        self.gate = false;
        self.edge = GateEdge::Off;
    }

    /// Retune the voice. Takes effect at the next control step, ramped across
    /// it, so a bend or glide moves the pitch every sample.
    pub(crate) fn set_pitch(&mut self, freq: impl Into<Hz>) {
        self.pitch = freq.into();
    }

    /// Return the voice to its just-built state. The caller silences its lanes
    /// (`VoiceBank::kill`); this resets only the control state.
    pub(crate) fn reset(&mut self) {
        self.note = NoteNumber::default();
        self.channel = MidiChannel::FIRST;
        self.velocity = Velocity::SILENT;
        self.active = false;
        self.gate = false;
        self.edge = GateEdge::None;
        self.snap_tone = false;
        self.snap_gain = false;
        self.velocity_mod_value = Velocity::MAX;
        self.cc_cutoff_value = Normalized::of(0.5);
        self.cc_resonance_value = Normalized::of(0.0);
        self.lfo.reset();
        self.mpe.reset();
        self.base_note_freq = Note::A4_HZ;
        self.tuned = None;
        self.tune = Semitones::UNISON;
        self.pitch = Note::A4_HZ;
        self.glide.reset(Note::A4_HZ);
    }

    /// Re-rates the glide.
    pub(crate) fn set_rate(&mut self, sample_rate: SampleRate) {
        self.glide.prepare(sample_rate);
    }

    /// Starts a glide from `from` to `to` over `time`: what the MIDI stream
    /// asked for (Portamento On/Off, Portamento Control).
    pub(crate) fn begin_glide(&mut self, from: Hz, to: Hz, time: Seconds) {
        self.glide.begin(from, to, time);
    }

    /// The glide the synth's config asks of a note that was given none by the
    /// stream: `last` is the pitch struck before it. A voice moved by legato
    /// glides on from where it is.
    pub(crate) fn config_glide(&mut self, last: Hz, to: Hz, legato: bool) {
        if !legato {
            self.glide.reset(last);
        }
        self.glide.retarget(to, legato);
    }

    /// The factor the glide puts on the voice's pitch: 1 when it is not
    /// gliding.
    pub(crate) fn glide_ratio(&self) -> f64 {
        self.glide.ratio()
    }

    /// Whether the voice is gliding now.
    pub(crate) fn is_gliding(&self) -> bool {
        self.glide.is_gliding()
    }

    /// Advances the glide by `frames`, to the end of a control step: the voices
    /// are aimed at where it will be at the end of the step and the bank ramps
    /// the lanes there.
    pub(crate) fn advance_glide(&mut self, frames: usize) {
        self.glide.advance(frames);
    }

    #[cfg(test)]
    pub(crate) fn sub_voice_count(&self) -> usize {
        usize::from(self.sub_voices.get())
    }

    /// The frequency the voice sounds at before unison detune: the per-note
    /// sounding pitch with the channel's bend on it. The first sub-voice
    /// sounds exactly this without unison.
    pub(crate) fn sounding_freq(&self) -> Hz {
        self.pitch
    }

    /// Takes the note logic's tuning of the voice's key, how far it sounds
    /// from equal temperament. A sounding voice moves to its new pitch at once
    /// ([`sound`](Self::sound) over `bends`, the bend of each channel); a voice
    /// that is not sounding only keeps the tune for its next note.
    pub(crate) fn retune(&mut self, tune: Semitones, bends: &[Semitones; 16]) {
        self.tune = tune;
        if self.active {
            self.sound(bends);
        }
    }

    /// Sets the pitch to what its factors make of it: the note's own (its
    /// key's, or the one a per-note controller told it), the glide it is on
    /// and its channel's bend.
    pub(crate) fn sound(&mut self, bends: &[Semitones; 16]) {
        let base_freq = self
            .tuned
            .unwrap_or_else(|| key_freq(f64::from(self.note.get()), self.tune));
        let bend = bends[self.channel.index()].to_pitch_ratio();
        self.set_pitch(base_freq * self.glide.ratio() * bend);
    }

    /// The sounding pitch a per-note controller gave the note, if any.
    #[cfg(test)]
    pub(crate) fn tuned(&self) -> Option<Hz> {
        self.tuned
    }

    /// The note returns to its key's pitch (Per-Note Management Reset); the
    /// caller sets the pitch.
    pub(crate) fn clear_tuning(&mut self) {
        self.tuned = None;
    }

    /// Write this voice's targets into its lanes for the next `frames` frames,
    /// applying any pending gate edge first. `index` is the voice's slot.
    ///
    /// Modulation is evaluated here, once per control step, and the bank ramps
    /// the lanes to it.
    pub(crate) fn drive<F: SynthFloat>(
        &mut self,
        bank: &mut VoiceBank<F>,
        index: usize,
        frames: usize,
        unison: Option<&UnisonEngine>,
        channel: &ChannelState,
    ) {
        let edge = core::mem::replace(&mut self.edge, GateEdge::None);
        let sub_voices = usize::from(self.sub_voices.get());
        for sub in 0..sub_voices {
            let lane = bank.lane(index, sub);
            match edge {
                GateEdge::On { fresh } => {
                    if fresh {
                        bank.start(lane, self.start_phases[sub.min(MAX_UNISON_VOICES - 1)]);
                    }
                    bank.gate_on(lane);
                }
                GateEdge::Off => bank.gate_off(lane),
                GateEdge::None => {}
            }
        }

        let cutoff = self.modulated_cutoff(frames, bank.sample_rate(), channel);
        let resonance = self.modulated_resonance();
        let freq = self.sounding_freq().get();
        let (gain, (pan_left, pan_right)) = (self.voice_gain(channel), channel_pan(channel));

        // One coefficient computation for the whole stack: the sub-voices
        // share the voice's cutoff.
        bank.set_filter(bank.lane(index, 0), sub_voices, cutoff, resonance);

        for sub in 0..sub_voices {
            let lane = bank.lane(index, sub);
            let (ratio, pan, amplitude) = match unison {
                Some(u) => {
                    let p = u.voice_params(sub);
                    (p.freq_ratio, p.pan, p.amplitude)
                }
                None => (1.0, Pan::CENTER, Amplitude::UNITY),
            };
            bank.set_pitch(lane, Hz::new(freq * ratio));
            // Constant-power pan law, then the unison voice's own gain and the
            // voice's. Evaluated per control step, not per sample.
            let (left, right) = pan_gains(pan, PanLaw::SquareRoot);
            let g = amplitude.get() * gain.get();
            bank.set_gains(
                lane,
                Amplitude::new(left.get() * g * pan_left.get()),
                Amplitude::new(right.get() * g * pan_right.get()),
            );
            if self.snap_tone {
                bank.snap_tone(lane);
            }
            if self.snap_gain {
                bank.snap_gain(lane);
            }
            bank.mark_live(lane);
        }
        self.snap_tone = false;
        self.snap_gain = false;
    }

    /// Velocity, pressure (the note's and the channel's), per-note gain and the
    /// channel's Volume and Expression, combined.
    fn voice_gain(&self, channel: &ChannelState) -> Amplitude {
        let factors = self.mpe.gain_factors(channel.pressure());
        Amplitude::new(
            self.velocity.get()
                * factors.pressure.get()
                * factors.note.get()
                * channel_level(channel).get(),
        )
    }

    /// The cutoff every modulation source leaves, advancing the filter LFO by
    /// `frames`.
    ///
    /// All sources multiply the base and compound, as [`FilterModConfig`]
    /// documents. MPE slide compounds with them too rather than overwriting
    /// the cutoff the others computed, and the cutoff is recomputed even when
    /// every source is idle, so a slide that returns to center returns the
    /// filter too.
    fn modulated_cutoff(
        &mut self,
        frames: usize,
        sample_rate: tutti_units::SampleRate,
        channel: &ChannelState,
    ) -> Hz {
        let fm = &self.filter_mod;
        let mut cutoff = self.base_filter_cutoff;

        // The cutoff is a `Hz` scaled by a chain of multipliers.
        if fm.mod_wheel_depth > Bipolar::of(0.0) {
            // The channel's wheel: its depth over the Modulation Depth Range
            // (RPN 5, CA-026) the depth is measured in, so at the default range
            // a full wheel is `mod_wheel_depth` and a range twice that opens
            // twice as far.
            let wheel = channel.modulation_depth().get() / DEFAULT_MODULATION_RANGE.get();
            cutoff *= 1.0 + wheel * fm.mod_wheel_depth.get();
        }

        if fm.velocity_depth > Bipolar::of(0.0) {
            let depth = fm.velocity_depth.get();
            let vel_mult = 1.0 - depth * 0.5 + self.velocity_mod_value.get() * depth * 0.5;
            cutoff *= vel_mult;
        }

        if let Some(lfo_rate) = fm.lfo_rate
            && fm.lfo_depth > Bipolar::of(0.0)
        {
            self.lfo.retarget(lfo_rate, sample_rate);
            self.lfo.advance(Samples::new(frames));
            let lfo_val = self.lfo.value().get();
            cutoff *= 1.0 + lfo_val * fm.lfo_depth.get() * 0.5;
        }

        if self.cc_cutoff_value != Normalized::of(0.5) {
            cutoff *= two_octave_factor(self.cc_cutoff_value.get() - 0.5);
        }

        // Slide modulates the cutoff around its center.
        if let Some(slide) = self.mpe.effective_slide() {
            cutoff *= two_octave_factor(slide.get() - SLIDE_CENTER.get());
        }

        cutoff
    }

    /// The ladder resonance after CC71, which blends the base toward a 0.95
    /// ceiling.
    fn modulated_resonance(&self) -> Resonance {
        if self.cc_resonance_value == Normalized::of(0.0) {
            return self.base_filter_resonance;
        }
        let base = self.base_filter_resonance.get();
        let max_res = 0.95;
        Resonance::clamped(base + self.cc_resonance_value.get() * (max_res - base))
    }

    /// CC 74 and CC 71 positions. Observability for tests.
    #[cfg(test)]
    pub(crate) fn sound_controllers(&self) -> (Normalized, Normalized) {
        (self.cc_cutoff_value, self.cc_resonance_value)
    }

    /// Takes a channel-wide sound controller: CC71 (Resonance) and CC74
    /// (Brightness). Any other number is not the voice's.
    pub(crate) fn apply_cc(&mut self, cc: CCNumber, value: Normalized) {
        match cc {
            CCNumber::RESONANCE => self.cc_resonance_value = value,
            CCNumber::BRIGHTNESS => self.cc_cutoff_value = value,
            _ => {}
        }
    }

    /// Stores one per-note controller.
    pub(crate) fn apply_mpe(&mut self, control: MpeControl) {
        self.mpe.apply(control);
    }

    /// Reset this voice's per-note expression (pitch bend, pressure, slide) to
    /// their defaults. Backs MIDI 2.0 Per-Note Management *Reset* (M2-104
    /// §7.4.5, S=1): the voice keeps sounding, only its accumulated per-note
    /// controllers snap back to the note-on baseline.
    pub(crate) fn reset_mpe(&mut self) {
        self.mpe.reset();
    }

    /// Override this voice's pitch to an absolute frequency: the note's
    /// sounding pitch (M2-104 §7.4.15: Pitch 7.25 or Attribute Pitch 7.9 with
    /// the per-note bend, summed by `tutti-voicing`). The note number loses its
    /// pitch meaning and becomes an index. The channel's bend acts as an
    /// offset from it, so the caller sets the pitch after.
    pub(crate) fn set_tuning_freq(&mut self, freq: impl Into<Hz>) {
        let freq = freq.into();
        self.base_note_freq = freq;
        self.tuned = Some(freq);
        self.set_pitch(freq);
    }
}

#[cfg(test)]
mod tests;
