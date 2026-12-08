//! Information fields: what a MIDI Machine Control response carries and a WRITE
//! loads (RP-013 pp.44 to 74).

use tutti_derive::WireEnum;
use tutti_ump::U7;
use tutti_units::Ranged;

use crate::smpte::MtcRate;

use super::values::{
    MmcFragment, MmcName, MmcPosition, MmcSegmentBytes, MmcShortTimeCode, MmcSlot, MmcSpeed,
    MmcTimeCode, MmcTrackBitmap, MmcUserBits,
};
use super::{MmcCommands, MmcNames};

/// The time code fields of five bytes (names `01` to `0F`, RP-013 pp.44 to 47);
/// the short form of each is its name plus `20`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcTimeCodeName {
    /// `01`, read/write.
    #[wire(0x01)]
    SelectedTimeCode,
    /// `02`, read only.
    #[wire(0x02)]
    SelectedMasterCode,
    /// `03`, read/write.
    #[wire(0x03)]
    RequestedOffset,
    /// `04`, read only.
    #[wire(0x04)]
    ActualOffset,
    /// `05`, read only.
    #[wire(0x05)]
    LockDeviation,
    /// `06`, read/write.
    #[wire(0x06)]
    GeneratorTimeCode,
    /// `07`, read only.
    #[wire(0x07)]
    MidiTimeCodeInput,
    /// `08`: general purpose register 0, the locate point.
    #[wire(0x08)]
    Gp0,
    /// `09`: general purpose register 1.
    #[wire(0x09)]
    Gp1,
    /// `0A`: general purpose register 2.
    #[wire(0x0A)]
    Gp2,
    /// `0B`: general purpose register 3.
    #[wire(0x0B)]
    Gp3,
    /// `0C`: general purpose register 4.
    #[wire(0x0C)]
    Gp4,
    /// `0D`: general purpose register 5.
    #[wire(0x0D)]
    Gp5,
    /// `0E`: general purpose register 6.
    #[wire(0x0E)]
    Gp6,
    /// `0F`: general purpose register 7.
    #[wire(0x0F)]
    Gp7,
}

impl From<MmcTimeCodeName> for MmcName {
    fn from(name: MmcTimeCodeName) -> Self {
        MmcName::of(name.wire())
    }
}

/// Success of a motion state (`aaa` of the tally's status byte, RP-013 pp.56 and 57).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum McsSuccess {
    /// `000`: transition in progress.
    #[wire(0)]
    InTransition,
    /// `001`: completely stopped, motion achieved, resolved, ejected or step completed.
    #[wire(1)]
    Achieved,
    /// `010`: failure.
    #[wire(2)]
    Failure,
    /// `011`: motion deduced, not commanded (STOP, FAST FORWARD, REWIND, PLAY).
    #[wire(3)]
    Deduced,
    /// `100`: STEP in progress.
    #[wire(4)]
    StepInProgress,
    /// `101`: playing but not resolved.
    #[wire(5)]
    NotResolved,
}

/// Success of a motion process (`bbb` of the tally's status byte, RP-013 p.57).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum McpSuccess {
    /// `000`: actively locating, or chasing in play.
    #[wire(0)]
    Active,
    /// `001`: locate complete, or synchronized.
    #[wire(1)]
    Complete,
    /// `010`: failure.
    #[wire(2)]
    Failure,
    /// `100`: locating with DEFERRED PLAY pending, or chasing in non-play mode.
    #[wire(4)]
    DeferredPlayPending,
    /// `110`: locating with DEFERRED VARIABLE PLAY pending, or parked in a chase.
    #[wire(6)]
    DeferredVariablePlayPending,
}

/// The motion control state a tally names (RP-013 p.56).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MotionControlState {
    /// `01`.
    #[wire(0x01)]
    Stop,
    /// `02`.
    #[wire(0x02)]
    Play,
    /// `04`.
    #[wire(0x04)]
    FastForward,
    /// `05`.
    #[wire(0x05)]
    Rewind,
    /// `09`.
    #[wire(0x09)]
    Pause,
    /// `0A`.
    #[wire(0x0A)]
    Eject,
    /// `45`.
    #[wire(0x45)]
    VariablePlay,
    /// `46`.
    #[wire(0x46)]
    Search,
    /// `47`.
    #[wire(0x47)]
    Shuttle,
    /// `48`.
    #[wire(0x48)]
    Step,
}

