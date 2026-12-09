use super::*;
use tutti_graph_node::{Offset, UmpAt};
use tutti_ump::{Message, MidiChannel, MidiGroup, SysexStatus, U7};

use crate::events::event_text;
use tutti_fixtures::midi;
use tutti_plugin_types::Window;
use tutti_ump::Rpn;
use tutti_ump::{ControlValue, Ump};
use tutti_units::Samples;
use tutti_vst3_ffi::EVENT_CAPACITY;

fn registered(rpn: Rpn, value: ControlValue) -> Ump {
    midi::registered(MidiChannel::FIRST, rpn, value.get())
}

/// A block longer than any offset these tests place an event at.
const TEST_BLOCK: usize = 1 << 16;

/// The offset `k` frames into a test block.
fn at(k: usize) -> Offset {
    Offset::of(Samples::new(k), Samples::new(TEST_BLOCK))
}

fn midi_only(midi: &[UmpAt]) -> InputEvents<'_> {
    InputEvents {
        midi,
        ..Default::default()
    }
}

fn len(list: &EventList) -> usize {
    list.with_events(|staged| staged.events.len())
}

/// A per-note bend sensitivity staged in one block sets the range a
/// later block's per-note bends are read at: the list keeps it.
#[test]
fn a_per_note_bend_range_outlives_its_block() {
    use tutti_midi_protocol::PitchBendSensitivity;
    use tutti_ump::BendValue;
    use tutti_units::Bipolar;

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    // A note sounds on the channel: a bend with no note is held, not sent.
    let sensitivity = [
        (Offset::ZERO, midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (
            Offset::ZERO,
            registered(
                tutti_ump::Rpn::PER_NOTE_PITCH_BEND_SENSITIVITY,
                ControlValue::new(PitchBendSensitivity::from_semitones(U7::of(24)).to_rpn_bits()),
            ),
        ),
    ];
    assert!(stager.stage(
        &list,
        &InputEvents {
            midi: &sensitivity,
            ..Default::default()
        },
        Window::default(),
    ));
    assert_eq!(len(&list), 1, "the Note On stages, the sensitivity nothing");

    let bend = [(
        Offset::ZERO,
        midi::per_note_pitch_bend(
            MidiChannel::FIRST,
            60,
            BendValue::from_bipolar(Bipolar::of(0.25)).get(),
        ),
    )];
    assert!(stager.stage(
        &list,
        &InputEvents {
            midi: &bend,
            ..Default::default()
        },
        Window::default(),
    ));
    list.with_events(|staged| match staged.events {
        [
            Event {
                payload: Payload::ExpressionValue(e),
                ..
            },
        ] => {
            assert_eq!(e.value, 0.5 + 6.0 / 240.0);
        }
        other => panic!("expected one tuning expression, got {other:?}"),
    });
}

/// **VST3 and CLAP read one stream's per-note bends at the same range.**
/// The same two blocks go to both formats' event lists: a per-note bend
/// sensitivity of 24 on channel 1, then a quarter bend there and on
/// channel 2, and a block later another quarter bend on channel 1. Both
/// tell their plugin 6 semitones on channel 1 (in either block) and 12
/// on channel 2 (the ±48 default). VST3 carries semitones as
/// `0.5 + st / 240`, CLAP as semitones.
#[test]
fn vst3_and_clap_bend_one_stream_by_the_same_semitones() {
    use tutti_clap_host::{ClapEvent, EventList as _, InputEventList};
    use tutti_midi_protocol::PitchBendSensitivity;
    use tutti_ump::BendValue;
    use tutti_units::Bipolar;

    let bend = |channel: u8| {
        (
            Offset::ZERO,
            midi::per_note_pitch_bend(
                MidiChannel::of(channel),
                60,
                BendValue::from_bipolar(Bipolar::of(0.25)).get(),
            ),
        )
    };
    let first = [
        (
            Offset::ZERO,
            registered(
                tutti_ump::Rpn::PER_NOTE_PITCH_BEND_SENSITIVITY,
                ControlValue::new(PitchBendSensitivity::from_semitones(U7::of(24)).to_rpn_bits()),
            ),
        ),
        bend(0),
        bend(1),
    ];
    let second = [bend(0)];

    let vst3 = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let mut clap = InputEventList::new(tutti_clap_host::InputRooms::new(1024));
    // A note sounds on each channel: a bend with no note is held, not sent.
    let notes: Vec<UmpAt> = (0..2)
        .map(|channel| {
            (
                Offset::ZERO,
                midi::note_on(MidiChannel::of(channel), 60, 0x8000),
            )
        })
        .collect();
    assert!(stager.stage(&vst3, &midi_only(&notes), Window::default()));
    clap.add_midi_events(&notes);
    for (block, want) in [(&first[..], &[6.0, 12.0][..]), (&second[..], &[6.0][..])] {
        assert!(stager.stage(&vst3, &midi_only(block), Window::default()));
        clap.clear();
        clap.add_midi_events(block);

        let vst3_st: Vec<f64> = vst3.with_events(|staged| {
            staged
                .events
                .iter()
                .map(|e| match &e.payload {
                    Payload::ExpressionValue(e) => (e.value - 0.5) * 240.0,
                    other => panic!("VST3: expected a tuning, got {other:?}"),
                })
                .collect()
        });
        let clap_st: Vec<f64> = clap
            .events()
            .iter()
            .map(|e| match e {
                ClapEvent::NoteExpression(e) => e.value,
                _ => panic!("CLAP: expected a tuning"),
            })
            .collect();
        assert_eq!(vst3_st.len(), want.len());
        assert_eq!(clap_st.len(), want.len());
        for ((v, c), w) in vst3_st.iter().zip(&clap_st).zip(want) {
            assert!((v - w).abs() < 1e-12, "VST3 {v} st, want {w}");
            assert!((c - w).abs() < 1e-12, "CLAP {c} st, want {w}");
        }
    }
}

#[test]
fn one_midi_event_stages_one_event() {
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let midi_events = [(at(0), midi::note_on(MidiChannel::FIRST, 60, 0x8000))];
    assert!(stager.stage(&list, &midi_only(&midi_events), Window::default()));
    assert_eq!(len(&list), 1);
}

#[test]
fn clear_empties_a_staged_block() {
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let midi_events = [
        (at(0), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (at(10), midi::note_off(MidiChannel::FIRST, 60, 0)),
    ];
    assert!(stager.stage(&list, &midi_only(&midi_events), Window::default()));
    assert!(list.clear());
    assert_eq!(len(&list), 0);
}

/// RT regression: staging MIDI and `clear` run every block;
/// they must reuse the pre-reserved Vec capacity without heap grow.
#[test]
fn midi_staging_is_allocation_free_after_warmup() {
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let events = [
        (at(0), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (at(32), midi::note_off(MidiChannel::FIRST, 60, 0)),
        (at(64), midi::note_on(MidiChannel::of(1), 64, 0x6000)),
        (at(96), midi::note_off(MidiChannel::of(1), 64, 0)),
    ];

    // Warm up — the first call may grow (the default Vec cap is 256,
    // so this shouldn't, but prime anyway).
    assert!(stager.stage(&list, &midi_only(&events), Window::default()));
    assert!(list.clear());

    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..10_000 {
            assert!(stager.stage(&list, &midi_only(&events), Window::default()));
            assert!(list.clear());
        }
    });
}

/// RT regression for the full-source path: staging MIDI + every other event
/// source (including arena-interned chord/scale/text) must stay
/// allocation-free once the events Vec and the text arena have warmed up.
#[test]
fn staging_every_source_is_allocation_free_after_warmup() {
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let midi = [
        (at(0), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (at(64), midi::note_off(MidiChannel::FIRST, 60, 0)),
    ];
    let note_expr = [NoteExpressionValue {
        sample_offset: 0,
        note_id: 0,
        expression_type: tutti_plugin_types::NoteExpressionType::Tuning,
        value: 0.5,
    }];
    let chords = [Utf16Chord {
        sample_offset: 0,
        root: 60,
        bass_note: 48,
        mask: 0,
        text: event_text("Cmaj7"),
    }];
    let scales = [Utf16Scale {
        sample_offset: 0,
        root: 62,
        mask: 0,
        text: event_text("D Dorian"),
    }];
    let texts = [Utf16Text {
        sample_offset: 0,
        note_id: 0,
        type_id: 0,
        text: event_text("la"),
    }];
    let ints = [NoteExpressionIntValue {
        sample_offset: 0,
        note_id: 0,
        type_id: 0,
        value: 1,
    }];

    let src = InputEvents {
        midi: &midi,
        note_expressions: &note_expr,
        chords: &chords,
        scales: &scales,
        expr_texts: &texts,
        expr_ints: &ints,
    };

    // Warm up every buffer (events Vec / text arena).
    assert!(stager.stage(&list, &src, Window::default()));
    assert!(list.clear());

    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..10_000 {
            assert!(stager.stage(&list, &src, Window::default()));
            assert!(list.clear());
        }
    });
}

