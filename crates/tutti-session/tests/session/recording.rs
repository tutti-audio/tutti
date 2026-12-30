//! Recording a node from one beat to another. A node that puts out the beat says what was recorded.

use crate::TestSample;
use crate::support::as_f32;
use crate::support::session_builder;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use futures_lite::Stream;
use tutti_session::tutti_audio_device::{SilentDevice, TestDevice};
use tutti_session::tutti_graph::{ChannelMap, Samples};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::web_time::Instant;
use tutti_session::{
    ChangeResult, IntoPatch, Key, Offline, Patch, RecordError, Recording, Session, Speakers, wire,
};
use tutti_units::{Beat, Bpm};

use crate::support::{
    DELAY, TestId, delay_node, level, level_node, numbers, numbers_node, session,
};
use crate::transport::{BEAT, BEATS, beats};

const BEAT_FRAMES: usize = BEAT as usize;

/// A session that puts out the beat it is at.
fn beat_session() -> (Session<TestId, TestSample>, Offline<TestId, TestSample>) {
    let (session, offline) = session();
    let source = session.transport().source();
    let patch = (beats(source), wire(BEATS, Speakers));
    session.patch(patch).unwrap();
    (session, offline)
}

fn render(offline: &mut Offline<TestId, TestSample>, frames: usize) {
    offline.render(Samples::new(frames), |_| {});
}

fn read_all(recording: &mut Recording<TestSample>) -> Vec<f32> {
    let blocks = std::iter::from_fn(|| recording.try_next());
    blocks
        .flat_map(|block| block.into_vec())
        .map(as_f32)
        .collect()
}

/// Checks that `samples` are the beats from `start` on, frame by frame.
#[track_caller]
fn assert_beats(samples: &[f32], start: f64) {
    for (index, sample) in samples.iter().enumerate() {
        let beat = start + index as f64 / BEAT as f64;
        assert!(
            (f64::from(*sample) - beat).abs() < 1e-4,
            "{sample} at {beat}"
        );
    }
}

fn beat(beat: f64) -> Beat {
    Beat::new(beat)
}

fn tempo(bpm: f64) -> TempoMap {
    TempoMap::constant(Bpm::new(bpm).unwrap())
}

#[test]
fn it_has_the_frames_from_the_start_beat_to_the_end_beat() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(1.0)..beat(3.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let mut samples = Vec::new();
    for _ in 0..10 {
        // Not a whole number of blocks, and one that ends inside the beat.
        render(&mut offline, 10_007);
        samples.append(&mut read_all(&mut recording));
    }
    assert_eq!(samples.len(), 2 * BEAT_FRAMES);
    assert_eq!(samples[0], 1.0);
    assert_beats(&samples, 1.0);
    assert!(recording.is_finished());
    assert_eq!(recording.losses().lost, 0);
    assert_eq!(recording.spec().channels, ChannelMap::MONO);
}

#[test]
fn it_gives_only_what_was_played() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..beat(3.0)).unwrap();
    render(&mut offline, 1_000);
    assert!(recording.try_next().is_none(), "the song is stopped");
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 5_000);
    assert_eq!(read_all(&mut recording).len(), 5_000);
    assert!(!recording.is_finished());
}

#[test]
fn it_is_right_across_a_change_of_tempo() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let mut recording = session.record(BEATS, beat(1.0)..beat(3.0)).unwrap();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 2 * BEAT_FRAMES);
    transport.set_tempo(tempo(240.0), At::NextBlock).unwrap();
    render(&mut offline, BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES + BEAT_FRAMES / 2);
    assert_beats(&samples[..BEAT_FRAMES], 1.0);
    assert!((samples[samples.len() - 1] - 3.0).abs() < 2e-4);
    assert!(recording.is_finished());
}

