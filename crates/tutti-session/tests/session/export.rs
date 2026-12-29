//! Writing a song to a file.

use crate::TestSample;
use crate::support::session_builder;
use crate::support::{mono_sound, to_f32};
use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use tutti_nodes_gain::{Gain, GainControls};
use tutti_session::tutti_buffers::{AudioBuf, ChannelMap, InterleavedMut, SignalSpec};
use tutti_session::tutti_export::{self, ExportOptions, WavOptions, WavSampleFormat};
use tutti_session::tutti_graph::{Frame, SampleRate, Samples, Seconds};
use tutti_session::tutti_nodes_stream::{ClipSource, MemorySource, WavSource};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, LoopRegion, SecondsPerBeat, Segment, StopMode, TimeMap};
use tutti_session::{
    ClipAudio, ClipConfig, ClipControls, ClipPitch, ClipSound, Event, Events, ExportConfig,
    ExportError, ExportTail, FeedbackConfig, IntoPatch, Key, NoControls, Offline, Patch, Session,
    Speakers, StreamCapacity, TransportControls, VocoderSettings, clip, feedback, node, wire,
};
use tutti_units::{Beat, BeatDuration, Bpm, Db};

use crate::patch::reports_node;
use crate::support::{Delay, play_once};

const CLIP: Key<ClipControls<TestSample>> = Key::new(1);
const ECHO: Key<NoControls> = Key::new(2);

/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

const FRAMES: usize = 8 * BEAT;

/// Each frame of this sound says which one it is.
fn numbered() -> AudioBuf<TestSample> {
    let values: Vec<f32> = (0..FRAMES).map(|frame| frame as f32 / 1e6).collect();
    mono_sound(SampleRate::HZ_48000, &values)
}

fn song(
    sound: &ClipSound<TestSample>,
    config: ClipConfig,
) -> impl IntoPatch<u32, TestSample> + use<> {
    (clip(CLIP, sound.clone(), config), wire(CLIP, Speakers))
}

fn numbered_song() -> impl IntoPatch<u32, TestSample> {
    song(&ClipSound::from(numbered()), ClipConfig::new(Beat::ZERO))
}

fn offline(
    patch: impl IntoPatch<u32, TestSample>,
) -> (Session<u32, TestSample>, Offline<u32, TestSample>) {
    let (session, offline) = session_builder().offline().unwrap();
    session.patch(patch).unwrap();
    (session, offline)
}

pub(crate) fn mono_file() -> ExportOptions {
    let mut options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
    options.channels(ChannelMap::MONO);
    options
}

pub(crate) fn beats(start: f64, end: f64) -> ExportConfig {
    ExportConfig::new(mono_file(), Beat::new(start)..Beat::new(end))
}

type Written = (Cursor<Vec<u8>>, tutti_export::Report);

fn export(
    offline: Offline<u32, TestSample>,
    config: ExportConfig,
) -> Result<Written, ExportError<u32>> {
    offline.export(config, Cursor::new(Vec::new())).wait()
}

pub(crate) fn export_samples(offline: Offline<u32, TestSample>, config: ExportConfig) -> Vec<f32> {
    let (mut file, report) = export(offline, config).unwrap();
    file.set_position(0);
    // The file is of 32-bit floats whatever the sample type of the session that wrote it, and an
    // `f32` session reads it.
    let (session, _offline) = Session::builder().offline::<u32>().unwrap();
    let source = WavSource::new(file).unwrap();
    assert_eq!(source.spec().sample_rate, SampleRate::HZ_48000);
    let sound = session.load(source).wait().unwrap();
    let Some(ClipAudio::Float(audio)) = sound.audio() else {
        panic!("{sound:?} is not in memory");
    };
    let samples = audio.as_planes().plane(0).to_vec();
    assert_eq!(samples.len() as u64, report.output_frames.get());
    samples
}