/// The kind and identity of a staged event, to read an order back: a
/// MIDI note by its pitch, a per-note expression by its note id, a
/// chord by its root, a scale by its root.
fn tag(e: &Event) -> (&'static str, i32) {
    match &e.payload {
        Payload::NoteOn(n) => ("on", i32::from(n.pitch)),
        Payload::NoteOff(n) => ("off", i32::from(n.pitch)),
        Payload::ExpressionValue(x) => ("expr", x.noteId),
        Payload::ExpressionInt(x) => ("int", x.noteId),
        Payload::Chord(c) => ("chord", i32::from(c.root)),
        Payload::Scale(c) => ("scale", i32::from(c.root)),
        Payload::ExpressionText(x) => ("text", x.note_id),
        other => panic!("unexpected event {other:?}"),
    }
}

fn staged(list: &EventList) -> Vec<(i32, (&'static str, i32))> {
    list.with_events(|staged| {
        staged
            .events
            .iter()
            .map(|e| (e.sample_offset(), tag(e)))
            .collect()
    })
}

fn expr(offset: i32, note_id: i32) -> NoteExpressionValue {
    NoteExpressionValue {
        sample_offset: offset,
        note_id,
        expression_type: tutti_plugin_types::NoteExpressionType::Tuning,
        value: 0.5,
    }
}

fn chord(offset: i32, root: i16) -> Utf16Chord {
    Utf16Chord {
        sample_offset: offset,
        root,
        bass_note: 0,
        mask: 0,
        text: event_text("C"),
    }
}

/// **A full block from every source stages without allocating**:
/// `EVENT_CAPACITY` events (256 MIDI on even frames, 256 per-note
/// expressions on odd ones, and four of each harmony kind on frames
/// running backwards), every source in its own order and the sources
/// interleaved, so the sort moves events across the whole list. Std's
/// stable sort allocates past 73 of these.
#[test]
fn a_full_block_from_every_source_stages_without_allocating() {
    use tutti_plugin_types::{HARMONY_CAPACITY, MIDI_STACK_CAPACITY};
    let midi: Vec<UmpAt> = (0..MIDI_STACK_CAPACITY)
        .map(|i| {
            (
                at(2 * i),
                midi::note_on(MidiChannel::FIRST, (i % 128) as u8, 0x8000),
            )
        })
        .collect();
    let note_expressions: Vec<NoteExpressionValue> = (0..MIDI_STACK_CAPACITY as i32)
        .map(|i| expr(2 * i + 1, i))
        .collect();
    let backwards = |i: usize| (HARMONY_CAPACITY - i) as i32 * 100;
    let chords: Vec<Utf16Chord> = (0..HARMONY_CAPACITY)
        .map(|i| chord(backwards(i), i as i16))
        .collect();
    let scales: Vec<Utf16Scale> = (0..HARMONY_CAPACITY)
        .map(|i| Utf16Scale {
            sample_offset: backwards(i),
            root: i as i16,
            mask: 0,
            text: event_text("D"),
        })
        .collect();
    let expr_texts: Vec<Utf16Text> = (0..HARMONY_CAPACITY)
        .map(|i| Utf16Text {
            sample_offset: backwards(i),
            note_id: i as i32,
            type_id: 0,
            text: event_text("la"),
        })
        .collect();
    let expr_ints: Vec<NoteExpressionIntValue> = (0..HARMONY_CAPACITY)
        .map(|i| NoteExpressionIntValue {
            sample_offset: backwards(i),
            note_id: i as i32,
            type_id: 0,
            value: 1,
        })
        .collect();
    let src = InputEvents {
        midi: &midi,
        note_expressions: &note_expressions,
        chords: &chords,
        scales: &scales,
        expr_texts: &expr_texts,
        expr_ints: &expr_ints,
    };

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..4 {
            assert!(stager.stage(&list, &src, Window::default()));
        }
    });
    assert_eq!(len(&list), EVENT_CAPACITY, "every event fits the room");
    assert_eq!(list.dropped(), 0);
    let offsets: Vec<i32> = staged(&list).iter().map(|(o, _)| *o).collect();
    assert!(offsets.is_sorted(), "in frame order: {offsets:?}");

    // Twice the room: the rest is dropped, counted, never grown into.
    let twice = InputEvents {
        midi: &[midi.as_slice(), midi.as_slice()].concat(),
        note_expressions: &[note_expressions.as_slice(), note_expressions.as_slice()].concat(),
        ..src
    };
    assert_no_alloc::assert_no_alloc(|| stager.stage(&list, &twice, Window::default()));
    assert_eq!(len(&list), EVENT_CAPACITY);
    let offered = 2 * (MIDI_STACK_CAPACITY + MIDI_STACK_CAPACITY) + 4 * HARMONY_CAPACITY;
    assert_eq!(list.dropped(), (offered - EVENT_CAPACITY) as u64);
}