/// These tempos put the beat between two frames, so the change comes a little after the beat.
#[test]
fn a_change_of_tempo_on_the_first_or_last_beat_does_not_hide_it() {
    let lengths = [4.0, 8.0].map(|changed_beat| {
        let (session, mut offline) = beat_session();
        let transport = session.transport();
        transport.set_tempo(tempo(137.0), At::NextBlock).unwrap();
        let mut recording = session.record(BEATS, beat(4.0)..beat(8.0)).unwrap();
        transport.play(At::NextBlock).unwrap();
        let at = At::Beat(beat(changed_beat));
        transport.set_tempo(tempo(60.0), at).unwrap();
        let mut samples = Vec::new();
        for _ in 0..80 {
            render(&mut offline, 5_003);
            samples.append(&mut read_all(&mut recording));
        }
        assert!(recording.is_finished());
        assert_eq!(recording.losses().lost, 0);
        assert!((samples[0] - 4.0).abs() < 1e-4, "{}", samples[0]);
        let last = samples[samples.len() - 1];
        assert!((last - 8.0).abs() < 2e-4, "{last}");
        samples.len() as f64
    });
    let expected = [60.0, 137.0].map(|bpm| 4.0 * 60.0 / bpm * 48_000.0);
    for (length, expected) in lengths.into_iter().zip(expected) {
        assert!((length - expected).abs() <= 1.0, "{length} for {expected}");
    }
}

/// The song reaches the frame of beat 1, but plays beat 6 there.
#[test]
fn a_seek_on_the_first_beat_leads_past_it() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let mut recording = session.record(BEATS, beat(1.0)..beat(2.0)).unwrap();
    transport.play(At::NextBlock).unwrap();
    transport.seek(beat(6.0), At::Beat(beat(1.0))).unwrap();
    render(&mut offline, 2 * BEAT_FRAMES);
    assert!(recording.try_next().is_none());
    assert!(!recording.is_finished());
}

#[test]
fn without_a_start_it_waits_until_the_song_is_before_the_end() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let region = LoopRegion::new(beat(1.0), beat(4.0));
    transport.set_loop(region, At::NextBlock).unwrap();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 3 * BEAT_FRAMES);
    let mut recording = session.record(BEATS, ..beat(2.0)).unwrap();
    render(&mut offline, 100);
    assert!(recording.try_next().is_none(), "beat 2 is over");
    render(&mut offline, 3 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 1.0);
    assert!(recording.is_finished());
}

/// It waits for longer than the queue lasts.
#[test]
fn what_is_played_before_the_start_does_not_fill_the_queue() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(20.0)..beat(21.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 22 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 20.0);
    assert_eq!(recording.losses().lost, 0);
}

/// The delay of a node beside it moves what the recorded node puts out, and the beats with it.
#[test]
fn it_starts_on_the_beat_in_a_graph_with_latency() {
    let (session, mut offline) = session();
    let source = session.transport().source();
    let patch = (
        (beats(source), level_node(1, 0.0), delay_node(1_000)),
        (wire(level(1), DELAY), wire(DELAY, Speakers)),
        wire(BEATS, Speakers),
    );
    session.patch(patch).unwrap();
    render(&mut offline, 100);
    let mut recording = session.record(BEATS, beat(1.0)..beat(2.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 3 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_eq!(samples[0], 1.0);
    assert_beats(&samples, 1.0);
}

#[test]
fn it_ends_where_the_song_stops() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let mut recording = session.record(BEATS, beat(1.0)..beat(9.0)).unwrap();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 100);
    transport
        .stop(StopMode::Pause, At::Beat(beat(2.5)))
        .unwrap();
    render(&mut offline, 4 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES * 3 / 2);
    assert_beats(&samples, 1.0);
    assert!(recording.is_finished());
}

/// With a delay in the graph, the node is ahead of what is played: its sound after the stop is there
/// before the song has stopped.
#[test]
fn it_gives_nothing_after_a_stop_that_is_still_to_come() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let patch = (
        (beats(transport.source()), wire(BEATS, Speakers)),
        (level_node(1, 0.0), delay_node(1_000)),
        (wire(level(1), DELAY), wire(DELAY, Speakers)),
    );
    session.patch(patch).unwrap();
    render(&mut offline, 100);
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    transport.play(At::NextBlock).unwrap();
    transport
        .stop(StopMode::Pause, At::Beat(beat(0.5)))
        .unwrap();
    let mut samples = Vec::new();
    for _ in 0..200 {
        render(&mut offline, 100);
        samples.append(&mut read_all(&mut recording));
    }
    assert_eq!(samples.len(), BEAT_FRAMES / 2);
    assert_beats(&samples, 0.0);
}

