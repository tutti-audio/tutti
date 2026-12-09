//! The value types that configure a synth (oscillator / filter / envelope). The synth
//! ([`PolySynth`](crate::PolySynth)) and its [`SynthConfig`](crate::SynthConfig) live in
//! `crate::polysynth`, its per-voice engine in `crate::synth_voice`.

use core::fmt;

use tutti_dsp::{LadderSaturation, SvfControls};
use tutti_units::{Bipolar, Hz, Normalized, Q, Ranged, Resonance};

/// The waveform every sub-voice of every voice generates.
///
/// One oscillator per synth, chosen at construction: the voice bank is built
/// for it, so changing it needs a new [`PolySynth`](crate::PolySynth). The
/// pitched waveforms are band-limited (PolyBLEP / PolyBLAMP), so a high note
/// does not fold its harmonics back below Nyquist as inharmonic partials. All
/// variants except [`Noise`](Self::Noise) track the voice's pitch; `Noise`
/// ignores it entirely.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub enum OscillatorType {
    /// A pure sine — no harmonics for the filter to work on.
    Sine,
    /// Band-limited sawtooth. The default, and the usual subtractive starting
    /// point: every harmonic present, so the filter has material to remove.
    #[default]
    Saw,
    /// Band-limited pulse whose duty cycle is `pulse_width`.
    Square {
        /// Duty cycle as a fraction of the period. `0.5` is a true square
        /// (odd harmonics only); values either side thin the tone toward a
        /// nasal pulse. The bank keeps it within `0.01..=0.99` (a pulse at 0 or 1 is
        /// DC). Fixed for the life of the
        /// synth — it is baked into the voice bank at construction rather than
        /// read per sample.
        pulse_width: Normalized,
    },
    /// Triangle — odd harmonics rolling off steeply, a mellow alternative to
    /// [`Square`](Self::Square).
    Triangle,
    /// Pink noise. Pitch-free: the voice's pitch is still tracked but no
    /// oscillator reads it, so note number only selects which voice sounds.
    /// `Display` renders this as "Pink Noise".
    Noise,
}

/// The [`Q`] of a synth's state-variable filter: from [`SvfControls::MIN_Q`]
/// to [`SvfControls::MAX_Q`], the range its poles are solved and stable in.
#[derive(Clone, Copy, Debug, PartialEq, Ranged)]
#[ranged(
    error = SvfQOutOfRange,
    what = "a Q from 0.01 to 1000",
    valid = |raw| raw.get() >= SvfControls::MIN_Q && raw.get() <= SvfControls::MAX_Q
)]
pub struct SvfQ(Q);

impl SvfQ {
    /// The maximally flat response, `1/sqrt(2)`.
    pub const BUTTERWORTH: Self = Self(Q::BUTTERWORTH);
}

/// Which response of the state-variable filter [`FilterType::Svf`] taps.
///
/// All four share one cutoff and one `Q`; only the output tap differs.
#[derive(Debug, Clone, Copy, PartialEq, Hash, Eq, Default)]
#[non_exhaustive]
pub enum SvfMode {
    /// Passes below cutoff. The default, and the conventional subtractive tap.
    #[default]
    Lowpass,
    /// Passes above cutoff.
    Highpass,
    /// Passes a band around cutoff, whose width narrows as `Q` rises.
    Bandpass,
    /// Rejects a band around cutoff, passing everything else.
    Notch,
}

/// Which filter each voice runs, and its settings.
///
/// Chosen at construction and baked into the voice bank, so the *variant*
/// cannot change on a live synth. The cutoff and resonance within it can: each
/// voice re-derives them from these base values every control step, which is
/// what [`FilterModConfig`], CC74, CC71 and MPE slide move.
///
/// # The two variants carry different resonance types deliberately
///
/// [`Resonance`] and [`Q`] both answer "how resonant", but a ladder at 1.0
/// self-oscillates while a `Q` of 1.0 is a mild bell. Swapping them is silent to
/// the compiler when both are bare floats, and sounds like a mistuned filter.
/// The nodes downstream take `Resonance` and `Q` respectively; these fields
/// carry that distinction all the way in.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub enum FilterType {
    /// A four-pole Moog-style ladder lowpass, 24 dB/octave.
    Moog {
        /// Corner frequency in [`Hz`]. This is the *base* cutoff — every
        /// modulation source multiplies it rather than replacing it — and the
        /// value each voice returns to on `reset`.
        cutoff: Hz,
        /// Ladder feedback. Musically 0.0 (no emphasis) to ~1.0, where the
        /// ladder self-oscillates; CC71 sweeps this up to a ceiling of 0.95.
        resonance: Resonance,
        /// Where the ladder's `tanh` saturators sit: the cheap
        /// [`Input`](LadderSaturation::Input) model or the
        /// [`PerStage`](LadderSaturation::PerStage) one, which costs several times more per
        /// sample and saturates the way `LadderFilterNode` does. Both run the lanes'
        /// approximate `tanh` (see [`LadderSaturation`]). Fixed for the life of the synth.
        saturation: LadderSaturation,
    },
    /// A state-variable filter, 12 dB/octave, tapped per [`SvfMode`].
    Svf {
        /// Corner (or center, for [`SvfMode::Bandpass`]/[`SvfMode::Notch`])
        /// frequency in [`Hz`]. Base value, modulated multiplicatively as above.
        cutoff: Hz,
        /// Filter [`SvfQ`]. Around 0.707 is maximally flat; higher values put a
        /// resonant peak at cutoff and narrow the band of the band tabs.
        ///
        /// Unlike `cutoff`, this one is fixed for the life of the synth —
        /// the SVF's output mix depends on it and is shared by every voice, so
        /// resonance modulation (CC71) reaches only [`Moog`](Self::Moog).
        q: SvfQ,
        /// Which response is tapped.
        mode: SvfMode,
    },
    /// No filter: the oscillator goes straight to the amplitude envelope. The
    /// default. Voices still compute a cutoff (from a base parked at 20 kHz),
    /// but nothing reads it.
    #[default]
    None,
}

