//! The settings of the nodes of other crates are saved with the `serde` feature.

use std::fmt::Debug;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tutti_session::tutti_graph::Samples;
use tutti_session::tutti_nodes_clip::{Law, SampleLayout};
use tutti_session::{ClipFade, ClipPitch};
use tutti_units::Seconds;

fn assert_comes_back<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T) {
    let json = serde_json::to_string(&value).unwrap();
    assert_eq!(serde_json::from_str::<T>(&json).unwrap(), value, "{json}");
}

#[test]
fn what_a_clip_is_set_to_can_be_saved() {
    assert_comes_back(ClipFade::new(Seconds::new(0.5), Law::Linear));
    assert_comes_back(ClipPitch::default());
    assert_comes_back(SampleLayout::new(Samples::new(48_000)).unwrap());
}

#[cfg(feature = "sfz")]
#[test]
fn what_an_sfz_instrument_is_set_to_can_be_saved() {
    use tutti_session::tutti_nodes_sfz::SfzConfig;

    let config = SfzConfig {
        voices: std::num::NonZeroUsize::new(12).unwrap(),
        ..SfzConfig::default()
    };
    assert_comes_back(config);
}

#[cfg(feature = "soundfont")]
#[test]
fn what_a_soundfont_instrument_is_set_to_can_be_saved() {
    use tutti_session::tutti_nodes_soundfont::SoundFontConfig;
    use tutti_session::tutti_ump::midi1::MidiChannel;

    let config = SoundFontConfig {
        channel: Some(MidiChannel::MIN),
        ..SoundFontConfig::default()
    };
    assert_comes_back(config);
}
