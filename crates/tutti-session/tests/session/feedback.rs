//! Sound that goes in a circle.

use crate::TestSample;
use crate::support::as_f32;
use crate::support::to_f32;
use crate::support::{TestId, add, add_node, level, level_node, session};
use tutti_nodes_gain::{Gain, GainControls};
use tutti_session::tutti_graph::{ChannelMap, Samples};
use tutti_session::tutti_timeline::At;
use tutti_session::{
    FeedbackConfig, IntoPatch, Key, NoControls, Offline, PatchError, Speakers, feedback, node, wire,
};
use tutti_units::{Beat, Db};

const LOOP: Key<NoControls, TestId> = Key::new(TestId::Other(1));
const HALF: Key<GainControls, TestId> = Key::new(TestId::Other(3));

const DELAY: usize = 600;

/// The longest block of a session, unless the app sets another one.
const MAX_BLOCK: usize = 512;

fn mono() -> FeedbackConfig {
    FeedbackConfig::new(ChannelMap::MONO)
}

fn render(offline: &mut Offline<TestId, TestSample>, frames: usize) -> Vec<f32> {
    let mut heard = Vec::new();
    offline.render(Samples::new(frames), |block| {
        heard.extend(to_f32(block.plane(0)));
    });
    heard
}

#[cfg(feature = "serde")]
#[test]
fn the_config_of_a_loop_can_be_saved() {
    for config in [mono(), mono().delay(Samples::new(DELAY))] {
        let saved = serde_json::to_string(&config).unwrap();
        let loaded: FeedbackConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, config);
    }
    // A config from a later version with a field of its own, and without a delay.
    let channels = serde_json::to_string(&ChannelMap::MONO).unwrap();
    let text = format!(r#"{{"channels":{channels},"damping":1}}"#);
    let loaded: FeedbackConfig = serde_json::from_str(&text).unwrap();
    assert_eq!(loaded, mono());
}

/// Counts the rounds: it plays 1 until the sound has come back, then 2, and so on.
fn counting_loop(config: FeedbackConfig) -> impl IntoPatch<TestId, TestSample> {
    (
        level_node(1, 0.0),
        feedback(LOOP, config),
        add_node(1, 1.0),
        [wire(level(1), add(1)), wire(add(1), Speakers)],
        [wire(add(1), LOOP), wire(LOOP, add(1))],
    )
}

#[test]
fn sound_comes_back_after_the_delay_each_time() {
    let (session, mut offline) = session();
    let config = mono().delay(Samples::new(DELAY));
    session.patch(counting_loop(config)).unwrap();
    let heard = render(&mut offline, 3 * DELAY);
    let expected = (0..3 * DELAY).map(|frame| (frame / DELAY + 1) as f32);
    assert!(heard.into_iter().eq(expected));
}

#[test]
fn the_default_delay_is_the_longest_block() {
    let (session, mut offline) = session();
    session.patch(counting_loop(mono())).unwrap();
    let heard = render(&mut offline, 2 * MAX_BLOCK);
    assert_eq!((heard[MAX_BLOCK - 1], heard[MAX_BLOCK]), (1.0, 2.0));
    // The same patch again changes nothing.
    session.patch(counting_loop(mono())).unwrap();
    assert_eq!(render(&mut offline, 1), [3.0]);
}

#[test]
fn a_delay_shorter_than_a_block_is_refused_and_leaves_nothing() {
    let (session, mut offline) = session();
    session.patch(counting_loop(mono())).unwrap();
    render(&mut offline, MAX_BLOCK);
    let too_short = mono().delay(Samples::new(MAX_BLOCK - 1));
    let refused = session.patch(counting_loop(too_short)).unwrap_err();
    assert!(std::error::Error::source(&refused).is_some());
    let PatchError::Prepare { id, error } = refused else {
        panic!("{refused:?}")
    };
    assert_eq!(id, TestId::Other(1));
    assert!(error.to_string().contains("511 frames"), "{error}");
    // The one that runs goes on.
    assert_eq!(render(&mut offline, 1), [2.0]);
}

#[test]
fn another_delay_makes_a_new_loop() {
    let (session, mut offline) = session();
    session.patch(counting_loop(mono())).unwrap();
    render(&mut offline, 4 * MAX_BLOCK);
    let longer = mono().delay(Samples::new(2 * MAX_BLOCK));
    session.patch(counting_loop(longer)).unwrap();
    let heard = render(&mut offline, 2 * MAX_BLOCK + 1);
    assert_eq!((heard[2 * MAX_BLOCK - 1], heard[2 * MAX_BLOCK]), (1.0, 2.0));
    // And it can be taken away.
    let without_loop = (level_node(1, 3.0), wire(level(1), Speakers));
    session.patch(without_loop).unwrap();
    assert_eq!(render(&mut offline, 1), [3.0]);
}

#[test]
fn a_loop_works_through_any_other_node() {
    let (session, mut offline) = session();
    let half = node(HALF, ChannelMap::MONO, |channels| {
        Gain::new(*channels, Db::new(-6.0206))
    });
    let patch = (
        (level_node(1, 1.0), feedback(LOOP, mono()), half),
        [wire(level(1), LOOP), wire(HALF, LOOP)],
        [wire(LOOP, HALF), wire(LOOP, Speakers)],
    );
    session.patch(patch).unwrap();
    let heard = render(&mut offline, 4 * MAX_BLOCK);
    let rounds = [0, 1, 2, 3].map(|round| heard[round * MAX_BLOCK + MAX_BLOCK / 2]);
    for (value, expected) in rounds.into_iter().zip([0.0, 1.0, 1.5, 1.75]) {
        assert!((value - expected).abs() < 1e-3, "{rounds:?}");
    }
}

#[test]
fn what_comes_back_can_be_recorded() {
    let (session, mut offline) = session();
    session.patch(counting_loop(mono())).unwrap();
    let beats = Beat::ZERO..Beat::new(1.0);
    let mut recording = session.record(LOOP, beats).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 2 * MAX_BLOCK);
    let mut recorded = Vec::new();
    while let Some(block) = recording.try_next() {
        recorded.append(&mut block.into_vec());
    }
    let expected = (0..2 * MAX_BLOCK).map(|frame| (frame / MAX_BLOCK) as f32);
    let recorded = recorded.into_iter().map(as_f32);
    assert!(recorded.eq(expected));
}