/// Renders as an app does that plays the song from beat `start` on.
fn play(
    session: &Session<u32, TestSample>,
    mut offline: Offline<u32, TestSample>,
    start: f64,
    frames: usize,
) -> Vec<f32> {
    let transport = session.transport();
    transport.seek(Beat::new(start), At::NextBlock).unwrap();
    offline.render(Samples::new(512), |_| {});
    transport.play(At::NextBlock).unwrap();
    let mut left = Vec::new();
    offline.render(Samples::new(frames), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    left
}

#[track_caller]
pub(crate) fn assert_same(exported: &[f32], played: &[f32]) {
    assert_eq!(exported.len(), played.len());
    let first_other = exported
        .iter()
        .zip(played)
        .position(|(a, b)| (a - b).abs() > 1e-6);
    assert_eq!(first_other, None);
    assert!(played.iter().any(|sample| *sample != 0.0));
}

#[test]
fn a_file_has_exactly_what_is_played_in_its_beats() {
    // The second one does not end with a block.
    for (start, end) in [(0.0, 2.0), (1.0, 2.7)] {
        let (_session, offline_export) = offline(numbered_song());
        let exported = export_samples(offline_export, beats(start, end));
        let (session, offline_play) = offline(numbered_song());
        let frames = ((end - start) * BEAT as f64).round() as usize;
        assert_same(&exported, &play(&session, offline_play, start, frames));
    }
}

/// The numbered song through a node with this latency.
fn late_song(latency: usize) -> impl IntoPatch<u32, TestSample> {
    const LATE: Key<NoControls> = Key::new(3);
    let late = node(LATE, latency, |latency| (Delay(*latency), NoControls));
    let config = ClipConfig::new(Beat::ZERO);
    (
        clip(CLIP, ClipSound::from(numbered()), config),
        late,
        wire(CLIP, LATE),
        wire(LATE, Speakers),
    )
}

#[test]
fn the_latency_of_a_node_is_not_in_the_file() {
    let (_session, offline_late) = offline(late_song(777));
    let late = export_samples(offline_late, beats(1.0, 2.0));
    let (_session, offline_direct) = offline(numbered_song());
    assert_same(&late, &export_samples(offline_direct, beats(1.0, 2.0)));
}

#[test]
fn a_patch_made_just_before_the_export_is_in_the_file_from_its_first_frame() {
    let (session, mut offline_late) = offline(Patch::new());
    offline_late.render(Samples::new(2_000), |_| {});
    session.patch(late_song(777)).unwrap();
    let late = export_samples(offline_late, beats(0.0, 1.0));
    let (_session, offline_direct) = offline(numbered_song());
    assert_same(&late, &export_samples(offline_direct, beats(0.0, 1.0)));
}

#[test]
fn the_length_follows_the_tempo() {
    let (session, offline) = offline(numbered_song());
    let transport = session.transport();
    let fast = TempoMap::constant(Bpm::new(240.0).unwrap());
    transport.set_tempo(fast, At::NextBlock).unwrap();
    let exported = export_samples(offline, beats(0.0, 3.0));
    assert_eq!(exported.len(), 3 * BEAT / 2);
}

#[test]
fn a_song_that_plays_in_a_loop_is_exported_without_it() {
    let (session, mut offline_looped) = offline(numbered_song());
    let transport = session.transport();
    let bar = LoopRegion::new(Beat::ZERO, Beat::new(1.0));
    transport.set_loop(bar, At::NextBlock).unwrap();
    transport.play(At::NextBlock).unwrap();
    offline_looped.render(Samples::new(10_000), |_| {});
    let exported = export_samples(offline_looped, beats(0.0, 3.0));
    let (_session, offline) = offline(numbered_song());
    let expected = export_samples(offline, beats(0.0, 3.0));
    // The last fraction of a second of what was played fades out at the start.
    assert_same(&exported[2_000..], &expected[2_000..]);
}

#[test]
fn a_clip_that_keeps_its_pitch_is_ready_on_the_first_beat() {
    let song = || {
        let faster = TimeMap::<Beat>::new([Segment {
            start: BeatDuration::ZERO,
            source: Seconds::ZERO,
            slope: SecondsPerBeat::new(0.75).unwrap(),
        }]);
        let config = ClipConfig::new(Beat::ZERO);
        song(
            &ClipSound::from(numbered()),
            config
                .with_map(faster.unwrap())
                .with_pitch(ClipPitch::Kept(VocoderSettings::new())),
        )
    };
    let (_session, offline_export) = offline(song());
    let exported = export_samples(offline_export, beats(1.0, 2.0));
    let (session, mut offline_play) = offline(song());
    let transport = session.transport();
    transport.seek(Beat::new(1.0), At::NextBlock).unwrap();
    offline_play.render(Samples::new(BEAT), |_| {});
    transport.play(At::NextBlock).unwrap();
    let mut played = Vec::new();
    offline_play.render(Samples::new(BEAT), |block| {
        played.extend(to_f32(block.plane(0)));
    });
    assert_same(&exported, &played);
}

/// A beat of sound, and its echoes, this many frames apart. The first is as loud, and then each is
/// half as loud as the one before.
fn echo_song(delay: usize) -> impl IntoPatch<u32, TestSample> {
    const HALF: Key<GainControls> = Key::new(4);
    let echo = FeedbackConfig::new(ChannelMap::MONO).delay(Samples::new(delay));
    let loud = mono_sound(SampleRate::HZ_48000, &[0.5; BEAT]);
    (
        clip(CLIP, ClipSound::from(loud), ClipConfig::new(Beat::ZERO)),
        feedback(ECHO, echo),
        node(HALF, ChannelMap::MONO, |channels| {
            Gain::new(*channels, Db::new(-6.0206))
        }),
        [
            wire(CLIP, ECHO),
            wire(ECHO, HALF),
            wire(HALF, ECHO),
            wire(CLIP, Speakers),
            wire(ECHO, Speakers),
        ],
    )
}

#[test]
fn the_tail_is_what_rings_on() {
    let end = |tail| {
        let (_session, offline) = offline(echo_song(BEAT));
        export_samples(offline, beats(0.0, 1.0).tail(tail))
    };
    assert_eq!(end(ExportTail::Cut).len(), BEAT);
    let long = end(ExportTail::Length(Seconds::new(1.25)));
    assert_eq!(long.len(), BEAT + 60_000);
    assert!((long[BEAT + 100] / long[2 * BEAT + 100] - 2.0).abs() < 1e-3);
    // The first echo has about -9 dB, the third -21 dB, and the fourth -27 dB.
    let below = Db::new(-24.0);
    let until_quiet = |max_length| ExportTail::UntilQuiet {
        below,
        max_silence: Seconds::new(2.0),
        max_length,
    };
    let quiet = end(until_quiet(Seconds::new(30.0)));
    let last_echo = quiet.len() as f64 / BEAT as f64;
    assert!((last_echo - 4.0).abs() < 0.01, "{last_echo} beats");
    assert_eq!(quiet[..long.len()], long);
    let cut = end(until_quiet(Seconds::new(0.75)));
    assert_eq!(cut.len(), BEAT + 36_000);
}

#[test]
fn a_tail_until_quiet_ends_after_the_silence_that_it_names() {
    // Only the first echo is louder.
    let below = Db::new(-9.0);
    let usual_tail = ExportTail::until_quiet(below);
    let one_second_tail = ExportTail::UntilQuiet {
        below,
        max_silence: Seconds::new(1.0),
        max_length: Seconds::new(30.0),
    };
    // A silence before the echo of just under the time that is named, and one of just over it: two
    // seconds for the usual tail.
    for (tail, silence, length) in [
        (usual_tail, 95_000, 2 * BEAT + 95_000),
        (usual_tail, 97_000, BEAT),
        (one_second_tail, 47_000, 2 * BEAT + 47_000),
        (one_second_tail, 49_000, BEAT),
    ] {
        let (_session, offline) = offline(echo_song(BEAT + silence));
        let file = export_samples(offline, beats(0.0, 1.0).tail(tail));
        assert_eq!(file.len(), length, "{silence} frames of silence");
    }
}

#[test]
fn a_range_that_is_empty_is_refused() {
    for (start, end) in [(1.0, 1.0), (2.0, 1.0), (f64::NAN, 1.0), (0.0, f64::NAN)] {
        let (_session, offline) = offline(numbered_song());
        let result = export(offline, beats(start, end));
        assert!(matches!(result, Err(ExportError::EmptyRange(_))));
    }
    let (_session, offline) = offline(numbered_song());
    let result = export(offline, beats(0.0, f64::INFINITY));
    assert!(matches!(result, Err(ExportError::Transport(_))));
}

/// The end of a range is mostly between two frames. The file has the frame that it is in.
#[test]
fn any_range_at_any_tempo_is_exported() {
    let ranges = [(0.0, 4.0), (1.0, 2.7), (0.0, 1.00001), (1e6, 1e6 + 1.7)];
    for tempo in [120.0, 123.456, 140.0, 999.0] {
        for (start, end) in ranges {
            let (session, offline) = offline(numbered_song());
            let tempo_map = TempoMap::constant(Bpm::new(tempo).unwrap());
            session
                .transport()
                .set_tempo(tempo_map, At::NextBlock)
                .unwrap();
            let (_, report) = export(offline, beats(start, end)).unwrap();
            let frames = (end - start) * 60.0 / tempo * 48_000.0;
            let written = report.output_frames.get() as f64;
            assert!(
                (written - frames).abs() < 1.01,
                "{written} for {frames} at {tempo}"
            );
        }
    }
}

/// Exports the beats 1 to 3 of a song, and calls `disturb` when it writes for the `nth` time.
fn export_disturbed(
    nth: usize,
    disturb: impl Fn(&TransportControls) + Send + 'static,
) -> Result<(), ExportError<u32>> {
    export_disturbed_beats(1.0..3.0, nth, disturb)
}

/// As [`export_disturbed`], for the beats `range`.
fn export_disturbed_beats(
    range: Range<f64>,
    nth: usize,
    disturb: impl Fn(&TransportControls) + Send + 'static,
) -> Result<(), ExportError<u32>> {
    let (session, offline) = offline(numbered_song());
    let mut write_count = 0;
    let file = TestFile(Cursor::new(Vec::new()), move || {
        write_count += 1;
        if write_count == nth {
            disturb(&session.transport());
        }
        Ok(())
    });
    let config = beats(range.start, range.end);
    offline.export(config, file).wait().map(|_| ())
}

#[test]
fn a_song_that_the_app_stops_or_moves_is_no_whole_file() {
    assert!(export_disturbed(40, |_| {}).is_ok());
    let disturbances: [fn(&TransportControls); 5] = [
        |transport| {
            transport.stop(StopMode::Pause, At::NextBlock).unwrap();
        },
        |transport| {
            transport.seek(Beat::new(1.0), At::NextBlock).unwrap();
        },
        |transport| {
            transport.seek(Beat::new(2.9), At::NextBlock).unwrap();
        },
        |transport| {
            transport.seek(Beat::new(100.0), At::NextBlock).unwrap();
        },
        |transport| {
            let region = LoopRegion::new(Beat::new(1.0), Beat::new(2.5));
            transport.set_loop(region, At::NextBlock).unwrap();
        },
    ];
    for (index, disturb) in disturbances.into_iter().enumerate() {
        let result = export_disturbed(40, disturb);
        assert!(
            matches!(result, Err(ExportError::Interrupted)),
            "{index}: {result:?}"
        );
    }
}

/// The first write is the header of the file, before the song plays.
#[test]
fn a_song_that_the_app_moves_before_it_plays_is_no_whole_file() {
    let played = export_disturbed(1, |transport| {
        transport.play(At::NextBlock).unwrap();
    });
    assert!(matches!(played, Err(ExportError::Interrupted)));
    let moved = export_disturbed(1, |transport| {
        transport.seek(Beat::new(1.5), At::NextBlock).unwrap();
    });
    assert!(matches!(moved, Err(ExportError::Interrupted)));
}

#[test]
fn a_song_that_plays_on_in_the_tail_is_no_whole_file() {
    let (session, offline) = offline(numbered_song());
    let mut write_count = 0;
    let file = TestFile(Cursor::new(Vec::new()), move || {
        write_count += 1;
        // The beat before has 47 blocks.
        if write_count == 60 {
            session.transport().play(At::NextBlock).unwrap();
        }
        Ok(())
    });
    let tail = ExportTail::Length(Seconds::new(1.0));
    let result = offline.export(beats(0.0, 1.0).tail(tail), file).wait();
    assert!(matches!(result, Err(ExportError::Interrupted)));
}

/// A play that waits for a frame just behind the last beat takes effect after the stop of the
/// export, in the same block. Without a tail no later block would show that the song went on.
#[test]
fn a_song_that_plays_on_right_after_the_last_beat_is_no_whole_file() {
    // Where the song is when it plays depends on how long the clips take, so each block in turn.
    let is_interrupted = (0..200).any(|block| {
        let frame = Frame::new(block * 64 + 2 * BEAT as u64 + 1);
        // The stop of the export is given by then, so it does not take the play back.
        let result = export_disturbed_beats(0.0..2.0, 40, move |transport| {
            transport.play(At::Frame(frame)).unwrap();
        });
        matches!(result, Err(ExportError::Interrupted))
    });
    assert!(is_interrupted);
}

/// With latency, the commands of the export take effect later, and the song plays until then.
#[test]
fn a_song_that_plays_through_a_late_node_can_be_exported() {
    let expected = {
        let (_session, offline) = offline(late_song(0));
        export_samples(offline, beats(1.0, 2.0))
    };
    for latency in [100, 513, 5_000] {
        let (session, mut offline) = offline(late_song(latency));
        session.transport().play(At::NextBlock).unwrap();
        offline.render(Samples::new(30_000), |_| {});
        let exported = export_samples(offline, beats(1.0, 2.0));
        assert_same(&exported, &expected);
    }
}

/// These were asked for before the export, and take effect while it runs.
#[test]
fn a_command_that_waited_for_its_beat_interrupts_the_export() {
    let export_after = |command: fn(&TransportControls)| {
        let (session, offline) = offline(numbered_song());
        command(&session.transport());
        export(offline, beats(0.0, 2.0)).map(|_| ())
    };
    let stopped = export_after(|transport| {
        transport.play(At::NextBlock).unwrap();
        let stop = At::Beat(Beat::new(1.0));
        transport.stop(StopMode::Pause, stop).unwrap();
    });
    assert!(matches!(stopped, Err(ExportError::Interrupted)));
    let moved = export_after(|transport| {
        let to = Beat::new(1.5);
        transport.seek(to, At::Beat(Beat::new(1.0))).unwrap();
    });
    assert!(matches!(moved, Err(ExportError::Interrupted)));
}

/// Patches a clip whose sound can be opened again only while the returned flag is set.
fn unreliable_song() -> (
    Session<u32, TestSample>,
    Offline<u32, TestSample>,
    Arc<AtomicBool>,
) {
    let (session, offline) = session_builder().offline().unwrap();
    let is_there = Arc::new(AtomicBool::new(true));
    let is_disk_there = Arc::clone(&is_there);
    let open = move || match is_disk_there.load(Ordering::SeqCst) {
        true => Ok::<_, io::Error>(MemorySource::new(numbered())),
        false => Err(io::Error::other("the disk is gone")),
    };
    let sound = session.stream(open).wait().unwrap();
    // The sound keeps the source that it was looked at with for the first clip: one of another
    // session takes it, so that the clip of the song opens its own.
    let config = ClipConfig::new(Beat::ZERO);
    play_once(&sound, &config);
    is_there.store(false, Ordering::SeqCst);
    session.patch(song(&sound, config)).unwrap();
    (session, offline, is_there)
}

#[test]
fn a_clip_that_cannot_be_read_fails_the_export() {
    let (_session, offline, _) = unreliable_song();
    let result = export(offline, beats(0.0, 1.0));
    assert!(matches!(result, Err(ExportError::Node { id: Some(1), .. })));
}

/// No clip has a fault: the export learns of it as the app does.
#[test]
fn an_export_fails_when_any_node_does() {
    const REPORTS: Key<NoControls> = Key::new(9);
    let flag = Arc::new(AtomicBool::new(false));
    let (session, offline) = offline((reports_node(REPORTS, &flag), wire(REPORTS, Speakers)));
    let result = export(offline, beats(0.0, 1.0));
    let Err(error @ ExportError::Node { id: Some(9), .. }) = result else {
        panic!("{:?}", result.map(|_| ()));
    };
    assert_eq!(error.to_string(), "the node 9 failed");
    // The first list is still the app's, with what happened on it.
    assert!(matches!(
        session.events().try_next(),
        Some(Event::NodeFailed { id: Some(9), .. })
    ));
}

#[test]
fn a_timeout_tells_apart_no_event_and_no_more() {
    let (session, mut offline, _) = unreliable_song();
    let mut events = session.events();
    let soon = Duration::from_millis(1);
    let none = events.wait_next_timeout(soon);
    assert!(matches!(none, Err(RecvTimeoutError::Timeout)), "{none:?}");
    offline.render(Samples::new(512), |_| {});
    let failed = events.wait_next_timeout(Duration::MAX);
    assert!(matches!(failed, Ok(Event::NodeFailed { .. })), "{failed:?}");
    drop(offline);
    while events.try_next().is_some() {}
    let end = events.wait_next_timeout(soon);
    assert!(
        matches!(end, Err(RecvTimeoutError::Disconnected)),
        "{end:?}"
    );
}

/// Returns how many times the events say that a clip failed.
fn count_failures(events: &mut Events<Event>) -> usize {
    let events = std::iter::from_fn(|| events.try_next());
    events
        .filter(|event| matches!(event, Event::NodeFailed { .. }))
        .count()
}

/// A clip reads for itself offline, and its graph is what hears of a failure, once.
#[test]
fn a_clip_that_fails_offline_is_told_of_once_by_a_render_and_by_an_export() {
    let (session, mut offline, _) = unreliable_song();
    let mut events = session.events();
    session.transport().play(At::NextBlock).unwrap();
    for _ in 0..3 {
        offline.render(Samples::new(2_048), |_| {});
    }
    assert_eq!(count_failures(&mut events), 1);

    let (session, offline, _) = unreliable_song();
    let mut events = session.events();
    let result = export(offline, beats(0.0, 1.0));
    assert!(matches!(result, Err(ExportError::Node { id: Some(1), .. })));
    assert_eq!(count_failures(&mut events), 1);
}

#[test]
fn a_clip_that_failed_before_the_export_fails_it_unless_it_was_read_again() {
    for is_retried in [false, true] {
        let (session, mut offline, is_there) = unreliable_song();
        // The app has read the news already.
        let mut events = session.events();
        offline.render(Samples::new(512), |_| {});
        assert!(matches!(events.try_next(), Some(Event::NodeFailed { .. })));
        if is_retried {
            is_there.store(true, Ordering::SeqCst);
            session.controls(CLIP).unwrap().now().retry();
            offline.render(Samples::new(512), |_| {});
        }
        let result = export(offline, beats(0.0, 1.0));
        match result {
            Ok(_) => assert!(is_retried),
            Err(ExportError::Node { id, .. }) => assert!(!is_retried && id == Some(1)),
            Err(error) => panic!("{error}"),
        }
    }
}

/// Gives `on_write` what is written.
struct TestFile<F>(Cursor<Vec<u8>>, F);

impl<F: FnMut() -> io::Result<()>> Write for TestFile<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (self.1)()?;
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<F> Seek for TestFile<F> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}

