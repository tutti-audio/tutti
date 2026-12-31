//! Recording what is played on a node, as messages on the beats of the song.

use std::ops::Bound;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use futures_lite::StreamExt;
use futures_lite::future::{block_on, poll_once};
use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::{ConnectionConfig, TestDevice};
use tutti_session::tutti_graph::{
    ChannelMap, Declaration, EventOutput, FixedRate, Io, Node, PrepareContext, PrepareError,
    Processor, Samples,
};
use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::tutti_ump::Ump;
use tutti_session::web_time::Instant;
use tutti_session::{
    ClipTimeline, Driver, EventRecording, IntoPatch, Key, MidiClipConfig, MidiClipControls,
    NoControls, NotesControls, Offline, Patch, RecordError, Recording, Session, Speakers,
    midi_clip, node, notes, wire,
};
use tutti_units::{Beat, BeatDuration, Bpm, Losses};

use crate::TestSample;
use crate::input::{MICROPHONE, Room, microphone};
use crate::notes::{counter, press, release};
use crate::support::as_f32;
use crate::support::{DELAY, TestId, delay_node, level, level_node, session, session_builder};
use crate::transport::{BEATS, beats};

const NOTES: Key<NotesControls, TestId> = Key::new(TestId::Other(10));
const COUNTER: Key<NoControls, TestId> = Key::new(TestId::Other(11));
const CLIP: Key<MidiClipControls, TestId> = Key::new(TestId::Other(20));
/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

type Offlined = Offline<TestId, TestSample>;
type Messages = Vec<(f64, Ump)>;

/// The app's notes into an instrument, with `behind` frames of latency after it.
fn instrument(behind: usize) -> Patch<TestId, TestSample> {
    let wires = [wire(NOTES, COUNTER)];
    let played = (notes(NOTES), counter(COUNTER), wires).into_patch();
    if behind == 0 {
        return (played, wire(COUNTER, Speakers)).into_patch();
    }
    let late = (
        delay_node(behind),
        wire(COUNTER, DELAY),
        wire(DELAY, Speakers),
    );
    (played, late).into_patch()
}

