//! Notes that the app plays, and wires that carry events.

use crate::TestSample;
use std::sync::mpsc::TrySendError;

use crate::support::{
    DELAY, SPEAKERS, TestId, add, add_node, delay_node, level, level_node, render_value, session,
};
use tutti_session::tutti_graph::{
    AudioInPlace, Declaration, EventInPlace, EventInput, EventOutput, FixedRate, Io, Node,
    PrepareContext, PrepareError, Processor, Samples,
};
use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
use tutti_session::tutti_ump::{Message, Ump};
use tutti_session::{
    IntoPatch, Key, NoControls, NotesControls, Patch, PatchError, RecordError, Speakers, node,
    notes, wire,
};
use tutti_units::{Beat, Losses};

const NOTES: Key<NotesControls, TestId> = Key::new(TestId::Other(10));
const FIRST: Key<NoControls, TestId> = Key::new(TestId::Other(11));
const SECOND: Key<NoControls, TestId> = Key::new(TestId::Other(12));

/// Adds the number of notes that are down to the sound in its port in place. Those at its other
/// event input count as 100 each, and go on to its other event output.
struct NoteCounter;

struct NoteCounterProcessor {
    sound: AudioInPlace,
    notes: EventInPlace,
    other_input: EventInput,
    other_output: EventOutput,
    sum: f32,
}

impl Node<TestSample> for NoteCounter {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let processor = NoteCounterProcessor {
            other_input: declaration.event_input(),
            other_output: declaration.event_output(FixedRate::new(16).unwrap()),
            notes: declaration.event_in_place(FixedRate::ZERO),
            sound: declaration.audio_in_place(SPEAKERS),
            sum: 0.0,
        };
        Ok((declaration, Box::new(processor)))
    }
}

/// Returns 1 for a note that starts, -1 for one that ends, and else 0.
fn change(event: Ump) -> f32 {
    match Message::try_from(event) {
        Ok(message) if message.started_note().is_some() => 1.0,
        Ok(message) if message.ended_note().is_some() => -1.0,
        _ => 0.0,
    }
}

impl Processor<TestSample> for NoteCounterProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let frames = io.block_frames().get();
        let mut changes = vec![0.0; frames];
        for event in io.event_in_place(self.notes).as_events().iter() {
            changes[event.offset.get()] += change(*event.value);
        }
        let others = io.event_input(self.other_input);
        let others: Vec<_> = others
            .iter()
            .map(|event| (event.offset, *event.value))
            .collect();
        for (offset, event) in others {
            changes[offset.get()] += 100.0 * change(event);
            let mut output = io.event_output(self.other_output);
            output.push_at(offset, event).unwrap();
        }
        let mut sound = io.audio_in_place(self.sound);
        for (sample, change) in sound.plane_mut(0).iter_mut().zip(changes) {
            self.sum += change;
            *sample += self.sum as TestSample;
        }
    }
}

pub(crate) fn counter(key: Key<NoControls, TestId>) -> Patch<TestId, TestSample> {
    node(key, (), |()| (NoteCounter, NoControls))
}

pub(crate) fn press(note: u8) -> Message {
    let note = NoteNumber::new(note).unwrap();
    Message::midi2(MidiChannel::MIN, ChannelVoice::note_on(note, Velocity::MAX))
}

pub(crate) fn release(note: u8) -> Message {
    let note = NoteNumber::new(note).unwrap();
    let off = ChannelVoice::note_off(note, Velocity::MAX);
    Message::midi2(MidiChannel::MIN, off)
}

fn one_counter() -> Patch<TestId, TestSample> {
    let wires = [wire(NOTES, FIRST), wire(FIRST, Speakers)];
    (notes(NOTES), counter(FIRST), wires).into_patch()
}

#[test]
fn a_note_sounds_from_the_next_block_until_it_is_released() {
    let (session, mut offline) = session();
    session.patch(one_counter()).unwrap();
    let keys = session.controls(NOTES).unwrap();
    assert_eq!(render_value(&mut offline), 0.0);
    keys.now().send(press(60)).unwrap();
    keys.now().send(press(64)).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
    // The same patch again keeps the node and its notes.
    session.patch(one_counter()).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
    keys.now().send(release(60)).unwrap();
    assert_eq!(render_value(&mut offline), 1.0);
    assert_eq!(keys.now().losses(), Losses::default());
}

