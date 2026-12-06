//! What an endpoint declares, as the service's numbers: the Function Blocks and the
//! endpoint's info.

use tutti_ump::FunctionBlockInfo;

/// One Function Block an endpoint declares: its fields and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The block's fields, its number included.
    pub info: FunctionBlockInfo,
    /// Its name, if it has one.
    pub name: Option<String>,
}

/// One Function Block as the service's properties give it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlatformBlock {
    pub(crate) number: u8,
    /// Empty for a block with no name.
    pub(crate) name: String,
    pub(crate) active: bool,
    pub(crate) direction: i32,
    pub(crate) ui_hint: i32,
    pub(crate) midi1: i32,
    pub(crate) first_group: u8,
    pub(crate) groups: u8,
    /// `0` for no MIDI-CI.
    pub(crate) ci_version: u8,
    pub(crate) max_sysex8_streams: u8,
}

/// The endpoint's declared info as the service's properties give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlatformInfo {
    pub(crate) midi1: bool,
    pub(crate) midi2: bool,
    pub(crate) rx_jr: bool,
    pub(crate) tx_jr: bool,
    pub(crate) static_blocks: bool,
    pub(crate) block_count: u8,
    pub(crate) version_major: u8,
    pub(crate) version_minor: u8,
}