#[test]
fn it_ends_where_the_song_jumps_away() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let mut recording = session.record(BEATS, beat(1.0)..beat(9.0)).unwrap();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 100);
    transport.seek(beat(4.0), At::Beat(beat(2.0))).unwrap();
    render(&mut offline, 3 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 1.0);
    assert!(recording.is_finished());
}

#[test]
fn a_seek_to_the_start_beat_starts_it() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 5 * BEAT_FRAMES);
    let mut recording = session.record(BEATS, beat(1.0)..beat(2.0)).unwrap();
    render(&mut offline, 100);
    assert!(recording.try_next().is_none(), "the beat is over");
    transport.seek(beat(1.0), At::NextBlock).unwrap();
    render(&mut offline, 2 * BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 1.0);
}

#[test]
fn it_records_one_round_of_a_loop() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let region = LoopRegion::new(beat(1.0), beat(3.0));
    transport.set_loop(region, At::NextBlock).unwrap();
    let mut whole = session.record(BEATS, beat(1.0)..beat(3.0)).unwrap();
    let mut open = session.record(BEATS, beat(2.0)..).unwrap();
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 3 * BEAT_FRAMES + 5_000);
    let samples = read_all(&mut whole);
    assert_eq!(samples.len(), 2 * BEAT_FRAMES);
    assert_beats(&samples, 1.0);
    assert_eq!(read_all(&mut open).len(), BEAT_FRAMES);
    assert!(whole.is_finished() && open.is_finished());
}

#[test]
fn an_open_range_is_from_play_to_stop() {
    let (session, mut offline) = beat_session();
    let transport = session.transport();
    let mut recording = session.record(BEATS, ..).unwrap();
    render(&mut offline, 1_000);
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 3_000);
    // This one starts in the middle, with the first sound that it gets.
    let mut later = session.record(BEATS, ..).unwrap();
    render(&mut offline, 2_000);
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    render(&mut offline, 1_000);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), 5_000);
    assert_beats(&samples, 0.0);
    let samples = read_all(&mut later);
    assert_eq!(samples.len(), 2_000);
    assert_beats(&samples, 3_000.0 / BEAT as f64);
    assert_eq!(later.losses().lost, 0);
}

#[test]
fn a_patch_does_not_disturb_it() {
    let (session, mut offline) = beat_session();
    let source = session.transport().source();
    let mut recording = session.record(BEATS, beat(0.0)..beat(1.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 5_000);
    let more = (level_node(1, 0.5), wire(level(1), Speakers));
    let patch = (beats(source), wire(BEATS, Speakers), more);
    session.patch(patch).unwrap();
    render(&mut offline, BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 0.0);
}

/// The node is built again with another level, taken away, and comes back.
#[test]
fn it_goes_on_with_a_node_that_is_built_again() {
    let (session, mut offline) = session();
    session.patch(level_node(1, 1.0)).unwrap();
    let mut recording = session.record(level(1), ..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 512);
    assert_eq!(read_all(&mut recording), [1.0; 512]);
    session.patch(level_node(1, 2.0)).unwrap();
    render(&mut offline, 512);
    assert_eq!(read_all(&mut recording).last(), Some(&2.0));
    session.patch(numbers_node(5, ChannelMap::MONO)).unwrap();
    render(&mut offline, 512);
    assert_eq!(read_all(&mut recording).last(), Some(&0.0));
    session.patch(level_node(1, 3.0)).unwrap();
    render(&mut offline, 512);
    assert_eq!(read_all(&mut recording).last(), Some(&3.0));
    assert_eq!(recording.losses().lost, 0);
}

#[test]
fn it_is_silent_when_the_node_gets_other_channels() {
    let (session, mut offline) = session();
    session.patch(numbers_node(5, ChannelMap::STEREO)).unwrap();
    let mut recording = session.record(numbers(5), ..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 512);
    assert_eq!(read_all(&mut recording)[..4], [1.0, 2.0, 1.0, 2.0]);
    session.patch(numbers_node(5, ChannelMap::MONO)).unwrap();
    render(&mut offline, 512);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), 2 * 512);
    assert_eq!(samples[1022..], [0.0, 0.0]);
}