/// The motion control process a tally names (RP-013 p.56).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MotionProcess {
    /// `0B`.
    #[wire(0x0B)]
    Chase,
    /// `44`.
    #[wire(0x44)]
    Locate,
    /// `7F`: no process is active.
    #[wire(0x7F)]
    None,
}

/// MOTION CONTROL TALLY (`48`, RP-013 pp.56 and 57).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MotionControlTally {
    /// The most recently activated state.
    pub state: MotionControlState,
    /// The most recently activated process.
    pub process: MotionProcess,
    /// How the state fared.
    pub state_success: McsSuccess,
    /// How the process fared.
    pub process_success: McpSuccess,
}

/// SELECTED TIME CODE SOURCE (`46`, RP-013 p.55).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcTimeCodeSource {
    /// `00`: longitudinal time code.
    #[wire(0x00)]
    Ltc,
    /// `01`: vertical interval time code.
    #[wire(0x01)]
    Vitc,
    /// `02`: the tape counter.
    #[wire(0x02)]
    TapeCounter,
    /// `04`: VITC or LTC, whichever is there.
    #[wire(0x04)]
    AutoVitcLtc,
    /// `7F`: as defined locally (write only).
    #[wire(0x7F)]
    Local,
}

/// STOP MODE (`4A`, RP-013 p.58).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcStopMode {
    /// `00`: no monitoring.
    #[wire(0x00)]
    Disabled,
    /// `01`: monitoring.
    #[wire(0x01)]
    Enabled,
    /// `7F`: as defined locally (write only).
    #[wire(0x7F)]
    Local,
}

/// FAST MODE (`4B`, RP-013 p.59).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcFastMode {
    /// `00`: maximum velocity, no monitoring.
    #[wire(0x00)]
    Unmonitored,
    /// `01`: the highest velocity that still monitors.
    #[wire(0x01)]
    Monitored,
    /// `7F`: as defined locally (write only).
    #[wire(0x7F)]
    Local,
}

/// RECORD MODE (`4C`, RP-013 p.60).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcRecordMode {
    /// `00`.
    #[wire(0x00)]
    Disabled,
    /// `01`: ATR record, VTR insert.
    #[wire(0x01)]
    Insert,
    /// `02`: ATR record, VTR assemble.
    #[wire(0x02)]
    Assemble,
    /// `04`.
    #[wire(0x04)]
    Rehearse,
    /// `05`: ATR record, VTR crash or full record.
    #[wire(0x05)]
    CrashRecord,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// The activity of RECORD STATUS (`aaaa`, RP-013 p.61).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcRecordActivity {
    /// `0`.
    #[wire(0)]
    None,
    /// `1`: ATR recording, VTR insert recording.
    #[wire(1)]
    Recording,
    /// `2`: VTR assemble recording.
    #[wire(2)]
    Assembling,
    /// `4`.
    #[wire(4)]
    Rehearsing,
    /// `5`: VTR crash or full record.
    #[wire(5)]
    CrashRecording,
    /// `6`.
    #[wire(6)]
    RecordPause,
}

/// RECORD STATUS (`4D`, RP-013 p.61).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcRecordStatus {
    /// What is recording or rehearsing.
    pub activity: MmcRecordActivity,
    /// `b`: local record inhibit.
    pub record_inhibited: bool,
    /// `c`: local rehearse inhibit.
    pub rehearse_inhibited: bool,
    /// `d`: no track is active (valid when the activity is not `None`).
    pub no_tracks_active: bool,
}

