//! MIDI clips on the timeline of the session.

use crate::TestSample;
use crate::notes::counter;
use crate::support::{TestId, session, to_f32};
use tutti_session::tutti_graph::Samples;
#[cfg(feature = "serde")]
use tutti_session::tutti_nodes_midi::tutti_midi_file::Clip;
use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
use tutti_session::tutti_ump::{Message, Ump};
use tutti_session::{
    ClipTimeline, IntoPatch, Key, MidiClipConfig, MidiClipControls, MidiClipError, NoControls,
    Offline, PatchError, Session, Speakers, midi_clip, wire,
};
use tutti_units::{Beat, BeatDuration, Bpm};

const CLIP: Key<MidiClipControls, TestId> = Key::new(TestId::Other(20));
const COUNTER: Key<NoControls, TestId> = Key::new(TestId::Other(21));

/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

/// Each of `notes` is a key, down from one content beat to another. They are in order, and none
/// begins before the one ahead of it ends.
fn content(notes: &[(u8, f64, f64)]) -> ClipTimeline {
    let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
    let mut timeline = Timeline::default();
    for &(number, from, to) in notes {
        let key = NoteNumber::new(number).unwrap();
        let on = message(ChannelVoice::note_on(key, Velocity::MAX));
        let off = message(ChannelVoice::note_off(key, Velocity::MAX));
        timeline
            .packets
            .extend([(Beat::new(from), on), (Beat::new(to), off)]);
    }
    ClipTimeline::try_from(&timeline).unwrap()
}

/// One key, down from content beat 0 to content beat `beats`.
fn one_note(beats: f64) -> ClipTimeline {
    content(&[(60, 0.0, beats)])
}

fn at(beat: f64) -> MidiClipConfig {
    MidiClipConfig::new(Beat::new(beat))
}

/// The clip into the node that puts out the number of notes that are down.
fn song(notes: ClipTimeline, config: MidiClipConfig) -> impl IntoPatch<TestId, TestSample> {
    (
        midi_clip(CLIP, notes, config),
        counter(COUNTER),
        wire(CLIP, COUNTER),
        wire(COUNTER, Speakers),
    )
}

type Parts = (Session<TestId, TestSample>, Offline<TestId, TestSample>);