/// Six seconds, of which the queue keeps four. The rest is silence, and what is read later is in
/// its place.
#[test]
fn what_is_read_too_late_is_silence() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..beat(13.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 12 * BEAT_FRAMES);
    let mut samples = read_all(&mut recording);
    render(&mut offline, 2 * BEAT_FRAMES);
    samples.append(&mut read_all(&mut recording));
    assert_eq!(samples.len(), 13 * BEAT_FRAMES);
    let lost = recording.losses().lost as usize;
    assert!(
        (4 * BEAT_FRAMES - 2_048..=4 * BEAT_FRAMES).contains(&lost),
        "{lost}"
    );
    let silent = samples[1..].iter().filter(|sample| **sample == 0.0).count();
    assert_eq!(silent, lost);
    assert_beats(&samples[12 * BEAT_FRAMES..], 12.0);
}

/// The last sound is lost, and nothing comes after it that would show the gap.
#[test]
fn sound_that_is_lost_at_the_end_is_silence_too() {
    for is_dropped in [false, true] {
        let (session, mut offline) = beat_session();
        let mut recording = session.record(BEATS, beat(0.0)..beat(13.0)).unwrap();
        session.transport().play(At::NextBlock).unwrap();
        render(&mut offline, 14 * BEAT_FRAMES);
        if is_dropped {
            drop(offline);
        }
        let samples = read_all(&mut recording);
        assert_eq!(samples.len(), 13 * BEAT_FRAMES);
        assert!(recording.is_finished());
        let silent = samples[1..].iter().filter(|sample| **sample == 0.0).count();
        assert!(silent > 4 * BEAT_FRAMES);
        assert_eq!(recording.losses().lost, silent as u64);
    }
}

/// The graph does not wait for a node that is not heard, so its sound comes after the beat was
/// followed.
#[test]
fn a_node_with_latency_that_is_not_heard_is_recorded() {
    for latency in [100, 1_000, 10_000] {
        let (session, mut offline) = session();
        let source = session.transport().source();
        let patch = (beats(source), delay_node(latency), wire(BEATS, DELAY));
        session.patch(patch).unwrap();
        // The sound of the node is as far behind, and there is nothing before frame 0.
        render(&mut offline, latency);
        let mut one_beat = session.record(DELAY, beat(1.0)..beat(2.0)).unwrap();
        let mut open = session.record(DELAY, ..).unwrap();
        // So that the play does not wait for the graph that `record` sent.
        render(&mut offline, 3 * 512);
        session.transport().play(At::NextBlock).unwrap();
        let (mut one_beat_samples, mut open_samples) = (Vec::new(), Vec::new());
        for _ in 0..200 {
            render(&mut offline, 512);
            one_beat_samples.append(&mut read_all(&mut one_beat));
            open_samples.append(&mut read_all(&mut open));
        }
        assert_eq!(one_beat_samples.len(), BEAT_FRAMES);
        assert_beats(&one_beat_samples, 1.0);
        assert_eq!(open_samples.len(), 200 * 512 - latency);
        assert_beats(&open_samples, 0.0);
        assert_eq!((one_beat.losses().lost, open.losses().lost), (0, 0));
    }
}

/// The queue keeps eight beats, and the session ends before any of them is read.
#[test]
fn sound_that_is_lost_before_the_session_ends_is_silence_too() {
    for end in [Some(beat(14.0)), None] {
        let (session, mut offline) = beat_session();
        let mut recording = match end {
            Some(end) => session.record(BEATS, beat(1.0)..end).unwrap(),
            None => session.record(BEATS, beat(1.0)..).unwrap(),
        };
        session.transport().play(At::NextBlock).unwrap();
        render(&mut offline, 12 * BEAT_FRAMES);
        drop(offline);
        drop(session);
        let samples = read_all(&mut recording);
        assert_eq!(samples.len(), 11 * BEAT_FRAMES);
        let silent = samples.iter().filter(|sample| **sample == 0.0).count();
        assert!(silent > 2 * BEAT_FRAMES, "{silent}");
        assert_eq!(recording.losses().lost, silent as u64);
        assert!(recording.is_finished());
    }
}

