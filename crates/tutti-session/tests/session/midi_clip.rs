//! MIDI clips on the timeline of the session.

use crate::TestSample;
use crate::notes::counter;
use crate::support::{TestId, session, to_f32};
use tutti_session::tutti_graph::Samples;
use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, StopMode};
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

/// One key, down from content beat 0 to content beat `beats`.
fn one_note(beats: f64) -> ClipTimeline {
    let key = NoteNumber::new(60).unwrap();
    let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
    let mut timeline = Timeline::default();
    let on = message(ChannelVoice::note_on(key, Velocity::MAX));
    let off = message(ChannelVoice::note_off(key, Velocity::MAX));
    timeline.packets = vec![(Beat::ZERO, on), (Beat::new(beats), off)];
    ClipTimeline::try_from(&timeline).unwrap()
}

fn at(beat: f64) -> MidiClipConfig {
    MidiClipConfig::new(one_note(1.0), Beat::new(beat))
}

/// The clip into the node that puts out the number of notes that are down.
fn song(config: MidiClipConfig) -> impl IntoPatch<TestId, TestSample> {
    (
        midi_clip(CLIP, config),
        counter(COUNTER),
        wire(CLIP, COUNTER),
        wire(COUNTER, Speakers),
    )
}

type Parts = (Session<TestId, TestSample>, Offline<TestId, TestSample>);

fn playing(config: MidiClipConfig) -> Parts {
    let (session, offline) = session();
    session.patch(song(config)).unwrap();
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
    let (_session, mut offline) = playing(at(1.0));
    let heard = notes_down(&mut offline, 3 * BEAT);
    assert_down(&heard, BEAT..2 * BEAT);
}

#[test]
fn the_tempo_of_the_transport_places_the_notes() {
    let (session, mut offline) = session();
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    session.transport().set_tempo(slow, At::NextBlock).unwrap();
    session.patch(song(at(1.0))).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let heard = notes_down(&mut offline, 5 * BEAT);
    assert_down(&heard, 2 * BEAT..4 * BEAT);
}

#[test]
fn a_stop_ends_the_note_that_is_down() {
    let (session, mut offline) = playing(at(0.0));
    assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    assert_down(&notes_down(&mut offline, 1_000), 0..0);
}

#[test]
fn a_patch_changes_the_running_clip_and_keeps_what_its_controls_set() {
    let (session, mut offline) = playing(at(1.0));
    let controls = session.controls(CLIP).unwrap().now().clone();
    let half = BeatDuration::new(0.5);
    controls.set(controls.config().with_length(half)).unwrap();
    session.patch(song(at(2.0))).unwrap();
    let heard = notes_down(&mut offline, 4 * BEAT);
    // Moved by the patch, and as short as the controls made it: the clip's end ends the note, on
    // the frame before it.
    assert_down(&heard, 2 * BEAT..2 * BEAT + BEAT / 2 - 1);
    // The controls of before the patch are those of the node that plays.
    assert_eq!(controls.config().start, Beat::new(2.0));
    assert_eq!(controls.config().length, Some(half));
}

#[test]
fn a_clip_or_a_wire_taken_out_ends_the_note_that_is_down() {
    let without_clip = (counter(COUNTER), wire(COUNTER, Speakers)).into_patch();
    let without_wire = (
        midi_clip(CLIP, at(0.0)),
        counter(COUNTER),
        wire(COUNTER, Speakers),
    )
        .into_patch();
    for patch in [without_clip, without_wire] {
        let (session, mut offline) = playing(at(0.0));
        assert_down(&notes_down(&mut offline, 1_000), 0..1_000);
        session.patch(patch).unwrap();
        assert_down(&notes_down(&mut offline, 1_000), 0..0);
    }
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
    assert_refused(session.patch(song(at(0.0).with_length(none))).unwrap_err());

    let (session, mut offline) = playing(at(0.0));
    assert_refused(session.patch(song(at(2.0).with_length(none))).unwrap_err());
    assert_down(&notes_down(&mut offline, 2 * BEAT), 0..BEAT);
}