fn playing(notes: ClipTimeline, config: MidiClipConfig) -> Parts {
    let (session, offline) = session();
    session.patch(song(notes, config)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    (session, offline)
}

/// Returns the number of notes down at each of the next `frames` frames.
fn notes_down(offline: &mut Offline<TestId, TestSample>, frames: usize) -> Vec<f32> {
    let mut left = Vec::new();
    offline.render(Samples::new(frames), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    left
}

/// Asserts that one note is down on the frames of `down`, and none on the others.
#[track_caller]
fn assert_down(heard: &[f32], down: std::ops::Range<usize>) {
    for (frame, &count) in heard.iter().enumerate() {
        let expected = if down.contains(&frame) { 1.0 } else { 0.0 };
        assert_eq!(count, expected, "frame {frame}");
    }
}

#[test]
fn a_midi_clip_plays_its_notes_on_their_beats() {
    let (_session, mut offline) = playing(one_note(1.0), at(1.0));
    let heard = notes_down(&mut offline, 3 * BEAT);
    assert_down(&heard, BEAT..2 * BEAT);
}

/// Once the session has rendered, the play waits up to three blocks for the new graph.
#[test]
fn a_play_right_after_a_patch_plays_a_midi_clip_from_its_first_note() {
    let (session, mut offline) = session();
    notes_down(&mut offline, 2_000);
    session.patch(song(one_note(1.0), at(0.0))).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let heard = notes_down(&mut offline, 2 * BEAT);
    assert_down(&heard, 3 * 512..3 * 512 + BEAT);
}

#[test]
fn the_tempo_of_the_transport_places_the_notes() {
    let (session, mut offline) = session();
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    session.transport().set_tempo(slow, At::NextBlock).unwrap();
    session.patch(song(one_note(1.0), at(1.0))).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let heard = notes_down(&mut offline, 5 * BEAT);
    assert_down(&heard, 2 * BEAT..4 * BEAT);
}

#[test]
fn a_stop_ends_the_note_that_is_down() {
    let (session, mut offline) = playing(one_note(1.0), at(0.0));
    assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    assert_down(&notes_down(&mut offline, 1_000), 0..0);
}

#[test]
fn a_seek_into_a_note_ends_it_and_does_not_start_it_again() {
    let (session, mut offline) = playing(one_note(2.0), at(0.0));
    assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
    let transport = session.transport();
    transport.seek(Beat::new(0.5), At::NextBlock).unwrap();
    assert_down(&notes_down(&mut offline, 2 * BEAT), 0..0);
}

#[test]
fn a_loop_ends_the_note_that_is_down_where_it_wraps() {
    let (session, mut offline) = session();
    let region = LoopRegion::new(Beat::new(1.0), Beat::new(1.5));
    session.transport().set_loop(region, At::NextBlock).unwrap();
    session.patch(song(one_note(2.0), at(0.0))).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    // Beat 1 is in the middle of the note, which the loop does not start again.
    let heard = notes_down(&mut offline, 3 * BEAT);
    assert_down(&heard, 0..BEAT + BEAT / 2);
}

/// Returns a loop of the first beat of the notes.
fn first_beat() -> LoopRegion {
    LoopRegion::new(Beat::ZERO, Beat::new(1.0)).unwrap()
}

/// Asserts that a note is down on the first half of each beat of `beats`, and on no other frame.
#[track_caller]
fn assert_down_in_first_halves(heard: &[f32], beats: std::ops::Range<usize>) {
    for (frame, &count) in heard.iter().enumerate() {
        let is_down = beats.contains(&(frame / BEAT)) && frame % BEAT < BEAT / 2;
        let expected = if is_down { 1.0 } else { 0.0 };
        assert_eq!(count, expected, "frame {frame}");
    }
}

#[test]
fn a_content_loop_goes_round_until_the_clip_is_over() {
    let config = at(1.0)
        .with_content_loop(first_beat())
        .with_length(BeatDuration::new(3.0));
    let (_session, mut offline) = playing(one_note(0.5), config);
    let heard = notes_down(&mut offline, 6 * BEAT);
    assert_down_in_first_halves(&heard, 1..4);
}

#[test]
fn a_content_loop_with_no_length_goes_round_without_end() {
    let (_session, mut offline) = playing(one_note(0.5), at(0.0).with_content_loop(first_beat()));
    let heard = notes_down(&mut offline, 40 * BEAT);
    assert_down_in_first_halves(&heard, 0..40);
}

/// The note starts before the loop, so it is not heard again.
#[test]
fn a_content_loop_ends_the_note_that_is_down_where_it_returns() {
    let content_loop = LoopRegion::new(Beat::new(0.5), Beat::new(1.5)).unwrap();
    let (_session, mut offline) = playing(one_note(3.0), at(0.0).with_content_loop(content_loop));
    let heard = notes_down(&mut offline, 5 * BEAT);
    assert_down(&heard, 0..BEAT + BEAT / 2);
}

#[test]
fn a_content_loop_that_cannot_play_is_refused() {
    let refused = |config| {
        let (session, _offline) = session();
        let error = session.patch(song(one_note(1.0), config)).unwrap_err();
        let PatchError::MidiClip { error, .. } = error else {
            panic!("{error:?}");
        };
        error
    };
    let before_the_content = at(0.0)
        .with_content_start(Beat::new(1.0))
        .with_content_loop(first_beat());
    let error = refused(before_the_content);
    assert!(
        matches!(error, MidiClipError::LoopBeforeContent { .. }),
        "{error:?}"
    );
    let short = LoopRegion::new(Beat::ZERO, Beat::new(0.01)).unwrap();
    let error = refused(at(0.0).with_content_loop(short));
    assert!(
        matches!(error, MidiClipError::LoopTooShort { .. }),
        "{error:?}"
    );
}

#[test]
fn a_patch_gives_a_playing_clip_a_content_loop_and_takes_it_away() {
    let (session, mut offline) = playing(one_note(0.5), at(0.0));
    let mut heard = notes_down(&mut offline, BEAT * 3 / 4);
    let looped = at(0.0).with_content_loop(first_beat());
    session.patch(song(one_note(0.5), looped)).unwrap();
    heard.extend(notes_down(&mut offline, BEAT * 5 / 2));
    assert_down_in_first_halves(&heard, 0..4);
    session.patch(song(one_note(0.5), at(0.0))).unwrap();
    let after = notes_down(&mut offline, 3 * BEAT);
    assert!(after.iter().all(|&count| count == 0.0));
}

#[test]
fn a_change_of_the_notes_or_of_their_place_ends_the_note_that_is_down() {
    // Moved one beat on, so that its note is still to come.
    let (session, mut offline) = playing(one_note(2.0), at(0.0));
    assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
    session.patch(song(one_note(2.0), at(1.0))).unwrap();
    let heard = notes_down(&mut offline, 4 * BEAT);
    assert_down(&heard, BEAT - 1_000..3 * BEAT - 1_000);

    // One note more, and the one that is down as it was: it stays silent.
    let more = content(&[(60, 0.0, 2.0), (62, 3.0, 4.0)]);
    let (session, mut offline) = playing(one_note(2.0), at(0.0));
    assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
    session.patch(song(more, at(0.0))).unwrap();
    let heard = notes_down(&mut offline, 5 * BEAT);
    assert_down(&heard, 3 * BEAT - 1_000..4 * BEAT - 1_000);
}

#[test]
fn a_patch_changes_the_running_clip_and_keeps_what_its_controls_set() {
    let (session, mut offline) = playing(one_note(1.0), at(1.0));
    let controls = session.controls(CLIP).unwrap().now().clone();
    let half = BeatDuration::new(0.5);
    controls.set(controls.config().with_length(half)).unwrap();
    session.patch(song(one_note(1.0), at(2.0))).unwrap();
    let heard = notes_down(&mut offline, 4 * BEAT);
    // Moved by the patch, and as short as the controls made it: the clip's end ends the note, on
    // the frame before it.
    assert_down(&heard, 2 * BEAT..2 * BEAT + BEAT / 2 - 1);
    // The controls of before the patch are those of the node that plays.
    assert_eq!(controls.config().start, Beat::new(2.0));
    assert_eq!(controls.config().length, Some(half));
}

#[test]
fn notes_that_the_app_sets_stay_until_a_patch_gives_others() {
    let apps = one_note(2.0);
    let (session, mut offline) = playing(one_note(1.0), at(0.0));
    let controls = session.controls(CLIP).unwrap();
    controls.now().set_notes(apps.clone(), at(0.0)).unwrap();
    let mut patch = |notes: ClipTimeline, config: MidiClipConfig| {
        session.patch(song(notes, config)).unwrap();
        notes_down(&mut offline, 1_000);
        controls.now().notes()
    };
    // The same patch again, and one with another config. No config needs a new node.
    assert_eq!(patch(one_note(1.0), at(0.0)), apps);
    assert_eq!(patch(one_note(1.0), at(1.0)), apps);
    // Other notes in the patch take over.
    assert_eq!(patch(one_note(3.0), at(1.0)), one_note(3.0));
}

#[test]
fn a_clip_or_a_wire_taken_out_ends_the_note_that_is_down() {
    let without_clip = (counter(COUNTER), wire(COUNTER, Speakers)).into_patch();
    let without_wire = (
        midi_clip(CLIP, one_note(1.0), at(0.0)),
        counter(COUNTER),
        wire(COUNTER, Speakers),
    )
        .into_patch();
    for patch in [without_clip, without_wire] {
        let (session, mut offline) = playing(one_note(1.0), at(0.0));
        assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
        session.patch(patch).unwrap();
        assert_down(&notes_down(&mut offline, 1_000), 0..0);
    }
}

/// Saved as the docs of `midi_clip` say, and loaded: a clip that is cut at notes on sevenths of a
/// beat, which no tick is on.
#[cfg(feature = "serde")]
#[test]
fn a_saved_clip_has_the_same_notes_at_both_ends_of_its_content() {
    let seventh = |n: u8| f64::from(n) / 7.0;
    let notes = content(&[(60, seventh(1), seventh(4)), (62, seventh(9), seventh(12))]);
    let config = at(0.0)
        .with_content_start(Beat::new(seventh(1)))
        .with_length(BeatDuration::new(seventh(9) - seventh(1)));

    let (file, saved) = notes.to_clip(&config).unwrap();
    let json = serde_json::to_string(&saved).unwrap();
    let file = Clip::from_bytes(&file.to_bytes()).unwrap();
    let loaded = ClipTimeline::try_from(&file.timeline()).unwrap();
    let saved: MidiClipConfig = serde_json::from_str(&json).unwrap();

    // The first note is where the content starts, and the second where it ends.
    assert_eq!(loaded.packets()[0].0, saved.content_start);
    let ends_at = loaded.packets()[2].0 - saved.content_start;
    assert_eq!(Some(ends_at), saved.length);
    // Only the first is heard, before and after. A tick may move its end by a frame.
    let heard = |notes, config| {
        let (_session, mut offline) = playing(notes, config);
        let down = notes_down(&mut offline, 2 * BEAT);
        assert_eq!(down[0], 1.0);
        down.iter().filter(|&&count| count > 0.0).count()
    };
    let (before, after) = (heard(notes, config), heard(loaded, saved));
    assert!(before.abs_diff(after) <= 1, "{before} and {after}");
}

/// A bound on a tick that `serde_json` reads back a step of an `f64` high, past the note on it.
#[cfg(feature = "serde")]
#[test]
fn a_saved_clip_keeps_a_note_on_a_bound_that_is_read_back_high() {
    let beat = (2.0_f64 / 11.0 * 61_440.0).round() / 61_440.0;
    let notes = content(&[(60, beat, beat + 1.0)]);
    let config = at(0.0)
        .with_content_start(Beat::new(beat))
        .with_length(BeatDuration::new(2.0));
    let (file, saved) = notes.to_clip(&config).unwrap();
    let json = serde_json::to_string(&saved).unwrap();
    let file = Clip::from_bytes(&file.to_bytes()).unwrap();
    let loaded = ClipTimeline::try_from(&file.timeline()).unwrap();
    let read: MidiClipConfig = serde_json::from_str(&json).unwrap();
    assert!(read.content_start > saved.content_start, "not read high");
    assert_eq!(loaded.packets()[0].0, saved.content_start);
    let (_session, mut offline) = playing(loaded, read);
    assert_down(&notes_down(&mut offline, 2 * BEAT), 0..BEAT);
}

#[test]
fn a_config_that_cannot_play_is_refused_and_changes_nothing() {
    let none = BeatDuration::new(0.0);
    let assert_refused = |refused: PatchError<TestId>| {
        let PatchError::MidiClip { id, error } = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(id, TestId::Other(20));
        assert_eq!(error, MidiClipError::Length { length: none });
    };
    let (session, _offline) = session();
    assert_refused(
        session
            .patch(song(one_note(1.0), at(0.0).with_length(none)))
            .unwrap_err(),
    );

    let (session, mut offline) = playing(one_note(1.0), at(0.0));
    assert_refused(
        session
            .patch(song(one_note(1.0), at(2.0).with_length(none)))
            .unwrap_err(),
    );
    assert_down(&notes_down(&mut offline, 2 * BEAT), 0..BEAT);
}