fn playing(behind: usize) -> (Session<TestId, TestSample>, Offlined) {
    let (session, offline) = session();
    session.patch(instrument(behind)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    (session, offline)
}

fn render(offline: &mut Offlined, frames: usize) {
    offline.render(Samples::new(frames), |_| {});
}

fn send(session: &Session<TestId, TestSample>, message: impl Into<Ump>) {
    let keys = session.controls(NOTES).unwrap();
    keys.now().send(message.into()).unwrap();
}

/// Sends a message, and returns the position that is shown at that moment.
fn strike(session: &Session<TestId, TestSample>, message: impl Into<Ump>) -> f64 {
    let beat = session.transport().position().beat.get();
    send(session, message);
    beat
}

fn read(recording: &mut EventRecording) -> Messages {
    std::iter::from_fn(|| recording.try_next())
        .map(|(beat, message)| (beat.get(), message))
        .collect()
}

fn messages(clip: &ClipTimeline) -> Messages {
    let packets = clip.packets().iter();
    packets
        .map(|&(beat, message)| (beat.get(), message))
        .collect()
}

/// The beats on which keys go down.
fn struck(messages: &[(f64, Ump)]) -> Vec<f64> {
    let strikes = messages.iter();
    strikes
        .filter(|(_, message)| (message.words()[0] >> 20) & 0xF == 9)
        .map(|&(beat, _)| beat)
        .collect()
}

#[track_caller]
fn assert_beats(actual: &[f64], expected: &[f64]) {
    let is_close = actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .all(|(a, e)| (a - e).abs() < 1e-6);
    assert!(is_close, "{actual:?} are not {expected:?}");
}

/// Each note is on the beat that the transport showed as it was struck: with latency after the
/// instrument, and ahead of it in the graph, over patches that change both, and under a tempo
/// change.
#[test]
fn a_note_is_on_the_beat_that_is_shown_as_it_is_struck() {
    let (session, mut offline) = playing(777);
    render(&mut offline, 5_000);
    let mut recording = session.record_events(NOTES, ..).unwrap();
    let mut shown = Vec::new();
    let mut struck_now = |session: &Session<TestId, TestSample>, offline: &mut Offlined| {
        shown.push(strike(session, press(60)));
        render(offline, 1_001);
        send(session, release(60));
        render(offline, 4_001);
    };
    struck_now(&session, &mut offline);
    // More latency behind the instrument.
    session.patch(instrument(3_000)).unwrap();
    struck_now(&session, &mut offline);
    struck_now(&session, &mut offline);
    // Less.
    session.patch(instrument(10)).unwrap();
    struck_now(&session, &mut offline);
    struck_now(&session, &mut offline);
    // Latency ahead of the instrument too: a node that another one delays, beside it.
    let ahead = (
        level_node(1, 0.0),
        delay_node(2_000),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    );
    session
        .patch((instrument(0), ahead.into_patch()).into_patch())
        .unwrap();
    struck_now(&session, &mut offline);
    struck_now(&session, &mut offline);
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    session.transport().set_tempo(slow, At::NextBlock).unwrap();
    struck_now(&session, &mut offline);
    struck_now(&session, &mut offline);
    render(&mut offline, 48_000);

    assert_beats(&struck(&read(&mut recording)), &shown);
    assert!(shown.windows(2).all(|pair| pair[0] < pair[1]), "{shown:?}");
    assert_eq!(recording.losses(), Losses::default());
}

/// Said later than right after the recording is made, it still counts for one that goes on, and
/// does not bring back one that has ended.
#[test]
fn every_lap_said_later_counts_until_the_recording_has_ended() {
    for is_ended in [false, true] {
        let (session, mut offline) = session();
        session.patch(instrument(0)).unwrap();
        let transport = session.transport();
        let bar = LoopRegion::new(Beat::ZERO, Beat::new(2.0)).unwrap();
        transport.set_loop(Some(bar), At::NextBlock).unwrap();
        let recording = session.record_events(NOTES, ..).unwrap();
        transport.play(At::NextBlock).unwrap();
        render(&mut offline, if is_ended { 3 * BEAT } else { BEAT });
        let mut recording = recording.every_lap();
        render(&mut offline, 4 * BEAT);
        send(&session, press(60));
        render(&mut offline, BEAT / 4);
        let (takes, _) = recording.to_takes();
        assert_eq!(takes.len() > 1, !is_ended, "{}", takes.len());
        read(&mut recording);
        assert_eq!(recording.is_finished(), is_ended);
    }
}

#[test]
fn it_begins_with_what_is_held_and_ends_it_at_the_end_beat() {
    let (session, mut offline) = playing(0);
    // Held before the recording is made, and pressed before the range.
    send(&session, press(60));
    render(&mut offline, BEAT / 2);
    let mut recording = session
        .record_events(NOTES, Beat::new(1.0)..Beat::new(2.0))
        .unwrap();
    render(&mut offline, BEAT / 4);
    send(&session, press(64));
    render(&mut offline, BEAT);
    send(&session, release(64));
    render(&mut offline, BEAT);
    let (clip, config) = recording.to_midi_clip();
    assert!(recording.try_next().is_some());
    let taken = messages(&clip);
    assert_beats(&struck(&taken), &[1.0, 1.0]);
    assert_beats(&[taken.last().unwrap().0], &[2.0]);
    assert_eq!(config.start, Beat::new(1.0));
    let again = read(&mut recording);
    assert_eq!(again.len() + 1, taken.len());
    assert!(recording.is_finished());
}

#[test]
fn every_lap_records_each_time_round_the_loop() {
    for every_lap in [false, true] {
        let (session, mut offline) = session();
        session.patch(instrument(500)).unwrap();
        let transport = session.transport();
        let bar = LoopRegion::new(Beat::ZERO, Beat::new(2.0)).unwrap();
        transport.set_loop(Some(bar), At::NextBlock).unwrap();
        let mut recording = session.record_events(NOTES, ..).unwrap();
        if every_lap {
            recording = recording.every_lap();
        }
        transport.play(At::NextBlock).unwrap();
        render(&mut offline, BEAT / 2);
        let mut shown = Vec::new();
        for _ in 0..3 {
            shown.push(strike(&session, press(60)));
            render(&mut offline, BEAT / 4);
            send(&session, release(60));
            render(&mut offline, 2 * BEAT - BEAT / 4);
        }
        let (takes, _) = recording.to_takes();
        let strikes: Vec<_> = takes.iter().map(|take| struck(&messages(take))).collect();
        if every_lap {
            assert!(!recording.is_finished());
            for (lap, beat) in shown.iter().enumerate() {
                assert_beats(&strikes[lap], &[*beat]);
            }
            transport.stop(StopMode::Pause, At::NextBlock).unwrap();
            render(&mut offline, 2 * BEAT);
            read(&mut recording);
            assert!(recording.is_finished());
        } else {
            assert_eq!(takes.len(), 1);
            assert_beats(&strikes[0], &shown[..1]);
            read(&mut recording);
            assert!(recording.is_finished());
        }
    }
}

#[test]
fn a_session_that_ends_ends_the_recording_with_what_there_is() {
    let (session, mut offline) = playing(0);
    let mut recording = session.record_events(NOTES, ..).unwrap();
    let second = session.record_events(NOTES, ..).unwrap().into_midi_clip();
    render(&mut offline, BEAT);
    send(&session, press(60));
    render(&mut offline, BEAT);
    assert!(!second.is_finished());
    drop(offline);
    drop(session);
    assert!(second.is_finished());
    let (clip, _) = second.wait();
    assert_beats(&struck(&messages(&clip)), &[1.0]);
    assert!(recording.wait_next().is_some());
    // The key, still down, is let go where the recording ended.
    let let_go = read(&mut recording);
    assert_beats(
        &let_go.iter().map(|&(beat, _)| beat).collect::<Vec<_>>(),
        &[2.0],
    );
    assert_eq!(struck(&let_go), Vec::<f64>::new(), "it is a Note Off");
    assert_eq!(recording.wait_next(), None);
    assert!(recording.is_finished());
    let (clip_after, _) = recording.to_midi_clip();
    assert_eq!(clip_after.packets().len(), 2);
}

#[test]
fn the_clip_is_given_by_each_wait_as_often_as_asked() {
    let (session, mut offline) = playing(0);
    let recording = session.record_events(NOTES, ..Beat::new(1.0)).unwrap();
    let mut task = recording.into_midi_clip();
    send(&session, press(60));
    render(&mut offline, BEAT / 2);
    assert!(task.try_wait().is_none());
    assert!(task.wait_timeout(Duration::ZERO).is_none());
    assert!(task.wait_timeout(Duration::from_millis(5)).is_none());
    assert!(task.wait_deadline(Instant::now()).is_none());
    render(&mut offline, BEAT);
    let clips = [
        task.try_wait(),
        task.try_wait(),
        task.wait_timeout(Duration::ZERO),
        task.wait_deadline(Instant::now()),
        Some(task.wait()),
    ];
    for clip in clips {
        let (clip, _) = clip.unwrap();
        assert_eq!(clip.packets().len(), 2);
    }
}

#[test]
fn a_recording_ends_while_its_clip_is_waited_for() {
    let (session, mut offline) = playing(0);
    let recording = session.record_events(NOTES, ..Beat::new(1.0)).unwrap();
    let mut task = recording.into_midi_clip();
    let waiting = thread::spawn(move || task.wait_timeout(Duration::MAX));
    // So that the wait has most likely begun. What is asserted holds either way.
    thread::sleep(Duration::from_millis(20));
    render(&mut offline, 2 * BEAT);
    assert!(waiting.join().unwrap().is_some());
}

#[test]
fn a_task_is_woken_when_the_recording_ends() {
    let (session, mut offline) = playing(0);
    let beats = Beat::new(0.5)..Beat::new(1.0);
    let task = session.record_events(NOTES, beats.clone()).unwrap();
    let mut task = task.into_midi_clip();
    let recording = session.record_events(NOTES, beats).unwrap();
    assert!(block_on(poll_once(&mut task)).is_none());
    let (sent, clip) = mpsc::channel();
    let waiting = thread::spawn(move || sent.send(block_on(task)).unwrap());
    let (sent, messages_of_stream) = mpsc::channel();
    let reading = thread::spawn(move || {
        let collected: Vec<_> = block_on(recording.collect::<Vec<_>>());
        sent.send(collected).unwrap();
    });
    render(&mut offline, 3 * BEAT / 4);
    send(&session, press(60));
    render(&mut offline, BEAT);
    let (clip, _): (ClipTimeline, MidiClipConfig) =
        clip.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_beats(&struck(&messages(&clip)), &[0.75]);
    let streamed = messages_of_stream
        .recv_timeout(Duration::from_secs(30))
        .unwrap();
    assert_eq!(streamed.len(), clip.packets().len());
    waiting.join().unwrap();
    reading.join().unwrap();
}

#[test]
fn waiting_with_a_timeout_tells_apart_no_message_and_no_more() {
    let (session, mut offline) = playing(0);
    let mut recording = session.record_events(NOTES, ..Beat::new(1.0)).unwrap();
    render(&mut offline, 100);
    let none = recording.wait_next_timeout(Duration::from_millis(1));
    assert_eq!(none, Err(RecvTimeoutError::Timeout));
    send(&session, press(60));
    render(&mut offline, 100);
    let first = recording.wait_next_timeout(Duration::from_millis(1));
    assert!(first.is_ok(), "{first:?}");
    render(&mut offline, 2 * BEAT);
    // The key that is let go at the end.
    assert!(recording.wait_next_timeout(Duration::MAX).is_ok());
    let end = recording.wait_next_timeout(Duration::from_millis(1));
    assert_eq!(end, Err(RecvTimeoutError::Disconnected));
}

#[test]
fn a_message_that_the_node_refuses_is_not_recorded() {
    let (session, mut offline) = playing(0);
    let mut recording = session.record_events(NOTES, ..).unwrap();
    render(&mut offline, 100);
    let keys = session.controls(NOTES).unwrap();
    let sent = std::iter::repeat_with(|| keys.now().send(press(60)))
        .take_while(Result::is_ok)
        .count();
    render(&mut offline, 512);
    assert_eq!(struck(&read(&mut recording)).len(), sent);
}

#[test]
fn a_dropped_recording_records_no_more() {
    let (session, mut offline) = playing(0);
    drop(session.record_events(NOTES, ..).unwrap());
    let mut recording = session.record_events(NOTES, ..).unwrap();
    render(&mut offline, 100);
    send(&session, press(60));
    render(&mut offline, 100);
    assert_eq!(struck(&read(&mut recording)).len(), 1);
}

/// Each note of the clip is one beat long, and they follow each other.
fn four_notes() -> ClipTimeline {
    let mut timeline = Timeline::default();
    for beat in 0..4 {
        let beat = f64::from(beat);
        timeline.packets.extend([
            (Beat::new(beat), Ump::from(press(60))),
            (Beat::new(beat + 0.5), Ump::from(release(60))),
        ]);
    }
    ClipTimeline::try_from(&timeline).unwrap()
}

/// A clip into an instrument, with `behind` frames of latency after it.
fn song(behind: usize) -> Patch<TestId, TestSample> {
    let clip = midi_clip(CLIP, four_notes(), MidiClipConfig::new(Beat::ZERO));
    let played = (clip, counter(COUNTER), wire(CLIP, COUNTER)).into_patch();
    let late = (
        delay_node(behind),
        wire(COUNTER, DELAY),
        wire(DELAY, Speakers),
    );
    (played, late).into_patch()
}

#[test]
fn what_a_node_puts_out_is_recorded_on_the_beats_it_is_heard_on() {
    for latency in [0, 100, 5_000] {
        let (session, mut offline) = session();
        session.patch(song(latency)).unwrap();
        render(&mut offline, 2_000);
        let mut recording = session
            .record_events(CLIP, Beat::ZERO..Beat::new(4.0))
            .unwrap();
        session.transport().play(At::NextBlock).unwrap();
        render(&mut offline, BEAT + BEAT / 4);
        // The latency changes while it records.
        session.patch(song(2_000)).unwrap();
        render(&mut offline, 4 * BEAT);
        let recorded = read(&mut recording);
        assert_beats(&struck(&recorded), &[0.0, 1.0, 2.0, 3.0]);
        assert!(recording.is_finished(), "{latency}");
    }
}

#[test]
fn a_node_that_is_taken_away_lets_go_what_it_held() {
    let (session, mut offline) = session();
    session.patch(song(100)).unwrap();
    let mut recording = session.record_events(CLIP.event_output(0), ..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, BEAT / 4);
    session.patch(counter(COUNTER)).unwrap();
    render(&mut offline, 2 * BEAT);
    // And back: what it plays then is recorded again.
    session.patch(song(100)).unwrap();
    render(&mut offline, 2 * BEAT);
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    render(&mut offline, BEAT);
    let recorded = read(&mut recording);
    let first_end = recorded.iter().find(|message| message.0 > 0.0).unwrap();
    assert!(first_end.0 < 0.5, "{recorded:?}");
    assert!(struck(&recorded).len() > 1, "{recorded:?}");
    assert!(recording.is_finished());
}

/// Puts out this many Note Ons, all in one block.
struct Flood(u32);

struct FloodProcessor(EventOutput, u32);

impl Node<TestSample> for Flood {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let output = declaration.event_output(FixedRate::new(10_000).unwrap());
        Ok((declaration, Box::new(FloodProcessor(output, self.0))))
    }
}