/// Fails at the frame `fails_at`, and sets `has_failed` as it does.
struct FailsLater {
    memory: MemorySource<TestSample>,
    fails_at: u64,
    has_failed: Arc<AtomicBool>,
}

impl ClipSource<TestSample> for FailsLater {
    type Error = io::Error;

    fn spec(&self) -> SignalSpec {
        self.memory.spec()
    }

    fn frames(&self) -> Samples {
        self.memory.frames()
    }

    fn position(&self) -> Frame {
        self.memory.position()
    }

    fn seek(&mut self, frame: Frame) -> io::Result<()> {
        self.memory.seek(frame).map_err(io::Error::other)
    }

    fn read(&mut self, out: InterleavedMut<'_, TestSample>) -> io::Result<Samples> {
        if self.memory.position().get() >= self.fails_at {
            self.has_failed.store(true, Ordering::SeqCst);
            return Err(io::Error::other("the disk is gone"));
        }
        self.memory.read(out).map_err(io::Error::other)
    }
}

/// A disk that goes takes the source and the file with it. The clip reads only a little ahead, and
/// the file is written once in a few blocks, so that for some of these starts both fail in one block.
#[test]
fn a_clip_that_fails_in_the_block_that_the_file_refuses_is_told_of() {
    const BLOCK: usize = 512;
    let capacity = StreamCapacity {
        page: NonZeroUsize::new(1_024).unwrap(),
        lookahead: Seconds::new(0.1),
        margin: Seconds::ZERO,
        ..StreamCapacity::default()
    };
    for blocks in 0..8 {
        let (session, offline) = session_builder().offline().unwrap();
        let has_failed = Arc::new(AtomicBool::new(false));
        let has_source_failed = Arc::clone(&has_failed);
        let open = move || {
            Ok::<_, io::Error>(FailsLater {
                memory: MemorySource::new(numbered()),
                fails_at: 6 * BEAT as u64,
                has_failed: Arc::clone(&has_source_failed),
            })
        };
        let sound = session.stream(open).wait().unwrap().with_capacity(capacity);
        let start = Beat::new((blocks * BLOCK) as f64 / BEAT as f64);
        session.patch(song(&sound, ClipConfig::new(start))).unwrap();
        let mut events = session.events();
        let file = TestFile(Cursor::new(Vec::new()), move || {
            match has_failed.load(Ordering::SeqCst) {
                true => Err(io::Error::other("the disk is gone")),
                false => Ok(()),
            }
        });
        let result = offline.export(beats(0.0, 8.0), file).wait();
        assert!(result.is_err());
        assert_eq!(count_failures(&mut events), 1, "{blocks} blocks");
    }
}