/// GLOBAL MONITOR (`50`, RP-013 p.62).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcGlobalMonitor {
    /// `00`: synchronous playback.
    #[wire(0x00)]
    PlaybackSynchronous,
    /// `01`: input, full.
    #[wire(0x01)]
    Input,
    /// `02`: repro playback.
    #[wire(0x02)]
    PlaybackRepro,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// RECORD MONITOR (`51`, RP-013 p.63).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcRecordMonitor {
    /// `00`.
    #[wire(0x00)]
    RecordOnly,
    /// `01`.
    #[wire(0x01)]
    RecordOrNonPlay,
    /// `02`.
    #[wire(0x02)]
    RecordOrRecordReady,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// PLAY SPEED REFERENCE (`55`, RP-013 p.65).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcPlaySpeedReference {
    /// `00`.
    #[wire(0x00)]
    Internal,
    /// `01`.
    #[wire(0x01)]
    External,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// LIFTER DEFEAT (`57`, RP-013 p.66).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcLifterDefeat {
    /// `00`: lifters work.
    #[wire(0x00)]
    NoDefeat,
    /// `01`: lifters defeated.
    #[wire(0x01)]
    Defeat,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// CONTROL DISABLE (`58`, RP-013 p.66).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcControlDisable {
    /// `00`: control enabled.
    #[wire(0x00)]
    Enable,
    /// `01`: transport control and synchronization commands ignored.
    #[wire(0x01)]
    Disable,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// RESOLVED PLAY MODE (`59`, RP-013 p.67).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcResolvedPlayMode {
    /// `00`.
    #[wire(0x00)]
    Normal,
    /// `01`.
    #[wire(0x01)]
    FreeResolve,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// CHASE MODE (`5A`, RP-013 p.67).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcChaseMode {
    /// `00`.
    #[wire(0x00)]
    AbsoluteStandard,
    /// `01`.
    #[wire(0x01)]
    AbsoluteResolve,
    /// `7F`: as selected locally (write only).
    #[wire(0x7F)]
    Local,
}

/// The action of GENERATOR COMMAND (`4A`, RP-013 p.31) and the command
/// GENERATOR COMMAND TALLY reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum GeneratorAction {
    /// `00`.
    #[wire(0x00)]
    Stop,
    /// `01`: run, frame locked as the set up says.
    #[wire(0x01)]
    Run,
    /// `02`: copy or jam the source time code.
    #[wire(0x02)]
    CopyJam,
}

/// The action of MIDI TIME CODE COMMAND (`4B`, RP-013 p.31) and the command
/// MIDI TIME CODE COMMAND TALLY reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MtcAction {
    /// `00`.
    #[wire(0x00)]
    Off,
    /// `02`: follow the time code the set up defines.
    #[wire(0x02)]
    Follow,
}

/// The success level of a generator or MIDI time code command
/// (RP-013 pp.68 and 69).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcCommandSuccess {
    /// `000`.
    #[wire(0)]
    InTransition,
    /// `001`.
    #[wire(1)]
    Successful,
    /// `010`.
    #[wire(2)]
    Failure,
}

/// GENERATOR COMMAND TALLY (`5B`, RP-013 p.68).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GeneratorTally {
    /// The most recent command.
    pub command: GeneratorAction,
    /// `c`: the external frame sync reference was lost.
    pub frame_sync_lost: bool,
    /// `b`: the source time code was lost during copy or jam.
    pub source_lost: bool,
    /// How the command fared.
    pub success: MmcCommandSuccess,
}

/// MIDI TIME CODE COMMAND TALLY (`5E`, RP-013 p.69).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MtcTally {
    /// The most recent command.
    pub command: MtcAction,
    /// How it fared.
    pub success: MmcCommandSuccess,
}

/// The frame sync reference for run mode (`nnn` of GENERATOR SET UP, RP-013 p.68).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum RunReference {
    /// `000`: internal crystal, standard.
    #[wire(0)]
    Standard,
    /// `001`: a locally defined external frame reference.
    #[wire(1)]
    External,
    /// `010`: internal crystal, drop A.
    #[wire(2)]
    DropA,
    /// `011`: internal crystal, drop B.
    #[wire(3)]
    DropB,
    /// `111`: as locally defined (write only).
    #[wire(7)]
    Local,
}

/// The frame sync reference for copy or jam (`yyy` of GENERATOR SET UP, RP-013 p.68).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum JamReference {
    /// `000`: the time code source's frame edges.
    #[wire(0)]
    SourceFrameEdges,
    /// `001`: a locally defined external frame reference.
    #[wire(1)]
    External,
    /// `111`: as locally defined (write only).
    #[wire(7)]
    Local,
}