/// Five seconds, of which the queue keeps four. What comes later is read in time.
#[test]
fn a_node_that_is_not_heard_loses_sound_only_once() {
    let (session, mut offline) = session();
    let source = session.transport().source();
    let patch = (beats(source), delay_node(1_000), wire(BEATS, DELAY));
    session.patch(patch).unwrap();
    let mut recording = session.record(DELAY, beat(1.0)..beat(14.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 11 * BEAT_FRAMES);
    let mut samples = read_all(&mut recording);
    for _ in 0..200 {
        render(&mut offline, 512);
        samples.append(&mut read_all(&mut recording));
    }
    assert_eq!(samples.len(), 13 * BEAT_FRAMES);
    let silent = samples.iter().filter(|sample| **sample == 0.0).count();
    assert_eq!(recording.losses().lost, silent as u64);
    assert!((1..=2 * BEAT_FRAMES).contains(&silent), "{silent}");
    assert_beats(&samples[11 * BEAT_FRAMES..], 12.0);
}

/// While the queue is full, a patch makes the sound of the node later still.
#[test]
fn a_change_of_latency_after_a_loss_does_not_silence_the_rest() {
    let (session, mut offline) = session();
    let source = session.transport().source();
    let patch = |latency| {
        let source = source.clone();
        (beats(source), delay_node(latency), wire(BEATS, DELAY))
    };
    session.patch(patch(1_000)).unwrap();
    let mut recording = session.record(DELAY, beat(0.0)..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 10 * BEAT_FRAMES);
    session.patch(patch(3_000)).unwrap();
    render(&mut offline, BEAT_FRAMES);
    read_all(&mut recording);
    for _ in 0..20 {
        render(&mut offline, 512);
        read_all(&mut recording);
    }
    let lost = recording.losses().lost;
    let mut samples = Vec::new();
    for _ in 0..100 {
        render(&mut offline, 512);
        samples.append(&mut read_all(&mut recording));
    }
    assert_eq!(recording.losses().lost, lost);
    assert_eq!(samples.len(), 100 * 512);
    assert_beats(&samples, f64::from(samples[0]));
    assert!(samples[0] > 11.0);
}

/// Sound is lost, a patch changes the latency, and more sound is lost, before any of it is read.
#[test]
fn a_loss_is_distinguished_from_a_change_of_latency() {
    for (old_latency, new_latency) in [(1_000, 9_000), (9_000, 1_000), (1_000, 1_000)] {
        for end in [beat(13.0), beat(20.0)] {
            let name = format!("{old_latency} to {new_latency}, end {}", end.get());
            let (session, mut offline) = session();
            let source = session.transport().source();
            let patch = |latency| {
                let source = source.clone();
                (beats(source), delay_node(latency), wire(BEATS, DELAY))
            };
            session.patch(patch(old_latency)).unwrap();
            let mut recording = session.record(DELAY, beat(0.0)..end).unwrap();
            session.transport().play(At::NextBlock).unwrap();
            // The queue keeps eight beats, so the ninth is lost.
            render(&mut offline, 9 * BEAT_FRAMES);
            let mut samples = Vec::new();
            while samples.len() < 4 * BEAT_FRAMES {
                let block = recording.try_next().unwrap().into_vec();
                samples.extend(block.into_iter().map(as_f32));
            }
            session.patch(patch(new_latency)).unwrap();
            // Four beats have room now.
            render(&mut offline, 4 * BEAT_FRAMES + new_latency + 2_000);
            samples.append(&mut read_all(&mut recording));
            if end == beat(13.0) {
                assert!(recording.is_finished(), "{name}");
                assert_eq!(samples.len(), 13 * BEAT_FRAMES, "{name}");
                continue;
            }
            // From here on it is read in time, and nothing of it is taken for lost.
            let mut heard = 0;
            for _ in 0..100 {
                render(&mut offline, 512);
                let samples = read_all(&mut recording);
                heard += samples.iter().filter(|sample| **sample != 0.0).count();
            }
            assert_eq!(heard, 100 * 512, "{name}");
        }
    }
}

/// The song jumps back to the start of its loop before the recording is connected to it, so there
/// is no tap for what played before the jump.
#[test]
fn an_open_recording_starts_after_a_jump_that_came_before_its_tap() {
    let (session, mut offline) = beat_session();
    let two_beats = LoopRegion::new(beat(0.0), beat(2.0));
    session
        .transport()
        .set_loop(two_beats, At::NextBlock)
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    // The loop ends at frame 48,000.
    render(&mut offline, 47_700);
    let mut recording = None;
    offline.render(Samples::new(2_048), |_| {
        recording.get_or_insert_with(|| session.record(BEATS, ..).unwrap());
    });
    render(&mut offline, 4_096);
    let mut recording = recording.expect("a block was rendered");
    let samples = read_all(&mut recording);
    assert!(!recording.is_finished());
    assert!(!samples.is_empty());
    assert_beats(&samples, f64::from(samples[0]));
}

/// The graph of a recording takes the place of that of a patch the renderer has not taken. The
/// patch still waits for it, so a newer patch takes the place of the first, too.
#[test]
fn a_patch_behind_a_recording_is_replaced_by_the_next_patch() {
    let (session, mut offline) = beat_session();
    render(&mut offline, 512);
    let first = session
        .patch(beats_and_a_node(&session, 1))
        .unwrap()
        .applied;
    let _recording = session.record(BEATS, ..).unwrap();
    let second = session
        .patch(beats_and_a_node(&session, 2))
        .unwrap()
        .applied;
    render(&mut offline, 4_096);
    assert_eq!(first.wait().unwrap(), ChangeResult::Replaced);
    assert_eq!(second.wait().unwrap(), ChangeResult::Applied);
}

/// As above, for the graph without a finished recording, which the driver sends.
#[test]
fn a_patch_behind_the_removal_of_a_recording_is_replaced_by_the_next_patch() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [plugged_in.clone()]);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let source = session.transport().source();
    session
        .patch((beats(source), wire(BEATS, Speakers)))
        .unwrap();
    let mut now = Instant::now();
    let mut turn = || {
        driver.poll(now).unwrap();
        now += Duration::from_millis(1);
    };
    for _ in 0..3 {
        turn();
        device.render(512);
    }
    let recording = session.record(BEATS, ..).unwrap();
    for _ in 0..3 {
        turn();
        device.render(512);
    }
    let first = session
        .patch(beats_and_a_node(&session, 1))
        .unwrap()
        .applied;
    drop(recording);
    turn();
    let second = session
        .patch(beats_and_a_node(&session, 2))
        .unwrap()
        .applied;
    for _ in 0..8 {
        device.render(512);
        turn();
    }
    assert_eq!(first.wait().unwrap(), ChangeResult::Replaced);
    assert_eq!(second.wait().unwrap(), ChangeResult::Applied);
}

