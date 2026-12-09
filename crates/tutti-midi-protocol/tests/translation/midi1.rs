//! `ExtremeValues::translate` and `midi1`: a message at MIDI 1.0.
//!
//! The expected bytes are written out from M2-104 Appendix D and M2-115, or
//! follow from `Voice2::from` and the figures `to_midi1.rs` pins.

use tutti_fixtures::midi;
use tutti_midi_protocol::midi1;
use tutti_ump::{
    Address, Attribute, Bank, CCNumber, DeltaTicks, ExtremeValues, JrTicks, ManufacturerId,
    MdsChunkUmps, MdsIdentity, Message, MidiChannel, MidiGroup, MixedDataSet, NoMidi1Form,
    NoteNumber, NoteVelocity, PerNoteManagement, Pitch, RegisteredPerNoteController, Sysex7Packet,
    Sysex8StreamIds, SysexStatus, System, TicksPerQuarterNote, U4, U7, U14, Utility, Voice1,
    Voice2,
};
use tutti_ump::{BendValue, ControlValue};

fn address(channel: u8) -> Address {
    Address {
        group: MidiGroup::FIRST,
        channel: MidiChannel::of(channel),
    }
}

fn bytes(message: Message) -> Vec<Vec<u8>> {
    midi1(message).map(|b| b.as_slice().to_vec()).collect()
}

/// M2-104 section 7.4.2: a translated velocity that would be
/// zero is replaced by 1. Every
/// 16-bit velocity that downscales to 0, and 0 itself.
/// Spec: m2-104/7.4.2#1
#[test]
fn a_note_on_never_translates_to_velocity_zero() {
    for velocity in 0..=u16::MAX {
        let Ok(Voice1::NoteOn { velocity: got, .. }) =
            ExtremeValues::Scaled.translate(Voice2::NoteOn {
                note: NoteNumber::of(60),
                velocity: NoteVelocity::new(velocity),
                attribute: Attribute::None,
            })
        else {
            panic!("{velocity:#x}");
        };
        assert_eq!(
            u16::from(got.get()),
            (velocity >> 9).max(1),
            "{velocity:#x}"
        );
    }
}

/// A Note Off at velocity 0 is a Note Off at release velocity 0: the rule is
/// the Note On's.
#[test]
fn a_note_off_keeps_a_zero_velocity() {
    for (velocity, want) in [(0, 0), (0x01FF, 0), (0x0200, 1), (0xFFFF, 127)] {
        let off = ExtremeValues::Scaled.translate(Voice2::NoteOff {
            note: NoteNumber::of(60),
            velocity: NoteVelocity::new(velocity),
            attribute: Attribute::None,
        });
        assert_eq!(
            off,
            Ok(Voice1::NoteOff {
                note: NoteNumber::of(60),
                velocity: U7::of(want)
            }),
            "{velocity:#x}"
        );
    }
}

/// The attribute does not exist in MIDI 1.0: a note with one, reserved types
/// included, still sends its bytes.
#[test]
fn a_note_with_any_attribute_type_sends_bytes() {
    let attributes = [
        Attribute::None,
        Attribute::Manufacturer(0x1234),
        Attribute::Profile(7),
        Attribute::Pitch(Pitch::from_q7_9(0x3C00)),
        midi::reserved_attribute(4, 1),
        midi::reserved_attribute(255, 0xFFFF),
    ];
    for attribute in attributes {
        let on = Message::Midi2(
            address(2),
            Voice2::NoteOn {
                note: NoteNumber::of(60),
                velocity: NoteVelocity::new(0x8000),
                attribute,
            },
        );
        assert_eq!(bytes(on), [[0x92, 60, 64]], "{attribute:?}");
        let off = Message::Midi2(
            address(2),
            Voice2::NoteOff {
                note: NoteNumber::of(60),
                velocity: NoteVelocity::new(0x8000),
                attribute,
            },
        );
        assert_eq!(bytes(off), [[0x82, 60, 64]], "{attribute:?}");
    }
}

/// M2-104 Appendix D: a Program Change with a valid bank is Bank Select MSB
/// (CC 0), Bank Select LSB (CC 32), then the Program Change.
#[test]
fn a_bank_is_three_messages() {
    let banked = Message::Midi2(
        address(5),
        Voice2::ProgramChange {
            program: U7::of(9),
            bank: Some(Bank {
                msb: U7::of(3),
                lsb: U7::of(4),
            }),
        },
    );
    assert_eq!(
        bytes(banked),
        [vec![0xB5, 0, 3], vec![0xB5, 32, 4], vec![0xC5, 9]]
    );
    let plain = Message::Midi2(
        address(5),
        Voice2::ProgramChange {
            program: U7::of(9),
            bank: None,
        },
    );
    assert_eq!(bytes(plain), [[0xC5, 9]]);
}