impl Processor<TestSample> for FloodProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let count = std::mem::take(&mut self.1);
        let mut output = io.event_output(self.0);
        for _ in 0..count {
            let pushed = output.push_at(Samples::ZERO, Ump::from(press(60)));
            pushed.expect("the output has the room");
        }
    }
}

#[test]
fn what_a_node_puts_out_too_fast_is_counted_and_no_key_sticks() {
    const FLOOD: Key<NoControls, TestId> = Key::new(TestId::Other(22));
    let (session, mut offline) = session();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 100);
    session
        .patch(node(FLOOD, 5_000, |count| (Flood(*count), NoControls)))
        .unwrap();
    let mut recording = session.record_events(FLOOD, ..).unwrap();
    render(&mut offline, 2_000);
    // The session takes 4,096 of a block.
    assert_eq!(recording.losses().lost, 5_000 - 4_096);
    let recorded = read(&mut recording);
    let ends = recorded.len() - struck(&recorded).len();
    assert_eq!(struck(&recorded).len(), ends, "a key sticks");
}

#[test]
fn a_key_of_a_node_that_is_taken_away_without_letting_go_ends_there() {
    const FLOOD: Key<NoControls, TestId> = Key::new(TestId::Other(22));
    let (session, mut offline) = session();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 100);
    session
        .patch(node(FLOOD, 1, |count| (Flood(*count), NoControls)))
        .unwrap();
    let mut recording = session.record_events(FLOOD, ..).unwrap();
    render(&mut offline, BEAT);
    session.patch(instrument(0)).unwrap();
    render(&mut offline, BEAT);
    let recorded = read(&mut recording);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    let end = recorded[1].0;
    assert!((end - 1.0).abs() < 0.1, "{recorded:?}");
}

