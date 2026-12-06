use super::*;
use tutti_ump::{
    BlockDirection, FunctionBlockCount, FunctionBlocks, Midi1Port, Protocol, UmpVersion,
};

/// `MidiFunctionBlockDirection` as the service numbers it: M2-104's direction field, `0b01`
/// input, `0b10` output, `0b11` bidirectional.
const DIRECTION_INPUT: i32 = 1;
const DIRECTION_OUTPUT: i32 = 2;
const DIRECTION_BIDIRECTIONAL: i32 = 3;
/// `MidiFunctionBlockRepresentsMidi10Connection`: the MIDI 1.0 port field.
const MIDI1_UNRESTRICTED: i32 = 1;
const MIDI1_RESTRICTED: i32 = 2;
/// `MidiFunctionBlockUIHint`: the UI hint field's sender.
const UI_HINT_SENDER: i32 = 2;

fn info() -> PlatformInfo {
    PlatformInfo {
        midi1: false,
        midi2: false,
        rx_jr: false,
        tx_jr: false,
        static_blocks: false,
        block_count: 0,
        version_major: 0,
        version_minor: 0,
    }
}

fn block() -> PlatformBlock {
    PlatformBlock {
        number: 0,
        name: String::new(),
        active: true,
        direction: DIRECTION_BIDIRECTIONAL,
        ui_hint: UI_HINT_SENDER,
        midi1: 0,
        first_group: 0,
        groups: 1,
        ci_version: 0,
        max_sysex8_streams: 0,
    }
}

/// M2-104 §7.1.2: each flag of the service's endpoint info is the Endpoint Info
/// Notification's flag of the same name, and the version and count are its bytes.
#[test]
fn each_endpoint_info_flag_is_the_notifications_flag_of_its_name() {
    let read = endpoint_info(&PlatformInfo {
        midi1: true,
        midi2: false,
        rx_jr: true,
        tx_jr: false,
        static_blocks: true,
        block_count: 3,
        version_major: 1,
        version_minor: 1,
    });
    assert_eq!(
        read,
        EndpointInfoNotification {
            version: UmpVersion { major: 1, minor: 1 },
            static_function_blocks: true,
            function_blocks: FunctionBlocks::Count(FunctionBlockCount::saturating(3)),
            midi2: false,
            midi1: true,
            rx_jr: true,
            tx_jr: false,
        }
    );
    let other = endpoint_info(&PlatformInfo {
        midi2: true,
        tx_jr: true,
        ..info()
    });
    assert!(other.midi2 && other.tx_jr && !other.midi1 && !other.rx_jr);
}

/// M2-104 §7.1.2: a count of Function Blocks above 32 is more than the field holds, and
/// reads as the most it does, 32, as a count read from ALSA does.
/// Spec: m2-104/6.1.1#2
#[test]
fn a_block_count_above_32_saturates_to_32() {
    let read = endpoint_info(&PlatformInfo {
        block_count: 40,
        ..info()
    });
    assert_eq!(
        read.function_blocks,
        FunctionBlocks::Count(FunctionBlockCount::saturating(32))
    );
    assert_eq!(read.function_blocks.count().map(|c| c.get()), Some(32));
}

/// The service's `MidiProtocol` is `Midi1` = 1 and `Midi2` = 2; `Default` = 0, which it
/// reports until protocol negotiation has run, and any other number are no agreement, which
/// is neither protocol.
#[test]
fn only_midi1_and_midi2_are_an_agreed_protocol() {
    assert_eq!(
        [0, 1, 2, 3, -1].map(agreed_protocol),
        [
            None,
            Some(Protocol::Midi1),
            Some(Protocol::Midi2),
            None,
            None
        ]
    );
}

/// M2-104 §7.1.8: the service's direction and MIDI 1.0 port numbers are the spec's, and a
/// block's other fields and its name pass through, an empty name as none.
/// Spec: m2-104/6.1.1#3
#[test]
fn a_blocks_numbers_read_as_the_specs_values() {
    let read = function_block(&PlatformBlock {
        number: 9,
        name: "Keys".into(),
        active: false,
        direction: DIRECTION_OUTPUT,
        midi1: MIDI1_RESTRICTED,
        first_group: 5,
        groups: 1,
        ci_version: 2,
        max_sysex8_streams: 7,
        ..block()
    });
    assert_eq!(read.name.as_deref(), Some("Keys"));
    assert!(!read.info.active);
    assert_eq!(read.info.direction, BlockDirection::Output);
    assert_eq!(read.info.midi1, Midi1Port::Restricted);
    assert_eq!(read.info.ui_hint, UiHint::Sender);
    assert_eq!(read.info.id.value().map(|id| id.get()), Some(9));
    assert_eq!(read.info.first_group.value().map(|g| g.get()), Some(5));
    assert_eq!(read.info.max_sysex8_streams.get(), 7);
    let nameless = function_block(&PlatformBlock {
        direction: DIRECTION_INPUT,
        midi1: MIDI1_UNRESTRICTED,
        ..block()
    });
    assert_eq!(nameless.name, None);
    assert_eq!(nameless.info.direction, BlockDirection::Input);
    assert_eq!(nameless.info.midi1, Midi1Port::Unrestricted);
}

/// M2-104 §7.1.8: a direction of `0b00`, which the spec reserves, reads as the reserved
/// direction, and a number that is no byte reads as reserved too.
#[test]
fn a_reserved_direction_is_kept_as_read() {
    for direction in [0, -1, 300] {
        let read = function_block(&PlatformBlock {
            direction,
            ..block()
        });
        assert!(
            matches!(read.info.direction, BlockDirection::Reserved(_)),
            "{direction}: {:?}",
            read.info.direction
        );
    }
}

/// The UI hint is two bits: a service number above them reads as its low two bits.
#[test]
fn a_ui_hint_is_its_low_two_bits() {
    let read = |ui_hint| {
        function_block(&PlatformBlock { ui_hint, ..block() })
            .info
            .ui_hint
    };
    assert_eq!(
        [0, 1, 2, 3, 6].map(read),
        [
            UiHint::Unknown,
            UiHint::Receiver,
            UiHint::Sender,
            UiHint::Both,
            UiHint::Sender
        ]
    );
}