/// **Events on one frame keep their source order**: the sources' order
/// (MIDI, then per-note expressions, integer expressions, chords), and
/// each source's own (a note-off before the note-on that reuses its key).
/// 330 events on ten frames, the expressions arriving on frames running
/// backwards, so the sort has many equal keys to move past each other.
#[test]
fn events_on_one_frame_keep_their_source_order() {
    // 12 MIDI events a frame, alternating off/on, the pitch their arrival.
    let midi: Vec<UmpAt> = (0..120u8)
        .map(|i| {
            let e = if i % 2 == 0 {
                (Offset::ZERO, midi::note_off(MidiChannel::FIRST, i, 0))
            } else {
                (Offset::ZERO, midi::note_on(MidiChannel::FIRST, i, 0x8000))
            };
            (at(usize::from(i / 12)), e.1)
        })
        .collect();
    // 20 expressions a frame, frames 9 down to 0.
    let note_expressions: Vec<NoteExpressionValue> =
        (0..200).map(|j| expr(9 - j / 20, j)).collect();
    let expr_ints: Vec<NoteExpressionIntValue> = (0..4)
        .map(|j| NoteExpressionIntValue {
            sample_offset: 5,
            note_id: j,
            type_id: 0,
            value: 1,
        })
        .collect();
    let chords: Vec<Utf16Chord> = (0..4).map(|j| chord(5, j)).collect();

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert!(stager.stage(
        &list,
        &InputEvents {
            midi: &midi,
            note_expressions: &note_expressions,
            chords: &chords,
            expr_ints: &expr_ints,
            ..Default::default()
        },
        Window::default(),
    ));

    // The expected order, built from the sources: every event in source
    // order, then a stable sort by frame (outside any gate).
    let mut expected: Vec<(i32, (&'static str, i32))> = Vec::new();
    for i in 0..120i32 {
        let kind = if i % 2 == 0 { "off" } else { "on" };
        expected.push((i / 12, (kind, i)));
    }
    for j in 0..200 {
        expected.push((9 - j / 20, ("expr", j)));
    }
    for j in 0..4 {
        expected.push((5, ("int", j)));
    }
    for j in 0..4 {
        expected.push((5, ("chord", j)));
    }
    expected.sort_by_key(|(offset, _)| *offset);
    assert_eq!(staged(&list), expected);
}

/// **Past the room, a note-off is kept and a note-on gives way, and
/// every loss is counted once; the list never grows.** A block of
/// `EVENT_CAPACITY` note-ons and then ten note-offs keeps all ten
/// note-offs, in place of the last ten note-ons. A chord past the room
/// is dropped without spending the text arena.
#[test]
fn past_the_room_note_offs_are_kept_and_the_rest_counted() {
    let ons = EVENT_CAPACITY;
    let midi: Vec<UmpAt> = (0..ons)
        .map(|i| {
            (
                at(i),
                midi::note_on(MidiChannel::FIRST, (i % 100) as u8, 0x8000),
            )
        })
        .chain((0..10u8).map(|k| (at(ons), midi::note_off(MidiChannel::FIRST, 100 + k, 0))))
        .collect();
    let chords = [chord(0, 1)];
    let src = InputEvents {
        midi: &midi,
        chords: &chords,
        ..Default::default()
    };

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let (storage, capacity) = list.with_events(|staged| (staged.events.as_ptr(), staged.capacity));
    assert_no_alloc::assert_no_alloc(|| stager.stage(&list, &src, Window::default()));
    assert_eq!(
        list.with_events(|staged| (staged.events.as_ptr(), staged.capacity)),
        (storage, capacity),
        "the list never grew"
    );
    assert_eq!(len(&list), EVENT_CAPACITY);
    assert_eq!(list.dropped(), 11, "ten note-ons gave way, and the chord");
    assert!(
        list.with_events(|staged| staged.text.is_empty()),
        "the dropped chord spent no text"
    );

    let events = staged(&list);
    let offs: Vec<i32> = events
        .iter()
        .filter(|(_, (kind, _))| *kind == "off")
        .map(|(_, (_, pitch))| *pitch)
        .collect();
    assert_eq!(offs, (100..110).collect::<Vec<_>>(), "every note-off kept");
    // The note-ons that gave way are the last ten staged.
    let last_on = events
        .iter()
        .rev()
        .find(|(_, (kind, _))| *kind == "on")
        .unwrap();
    assert_eq!(last_on.0, (ons - 11) as i32);
}

/// **A dense expression block does not spend the harmony kinds' room.**
/// A full MIDI block, 300 per-note expressions (44 past their budget)
/// and four chords and scales: every chord and scale is staged, and the
/// 44 expressions past `NOTE_EXPRESSION_ROOM` are what is dropped,
/// counted.
#[test]
fn note_expressions_past_their_budget_leave_the_harmony_room() {
    use tutti_plugin_types::{HARMONY_CAPACITY, MIDI_STACK_CAPACITY};
    let midi: Vec<UmpAt> = (0..MIDI_STACK_CAPACITY)
        .map(|i| {
            (
                at(i),
                midi::note_on(MidiChannel::FIRST, (i % 128) as u8, 0x8000),
            )
        })
        .collect();
    let note_expressions: Vec<NoteExpressionValue> = (0..NOTE_EXPRESSION_ROOM as i32 + 44)
        .map(|j| expr(j, j))
        .collect();
    let chords: Vec<Utf16Chord> = (0..HARMONY_CAPACITY as i16)
        .map(|j| chord(j as i32, j))
        .collect();
    let scales: Vec<Utf16Scale> = (0..HARMONY_CAPACITY as i16)
        .map(|j| Utf16Scale {
            sample_offset: i32::from(j),
            root: j,
            mask: 0,
            text: event_text("D"),
        })
        .collect();

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert_no_alloc::assert_no_alloc(|| {
        stager.stage(
            &list,
            &InputEvents {
                midi: &midi,
                note_expressions: &note_expressions,
                chords: &chords,
                scales: &scales,
                ..Default::default()
            },
            Window::default(),
        )
    });
    assert_eq!(list.dropped(), 44, "only the expressions past their budget");
    let events = staged(&list);
    let count = |kind: &str| events.iter().filter(|(_, (k, _))| *k == kind).count();
    assert_eq!(count("chord"), HARMONY_CAPACITY);
    assert_eq!(count("scale"), HARMONY_CAPACITY);
    assert_eq!(count("expr"), NOTE_EXPRESSION_ROOM);
    // The first ones are kept: the budget takes them in source order.
    let last_expr = events
        .iter()
        .filter(|(_, (k, _))| *k == "expr")
        .map(|(_, (_, id))| *id)
        .max();
    assert_eq!(last_expr, Some(NOTE_EXPRESSION_ROOM as i32 - 1));
}

/// **Draining a plugin's SysEx allocates nothing**, whichever way the plugin
/// handed it over: a framed message in a plain `Data` event (the single-packet
/// path), and a message of several packets (the reassembled path). A message
/// with a byte whose top bit is set is malformed: it is dropped (a `Data` event
/// that does not convert is not counted, like one too long for a packet), and
/// nothing is read from it with the bit dropped.
#[test]
fn draining_a_plugins_sysex_allocates_nothing() {
    use tutti_vst3_ffi::{Data, Payload};

    // Single packet: `F0 .. F7` in a Data event of subtype 0.
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut staging = list.begin();
    for bytes in [&[0xF0, 1, 2, 3, 0xF7][..], &[0xF0, 0xF7]] {
        let data = Data::new(0, bytes.iter().copied()).unwrap();
        assert!(staging.push(Event::at(7, Payload::Data(data))));
    }
    staging.finish();
    let mut out = RtMidiEvents::new();
    assert_no_alloc::assert_no_alloc(|| {
        drain_midi(&list, &mut OutputStream::new(), &mut out, Samples::ZERO)
    });
    let payloads: Vec<Vec<u8>> = out
        .iter()
        .map(|e| {
            let Ok(Message::Sysex7(_, packet)) = e.ump.decode() else {
                panic!("a SysEx7 packet");
            };
            assert_eq!((packet.status(), e.offset), (SysexStatus::Complete, 7));
            packet.data().to_vec()
        })
        .collect();
    assert_eq!(payloads, [vec![1, 2, 3], vec![]]);
    assert_eq!(list.dropped(), 0);

    // A byte with its top bit set: the message is dropped whole.
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut staging = list.begin();
    let data = Data::new(0, [0xF0, 0x81, 0xFF, 2, 0xF7]).unwrap();
    assert!(staging.push(Event::at(7, Payload::Data(data))));
    staging.finish();
    let mut out = RtMidiEvents::new();
    drain_midi(&list, &mut OutputStream::new(), &mut out, Samples::ZERO);
    assert!(out.is_empty());
    assert!(!out.is_overflowed(), "malformed is not an overflow");

    // Several packets, staged through the reassembler and drained.
    let payload: Vec<u8> = (0..20).collect();
    let mut fragments = Vec::new();
    fragments.extend(tutti_ump::Sysex7Packets::from_payload(
        MidiGroup::FIRST,
        tutti_ump::Sysex7Payload::try_from(&payload[..]).expect("a 7-bit payload"),
    ));
    let packets: Vec<UmpAt> = fragments
        .into_iter()
        .map(|ump| (Offset::ZERO, ump))
        .collect();
    let list = EventList::input(tutti_fixtures::panic_tally());
    assert!(Stager::default().stage(&list, &midi_only(&packets), Window::default()));
    let mut out = RtMidiEvents::new();
    assert_no_alloc::assert_no_alloc(|| {
        drain_midi(&list, &mut OutputStream::new(), &mut out, Samples::ZERO)
    });
    // 20 payload bytes, six to a packet (M2-104 section 7.7): 4 packets.
    assert_eq!(out.len(), 4);
}

/// **The MIDI bound the Processor declares is held beside a full expression
/// room**: `MIDI_STACK_CAPACITY` note-ons and `NOTE_EXPRESSION_ROOM` expression
/// values stage in one block with nothing dropped.
#[test]
fn the_declared_midi_bound_is_held_beside_a_full_expression_room() {
    use tutti_plugin_types::MIDI_STACK_CAPACITY;
    use tutti_vst3_ffi::NOTE_EXPRESSION_ROOM;

    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    let notes: Vec<UmpAt> = (0..MIDI_STACK_CAPACITY)
        .map(|_| (at(0), midi::note_on(MidiChannel::FIRST, 60, 0x8000)))
        .collect();
    let expressions: Vec<NoteExpressionValue> = (0..NOTE_EXPRESSION_ROOM)
        .map(|k| expr(0, k as i32))
        .collect();
    assert!(stager.stage(
        &list,
        &InputEvents {
            midi: &notes,
            note_expressions: &expressions,
            ..Default::default()
        },
        Window::default()
    ));
    assert_eq!(list.dropped(), 0);
    assert_eq!(len(&list), MIDI_STACK_CAPACITY + NOTE_EXPRESSION_ROOM);
}

/// **A plugin with no event input bus takes no events**: the list stays empty
/// whatever is offered, and each event offered is counted as dropped, so a
/// caller sees them go nowhere; the stager of a plugin with a bus sends the
/// same note.
#[test]
fn a_plugin_with_no_event_bus_takes_no_events_and_counts_them() {
    let list = EventList::input(tutti_fixtures::panic_tally());
    let note = [(Offset::ZERO, midi::note_on(MidiChannel::FIRST, 60, 0x8000))];

    let mut bare = Stager::without_buses();
    bare.count_unheld(&midi_only(&note), Window::default());
    assert!(bare.stage(&list, &midi_only(&note), Window::default()));
    assert_eq!(len(&list), 0);
    assert_eq!(bare.groups_dropped(), 1);

    let mut bussed = Stager::new(GroupSpan::of(1));
    assert!(bussed.stage(&list, &midi_only(&note), Window::default()));
    assert_eq!(len(&list), 1);
    assert_eq!(bussed.groups_dropped(), 0);
}

fn piece(start: usize, len: usize) -> Window {
    Window {
        start: Samples::new(start),
        len: Samples::new(len),
    }
}

/// **A window holds its first frame and not its end**: an event is staged by the
/// window that holds its frame, at the frame counted from the window's start, so
/// across the pieces of a block each event is staged once.
#[test]
fn a_window_takes_its_first_frame_and_leaves_its_end_to_the_next() {
    let notes = [
        (at(31), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (at(32), midi::note_on(MidiChannel::FIRST, 61, 0x8000)),
        (at(47), midi::note_on(MidiChannel::FIRST, 62, 0x8000)),
        (at(48), midi::note_on(MidiChannel::FIRST, 63, 0x8000)),
    ];
    let src = InputEvents {
        midi: &notes,
        note_expressions: &[expr(31, 1), expr(32, 2), expr(48, 3)],
        chords: &[chord(32, 5), chord(48, 6)],
        ..Default::default()
    };
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert!(stager.stage(&list, &src, piece(32, 16)));
    assert_eq!(
        staged(&list),
        [
            (0, ("on", 61)),
            (0, ("expr", 2)),
            (0, ("chord", 5)),
            (15, ("on", 62)),
        ]
    );
    assert!(stager.stage(&list, &src, piece(0, 32)));
    assert_eq!(staged(&list), [(31, ("on", 60)), (31, ("expr", 1))]);
}

/// **The MIDI state carries across the pieces of a block**: a per-note bend range
/// set in one piece is the range of a per-note bend in the next, which stages
/// once, at its frame counted from its own piece.
#[test]
fn a_bend_range_set_in_one_piece_reads_the_bend_of_the_next() {
    use tutti_midi_protocol::PitchBendSensitivity;
    use tutti_ump::BendValue;
    use tutti_units::Bipolar;

    let block = [
        (at(2), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (
            at(5),
            registered(
                tutti_ump::Rpn::PER_NOTE_PITCH_BEND_SENSITIVITY,
                ControlValue::new(PitchBendSensitivity::from_semitones(U7::of(24)).to_rpn_bits()),
            ),
        ),
        (
            at(40),
            midi::per_note_pitch_bend(
                MidiChannel::FIRST,
                60,
                BendValue::from_bipolar(Bipolar::of(0.25)).get(),
            ),
        ),
    ];
    let src = midi_only(&block);
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert!(stager.stage(&list, &src, piece(0, 32)));
    assert_eq!(staged(&list), [(2, ("on", 60))]);
    assert!(stager.stage(&list, &src, piece(32, 32)));
    list.with_events(|staged| match staged.events {
        [e] => {
            assert_eq!(e.sample_offset(), 8);
            assert!(matches!(e.payload, Payload::ExpressionValue(_)));
        }
        other => panic!("expected one tuning expression, got {other:?}"),
    });
}

/// **A SysEx cut by a piece's edge stages once, at its end packet's frame,
/// in the piece that holds it.**
#[test]
fn a_sysex_across_a_cut_stages_once_in_the_piece_of_its_end() {
    let payload: Vec<u8> = (1..=12).collect();
    let packets: Vec<UmpAt> = tutti_ump::Sysex7Packets::from_payload(
        MidiGroup::FIRST,
        tutti_ump::Sysex7Payload::try_from(&payload[..]).expect("a 7-bit payload"),
    )
    .enumerate()
    .map(|(i, ump)| (at(if i == 0 { 30 } else { 40 }), ump))
    .collect();
    let src = midi_only(&packets);
    let list = EventList::input(tutti_fixtures::panic_tally());
    let mut stager = Stager::default();
    assert!(stager.stage(&list, &src, piece(0, 32)));
    assert_eq!(len(&list), 0, "the message is not complete");
    assert!(stager.stage(&list, &src, piece(32, 32)));
    let at_frame = list.with_events(|s| {
        assert_eq!(s.events.len(), 1);
        assert!(matches!(s.events[0].payload, Payload::SysEx(_)));
        s.events[0].sample_offset()
    });
    assert_eq!(at_frame, 8);
}

/// **A drained call is appended after the one before, at its frame in the
/// block.**
#[test]
fn a_drain_appends_after_the_pieces_before_it_at_the_frame_of_the_block() {
    use crate::events::Data;
    let mut out = RtMidiEvents::new();
    let mut stream = OutputStream::new();
    for (start, offset) in [(0, 5), (32, 3)] {
        let list = EventList::input(tutti_fixtures::panic_tally());
        let mut staging = list.begin();
        let data = Data::new(0, [0x90, 60, 100]).unwrap();
        assert!(staging.push(Event::at(offset, Payload::Data(data))));
        staging.finish();
        drain_midi(&list, &mut stream, &mut out, Samples::new(start));
    }
    let frames: Vec<u32> = out.iter().map(|e| e.offset).collect();
    assert_eq!(frames, [5, 35]);
}

/// What each of the block's two pieces ([0, 32) and [32, 64)) stages of `src`,
/// after the block's own count of what no piece holds.
fn staged_by_the_pieces_of_a_64_frame_block(
    stager: &mut Stager,
    src: &InputEvents<'_>,
) -> [Vec<(i32, (&'static str, i32))>; 2] {
    stager.count_unheld(src, piece(0, 64));
    let list = EventList::input(tutti_fixtures::panic_tally());
    [piece(0, 32), piece(32, 32)].map(|window| {
        assert!(stager.stage(&list, src, window));
        staged(&list)
    })
}

/// **An event at a frame the block does not have is counted, never staged**
/// (notes.deliver#4): a MIDI event at frame `numSamples` is in no piece, so it
/// is not clamped to the last frame or handed to the last piece; the block
/// counts it once, and the events inside are staged once each.
#[test]
fn a_midi_event_past_the_block_is_counted_once_and_staged_by_no_piece() {
    let notes = [
        (at(5), midi::note_on(MidiChannel::FIRST, 60, 0x8000)),
        (at(40), midi::note_on(MidiChannel::FIRST, 61, 0x8000)),
        (at(64), midi::note_on(MidiChannel::FIRST, 62, 0x8000)),
    ];
    let mut stager = Stager::default();
    let pieces = staged_by_the_pieces_of_a_64_frame_block(&mut stager, &midi_only(&notes));
    assert_eq!(pieces[0], [(5, ("on", 60))]);
    assert_eq!(pieces[1], [(8, ("on", 61))]);
    assert_eq!(stager.groups_dropped(), 1);
}

/// **A note expression at a negative frame is counted, never staged**, and an
/// expression past the block likewise: no piece holds a negative frame.
#[test]
fn a_negative_or_late_note_expression_is_counted_once_and_staged_by_no_piece() {
    let src = InputEvents {
        note_expressions: &[expr(-1, 1), expr(10, 2), expr(64, 3)],
        ..Default::default()
    };
    let mut stager = Stager::default();
    let pieces = staged_by_the_pieces_of_a_64_frame_block(&mut stager, &src);
    assert_eq!(pieces[0], [(10, ("expr", 2))]);
    assert!(pieces[1].is_empty());
    assert_eq!(stager.groups_dropped(), 2);
}

/// **A plugin with no event bus counts each event once**: the block counts
/// every event, and no piece counts again.
#[test]
fn a_busless_stager_counts_an_event_once_whatever_the_cut() {
    let src = InputEvents {
        note_expressions: &[expr(-1, 1), expr(10, 2), expr(40, 3), expr(64, 4)],
        ..Default::default()
    };
    let mut stager = Stager::without_buses();
    let pieces = staged_by_the_pieces_of_a_64_frame_block(&mut stager, &src);
    assert!(pieces.iter().all(Vec::is_empty));
    assert_eq!(stager.groups_dropped(), 4);
}

/// **A plugin with no event bus counts every event once per block, whether or
/// not the pieces after a failing one run**: piece 0's list is held by a plugin
/// thread, so it stages nothing and the block fails before piece 1; the block
/// has counted all four events, including the one piece 1 would have held.
#[test]
fn a_busless_stager_counts_the_unheld_once_when_a_piece_fails() {
    let src = InputEvents {
        note_expressions: &[expr(-1, 1), expr(10, 2), expr(40, 3), expr(64, 4)],
        ..Default::default()
    };
    let mut stager = Stager::without_buses();
    stager.count_unheld(&src, piece(0, 64));
    let list = EventList::input(tutti_fixtures::panic_tally());
    let _plugin_reading = list.hold_as_plugin();
    assert!(!stager.stage(&list, &src, piece(0, 32)));
    assert_eq!(stager.groups_dropped(), 4);
}