#[test]
fn record_and_record_events_point_to_each_other() {
    let (session, _offline) = session();
    session
        .patch((instrument(0), level_node(1, 0.0)).into_patch())
        .unwrap();
    let sound = session.record(NOTES, ..).map(drop);
    assert_eq!(sound, Err(RecordError::Events(*NOTES.id())));
    let events = session.record_events(level(1), ..).map(drop);
    assert_eq!(events, Err(RecordError::Sound(*level(1).id())));
    let events = session.record_events(COUNTER.output(0), ..).map(drop);
    assert_eq!(events, Err(RecordError::Sound(*COUNTER.id())));
    let missing = session.record_events(NOTES.event_output(1), ..).map(drop);
    let id = *NOTES.id();
    assert_eq!(
        missing,
        Err(RecordError::MissingEventOutput { id, index: 1 })
    );
    let unknown = session.record_events(CLIP, ..).map(drop);
    assert_eq!(unknown, Err(RecordError::UnknownNode(*CLIP.id())));
    let empty = session
        .record_events(NOTES, Beat::new(1.0)..Beat::new(1.0))
        .map(drop);
    assert_eq!(empty, Err(RecordError::EmptyRange));
}

/// A session on speakers that are 100 ms late, with a driver that is polled by [`run`](Self::run).
struct Card {
    session: Session<TestId, TestSample>,
    driver: Driver<TestId, TestSample>,
    speakers: TestDevice,
    now: Instant,
}