#[test]
fn notes_end_when_their_node_or_wire_is_taken_away() {
    let (session, mut offline) = session();
    let without_notes = || (counter(FIRST), wire(FIRST, Speakers)).into_patch();
    session.patch(one_counter()).unwrap();
    let keys = session.controls(NOTES).unwrap();
    keys.now().send(press(60)).unwrap();
    assert_eq!(render_value(&mut offline), 1.0);
    session.patch((notes(NOTES), without_notes())).unwrap();
    offline.render(Samples::new(64), |_| {});
    assert_eq!(render_value(&mut offline), 0.0);

    keys.now().send(release(60)).unwrap();
    offline.render(Samples::new(64), |_| {});
    session.patch(one_counter()).unwrap();
    keys.now().send(press(60)).unwrap();
    assert_eq!(render_value(&mut offline), 1.0);
    session.patch(without_notes()).unwrap();
    offline.render(Samples::new(64), |_| {});
    assert_eq!(render_value(&mut offline), 0.0);
    // Nothing plays what is sent now.
    let refused = keys.now().send(press(60));
    assert_eq!(
        refused,
        Err(TrySendError::Disconnected(Ump::from(press(60))))
    );
}

#[test]
fn messages_that_do_not_fit_are_refused() {
    let (session, mut offline) = session();
    session.patch(one_counter()).unwrap();
    let keys = session.controls(NOTES).unwrap();
    for _ in 0..128 {
        keys.now().send(press(60)).unwrap();
        keys.now().send(release(60)).unwrap();
    }
    // The message comes back.
    let refused = keys.now().send(press(62));
    assert_eq!(refused, Err(TrySendError::Full(Ump::from(press(62)))));
    assert_eq!(render_value(&mut offline), 0.0);
    keys.now().send(press(60)).unwrap();
    assert_eq!(render_value(&mut offline), 1.0);
}

/// With latency in the graph, a note sent for the frame that is rendered next would be late.
#[test]
fn a_note_is_not_late_in_a_graph_with_latency() {
    const LATENCY: usize = 100;
    let (session, mut offline) = session();
    session
        .patch((
            (one_counter(), level_node(1, 0.0), delay_node(LATENCY)),
            [wire(level(1), DELAY), wire(DELAY, Speakers)],
        ))
        .unwrap();
    offline.render(Samples::new(1_000), |_| {});
    let keys = session.controls(NOTES).unwrap();
    keys.now().send(press(60)).unwrap();
    let mut heard = Vec::new();
    offline.render(Samples::new(300), |block| {
        heard.extend_from_slice(block.plane(0));
    });
    assert_eq!(heard.iter().position(|value| *value == 1.0), Some(LATENCY));
    assert_eq!(keys.now().losses(), Losses::default());
}

#[test]
fn a_wire_between_nodes_with_both_carries_sound_unless_it_says_events() {
    let (session, mut offline) = session();
    let patch = |second_wire| {
        let counters = (counter(FIRST), counter(SECOND));
        let wires = [wire(NOTES, FIRST), wire(SECOND, Speakers), second_wire];
        (notes(NOTES), counters, wires)
    };
    session.patch(patch(wire(FIRST, SECOND))).unwrap();
    let keys = session.controls(NOTES).unwrap();
    keys.now().send(press(60)).unwrap();
    // The sound of the first, which has 1. The second has no note.
    assert_eq!(render_value(&mut offline), 1.0);
    keys.now().send(release(60)).unwrap();
    offline.render(Samples::new(64), |_| {});

    for events in [
        wire(FIRST.event_output(0), SECOND),
        wire(FIRST, SECOND.event_input(0)),
        wire(FIRST.event_output(0), SECOND.event_input(0)),
    ] {
        session.patch(patch(events)).unwrap();
        offline.render(Samples::new(64), |_| {});
        keys.now().send(press(60)).unwrap();
        keys.now().send(press(62)).unwrap();
        // The notes of the second, and no sound of the first.
        assert_eq!(render_value(&mut offline), 2.0);
        keys.now().send(release(60)).unwrap();
        keys.now().send(release(62)).unwrap();
        assert_eq!(render_value(&mut offline), 0.0);
    }
    // And both at once: the 1 of the first and the 1 of the second.
    let both = [
        wire(FIRST, SECOND),
        wire(FIRST.event_output(0), SECOND.event_input(0)),
    ];
    session.patch(patch(both.into_patch())).unwrap();
    offline.render(Samples::new(64), |_| {});
    keys.now().send(press(60)).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
}