/// The beats, and a silent node `id`, so that the graph changes.
fn beats_and_a_node(session: &Session<TestId, TestSample>, id: u32) -> Patch<TestId, TestSample> {
    let beats = (beats(session.transport().source()), wire(BEATS, Speakers));
    (beats, level_node(id, 0.0)).into_patch()
}

/// The nodes go on 1,000 frames ahead of what they had rendered.
#[test]
fn what_a_patch_adds_to_the_latency_is_silence() {
    let (session, mut offline) = beat_session();
    let source = session.transport().source();
    let mut recording = session.record(BEATS, beat(0.0)..beat(1.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 5_000);
    let patch = (
        (beats(source), wire(BEATS, Speakers)),
        (level_node(1, 0.0), delay_node(1_000)),
        (wire(level(1), DELAY), wire(DELAY, Speakers)),
    );
    session.patch(patch).unwrap();
    render(&mut offline, BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_eq!(recording.losses().lost, 1_000);
    assert_beats(&samples[..5_000], 0.0);
    assert_beats(&samples[7_000..], 7_000.0 / BEAT as f64);
}

/// The graph with the tap is sent before `record` returns, so a play cannot be heard before it,
/// also with no turn of the driver in between.
#[test]
fn a_play_right_after_a_recording_on_a_device_loses_nothing() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [plugged_in.clone()]);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let source = session.transport().source();
    session
        .patch((beats(source), wire(BEATS, Speakers)))
        .unwrap();
    let mut now = Instant::now();
    for _ in 0..10 {
        driver.poll(now).unwrap();
        now += Duration::from_millis(1);
        device.render(512);
    }
    // A patch that no block has taken yet, which the graph with the tap has to follow.
    session.patch(beats_and_a_node(&session, 1)).unwrap();
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    for _ in 0..8 {
        device.render(512);
    }
    driver.poll(now).unwrap();
    let samples = read_all(&mut recording);
    assert_eq!(recording.losses().lost, 0);
    assert_eq!(samples.first(), Some(&0.0), "{} frames", samples.len());
    assert_beats(&samples, 0.0);
}