impl Card {
    fn new() -> Self {
        let speakers = TestDevice::new("speakers").with_latency(Duration::from_millis(100));
        let plugged = speakers.clone();
        let (session, driver) = session_builder()
            .speakers(ChannelMap::MONO)
            .output_devices(move || [plugged.clone()])
            .build()
            .unwrap();
        let now = Instant::now();
        let mut card = Self {
            session,
            driver,
            speakers,
            now,
        };
        card.run(3);
        card
    }

    fn poll(&mut self) {
        for _ in 0..3 {
            self.driver.poll(self.now).unwrap();
        }
    }

    /// Renders this many buffers of 10 ms, each followed by a poll.
    fn run(&mut self, buffers: usize) {
        for _ in 0..buffers {
            self.poll();
            self.now += Duration::from_millis(10);
            self.speakers.render(480).unwrap();
        }
        self.poll();
    }

    fn position(&self) -> f64 {
        self.session.transport().position().beat.get()
    }
}

#[derive(Clone, Copy, Debug)]
enum Move {
    Pause,
    ReturnToStart,
    Seek,
    SeekAndPlay,
}

/// A stop or a seek given before a recording is made never ends it, whether it still waits, is
/// rendered, or is heard. Of the notes and of the sound: the key struck after it is on the beat
/// that is shown, and the sound begins where the song goes on from, or with what is rendered next
/// if that is later. It has nothing from before.
#[test]
fn a_move_given_before_a_recording_does_not_end_it() {
    let moves = [
        Move::Pause,
        Move::ReturnToStart,
        Move::Seek,
        Move::SeekAndPlay,
    ];
    let ranges = [(None, None), (None, Some(8.0)), (Some(4.0), Some(8.0))];
    for given in moves {
        // Waiting, rendered and not heard, and heard.
        for buffers in [0, 1, 4, 20] {
            for (start, end) in ranges {
                let case = format!("{given:?} after {buffers} buffers, {start:?}..{end:?}");
                let mut card = Card::new();
                let source = card.session.transport().source();
                let heard_beats = (beats(source), wire(BEATS, Speakers));
                let patch = (instrument(0), heard_beats.into_patch()).into_patch();
                card.session.patch(patch).unwrap();
                let transport = card.session.transport();
                transport.play(At::NextBlock).unwrap();
                card.run(100);
                match given {
                    Move::Pause => transport.stop(StopMode::Pause, At::NextBlock),
                    Move::ReturnToStart => transport.stop(StopMode::ReturnToStart, At::NextBlock),
                    Move::Seek => transport.seek(Beat::new(1.0), At::NextBlock),
                    Move::SeekAndPlay => {
                        transport.seek(Beat::new(1.0), At::NextBlock).unwrap();
                        transport.play(At::NextBlock)
                    }
                }
                .unwrap();
                card.run(buffers);
                let beats = match (start, end) {
                    (None, None) => card.session.record_events(NOTES, ..),
                    (None, Some(end)) => card.session.record_events(NOTES, ..Beat::new(end)),
                    (Some(start), Some(end)) => card
                        .session
                        .record_events(NOTES, Beat::new(start)..Beat::new(end)),
                    (Some(start), None) => card.session.record_events(NOTES, Beat::new(start)..),
                };
                let mut recording = beats.unwrap();
                let range = (
                    start.map_or(Bound::Unbounded, |beat| Bound::Included(Beat::new(beat))),
                    end.map_or(Bound::Unbounded, |beat| Bound::Excluded(Beat::new(beat))),
                );
                let mut sound = card.session.record(BEATS, range).unwrap();
                // Where the song goes on from is heard by then.
                card.run(20);
                let goes_on_from = match given {
                    Move::Pause | Move::ReturnToStart => card.position(),
                    Move::Seek | Move::SeekAndPlay => 1.0,
                };
                transport.play(At::NextBlock).unwrap();
                while card.position() < 4.5 {
                    card.run(1);
                }
                assert!(!recording.is_finished(), "{case}");
                let shown = strike(&card.session, press(60));
                card.run(5);
                send(&card.session, release(60));
                card.run(20);
                let struck = struck(&read(&mut recording));
                assert!(
                    matches!(struck[..], [beat] if (beat - shown).abs() < 0.05),
                    "{case}: {struck:?}, shown {shown}"
                );
                assert!(!recording.is_finished(), "{case}");
                let first = f64::from(read_samples(&mut sound)[0]);
                // With no first beat, what was rendered before the call is not in it.
                let rendered = if start.is_some() {
                    0.0
                } else {
                    buffers as f64 * 0.02
                };
                let expected = start.unwrap_or(goes_on_from);
                assert!(
                    (expected - 0.001..=expected + rendered + 0.001).contains(&first),
                    "{case}: the sound begins at {first}, not {expected}"
                );
                assert!(!sound.is_finished(), "{case}");
            }
        }
    }
}