/// MIDI 1.0 voice and System messages are their own bytes; a MIDI 2.0
/// controller, pressure and bend downscale to the top bits.
#[test]
fn the_other_messages_are_their_bytes() {
    let channel = MidiChannel::of(1);
    let cc = Voice1::ControlChange {
        controller: CCNumber::of(7),
        value: U7::of(100),
    };
    assert_eq!(
        bytes(Message::Midi1(address(1), cc)),
        [cc.bytes(channel).as_slice()]
    );
    assert_eq!(
        bytes(Message::System(
            MidiGroup::FIRST,
            System::SongPosition(U14::of(0x101))
        )),
        [[0xF2, 0x01, 0x02]]
    );
    assert_eq!(
        bytes(Message::Midi2(
            address(1),
            Voice2::ControlChange {
                controller: CCNumber::of(7),
                value: ControlValue::new(0x8000_0000)
            }
        )),
        [[0xB1, 7, 64]]
    );
    assert_eq!(
        bytes(Message::Midi2(
            address(1),
            Voice2::PitchBend(BendValue::new(0x8000_0000))
        )),
        [[0xE1, 0x00, 0x40]]
    );
    assert_eq!(
        bytes(Message::Midi2(
            address(1),
            Voice2::ChannelPressure(ControlValue::new(u32::MAX))
        )),
        [[0xD1, 127]]
    );
    assert_eq!(
        bytes(Message::Midi2(
            address(1),
            Voice2::PolyPressure {
                note: NoteNumber::of(60),
                value: ControlValue::new(0)
            }
        )),
        [[0xA1, 60, 0]]
    );
}

#[test]
fn messages_without_a_midi1_form_send_nothing() {
    let none = [
        Voice2::PerNotePitchBend {
            note: NoteNumber::of(60),
            value: BendValue::new(0x8000_0000),
        },
        Voice2::RegisteredPerNote {
            note: NoteNumber::of(60),
            controller: RegisteredPerNoteController::Volume,
            value: ControlValue::new(1),
        },
        Voice2::Registered {
            bank: U7::of(0),
            index: U7::of(0),
            value: ControlValue::new(0),
        },
        Voice2::PerNoteManagement {
            note: NoteNumber::of(60),
            management: PerNoteManagement::Detach,
        },
    ];
    for voice in none {
        assert!(ExtremeValues::Scaled.translate(voice).is_err(), "{voice:?}");
        assert!(
            bytes(Message::Midi2(address(0), voice)).is_empty(),
            "{voice:?}"
        );
    }
    let packet = Sysex7Packet::new(SysexStatus::Complete, &[1, 2]).unwrap();
    assert!(bytes(Message::Sysex7(MidiGroup::FIRST, packet)).is_empty());
}

/// Translating a MIDI 1.0 voice message to MIDI 2.0 and back returns it, for
/// every value on every channel, except the Note On at velocity 0 that
/// `Voice2::from` turns into a Note Off (Appendix D.3.1).
/// Spec: m2-104/d.1.1#2, m2-104/d.1.2#1
#[test]
fn to_midi1_returns_what_to_midi2_was_given() {
    for d1 in 0..128u8 {
        for d2 in 0..128u8 {
            let (note, v) = (NoteNumber::of(d1), U7::of(d2));
            let voices = [
                Voice1::NoteOff { note, velocity: v },
                Voice1::PolyPressure { note, pressure: v },
                Voice1::ControlChange {
                    controller: CCNumber::of(d1),
                    value: v,
                },
                Voice1::ProgramChange(U7::of(d1)),
                Voice1::ChannelPressure(U7::of(d1)),
                Voice1::PitchBend(U14::of(u16::from(d1) << 7 | u16::from(d2))),
            ];
            for voice in voices {
                assert_eq!(
                    ExtremeValues::Scaled.translate(Voice2::from(voice)),
                    Ok(voice),
                    "{voice:?}"
                );
            }
            let on = Voice1::NoteOn { note, velocity: v };
            let want = if d2 == 0 {
                Voice1::NoteOff {
                    note,
                    velocity: U7::of(64),
                }
            } else {
                on
            };
            assert_eq!(
                ExtremeValues::Scaled.translate(Voice2::from(on)),
                Ok(want),
                "{on:?}"
            );
        }
    }
}