/// The copy or jam mode of GENERATOR SET UP (RP-013 p.68).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum JamMode {
    /// `00`: stop when the source stops.
    #[wire(0)]
    StopWithSource,
    /// `01`: keep running when the source stops.
    #[wire(1)]
    FreeRun,
}

/// GENERATOR SET UP (`5C`, RP-013 p.68).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GeneratorSetUp {
    /// The reference for run mode.
    pub run: RunReference,
    /// The reference for copy or jam mode.
    pub jam: JamReference,
    /// The source of copy or jam: `01` selected time code, `02` selected
    /// master code, `7F` as defined locally.
    pub source: MmcName,
    /// What a vanished source does to the generator.
    pub mode: JamMode,
}

/// The flags of MIDI TIME CODE SET UP (`5F`, RP-013 p.70).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MtcFlags {
    /// `a`: keep transmitting while the source is stopped.
    pub send_while_stopped: bool,
    /// `b`: send full messages, not quarter frames, while stopped.
    pub full_messages_stopped: bool,
    /// `c`: keep transmitting while the source is fast.
    pub send_while_fast: bool,
    /// `d`: send full messages, not quarter frames, while fast.
    pub full_messages_fast: bool,
    /// `e`: transmit the user bits.
    pub send_user_bits: bool,
    /// `f`: do not transmit on the MMC response cable.
    pub mute_response_cable: bool,
}

/// MIDI TIME CODE SET UP (`5F`, RP-013 p.70).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MtcSetUp {
    /// The flags.
    pub flags: MtcFlags,
    /// The time code source: `01`, `02`, `06`, `07`, or `7F` as defined locally.
    pub source: MmcName,
}

/// VITC INSERT ENABLE (`63`, RP-013 p.72).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VitcInsert {
    /// `00` disable, `01` enable, `7F` as selected locally.
    pub control: U7,
    /// The first horizontal line, `7F` as selected locally.
    pub first_line: U7,
    /// The second, non-adjacent line, `7F` as selected locally.
    pub second_line: U7,
}

/// The flags of an event (RP-013 p.36): when it triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcEventFlags {
    /// Which direction of motion triggers it.
    pub direction: MmcEventDirection,
    /// `a`: trigger at any speed, as soon as the time is reached or passed.
    pub all_speeds: bool,
    /// `k`: keep the event after it triggers.
    pub keep: bool,
}

/// The direction modes of an event (`dd`, RP-013 p.36).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcEventDirection {
    /// `00`: forward only.
    #[wire(0)]
    Forward,
    /// `01`: reverse only.
    #[wire(1)]
    Reverse,
    /// `10`: either.
    #[wire(2)]
    Either,
}

/// EVENT RESPONSE (`61`, RP-013 p.71).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MmcEventResponse {
    /// `7F`: no event is set.
    Invalid,
    /// An event as defined.
    Event {
        /// Its name.
        event: MmcSlot,
        /// When it triggers.
        flags: MmcEventFlags,
        /// The time code stream it triggers against: `01`, `02`, `06` or `07`.
        trigger_source: MmcName,
        /// The trigger time.
        time: MmcPosition,
        /// The command it runs.
        command: MmcCommands,
    },
}

/// PROCEDURE RESPONSE (`60`, RP-013 p.71).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MmcProcedureResponse {
    /// `7F`: no procedure is set.
    Invalid,
    /// A procedure as assembled.
    Procedure {
        /// Its name.
        procedure: MmcSlot,
        /// Its commands.
        commands: MmcCommands,
    },
}

/// Where a segment sits in its string (RP-013 p.5): the `f` bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcSegmentPlace {
    /// `0`: a later segment.
    #[wire(0)]
    Later,
    /// `1`: the first segment.
    #[wire(1)]
    First,
}

/// The count of segments still to come in a string, `0` to `63`: six bits;
/// the last segment carries `0` (RP-013 pp.5, 40 and 73).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ranged)]
#[ranged(error = NotMmcSegmentCount, bits = 6)]
pub struct MmcSegmentCount(u8);

/// One segment of a longer command or response string (RP-013 pp.5, 40 and 73).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcSegment {
    place: MmcSegmentPlace,
    remaining: MmcSegmentCount,
    bytes: MmcSegmentBytes,
}