#[test]
fn it_ends_with_the_session() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 3_000);
    drop(offline);
    assert_eq!(read_all(&mut recording).len(), 3_000);
    assert!(recording.is_finished());
    assert!(recording.wait_next().is_none());
    let mut late = session.record(BEATS, ..).unwrap();
    assert!(late.is_finished());
    assert!(late.wait_next().is_none());
}

#[test]
fn a_timeout_tells_apart_no_block_and_no_more() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    let soon = Duration::from_millis(1);
    let none = recording.wait_next_timeout(soon);
    assert_eq!(none.unwrap_err(), RecvTimeoutError::Timeout);
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 3_000);
    assert!(recording.wait_next_timeout(Duration::MAX).is_ok());
    drop(offline);
    read_all(&mut recording);
    let end = recording.wait_next_timeout(soon);
    assert_eq!(end.unwrap_err(), RecvTimeoutError::Disconnected);
}

struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_task_is_woken_when_there_is_a_block_and_at_the_end() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..beat(0.1)).unwrap();
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);
    assert!(pin!(&mut recording).poll_next(&mut cx).is_pending());
    render(&mut offline, 1_000);
    assert!(!flag.0.load(Ordering::Relaxed), "the song is stopped");
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 1_000);
    assert!(flag.0.swap(false, Ordering::Relaxed));
    let mut frames = 0;
    while let std::task::Poll::Ready(block) = pin!(&mut recording).poll_next(&mut cx) {
        frames += block.expect("it has not ended").frames().get();
    }
    assert_eq!(frames, 1_000);
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    render(&mut offline, 1_000);
    assert!(flag.0.load(Ordering::Relaxed));
    assert!(pin!(&mut recording).poll_next(&mut cx) == std::task::Poll::Ready(None));
}

#[test]
fn it_says_what_is_wrong() {
    let (session, _offline) = beat_session();
    let missing = session.record(level(7), ..).unwrap_err();
    assert_eq!(missing, RecordError::UnknownNode(TestId::Level(7)));
    let wrong: Key<u8, TestId> = Key::new(*BEATS.id());
    let wrong = session.record(wrong, ..).unwrap_err();
    assert_eq!(wrong, RecordError::WrongControls(*BEATS.id()));
    let second = session.record(BEATS.output(1), ..).unwrap_err();
    let id = *BEATS.id();
    assert_eq!(second, RecordError::MissingOutput { id, index: 1 });
    for range in [
        beat(1.0)..beat(1.0),
        beat(2.0)..beat(1.0),
        beat(f64::NAN)..beat(1.0),
        beat(0.0)..beat(f64::INFINITY),
    ] {
        let error = session.record(BEATS, range).unwrap_err();
        assert_eq!(error, RecordError::EmptyRange);
    }
}

#[test]
fn the_same_sound_can_be_recorded_twice() {
    let (session, mut offline) = beat_session();
    let mut first = session.record(BEATS, beat(0.0)..beat(1.0)).unwrap();
    let dropped = session.record(BEATS, beat(0.0)..beat(1.0)).unwrap();
    let mut second = session.record(BEATS, beat(0.0)..beat(1.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 5_000);
    drop(dropped);
    render(&mut offline, BEAT_FRAMES);
    let samples = read_all(&mut first);
    assert_eq!(samples.len(), BEAT_FRAMES);
    assert_beats(&samples, 0.0);
    assert_eq!(read_all(&mut second), samples);
}

/// The app reads on another thread than the driver, which does all the rest.
#[test]
fn it_records_while_a_device_plays() {
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(|| [SilentDevice]);
    let session: Session<TestId, TestSample> = builder.start().unwrap();
    let source = session.transport().source();
    let patch = session
        .patch((beats(source), wire(BEATS, Speakers)))
        .unwrap();
    patch.applied.wait().unwrap();
    let mut recording = session.record(BEATS, beat(0.5)..beat(1.0)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let mut samples = Vec::new();
    let (sender, blocks) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        while let Some(block) = recording.wait_next() {
            sender.send(block).unwrap();
        }
        recording.losses()
    });
    // Ends the test if there would be no block for ever.
    loop {
        match blocks.recv_timeout(Duration::from_secs(20)) {
            Ok(block) => {
                samples.extend(block.into_vec().into_iter().map(as_f32));
                assert!(samples.len() <= BEAT_FRAMES / 2, "it does not end");
            }
            Err(error) => {
                assert_eq!(error, RecvTimeoutError::Disconnected);
                break;
            }
        }
    }
    let losses = reader.join().unwrap();
    assert_eq!(samples.len(), BEAT_FRAMES / 2);
    // On a busy machine some of it can be lost, and is silent.
    let silent = samples.iter().filter(|sample| **sample == 0.0).count();
    assert_eq!(silent as u64, losses.lost);
    for (index, sample) in samples.iter().enumerate() {
        let beat = 0.5 + index as f32 / BEAT as f32;
        assert!(
            *sample == 0.0 || (sample - beat).abs() < 1e-4,
            "{sample} at {beat}"
        );
    }
}

