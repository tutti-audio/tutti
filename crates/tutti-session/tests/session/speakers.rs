//! What fits the speakers, and what does not.

use crate::TestSample;
use crate::support::as_f32;
use crate::support::session_builder;
use tutti_buffers::{ChannelCount, SoundSystem};
use tutti_nodes_filter::{Response, Svf, SvfControls};
use tutti_session::tutti_graph::{ChannelMap, Samples};
use tutti_session::{IntoPatch, Key, PatchError, Speakers, node, wire};
use tutti_units::{Hz, Q};

use crate::support::{TestId, level, level_node, numbers, numbers_node};

const FILTER: Key<SvfControls, TestId> = Key::new(TestId::Other(20));

/// Returns the last frame of a block on speakers with `channels`, or why `patch` is refused.
fn render_frame(
    channels: ChannelMap,
    patch: impl IntoPatch<TestId, TestSample>,
) -> Result<Vec<f32>, PatchError<TestId>> {
    let builder = session_builder().speakers(channels);
    let (session, mut offline) = builder.offline().unwrap();
    session.patch(patch)?;
    let mut frame = Vec::new();
    offline.render(Samples::new(64), |block| {
        let channels = 0..block.channels().count();
        frame.extend(channels.map(|channel| as_f32(block.plane(channel)[63])));
    });
    Ok(frame)
}

fn refusal_message(channels: ChannelMap, patch: impl IntoPatch<TestId, TestSample>) -> String {
    let error = render_frame(channels, patch).unwrap_err();
    assert!(matches!(error, PatchError::Channels { .. }));
    error.to_string()
}

#[test]
fn mono_plays_on_both_sides() {
    let mono = || (level_node(1, 5.0), wire(level(1), Speakers));
    assert_eq!(render_frame(ChannelMap::MONO, mono()).unwrap(), [5.0]);
    assert_eq!(
        render_frame(ChannelMap::STEREO, mono()).unwrap(),
        [5.0, 5.0]
    );
    let surround = SoundSystem::Surround51.into();
    assert_eq!(
        render_frame(surround, mono()).unwrap(),
        [0.0, 0.0, 5.0, 0.0, 0.0, 0.0]
    );
}

#[test]
fn mono_and_stereo_are_summed() {
    let both = (
        (level_node(1, 5.0), level_node(2, 10.0)),
        numbers_node(1, ChannelMap::STEREO),
        (wire(level(1), Speakers), wire(level(2), Speakers)),
        wire(numbers(1), Speakers),
    );
    assert_eq!(
        render_frame(ChannelMap::STEREO, both).unwrap(),
        [16.0, 17.0]
    );
}

/// Only mono is converted, and only to the speakers. Everything else could be a mistake.
#[test]
fn other_channels_are_refused() {
    let play = |channels| (numbers_node(1, channels), wire(numbers(1), Speakers));
    let surround = SoundSystem::Surround51.into();
    assert_eq!(
        refusal_message(ChannelMap::STEREO, play(surround)),
        "Other(1) has 6 channels, and the speakers have 2"
    );
    assert_eq!(
        refusal_message(ChannelMap::MONO, play(ChannelMap::STEREO)),
        "Other(1) has 2 channels, and the speakers have 1"
    );
    // One channel that nothing says is mono.
    let one = ChannelMap::Discrete(ChannelCount::MONO);
    assert_eq!(
        refusal_message(ChannelMap::STEREO, play(one)),
        "Other(1) has 1 channel, and the speakers have 2"
    );
    let numbered = ChannelMap::Discrete(ChannelCount::from_count(2));
    let same_count = refusal_message(ChannelMap::STEREO, play(numbered));
    let front = "the channels [FrontLeft, FrontRight]";
    assert_eq!(
        same_count,
        format!("Other(1) has numbered channels, and the speakers have {front}")
    );
    let mono = (level_node(1, 5.0), wire(level(1), Speakers));
    assert_eq!(
        refusal_message(numbered, mono),
        "Level(1) has 1 channel, and the speakers have 2"
    );
    let filter = node(FILTER, Response::LowPass, |response| {
        Svf::new(
            ChannelMap::STEREO,
            *response,
            Hz::new(300.0),
            Q::BUTTERWORTH,
        )
    });
    assert_eq!(
        refusal_message(
            ChannelMap::STEREO,
            (level_node(1, 5.0), filter, wire(level(1), FILTER))
        ),
        "Level(1) has 1 channel, and Other(20) takes 2"
    );
}