impl MmcSegment {
    /// The segment `bytes` at `place` in its string, with `remaining`
    /// segments still to come (the last is `0`).
    #[must_use]
    pub const fn new(
        place: MmcSegmentPlace,
        remaining: MmcSegmentCount,
        bytes: MmcSegmentBytes,
    ) -> Self {
        Self {
            place,
            remaining,
            bytes,
        }
    }

    /// Whether this is the first segment of its string.
    #[must_use]
    pub const fn place(&self) -> MmcSegmentPlace {
        self.place
    }

    /// The segments still to come; the last is `0`.
    #[must_use]
    pub const fn remaining(&self) -> MmcSegmentCount {
        self.remaining
    }

    /// This segment's bytes, which need not end on a message boundary.
    #[must_use]
    pub const fn bytes(&self) -> &MmcSegmentBytes {
        &self.bytes
    }
}

/// The error codes of COMMAND ERROR (RP-013 pp.52 and 53). `01` to `09` are
/// major errors, `20` to `26` immediate operational ones, `40` to `63` implementation
/// ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, WireEnum)]
pub enum MmcErrorKind {
    /// `01`: receive buffer overflow.
    #[wire(0x01)]
    ReceiveBufferOverflow,
    /// `02`: the Sysex ends or a status byte comes off a message boundary.
    #[wire(0x02)]
    CommandSysexLength,
    /// `03`: a command's count disagrees with the Sysex length.
    #[wire(0x03)]
    CommandCount,
    /// `04`: a field's count disagrees with the Sysex length during WRITE.
    #[wire(0x04)]
    FieldCountDuringWrite,
    /// `05`: a group named `7F`.
    #[wire(0x05)]
    IllegalGroupName,
    /// `06`: a procedure named `7F`.
    #[wire(0x06)]
    IllegalProcedureName,
    /// `07`: an event named `7F`.
    #[wire(0x07)]
    IllegalEventName,
    /// `08`: a name extended past the second level.
    #[wire(0x08)]
    IllegalNameExtension,
    /// `09`: segmentation error.
    #[wire(0x09)]
    Segmentation,
    /// `20`: UPDATE list overflow.
    #[wire(0x20)]
    UpdateListOverflow,
    /// `21`: GROUP buffer overflow.
    #[wire(0x21)]
    GroupBufferOverflow,
    /// `22`: undefined procedure.
    #[wire(0x22)]
    UndefinedProcedure,
    /// `23`: PROCEDURE buffer overflow.
    #[wire(0x23)]
    ProcedureBufferOverflow,
    /// `24`: undefined event.
    #[wire(0x24)]
    UndefinedEvent,
    /// `25`: EVENT buffer overflow.
    #[wire(0x25)]
    EventBufferOverflow,
    /// `26`: blank time code.
    #[wire(0x26)]
    BlankTimeCode,
    /// `40`: unsupported command.
    #[wire(0x40)]
    UnsupportedCommand,
    /// `41`: unrecognized sub-command.
    #[wire(0x41)]
    UnrecognizedSubCommand,
    /// `42`: unrecognized command data.
    #[wire(0x42)]
    UnrecognizedCommandData,
    /// `43`: unsupported information field name in command data.
    #[wire(0x43)]
    UnsupportedFieldInCommandData,
    /// `44`: unsupported information field name in a READ or UPDATE within a procedure.
    #[wire(0x44)]
    UnsupportedFieldInProcedure,
    /// `45`: event trigger source unavailable or unsupported.
    #[wire(0x45)]
    EventTriggerUnavailable,
    /// `46`: nested PROCEDURE assemble.
    #[wire(0x46)]
    NestedProcedureAssemble,
    /// `47`: recursive PROCEDURE execute.
    #[wire(0x47)]
    RecursiveProcedureExecute,
    /// `48`: nested EVENT define.
    #[wire(0x48)]
    NestedEventDefine,
    /// `49`: PROCEDURE assemble within EVENT define.
    #[wire(0x49)]
    ProcedureAssembleInEventDefine,
    /// `60`: a WRITE to an unsupported field.
    #[wire(0x60)]
    WriteToUnsupportedField,
    /// `61`: a WRITE to a read-only field.
    #[wire(0x61)]
    WriteToReadOnlyField,
    /// `62`: unrecognized field data during WRITE.
    #[wire(0x62)]
    UnrecognizedFieldData,
    /// `63`: unsupported field name in field data during WRITE.
    #[wire(0x63)]
    UnsupportedFieldInFieldData,
    /// `7F`: no errors since power up or MMC RESET.
    #[wire(0x7F)]
    NoErrors,
}