/// The ports in place come first, although the node declares them last.
#[test]
fn other_event_ports_are_counted_after_those_in_place() {
    let (session, mut offline) = session();
    session
        .patch((
            (notes(NOTES), counter(FIRST), counter(SECOND)),
            wire(NOTES, FIRST.event_input(1)),
            wire(FIRST.event_output(1), SECOND.event_input(0)),
            [wire(FIRST, Speakers), wire(SECOND, Speakers)],
        ))
        .unwrap();
    let keys = session.controls(NOTES).unwrap();
    keys.now().send(press(60)).unwrap();
    assert_eq!(render_value(&mut offline), 101.0);
}

#[test]
fn wires_that_do_not_fit_are_refused() {
    let (session, mut offline) = session();
    session.patch(one_counter()).unwrap();
    session
        .controls(NOTES)
        .unwrap()
        .now()
        .send(press(60))
        .unwrap();
    let refuse = |wire: Patch<TestId, TestSample>| {
        let nodes = (
            (notes(NOTES), counter(FIRST), counter(SECOND)),
            (level_node(1, 0.0), add_node(1, 0.0)),
        );
        session.patch((nodes, wire)).unwrap_err()
    };
    for (wire, message) in [
        (wire(NOTES, add(1)), "Add(1) has no event input 0"),
        (wire(NOTES, Speakers), "Other(10) has no audio output 0"),
        (wire(level(1), NOTES), "Other(10) has no audio input 0"),
        (
            wire(add(1), FIRST.event_input(0)),
            "Add(1) has no event output 0",
        ),
        (
            wire(NOTES.event_output(1), FIRST),
            "Other(10) has no event output 1",
        ),
        (
            wire(NOTES, FIRST.event_input(2)),
            "Other(11) has no event input 2",
        ),
        (
            wire(NOTES.event_output(0), add(1)),
            "Add(1) has no event input 0",
        ),
        (
            wire(FIRST.output(0), SECOND.event_input(0)),
            "the wire from Other(11) to Other(12) has sound at one end and events at the other",
        ),
        (
            wire(FIRST.event_output(0), SECOND.input(0)),
            "the wire from Other(11) to Other(12) has sound at one end and events at the other",
        ),
        (
            wire(FIRST.event_output(0), Speakers),
            "the wire from Other(11) to the speakers has sound at one end and events at the other",
        ),
        (
            wire(FIRST.event_output(0), level(1).param(|node| &node.level)),
            "the wire from Other(11) to Level(1) has sound at one end and events at the other",
        ),
    ] {
        assert_eq!(refuse(wire).to_string(), message);
    }
    let circle = [
        wire(FIRST.event_output(0), SECOND),
        wire(SECOND.event_output(0), FIRST),
    ];
    let error = refuse(circle.into_patch());
    assert!(matches!(error, PatchError::Circle { .. }), "{error}");
    // What played before goes on.
    assert_eq!(render_value(&mut offline), 1.0);
}

#[test]
fn events_cannot_be_recorded() {
    let (session, _offline) = session();
    session.patch(one_counter()).unwrap();
    let error = session.record(FIRST.event_output(0), Beat::ZERO..);
    assert_eq!(error.unwrap_err(), RecordError::Events(*FIRST.id()));
    let error = session.record(NOTES, Beat::ZERO..);
    assert_eq!(error.unwrap_err(), RecordError::Events(*NOTES.id()));
}

#[test]
fn notes_beyond_128_that_sound_are_counted() {
    let (session, mut offline) = session();
    session.patch(one_counter()).unwrap();
    let keys = session.controls(NOTES).unwrap();
    for count in 1..=129_u64 {
        keys.now().send(press(60)).unwrap();
        offline.render(Samples::new(64), |_| {});
        let lost = count.saturating_sub(128);
        assert_eq!(keys.now().losses().total(), lost, "note {count}");
    }
}