/// M2-104 Appendix D.2.8: per-note controllers, registered and assignable
/// controllers and per-note management have no single MIDI 1.0 message, and
/// the refusal says which of them it was.
#[test]
fn a_refusal_names_why_there_is_no_midi1_message() {
    let note = NoteNumber::of(60);
    assert_eq!(
        ExtremeValues::Scaled.translate(Voice2::PerNotePitchBend {
            note,
            value: BendValue::new(0)
        }),
        Err(NoMidi1Form::PerNote)
    );
    assert_eq!(
        ExtremeValues::Scaled.translate(Voice2::Registered {
            bank: U7::of(0),
            index: U7::of(0),
            value: ControlValue::new(0)
        }),
        Err(NoMidi1Form::Parameter)
    );
    assert_eq!(
        ExtremeValues::Scaled.translate(Voice2::PerNoteManagement {
            note,
            management: PerNoteManagement::Detach
        }),
        Err(NoMidi1Form::PerNoteManagement)
    );
}

/// `Message::to_midi1` is `ExtremeValues::translate` on the voice with the Group and Channel kept
/// (M2-104 Appendix D.2): a MIDI 2.0 Note On on Group 2, Channel 5 is the MIDI
/// 1.0 Note On there, and a message that is not MIDI 2.0 channel voice is as
/// it came.
#[test]
fn to_midi1_keeps_the_address() {
    let to = Address::new(MidiGroup::of(2), MidiChannel::of(5));
    let note = NoteNumber::of(60);
    let on2 = Message::Midi2(to, Voice2::note_on(note, NoteVelocity::from(U7::of(100))));
    assert_eq!(
        on2.to_midi1(),
        Ok(Message::midi1(to, Voice1::note_on(note, U7::of(100))))
    );
    let clock = Message::System(MidiGroup::of(2), System::TimingClock);
    assert_eq!(clock.to_midi1(), Ok(clock));
    let already = Message::midi1(to, Voice1::note_on(note, U7::of(9)));
    assert_eq!(already.to_midi1(), Ok(already));
}

/// A message MIDI 1.0 has no single message for is refused with the reason
/// `ExtremeValues::translate` gives, not dropped: a Per-Note Pitch Bend (D.2.8).
#[test]
fn to_midi1_refuses_what_try_from_refuses() {
    let bend = Message::Midi2(
        address(0),
        Voice2::PerNotePitchBend {
            note: NoteNumber::of(60),
            value: BendValue::CENTER,
        },
    );
    assert_eq!(bend.to_midi1(), Err(NoMidi1Form::PerNote));
}

/// **SysEx 8, Mixed Data Set and Utility messages have no MIDI 1.0 bytes.**
/// M2-104 Appendix D.2.9: outside the UMP Format these messages are not used
/// with MIDI 1.0, so the byte stream an output writes holds none of them: every
/// packet of a SysEx 8 message, of a Mixed Data Set of several chunks, and each
/// Utility message is nothing.
/// Spec: m2-104/d.2.9#1
#[test]
fn sysex8_mixed_data_and_utility_have_no_midi1_bytes() {
    let g = MidiGroup::FIRST;
    let ids = Sysex8StreamIds::undiscovered();
    let sysex8: Vec<_> = ids.open().unwrap().packets(g, &[0x80; 30]).collect();
    assert!(sysex8.len() > 1, "a message of several packets");
    let data = [0xAAu8; 40];
    let set = MixedDataSet {
        group: g,
        mds_id: U4::of(1),
        identity: MdsIdentity {
            manufacturer: ManufacturerId::NON_COMMERCIAL,
            device: 0xFFFF,
            sub_id_1: 1,
            sub_id_2: 2,
        },
        data: &data,
    };
    let mixed: Vec<_> = set.packets(MdsChunkUmps::of(1)).unwrap().collect();
    assert!(mixed.len() > 2, "a set of several chunks");
    let utility = [
        Utility::Noop,
        Utility::JrClock(JrTicks::new(0x1234)),
        Utility::JrTimestamp(JrTicks::new(0x0100)),
        Utility::TicksPerQuarterNote(TicksPerQuarterNote::of(96)),
        Utility::DeltaClockstamp(DeltaTicks::masked(5)),
    ]
    .map(|u| tutti_ump::Ump::from(Message::Utility(u)));
    for packet in sysex8.into_iter().chain(mixed).chain(utility) {
        assert_eq!(midi1(packet).count(), 0, "{packet:?}");
    }
}
