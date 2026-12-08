use crate::UnisonVoices;
use crate::{SynthConfig, UnisonConfig};

/// The synth at `f32`, the width these tests run at.
type PolySynth = crate::PolySynth<f32>;

/// **The ports and their bases.** A synth declares its volume, and its detune and spread
/// exactly when the config sets a unison stack, each port's base its cell: 0 and 0.0 by
/// default, the config's values when it gives them.
#[test]
fn the_shape_declares_volume_and_the_unison_params() {
    use tutti_graph_node::Node;
    use tutti_units::UnitParam;

    let plain = PolySynth::from(SynthConfig::new().volume(tutti_units::Amplitude::new(0.5)));
    assert_eq!(plain.shape().params.as_slice(), &[UnitParam::Volume][..]);
    assert_eq!(plain.param_base(0), Some(0.5));
    assert_eq!(plain.param_base(1), None);

    let rows = [
        UnitParam::Volume,
        UnitParam::Detune,
        UnitParam::StereoSpread,
    ];
    let stacked = UnisonConfig::new().voice_count(UnisonVoices::of(3));
    let default = PolySynth::from(SynthConfig::new().unison(stacked.clone()));
    assert_eq!(default.shape().params.as_slice(), &rows[..]);
    assert_eq!(default.param_base(1), Some(0.0));
    assert_eq!(default.param_base(2), Some(0.0));

    let unison = PolySynth::from(
        SynthConfig::new().unison(
            stacked
                .detune(tutti_units::CentsSpan::of(12.0))
                .spread(tutti_units::Spread::new_clamped(0.25))
                .phase_randomize(false),
        ),
    );
    assert_eq!(unison.shape().params.as_slice(), &rows[..]);
    assert_eq!(unison.param_base(1), Some(12.0));
    assert_eq!(unison.param_base(2), Some(0.25));
}

/// **The tail follows the rate the graph prepares the synth at**, not a
/// rate the config named: a 0.5 s release is 24 000 frames at 48 kHz and
/// 48 000 at 96 kHz.
#[test]
fn the_release_tail_is_in_frames_at_the_prepared_rate() {
    use tutti_buffers::MaxBlock;
    use tutti_graph_node::{Node, Prepare};
    use tutti_units::{SampleRate, Samples, Tail};

    let mut synth = PolySynth::from(SynthConfig::new().envelope(tutti_music::Adsr {
        release: tutti_units::Seconds::new(0.5),
        ..Default::default()
    }));
    for (rate, frames) in [(48_000.0, 24_000), (96_000.0, 48_000)] {
        synth.prepare(&Prepare::new(
            SampleRate::of(rate),
            MaxBlock::of(Samples::new(64)),
        ));
        assert_eq!(
            synth.shape().tail,
            Tail::Finite(Samples::new(frames)),
            "at {rate} Hz"
        );
    }
}