/// A stop or a seek for later, given before a recording is made, does not hold it back, and ends
/// it when it comes. Of the notes and of the sound.
#[test]
fn a_move_for_later_holds_no_recording_back() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Later {
        Stop,
        SeekBack,
        StopInALoop,
        StopAtTheBar,
        /// Given while the song is stopped, which plays after the recording is made.
        StopWhileStopped,
        /// The seek is for now, and counts. The stop is for later.
        StopThenSeekNow,
    }
    for later in [
        Later::Stop,
        Later::SeekBack,
        Later::StopInALoop,
        Later::StopAtTheBar,
        Later::StopWhileStopped,
        Later::StopThenSeekNow,
    ] {
        let (session, mut offline) = session();
        let source = session.transport().source();
        let heard_beats = (beats(source), wire(BEATS, Speakers));
        session
            .patch((instrument(0), heard_beats.into_patch()).into_patch())
            .unwrap();
        let transport = session.transport();
        let (at_8, at_16) = (At::Beat(Beat::new(8.0)), At::Beat(Beat::new(16.0)));
        if later != Later::StopWhileStopped {
            transport.play(At::NextBlock).unwrap();
        }
        if later == Later::StopInALoop {
            let bar = LoopRegion::new(Beat::ZERO, Beat::new(4.0)).unwrap();
            transport.set_loop(Some(bar), At::NextBlock).unwrap();
        }
        render(&mut offline, BEAT / 2);
        match later {
            Later::Stop | Later::StopWhileStopped | Later::StopThenSeekNow => {
                transport.stop(StopMode::Pause, at_8).unwrap();
            }
            Later::SeekBack => drop(transport.seek(Beat::ZERO, at_16).unwrap()),
            Later::StopInALoop => {
                let at = At::Beat(Beat::new(100.0));
                transport.stop(StopMode::Pause, at).unwrap();
            }
            Later::StopAtTheBar => {
                let bar = At::NextGrid(BeatDuration::new(4.0));
                transport.stop(StopMode::Pause, bar).unwrap();
            }
        }
        let now_at = if later == Later::StopThenSeekNow {
            transport.seek(Beat::new(1.0), At::NextBlock).unwrap();
            Some(1.0)
        } else {
            None
        };
        let range = Beat::new(1.0)..Beat::new(3.0);
        let mut ranged = session.record_events(NOTES, range.clone()).unwrap();
        // It goes on round a loop, so nothing but a move ends it.
        let mut open = session.record_events(NOTES, ..).unwrap().every_lap();
        let mut sound = session.record(BEATS, range).unwrap();
        if later == Later::StopWhileStopped {
            transport.play(At::NextBlock).unwrap();
        }
        render(&mut offline, 3 * BEAT / 2);
        let shown = strike(&session, press(60));
        render(&mut offline, BEAT / 5);
        send(&session, release(60));
        render(&mut offline, 2 * BEAT);
        assert_beats(&struck(&read(&mut ranged)), &[shown]);
        assert_beats(&struck(&read(&mut open)), &[shown]);
        assert!(ranged.is_finished(), "{later:?}");
        let samples = read_samples(&mut sound);
        assert_eq!(samples.len(), 2 * BEAT, "{later:?}");
        assert_eq!(f64::from(samples[0]), 1.0, "{later:?}: {now_at:?}");
        assert!(sound.is_finished(), "{later:?}");
        // To where the move comes, if it does.
        render(&mut offline, 20 * BEAT);
        read(&mut open);
        let comes = later != Later::StopInALoop;
        assert_eq!(open.is_finished(), comes, "{later:?}");
    }
}

/// An input comes later than what is heard, and its recording is moved back for that: not into
/// the time before a seek.
#[test]
fn a_recording_of_an_input_has_nothing_from_before_a_seek() {
    for buffers in [0, 4, 30] {
        let microphone = microphone("microphone").with_latency(Duration::from_millis(20));
        let mut room = Room::with_latency(&[&microphone], 100, 20);
        room.patch(ConnectionConfig::new());
        let transport = room.session.transport();
        transport.play(At::NextBlock).unwrap();
        room.run(100);
        transport.seek(Beat::new(16.0), At::NextBlock).unwrap();
        room.run(buffers);
        let mut recording = room.session.record(MICROPHONE, ..).unwrap();
        room.run(150);
        let samples = read_samples(&mut recording);
        // The song was at beat 2 before the seek. The device's samples are converted, so those
        // at the seek are near beat 16, not on it.
        let lowest = samples.iter().copied().fold(f32::MAX, f32::min);
        assert!(lowest > 15.0, "{buffers}: {lowest}");
        let early = f64::from(samples[100]);
        let rendered = buffers as f64 * 0.02;
        assert!(
            (16.0..16.01 + rendered).contains(&early),
            "{buffers}: {early}"
        );
        assert!(!recording.is_finished(), "{buffers}");
    }
}

