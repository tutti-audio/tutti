//! The numbers of a Function Block Info (M2-104 §7.1.8) and the reserved field that refuses them.

use tutti_ump::{
    BlockNumbers, FunctionBlockInfo, OsFunctionBlock, ReservedBlockField, Sysex8StreamCount,
    UiHint, read_function_block,
};

/// A block with every field defined: block 5, output, restricted MIDI 1.0 port, Groups 3 to 6.
fn os_block() -> OsFunctionBlock {
    OsFunctionBlock {
        active: true,
        id: 5,
        direction: 2,
        ui_hint: UiHint::Both,
        midi1: 2,
        first_group: 3,
        groups_spanned: 4,
        midi_ci_version: 0,
        max_sysex8_streams: Sysex8StreamCount::new(0),
    }
}

fn numbers(block: OsFunctionBlock) -> Result<BlockNumbers, ReservedBlockField> {
    BlockNumbers::try_from(&read_function_block(block))
}

fn reserved(edit: impl FnOnce(&mut OsFunctionBlock)) -> ReservedBlockField {
    let mut block = os_block();
    edit(&mut block);
    numbers(block).unwrap_err()
}

/// A block of defined fields reads as the spec's numbers: the direction `2` is output and the
/// MIDI 1.0 port `2` restricted.
#[test]
fn a_defined_block_reads_as_the_spec_numbers() {
    assert_eq!(
        numbers(os_block()),
        Ok(BlockNumbers {
            id: 5,
            direction: 2,
            midi1: 2,
            first_group: 3,
            groups_spanned: 4,
        })
    );
}

/// A block number above 31 is reserved.
#[test]
fn a_block_number_above_31_is_reserved() {
    assert_eq!(reserved(|b| b.id = 32), ReservedBlockField::BlockNumber);
}

/// The direction `0b00` is reserved.
#[test]
fn the_direction_0b00_is_reserved() {
    assert_eq!(reserved(|b| b.direction = 0), ReservedBlockField::Direction);
}

/// The MIDI 1.0 port status `0b11` is reserved.
#[test]
fn the_midi1_port_status_0b11_is_reserved() {
    assert_eq!(reserved(|b| b.midi1 = 3), ReservedBlockField::Midi1Port);
}

/// A first Group above 15 is reserved.
#[test]
fn a_first_group_above_15_is_reserved() {
    assert_eq!(
        reserved(|b| b.first_group = 16),
        ReservedBlockField::FirstGroup
    );
}

/// A span of no Groups, or of more than 16, is reserved.
#[test]
fn a_group_span_outside_1_to_16_is_reserved() {
    assert_eq!(
        reserved(|b| b.groups_spanned = 0),
        ReservedBlockField::GroupsSpanned
    );
    assert_eq!(
        reserved(|b| b.groups_spanned = 17),
        ReservedBlockField::GroupsSpanned
    );
}

/// With several reserved fields the refusal names the first of block number, direction, MIDI 1.0
/// port, first Group, Groups spanned.
#[test]
fn the_first_reserved_field_in_the_spec_order_is_named() {
    assert_eq!(
        reserved(|b| {
            b.groups_spanned = 0;
            b.first_group = 16;
            b.midi1 = 3;
            b.direction = 0;
        }),
        ReservedBlockField::Direction
    );
    assert_eq!(
        reserved(|b| {
            b.groups_spanned = 0;
            b.first_group = 16;
        }),
        ReservedBlockField::FirstGroup
    );
    assert_eq!(
        reserved(|b| {
            b.groups_spanned = 0;
            b.id = 40;
        }),
        ReservedBlockField::BlockNumber
    );
}

/// The refusal reads as the field's name in the spec's words.
#[test]
fn a_refusal_displays_the_spec_field_name() {
    let texts = [
        ReservedBlockField::BlockNumber,
        ReservedBlockField::Direction,
        ReservedBlockField::Midi1Port,
        ReservedBlockField::FirstGroup,
        ReservedBlockField::GroupsSpanned,
    ]
    .map(|field| field.to_string());
    assert_eq!(
        texts,
        [
            "block number",
            "direction",
            "MIDI 1.0 port status",
            "first Group",
            "Groups spanned"
        ]
    );
    let _: fn(&FunctionBlockInfo) -> Result<BlockNumbers, ReservedBlockField> = |i| i.try_into();
}
