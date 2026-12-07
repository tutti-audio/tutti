//! The byte-valued Machine Control enums: each writes the byte RP-013 gives and reads back
//! only the bytes it defines.

use tutti_midi_protocol::{
    JamReference, MmcDirection, MmcEventDirection, MmcSegmentPlace, MmcSign, MmcTimeCodeName,
};

/// **`from_wire` is the inverse of `wire` on the defined bytes and `None` elsewhere**: over
/// every byte, the enum reads exactly `defined` and writes each back unchanged.
fn assert_defined<T: Copy + std::fmt::Debug>(
    defined: &[u8],
    from_wire: fn(u8) -> Option<T>,
    wire: fn(T) -> u8,
) {
    for byte in 0..=u8::MAX {
        match from_wire(byte) {
            Some(value) => {
                assert!(
                    defined.contains(&byte),
                    "{byte:#04x} is undefined: {value:?}"
                );
                assert_eq!(wire(value), byte, "{value:?}");
            }
            None => assert!(!defined.contains(&byte), "{byte:#04x} is defined"),
        }
    }
}

/// RP-013 pp.8, 9, 11, 30, 36, 5, 68 and 44 to 47: the bytes each field defines.
#[test]
fn a_wire_enum_reads_exactly_the_bytes_the_spec_defines() {
    assert_defined(&[0, 1], MmcDirection::from_wire, MmcDirection::wire);
    assert_defined(&[0, 1], MmcSign::from_wire, MmcSign::wire);
    assert_defined(&[0, 1], MmcSegmentPlace::from_wire, MmcSegmentPlace::wire);
    assert_defined(
        &[0, 1, 2],
        MmcEventDirection::from_wire,
        MmcEventDirection::wire,
    );
    assert_defined(&[0, 1, 7], JamReference::from_wire, JamReference::wire);
    let names: Vec<u8> = (0x01..=0x0F).collect();
    assert_defined(&names, MmcTimeCodeName::from_wire, MmcTimeCodeName::wire);
}