fn read_samples(recording: &mut Recording<TestSample>) -> Vec<f32> {
    let blocks = std::iter::from_fn(|| recording.try_next());
    let samples = blocks.flat_map(|block| block.into_vec());
    samples.map(as_f32).collect()
}

/// Puts out a Note On in its first block, and its Note Off half a second later.
struct Sustain(u8);

struct SustainProcessor(EventOutput, u8, usize);

impl Node<TestSample> for Sustain {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let output = declaration.event_output(FixedRate::new(16).unwrap());
        Ok((declaration, Box::new(SustainProcessor(output, self.0, 0))))
    }
}

impl Processor<TestSample> for SustainProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let before = self.2;
        self.2 += io.block_frames().get();
        let mut output = io.event_output(self.0);
        if before == 0 {
            let pushed = output.push_at(Samples::ZERO, Ump::from(press(self.1)));
            pushed.expect("there is room");
        }
        if before <= BEAT && self.2 > BEAT {
            let pushed = output.push_at(Samples::ZERO, Ump::from(release(self.1)));
            pushed.expect("there is room");
        }
    }
}

/// The keys that go down and up, in order.
fn key_changes(messages: &[(f64, Ump)]) -> Vec<(bool, u32)> {
    let changes = messages.iter().map(|(_, message)| message.words()[0]);
    changes
        .map(|word| ((word >> 20) & 0xF == 9, (word >> 8) & 0x7F))
        .collect()
}

/// The node that takes the place of a tapped one keeps its notes, also if the driver is polled
/// only after two buffers of the new graph.
#[test]
fn a_tapped_node_that_is_replaced_does_not_cut_the_notes_of_the_new_one() {
    const SUSTAIN: Key<NoControls, TestId> = Key::new(TestId::Other(30));
    let sustain = |key: u8| node(SUSTAIN, key, |key| (Sustain(*key), NoControls));
    for is_polled_late in [false, true] {
        let mut card = Card::new();
        card.session.patch(sustain(60)).unwrap();
        card.session.transport().play(At::NextBlock).unwrap();
        let mut recording = card.session.record_events(SUSTAIN, ..).unwrap();
        card.run(25);
        card.session.patch(sustain(64)).unwrap();
        if is_polled_late {
            card.poll();
            card.speakers.render(480).unwrap();
            card.speakers.render(480).unwrap();
        }
        card.run(100);
        let recorded = read(&mut recording);
        let changes = key_changes(&recorded);
        let expected = [(true, 60), (true, 64), (false, 60), (false, 64)];
        let mut sorted = changes.clone();
        sorted.sort_unstable();
        let mut wanted = expected.to_vec();
        wanted.sort_unstable();
        assert_eq!(sorted, wanted, "{is_polled_late}: {recorded:?}");
        let [on, off] = [true, false].map(|is_down| {
            let at = changes.iter().position(|&change| change == (is_down, 64));
            recorded[at.expect("it is there")].0
        });
        assert!(
            (off - on - 1.0).abs() < 0.1,
            "{is_polled_late}: {recorded:?}"
        );
    }
}

/// Puts out nothing but a Note On of `key` in its thirtieth block. In that block it waits for the
/// test twice: to say that it is in it, and to be let out.
#[derive(Clone)]
struct LateKey {
    key: u8,
    test: Arc<Barrier>,
}

impl PartialEq for LateKey {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

struct LateKeyProcessor(EventOutput, LateKey, usize);

impl Node<TestSample> for LateKey {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let output = declaration.event_output(FixedRate::new(16).unwrap());
        let processor = LateKeyProcessor(output, self.clone(), 0);
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<TestSample> for LateKeyProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        self.2 += 1;
        if self.2 != 30 {
            return;
        }
        self.1.test.wait();
        self.1.test.wait();
        let mut output = io.event_output(self.0);
        let pushed = output.push_at(Samples::ZERO, Ump::from(press(self.1.key)));
        pushed.expect("there is room");
    }
}

/// A node can be in the middle of a block when a patch takes it away. What it puts out then is let
/// go too, also if the graph has dropped the node before the driver takes what it put out.
#[test]
fn a_key_that_a_node_strikes_as_it_is_taken_away_is_let_go() {
    const LATE: Key<NoControls, TestId> = Key::new(TestId::Other(31));
    for is_patched_again in [false, true] {
        let test = Arc::new(Barrier::new(2));
        let late = LateKey {
            key: 61,
            test: Arc::clone(&test),
        };
        let late = node(LATE, late, |late| (late.clone(), NoControls));
        let mut card = Card::new();
        card.session.patch(late).unwrap();
        card.session.transport().play(At::NextBlock).unwrap();
        let mut recording = card.session.record_events(LATE, ..).unwrap();
        card.run(5);
        let speakers = card.speakers.clone();
        let renders = thread::spawn(move || {
            for _ in 0..40 {
                speakers.render(480).unwrap();
            }
        });
        test.wait();
        card.session.patch(counter(COUNTER)).unwrap();
        test.wait();
        renders.join().unwrap();
        if is_patched_again {
            // Drops the old node.
            card.session.patch(instrument(0)).unwrap();
        }
        card.run(20);
        let changes = key_changes(&read(&mut recording));
        let expected = [(true, 61), (false, 61)];
        assert_eq!(changes, expected, "patched again: {is_patched_again}");
    }
}