impl fmt::Display for OscillatorType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OscillatorType::Sine => write!(f, "Sine"),
            OscillatorType::Saw => write!(f, "Saw"),
            OscillatorType::Square { .. } => write!(f, "Square"),
            OscillatorType::Triangle => write!(f, "Triangle"),
            OscillatorType::Noise => write!(f, "Pink Noise"),
        }
    }
}

impl fmt::Display for SvfMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SvfMode::Lowpass => write!(f, "Lowpass"),
            SvfMode::Highpass => write!(f, "Highpass"),
            SvfMode::Bandpass => write!(f, "Bandpass"),
            SvfMode::Notch => write!(f, "Notch"),
        }
    }
}

impl fmt::Display for FilterType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FilterType::Moog { .. } => write!(f, "Moog Ladder"),
            FilterType::Svf { mode, .. } => write!(f, "SVF ({})", mode),
            FilterType::None => write!(f, "None"),
        }
    }
}

/// Per-voice modulation routed onto the filter cutoff.
///
/// All three sources multiply the [`FilterType`] base cutoff rather than
/// replacing it, and they compound: with every depth at zero the whole block is
/// skipped, which is the default and costs nothing per sample. Each voice runs
/// its own LFO phase, so the sweep is not synchronised across a chord.
///
/// Evaluated once per control step (at most 16 frames apart), on the audio
/// thread; the filter coefficients are ramped per sample between steps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterModConfig {
    pub(crate) mod_wheel_depth: Bipolar,
    pub(crate) velocity_depth: Bipolar,
    pub(crate) lfo_rate: Option<Hz>,
    pub(crate) lfo_depth: Bipolar,
}

impl FilterModConfig {
    /// No routing: every depth zero and no LFO, which skips the modulation block.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mod_wheel_depth: Bipolar::of(0.0),
            velocity_depth: Bipolar::of(0.0),
            lfo_rate: None,
            lfo_depth: Bipolar::of(0.0),
        }
    }

    /// How far the mod wheel (CC1) opens the filter, as a [`Bipolar`] in 0.0..1.0.
    /// At 1.0 a fully-open wheel doubles the cutoff frequency; at 0.0 (the
    /// default) the wheel is unrouted.
    #[must_use]
    pub const fn mod_wheel_depth(mut self, depth: Bipolar) -> Self {
        self.mod_wheel_depth = depth;
        self
    }

    /// How far note velocity opens the filter, as a [`Bipolar`] in 0.0..1.0.
    /// At 1.0 the softest note halves the cutoff and the hardest leaves it at
    /// the base value: velocity only ever darkens. Per-note, latched at
    /// note-on from that voice's velocity.
    #[must_use]
    pub const fn velocity_depth(mut self, depth: Bipolar) -> Self {
        self.velocity_depth = depth;
        self
    }

    /// The LFO rate in [`Hz`], above zero. Without one (the default) there is no LFO:
    /// the sweep block is skipped, so a nonzero [`lfo_depth`](Self::lfo_depth) alone
    /// does nothing.
    #[must_use]
    pub const fn lfo_rate(mut self, rate: Hz) -> Self {
        self.lfo_rate = Some(rate);
        self
    }

    /// How far the LFO sweeps the cutoff, as a [`Bipolar`] in 0.0..1.0. At 1.0
    /// the sine sweeps cutoff ±50% around its base. Needs an
    /// [`lfo_rate`](Self::lfo_rate) to do anything.
    #[must_use]
    pub const fn lfo_depth(mut self, depth: Bipolar) -> Self {
        self.lfo_depth = depth;
        self
    }
}

impl Default for FilterModConfig {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
