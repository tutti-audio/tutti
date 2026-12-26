//! Recording a node from one beat to another. A node that puts out the beat says what was recorded.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use futures_lite::Stream;
use tutti_session::tutti_audio_device::{SilentDevice, TestDevice};
use tutti_session::tutti_graph::{ChannelMap, Samples};
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::web_time::Instant;
use tutti_session::{Key, Offline, RecordError, Recording, Session, Speakers, wire};
use tutti_units::{Beat, Bpm};

use crate::support::{
    DELAY, TestId, delay_node, level, level_node, numbers, numbers_node, session,
};
use crate::transport::{BEAT, BEATS, beats};

const BEAT_FRAMES: usize = BEAT as usize;

/// A session that puts out the beat it is at.
fn beat_session() -> (Session<TestId>, Offline<TestId>) {
    let (session, offline) = session();
    let source = session.transport().source();
    let patch = (beats(source), wire(BEATS, Speakers));
    session.patch(patch).unwrap();
    (session, offline)
}

fn render(offline: &mut Offline<TestId>, frames: usize) {
    offline.render(Samples::new(frames), |_| {});
}

fn read_all(recording: &mut Recording) -> Vec<f32> {
    let blocks = std::iter::from_fn(|| recording.try_next());
    blocks.flat_map(|block| block.into_vec()).collect()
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
    let double =
        tutti_session::tutti_timeline::tutti_tempo::TempoMap::constant(Bpm::new(240.0).unwrap());
    transport.set_tempo(double, At::NextBlock).unwrap();
    render(&mut offline, BEAT_FRAMES);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT_FRAMES + BEAT_FRAMES / 2);
    assert_beats(&samples[..BEAT_FRAMES], 1.0);
    assert!((samples[samples.len() - 1] - 3.0).abs() < 2e-4);
    assert!(recording.is_finished());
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

#[test]
fn it_ends_with_the_session() {
    let (session, mut offline) = beat_session();
    let mut recording = session.record(BEATS, beat(0.0)..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 3_000);
    drop(offline);
    assert_eq!(read_all(&mut recording).len(), 3_000);
    assert!(recording.is_finished());
    assert!(recording.wait().is_none());
    let mut late = session.record(BEATS, ..).unwrap();
    assert!(late.is_finished());
    assert!(late.wait().is_none());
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
    let builder = Session::builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(|| [SilentDevice]);
    let session: Session<TestId> = builder.start().unwrap();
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
        while let Some(block) = recording.wait() {
            sender.send(block).unwrap();
        }
        recording.losses()
    });
    // Ends the test if there would be no block for ever.
    loop {
        match blocks.recv_timeout(Duration::from_secs(20)) {
            Ok(block) => samples.extend(block.into_vec()),
            Err(error) => {
                assert_eq!(error, RecvTimeoutError::Disconnected);
                break;
            }
        }
    }
    let losses = reader.join().unwrap();
    assert_eq!(samples.len(), BEAT_FRAMES / 2);
    if losses.lost == 0 {
        assert_beats(&samples, 0.5);
    }
}

/// What the device has played when the driver goes away is there to the last frame, and the tap of
/// a dropped recording is taken out while the session plays.
#[test]
fn it_has_everything_that_was_played_when_the_driver_ends() {
    let device = TestDevice::new("speakers");
    let plugged_in = device.clone();
    let builder = Session::builder().speakers(ChannelMap::MONO);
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