/// The error code of a COMMAND ERROR: one of the table, or a code of an
/// extension set, which the specification reserves and classes as the code's
/// final byte is (RP-013 p.52).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MmcErrorCode {
    /// A code of the table.
    Kind(MmcErrorKind),
    /// `00 nn` or `00 00 nn`.
    Extended(MmcName),
}

/// A COMMAND ERROR's flags (RP-013 p.51).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcErrorFlags {
    /// `a`: error halt in effect.
    pub halted: bool,
    /// `b`: an error was found pre-checking a procedure assembly.
    pub procedure_error: bool,
    /// `c`: an error was found pre-checking an event definition.
    pub event_error: bool,
    /// `e`: sent unsolicited, not in answer to a READ.
    pub unsolicited: bool,
    /// `f`: sent before since the most recent error was recorded.
    pub sent_before: bool,
}

/// The command a COMMAND ERROR names: where in it the error lay, and as much of
/// it as fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcErrorCommand {
    /// The offset of the offending byte in the command string, `7F` if unknown.
    pub offset: U7,
    /// The command, possibly truncated.
    pub command: MmcFragment,
}

/// COMMAND ERROR (`43`, RP-013 pp.51 to 53).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcErrorReport {
    /// The flags.
    pub flags: MmcErrorFlags,
    /// The COMMAND ERROR LEVEL in force.
    pub level: U7,
    /// The error code.
    pub error: MmcErrorCode,
    /// The command at fault, `None` for the errors that name none.
    pub command: Option<MmcErrorCommand>,
}

/// A bitmap of the commands or fields a device supports (RP-013 p.48): a bit
/// a name, seven to a byte (the last byte of each run of 32 holds four), with
/// the extension sets after the base set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcSupportBitmap(MmcFragment);

impl MmcSupportBitmap {
    /// The bitmap of wire bytes, or `None` for a byte over 127 or more than
    /// [`MmcFragment::MAX`] bytes.
    #[must_use]
    pub fn from_bytes(wire: &[u8]) -> Option<Self> {
        MmcFragment::new(wire).map(Self)
    }

    /// The wire bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// The number of wire bytes.
    pub(super) const fn len(&self) -> u8 {
        self.0.len()
    }

    /// Whether `name` is supported: its bit is set. Names past the bytes sent
    /// are unsupported.
    #[must_use]
    pub fn supports(&self, name: MmcName) -> bool {
        let set = match name.extension() {
            super::values::MmcExtension::Base => 0,
            super::values::MmcExtension::First => 20,
            super::values::MmcExtension::Second => 40,
        };
        // Each run of 32 codes is five bytes: four of seven bits and one of four.
        let code = usize::from(name.code().get());
        let (run, within) = (code / 32, code % 32);
        self.as_bytes()
            .get(set + run * 5 + within / 7)
            .is_some_and(|b| b >> (within % 7) & 1 != 0)
    }
}

/// SIGNATURE (`40`, RP-013 pp.48 and 49).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcSignature {
    /// The MMC version, integer part.
    pub major: U7,
    /// The MMC version, fractional part in hundredths.
    pub minor: U7,
    /// The commands supported.
    pub commands: MmcSupportBitmap,
    /// The responses and information fields supported.
    pub fields: MmcSupportBitmap,
}

/// A field the specification leaves undefined, whose length its name gives
/// (RP-013 p.6): a response is skipped without knowing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MmcOtherField {
    /// Its name.
    pub name: MmcName,
    /// Its data, without the count byte.
    pub data: MmcFragment,
}

