use super::*;
use tutti_units::Semitones;

const BASE: Hz = Hz::new(1000.0);

fn voice(lfo_rate: Option<Hz>) -> SynthVoice {
    let filter_mod = FilterModConfig::new().lfo_depth(Bipolar::MAX);
    let filter = FilterType::Moog {
        cutoff: BASE,
        resonance: Resonance::NONE,
        saturation: tutti_dsp::LadderSaturation::PerStage,
    };
    let filter_mod = match lfo_rate {
        Some(rate) => filter_mod.lfo_rate(rate),
        None => filter_mod,
    };
    SynthVoice::from_parts(
        filter,
        filter_mod,
        None,
        SampleRate::SR_48K,
        UnisonVoices::ONE,
    )
}

/// **A filter LFO with no rate does not move the cutoff**, whatever its depth:
/// the rate is what makes the sweep exist.
#[test]
fn an_lfo_with_no_rate_leaves_the_cutoff_at_its_base() {
    let mut voice = voice(None);
    let channel = ChannelState::new(Semitones::new(2.0));
    for _ in 0..4 {
        assert_eq!(
            voice.modulated_cutoff(2400, SampleRate::SR_48K, &channel),
            BASE
        );
    }
}

/// **The LFO sweeps the cutoff by `1 + sin(phase) * depth / 2`**: after a
/// quarter period of a 5 Hz LFO (2400 frames at 48 kHz) the sine is at its
/// crest, so a full depth lifts the cutoff by 50%.
#[test]
fn an_lfo_sweeps_the_cutoff_by_half_its_depth_at_the_crest() {
    let mut voice = voice(Some(Hz::new(5.0)));
    let channel = ChannelState::new(Semitones::new(2.0));
    let cutoff = voice.modulated_cutoff(2400, SampleRate::SR_48K, &channel);
    assert!(
        (cutoff.get() - 1.5 * BASE.get()).abs() < 0.5,
        "the crest cutoff is {cutoff:?}, expected 1500 Hz"
    );
}

/// A control `x` off its centre scales the cutoff by `4^x`: two octaves per unit, so a half
/// unit up doubles it, a half unit down halves it and the centre leaves it alone.
#[test]
fn the_cutoff_control_moves_two_octaves_per_unit() {
    assert_eq!(two_octave_factor(0.0), 1.0);
    assert_eq!(two_octave_factor(0.5), 2.0);
    assert_eq!(two_octave_factor(-0.5), 0.5);
    assert_eq!(two_octave_factor(1.0), 4.0);
}

/// **A channel's pan is RP-036's gains times `sqrt(2)`**: the centre is exactly `(1, 1)`, hard
/// left is `(sqrt(2), 0)` and hard right `(0, sqrt(2))`, the dead side exactly 0 with no
/// tolerance, a pan past an end is that end, and a quarter right has the right over the left
/// at `tan(Pi/4 * 1.25)`.
#[test]
fn a_channels_pan_is_rp_036_scaled_to_unity_at_the_centre_with_exact_dead_sides() {
    let pair = |p: f64| {
        let (l, r) = unity_centre_pan(Pan::new(p));
        (l.get(), r.get())
    };
    let root = std::f64::consts::SQRT_2;
    assert_eq!(pair(0.0), (1.0, 1.0));
    assert_eq!(pair(-1.0), (root, 0.0));
    assert_eq!(pair(1.0), (0.0, root));
    assert_eq!(pair(-7.0), (root, 0.0));
    assert_eq!(pair(f64::NAN), (1.0, 1.0));
    let (l, r) = pair(0.25);
    let want = (std::f64::consts::FRAC_PI_4 * 1.25).tan();
    assert!(((r / l) - want).abs() < 1e-14, "{}", r / l);
}

fn moog_voice(resonance: f64, filter_mod: FilterModConfig) -> SynthVoice {
    SynthVoice::from_parts(
        FilterType::Moog {
            cutoff: BASE,
            resonance: Resonance::new(resonance),
            saturation: tutti_dsp::LadderSaturation::PerStage,
        },
        filter_mod,
        None,
        SampleRate::SR_48K,
        UnisonVoices::ONE,
    )
}

/// **CC71 blends the ladder resonance from its base toward the 0.95 ceiling**: full is the
/// ceiling, half is the midpoint.
#[test]
fn apply_cc_resonance_blends_the_base_toward_the_ceiling() {
    let mut v = moog_voice(0.4, FilterModConfig::new());
    v.apply_cc(CCNumber::RESONANCE, Normalized::of(1.0));
    assert!((v.modulated_resonance().get() - 0.95).abs() < 1e-12);
    v.apply_cc(CCNumber::RESONANCE, Normalized::of(0.5));
    assert!((v.modulated_resonance().get() - (0.4 + 0.5 * (0.95 - 0.4))).abs() < 1e-12);
}

/// **CC74 moves the cutoff `4^(v - 0.5)`**: the centre leaves the base, full doubles it.
#[test]
fn apply_cc_brightness_moves_the_cutoff_two_octaves_per_unit() {
    let channel = ChannelState::new(Semitones::new(2.0));
    let mut v = moog_voice(0.0, FilterModConfig::new());
    v.apply_cc(CCNumber::BRIGHTNESS, Normalized::of(0.5));
    assert_eq!(v.modulated_cutoff(64, SampleRate::SR_48K, &channel), BASE);
    v.apply_cc(CCNumber::BRIGHTNESS, Normalized::of(1.0));
    assert_eq!(
        v.modulated_cutoff(64, SampleRate::SR_48K, &channel),
        Hz::new(2000.0)
    );
}

/// **A controller that is not CC71 or CC74 is not the voice's**: it changes neither reading.
#[test]
fn apply_cc_ignores_every_other_controller() {
    let mut v = moog_voice(0.4, FilterModConfig::new());
    let before = v.sound_controllers();
    v.apply_cc(CCNumber::VOLUME, Normalized::of(1.0));
    v.apply_cc(CCNumber::MOD_WHEEL, Normalized::of(0.0));
    assert_eq!(v.sound_controllers(), before);
}

/// **A legato move keeps the gain's velocity and takes the new one for the filter**: the
/// cutoff follows `1 - d/2 + v d/2` at the new velocity while the voice's gain is the old
/// velocity's.
#[test]
fn a_legato_move_keeps_the_gain_velocity_and_takes_the_new_velocity_for_the_filter() {
    let depth = 0.8;
    let mut v = moog_voice(
        0.0,
        FilterModConfig::new().velocity_depth(Bipolar::of(depth)),
    );
    let channel = ChannelState::new(Semitones::new(2.0));
    let (old, new) = (Velocity::new(0.9), Velocity::new(0.25));
    v.note_on(
        NoteNumber::of(60),
        MidiChannel::FIRST,
        old,
        Semitones::UNISON,
        BASE,
    );
    let gain = v.voice_gain(&channel);
    v.legato(
        NoteNumber::of(64),
        MidiChannel::FIRST,
        new,
        Semitones::UNISON,
    );
    assert_eq!(v.voice_gain(&channel), gain);
    let expected = BASE.get() * (1.0 - depth * 0.5 + new.get() * depth * 0.5);
    let cutoff = v.modulated_cutoff(64, SampleRate::SR_48K, &channel);
    assert!((cutoff.get() - expected).abs() < 1e-9, "{cutoff:?}");
}