/// A change of tempo that was given just before a recording of events, and is not heard yet, does
/// not move where the recording begins: a key struck before it is heard is in it.
#[test]
fn a_change_of_tempo_does_not_move_where_a_recording_begins() {
    for buffers in [0, 1, 4] {
        let mut card = Card::new();
        card.session.patch(instrument(0)).unwrap();
        let transport = card.session.transport();
        transport.play(At::NextBlock).unwrap();
        card.run(100);
        let faster = TempoMap::constant(Bpm::new(240.0).unwrap());
        transport.set_tempo(faster, At::NextBlock).unwrap();
        card.run(buffers);
        let mut recording = card.session.record_events(NOTES, ..).unwrap();
        let shown = card.position();
        send(&card.session, press(60));
        card.run(40);
        let struck = struck(&read(&mut recording));
        assert_eq!(struck.len(), 1, "{buffers}: {struck:?}");
        let beat = struck[0];
        let is_where_shown = (shown - 0.05..shown + 0.5).contains(&beat);
        assert!(is_where_shown, "{buffers}: {beat}, not {shown}");
    }
}

/// The same of a `notes` node that is taken away and comes back before the song has moved on.
#[test]
fn a_new_notes_node_keeps_the_keys_struck_on_it() {
    let mut card = Card::new();
    card.session.patch(instrument(0)).unwrap();
    card.session.transport().play(At::NextBlock).unwrap();
    let mut recording = card.session.record_events(NOTES, ..).unwrap();
    card.run(20);
    send(&card.session, press(60));
    card.run(20);
    card.session.patch(counter(COUNTER)).unwrap();
    card.session.patch(instrument(0)).unwrap();
    send(&card.session, press(62));
    card.run(40);
    let changes = key_changes(&read(&mut recording));
    assert_eq!(changes, [(true, 60), (true, 62), (false, 60)]);
}

/// With no card, a command is shown at once, and so is what is recorded then: the card that comes
/// later has not moved it.
#[test]
fn a_key_struck_with_no_card_is_on_the_beat_that_is_shown() {
    let devices: Arc<Mutex<Vec<TestDevice>>> = Arc::default();
    let found = Arc::clone(&devices);
    let (session, mut driver) = session_builder()
        .speakers(ChannelMap::MONO)
        .output_devices(move || found.lock().clone())
        .build()
        .unwrap();
    session.patch(instrument(4_800)).unwrap();
    let mut now = Instant::now();
    driver.poll(now).unwrap();
    let mut open = session.record_events(NOTES, ..).unwrap();
    let mut bar = session
        .record_events(NOTES, Beat::ZERO..Beat::new(4.0))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(strike(&session, press(60)), 0.0);
    send(&session, release(60));
    let speakers = TestDevice::new("speakers");
    devices.lock().push(speakers.clone());
    for _ in 0..50 {
        now += Duration::from_millis(100);
        driver.poll(now).unwrap();
        // The device is opened by one of the polls, and renders from then on.
        let _ = speakers.render(480);
    }
    for recording in [&mut open, &mut bar] {
        let recorded = read(recording);
        assert_eq!(key_changes(&recorded), [(true, 60), (false, 60)]);
        assert_beats(&struck(&recorded), &[0.0]);
        assert_beats(&[recorded[1].0], &[0.0]);
    }
}

/// What is held then is struck where the move went to, not on a beat before it. What is played
/// while the move is not heard yet is from before the recording.
#[test]
fn a_recording_made_after_a_seek_begins_where_it_went_to() {
    // Waiting, rendered and not heard, and heard.
    for buffers in [0, 4, 20] {
        // A device's clock goes on with the time of the system. If the system takes the thread
        // away between the last render and the keys, they are struck later than meant: again.
        let struck = (0..20).find_map(|_| {
            let mut card = Card::new();
            card.session.patch(instrument(0)).unwrap();
            let transport = card.session.transport();
            transport.play(At::NextBlock).unwrap();
            card.run(100);
            send(&card.session, press(60));
            transport.seek(Beat::new(16.0), At::NextBlock).unwrap();
            card.run(buffers);
            let rendered_at = std::time::Instant::now();
            let mut recording = card.session.record_events(NOTES, ..).unwrap();
            if buffers < 20 {
                send(&card.session, press(62));
                send(&card.session, release(62));
            }
            let is_in_time = rendered_at.elapsed() < Duration::from_millis(20);
            card.run(40);
            is_in_time.then(|| struck(&read(&mut recording)))
        });
        let struck = struck.expect("the thread had 20 ms once in 20 times");
        assert_eq!(struck.len(), 1, "{buffers}: {struck:?}");
        let first = struck[0];
        let at_least = if buffers == 20 { 16.1 } else { 16.0 };
        assert!(
            (at_least - 0.001..at_least + 0.3).contains(&first),
            "{buffers}: {first}"
        );
    }
}