#[test]
fn a_writer_that_fails_or_panics_ends_the_export() {
    let export_to = |on_write: fn() -> io::Result<()>| {
        let (_session, offline) = offline(numbered_song());
        let file = TestFile(Cursor::new(Vec::new()), on_write);
        offline.export(beats(0.0, 1.0), file).wait().map(|_| ())
    };
    let full = export_to(|| Err(io::ErrorKind::StorageFull.into()));
    assert!(matches!(full, Err(ExportError::File(_))));
    let panicked = export_to(|| panic!("no file"));
    assert!(matches!(panicked, Err(ExportError::Panicked(message)) if message == "no file"));
}

#[test]
fn a_dropped_task_stops_the_export() {
    let (session, offline) = offline(numbered_song());
    let (is_dropped, wait_for_drop) = mpsc::channel::<()>();
    // It is dropped with the writer.
    let file = TestFile(Cursor::new(Vec::new()), move || {
        let _ = &is_dropped;
        Ok(())
    });
    let task = offline.export(beats(0.0, 1e9), file);
    while task.progress() == 0.0 {
        thread::yield_now();
    }
    drop(task);
    let result = wait_for_drop.recv_timeout(Duration::from_secs(10));
    assert_eq!(result, Err(mpsc::RecvTimeoutError::Disconnected));
    drop(session);
}