/// An information field: one response of a Machine Control Response message,
/// or one field a WRITE loads (RP-013 pp.44 to 74).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MmcInfoField {
    /// A time code field (`01` to `0F`).
    TimeCode(MmcTimeCodeName, MmcTimeCode),
    /// The short form of a time code field (`21` to `2F`).
    ShortTimeCode(MmcTimeCodeName, MmcShortTimeCode),
    /// SIGNATURE (`40`).
    Signature(MmcSignature),
    /// UPDATE RATE (`41`): the minimum interval between updates in frames.
    UpdateRate(U7),
    /// RESPONSE ERROR (`42`): the fields that were asked for and are not there.
    ResponseError(MmcNames),
    /// COMMAND ERROR (`43`).
    CommandError(MmcErrorReport),
    /// COMMAND ERROR LEVEL (`44`): `00` all disabled, `7F` all enabled.
    CommandErrorLevel(U7),
    /// TIME STANDARD (`45`).
    TimeStandard(MtcRate),
    /// SELECTED TIME CODE SOURCE (`46`).
    TimeCodeSource(MmcTimeCodeSource),
    /// SELECTED TIME CODE USERBITS (`47`).
    TimeCodeUserBits(MmcUserBits),
    /// MOTION CONTROL TALLY (`48`).
    MotionControlTally(MotionControlTally),
    /// VELOCITY TALLY (`49`).
    VelocityTally(MmcSpeed),
    /// STOP MODE (`4A`).
    StopMode(MmcStopMode),
    /// FAST MODE (`4B`).
    FastMode(MmcFastMode),
    /// RECORD MODE (`4C`).
    RecordMode(MmcRecordMode),
    /// RECORD STATUS (`4D`).
    RecordStatus(MmcRecordStatus),
    /// TRACK RECORD STATUS (`4E`).
    TrackRecordStatus(MmcTrackBitmap),
    /// TRACK RECORD READY (`4F`).
    TrackRecordReady(MmcTrackBitmap),
    /// GLOBAL MONITOR (`50`).
    GlobalMonitor(MmcGlobalMonitor),
    /// RECORD MONITOR (`51`).
    RecordMonitor(MmcRecordMonitor),
    /// TRACK SYNC MONITOR (`52`).
    TrackSyncMonitor(MmcTrackBitmap),
    /// TRACK INPUT MONITOR (`53`).
    TrackInputMonitor(MmcTrackBitmap),
    /// STEP LENGTH (`54`): hundredths of a frame.
    StepLength(U7),
    /// PLAY SPEED REFERENCE (`55`).
    PlaySpeedReference(MmcPlaySpeedReference),
    /// FIXED SPEED (`56`): `3F` next lower, `40` medium, `41` next higher,
    /// `7F` as selected locally.
    FixedSpeed(U7),
    /// LIFTER DEFEAT (`57`).
    LifterDefeat(MmcLifterDefeat),
    /// CONTROL DISABLE (`58`).
    ControlDisable(MmcControlDisable),
    /// RESOLVED PLAY MODE (`59`).
    ResolvedPlayMode(MmcResolvedPlayMode),
    /// CHASE MODE (`5A`).
    ChaseMode(MmcChaseMode),
    /// GENERATOR COMMAND TALLY (`5B`).
    GeneratorCommandTally(GeneratorTally),
    /// GENERATOR SET UP (`5C`).
    GeneratorSetUp(GeneratorSetUp),
    /// GENERATOR USERBITS (`5D`).
    GeneratorUserBits(MmcUserBits),
    /// MIDI TIME CODE COMMAND TALLY (`5E`).
    MtcCommandTally(MtcTally),
    /// MIDI TIME CODE SET UP (`5F`).
    MtcSetUp(MtcSetUp),
    /// PROCEDURE RESPONSE (`60`).
    ProcedureResponse(MmcProcedureResponse),
    /// EVENT RESPONSE (`61`).
    EventResponse(MmcEventResponse),
    /// TRACK MUTE (`62`).
    TrackMute(MmcTrackBitmap),
    /// VITC INSERT ENABLE (`63`).
    VitcInsertEnable(VitcInsert),
    /// RESPONSE SEGMENT (`64`).
    ResponseSegment(MmcSegment),
    /// FAILURE (`65`): ASCII text for the controller's display.
    Failure(MmcFragment),
    /// WAIT (`7C`): hold transmissions.
    Wait,
    /// RESUME (`7F`): transmit again.
    Resume,
    /// A field the specification leaves undefined, skipped by its length.
    Other(MmcOtherField),
}