/// What the device has played when the driver goes away is there to the last frame, also after
/// another recording was dropped.
#[test]
fn it_has_everything_that_was_played_when_the_driver_ends() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [plugged_in.clone()]);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let source = session.transport().source();
    let patch = (beats(source), wire(BEATS, Speakers));
    session.patch(patch).unwrap();
    let mut now = Instant::now();
    let mut play = |frames| {
        for _ in 0..3 {
            driver.poll(now).unwrap();
            now += Duration::from_millis(1);
        }
        device.render(frames).unwrap();
    };
    play(512);
    play(512);
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    let dropped = session.record(BEATS, ..).unwrap();
    play(512);
    drop(dropped);
    // So that the play does not wait for the graph that `record` sent.
    for _ in 0..3 {
        play(512);
    }
    session.transport().play(At::NextBlock).unwrap();
    for _ in 0..8 {
        play(512);
    }
    let played = session.transport().position().beat.get() * BEAT as f64;
    drop(driver);
    let samples = read_all(&mut recording);
    assert!(recording.is_finished());
    assert_eq!(samples.len(), played.round() as usize);
    assert!(samples.len() >= 7 * 512);
    assert_beats(&samples, 0.0);
    assert_eq!(recording.losses().lost, 0);
}

/// The driver does not know yet that the device has played the start beat.
#[test]
fn a_beat_that_was_just_played_does_not_start_it() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [plugged_in.clone()]);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let source = session.transport().source();
    session
        .patch((beats(source), wire(BEATS, Speakers)))
        .unwrap();
    let mut now = Instant::now();
    let mut poll = || {
        for _ in 0..3 {
            driver.poll(now).unwrap();
            now += Duration::from_millis(1);
        }
    };
    poll();
    session.transport().play(At::NextBlock).unwrap();
    device.render(2_048).unwrap();
    assert!(session.transport().position().beat > beat(0.01));
    let mut recording = session.record(BEATS, beat(0.01)..).unwrap();
    for _ in 0..4 {
        poll();
        device.render(512).unwrap();
    }
    poll();
    assert!(recording.try_next().is_none());
    assert!(!recording.is_finished());
}

#[test]
fn a_task_is_woken_when_the_device_is_lost() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [plugged_in.clone()]);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let source = session.transport().source();
    session
        .patch((beats(source), wire(BEATS, Speakers)))
        .unwrap();
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    let mut now = Instant::now();
    let mut poll = || {
        for _ in 0..3 {
            driver.poll(now).unwrap();
            now += Duration::from_millis(1);
        }
    };
    poll();
    device.render(512).unwrap();
    poll();
    session.transport().play(At::NextBlock).unwrap();
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);
    assert!(pin!(&mut recording).poll_next(&mut cx).is_pending());
    device.render(2_048).unwrap();
    device.unplug();
    poll();
    assert!(flag.0.load(Ordering::Relaxed));
    assert!(!read_all(&mut recording).is_empty());
}

#[test]
fn a_recording_that_is_dropped_lets_go_of_the_task() {
    let (session, _offline) = beat_session();
    let mut recording = session.record(BEATS, beat(1.0)..).unwrap();
    let task = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&task));
    let next = pin!(&mut recording).poll_next(&mut Context::from_waker(&waker));
    assert!(next.is_pending());
    drop(waker);
    assert_eq!(Arc::strong_count(&task), 2);
    drop(recording);
    assert_eq!(Arc::strong_count(&task), 1);
}
