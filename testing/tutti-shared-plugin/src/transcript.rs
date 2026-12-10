//! The shared plugin's state blob, read: the format of its transcript, owned
//! here with the plugin that writes it (`core`, "State"), so every reader (the
//! host contract, the session's instrument contract) parses one definition.
//!
//! The plugin is configured and observed through its state, the one channel
//! every format and every process boundary has: nothing here depends on an
//! environment variable or a symbol of the plugin image.

/// The close record's byte when the plugin closed on the thread that created it.
pub const CLOSED_ON_CREATOR: u8 = b'1';
/// The close record's byte when the plugin closed on another thread.
pub const CLOSED_OFF_CREATOR: u8 = b'0';

/// The file a plugin told to record its close (`core`, "Faults") writes, named
/// by the process so a plugin and the host in one process agree on it without
/// being told.
#[must_use]
pub fn close_record_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("tutti-shared-plugin-close-{}", std::process::id()))
}

/// The blob's first four bytes.
pub const MAGIC: [u8; 4] = *b"TSP1";

/// What kind of event the host sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A parameter value.
    Param,
    /// A note on.
    NoteOn,
    /// A note off.
    NoteOff,
    /// A control change: its controller number is the `id`, its value the
    /// `value`. Recorded, never acted on.
    Control,
    /// A VST3 data event (`kMidiSysEx`): the `id` is its first byte, the
    /// `value` its size in bytes. Recorded, never acted on.
    Data,
    /// A VST3 process call whose `inputParameterChanges` was null (offset 0).
    NullParams,
    /// A VST3 process call with `numSamples == 0`, a parameter flush (offset 0).
    Flush,
    /// A key press the host forwarded to the editor: the `id` is the character in the
    /// low 16 bits and the virtual key in the high 16, the `value` the modifier bits.
    KeyDown,
    /// A key release, recorded as [`Kind::KeyDown`] is.
    KeyUp,
    /// An AU ramped parameter event: the `offset` is its start offset in the
    /// block (negative when it began in an earlier one), the `value` its start
    /// value, and [`Logged::ramp`] the rest.
    Ramp,
    /// An AU mapping the host added to the unit's table: the `id` is its
    /// parameter, the `value` its `status << 8 | data1`.
    Mapped,
    /// An AU mapping the host removed from the unit's table, recorded as
    /// [`Kind::Mapped`] is.
    Unmapped,
    /// VST3 `beginEditFromHost`: the `id` is the parameter.
    HostBegin,
    /// A `setParamNormalized` of the helper parameter: the `id` and the `value`.
    HostValue,
    /// VST3 `endEditFromHost`.
    HostEnd,
}

/// The part of a ramped parameter event beyond a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    /// Frames the ramp lasts.
    pub duration: u32,
    /// The value it ends on, in the parameter's plain units.
    pub end: f64,
}

/// An event as the plugin received it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Logged {
    /// What it was.
    pub kind: Kind,
    /// Its sample offset in the block; for a ramp the start offset, whose
    /// two's-complement bits read as `i32` when the ramp began before the block.
    pub offset: u32,
    /// The parameter id or the key.
    pub id: u32,
    /// The parameter value (0 for a note); a ramp's start value.
    pub value: f64,
    /// A ramp's duration and end value; `None` for every other kind.
    pub ramp: Option<Ramp>,
}

/// A transport as the plugin received it, before it read anything from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Told {
    /// The process call it came with, counted from 0 since the activation.
    pub call: u32,
    /// Its sample offset in that block.
    pub offset: u32,
    /// Rolling.
    pub playing: bool,
    /// Capturing.
    pub recording: bool,
    /// The loop is on.
    pub cycle: bool,
    /// The host marked `tempo` valid.
    pub tempo_valid: bool,
    /// The host marked `beat` valid.
    pub beat_valid: bool,
    /// Beats per minute, as written.
    pub tempo: f64,
    /// Quarter notes from the timeline's start, as written.
    pub beat: f64,
}

/// What the plugin recorded of what the host sent, read from its state.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    /// The mode index.
    pub mode: u32,
    /// The `level` and `aux` parameters, as the plugin holds them.
    pub level: f64,
    /// See `level`.
    pub aux: f64,
    /// Blocks processed since the last activation.
    pub calls: u64,
    /// Frames processed since the last activation.
    pub frames: u64,
    /// Frame counts of the last blocks, oldest first.
    pub blocks: Vec<u32>,
    /// Activations.
    pub prepares: u32,
    /// The rate it was last activated at.
    pub rate: f64,
    /// The block size it was last activated with.
    pub max_block: u32,
    /// Events in arrival order.
    pub events: Vec<Logged>,
    /// The host sent more than the plugin keeps, so the lists above are
    /// incomplete.
    pub overflow: bool,
    /// The first transports the host sent since the activation, in arrival
    /// order.
    pub transports: Vec<Told>,
    /// How many it sent: more than `transports` holds when the plugin kept
    /// only the first.
    pub transports_sent: u32,
    /// How many times the host told the plugin its automation state: the
    /// plugin's whole life, not one activation's.
    pub automation_sent: u32,
    /// The last raw automation state it was told, in the format's own number
    /// (0 before any).
    pub automation_last: u32,
    /// The pulls of the host's input the plugin made in the last block, in
    /// order, as the host answered them (empty for a shell that records none).
    pub pulls: Vec<Pulled>,
    ports: Option<PortsSeen>,
    pool: Option<PoolSeen>,
}

/// What the plugin recorded of its thread-pool requests, as the host answered
/// them, over the plugin's whole life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolSeen {
    /// Requests the host refused.
    pub refused: u32,
    /// Requests the host accepted.
    pub accepted: u32,
    /// `exec` calls the host made.
    pub exec_calls: u32,
    /// Tasks the plugin ran itself.
    pub ran_itself: u32,
}

/// One pull of the host's input, as the host answered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pulled {
    /// The input bus the plugin pulled.
    pub bus: u32,
    /// The block frame the pull began at.
    pub frame: u32,
    /// The frames the plugin asked for.
    pub frames: u32,
    /// The flags word the host returned.
    pub flags: u32,
    /// How many frames of the answer are not zero.
    pub nonzero: u32,
}

/// What the plugin recorded of its first input port in the last block, as the
/// host sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortsSeen {
    /// The port's constant mask: bit `c` set flags channel `c`.
    pub constant_mask: u64,
    /// Bit `c` is set when input channel `c` is the output channel's buffer.
    pub aliased: u64,
}

/// A reader over the blob.
struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let (head, rest) = self
            .0
            .split_first_chunk::<N>()
            .expect("the blob is complete");
        self.0 = rest;
        *head
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take())
    }
    fn f64(&mut self) -> f64 {
        f64::from_bits(self.u64())
    }
}

/// Transports the plugin keeps per activation.
const LOG_TRANSPORTS: u32 = 16;

/// Where the plugin's bytes start inside a state the host saved verbatim.
fn blob_at(state: &[u8]) -> usize {
    state
        .windows(MAGIC.len())
        .position(|w| w == MAGIC)
        .expect("the state holds the plugin's blob")
}

/// The plugin's blob, found in a state the host stores verbatim: what
/// `Format::extract_blob` does by default.
#[must_use]
pub fn find_blob(state: &[u8]) -> Vec<u8> {
    state[blob_at(state)..].to_vec()
}

/// `state` with the plugin's blob replaced by `blob` (the same length, found
/// as [`find_blob`] does): the default of
/// `Format::embed_blob`.
#[must_use]
pub fn replace_blob(state: &[u8], blob: &[u8]) -> Vec<u8> {
    let at = blob_at(state);
    let mut out = state.to_vec();
    out[at..at + blob.len()].copy_from_slice(blob);
    out
}

impl Transcript {
    /// Parses the plugin's blob (from its magic).
    ///
    /// # Panics
    ///
    /// When `blob` is not a complete blob of the plugin's.
    #[must_use]
    pub fn parse(blob: &[u8]) -> Self {
        let mut c = Cursor(blob);
        assert_eq!(
            c.take::<4>(),
            MAGIC,
            "the blob starts with the plugin's magic"
        );
        let mode = c.u32();
        let (level, aux) = (c.f64(), c.f64());
        let (calls, frames) = (c.u64(), c.u64());
        let prepares = c.u32();
        let rate = c.f64();
        let max_block = c.u32();
        let overflow = c.u32() != 0;
        let blocks = (0..c.u32()).map(|_| c.u32()).collect();
        let events = (0..c.u32())
            .map(|_| {
                let head = c.u64();
                let kind = match head >> 32 {
                    1 => Kind::Param,
                    2 => Kind::NoteOn,
                    3 => Kind::NoteOff,
                    4 => Kind::Control,
                    5 => Kind::Data,
                    6 => Kind::NullParams,
                    7 => Kind::Flush,
                    8 => Kind::KeyDown,
                    9 => Kind::KeyUp,
                    10 => Kind::Ramp,
                    11 => Kind::Mapped,
                    12 => Kind::Unmapped,
                    13 => Kind::HostBegin,
                    14 => Kind::HostValue,
                    15 => Kind::HostEnd,
                    other => panic!("the transcript holds event kind {other}"),
                };
                let id_word = c.u64();
                let value_word = c.u64();
                if kind == Kind::Ramp {
                    let (start, end) = (value_word as u32, (value_word >> 32) as u32);
                    return Logged {
                        kind,
                        offset: head as u32,
                        id: id_word as u32,
                        value: f64::from(f32::from_bits(start)),
                        ramp: Some(Ramp {
                            duration: (id_word >> 32) as u32,
                            end: f64::from(f32::from_bits(end)),
                        }),
                    };
                }
                Logged {
                    kind,
                    offset: head as u32,
                    id: id_word as u32,
                    value: f64::from_bits(value_word),
                    ramp: None,
                }
            })
            .collect();
        let transports_sent = c.u32();
        let transports = (0..transports_sent.min(LOG_TRANSPORTS))
            .map(|_| {
                let (call, offset, flags, _) = (c.u32(), c.u32(), c.u32(), c.u32());
                let bit = |b: u32| flags & b != 0;
                Told {
                    call,
                    offset,
                    playing: bit(1),
                    recording: bit(2),
                    cycle: bit(4),
                    tempo_valid: bit(8),
                    beat_valid: bit(16),
                    tempo: c.f64(),
                    beat: c.f64(),
                }
            })
            .collect();
        let (automation_sent, automation_last) = (c.u32(), c.u32());
        let ports = (c.0.len() >= 16).then(|| PortsSeen {
            constant_mask: c.u64(),
            aliased: c.u64(),
        });
        // A shell that records no pulls ends its blob before the log; one that does
        // writes the count, and a blob cut inside the log fails `take`.
        let pulls = if c.0.is_empty() {
            Vec::new()
        } else {
            (0..c.u32())
                .map(|_| Pulled {
                    bus: c.u32(),
                    frame: c.u32(),
                    frames: c.u32(),
                    flags: c.u32(),
                    nonzero: c.u32(),
                })
                .collect()
        };
        let pool = (!c.0.is_empty()).then(|| PoolSeen {
            refused: c.u32(),
            accepted: c.u32(),
            exec_calls: c.u32(),
            ran_itself: c.u32(),
        });
        Self {
            mode,
            level,
            aux,
            calls,
            frames,
            blocks,
            prepares,
            rate,
            max_block,
            events,
            overflow,
            transports,
            transports_sent,
            automation_sent,
            automation_last,
            pulls,
            ports,
            pool,
        }
    }

    /// What the host sent of the first input port in the last block.
    ///
    /// # Panics
    ///
    /// When the plugin records none (the C++ twin does not).
    #[must_use]
    pub fn ports(&self) -> PortsSeen {
        self.ports.expect("the plugin records its first input port")
    }

    /// What the plugin recorded of its thread-pool requests.
    ///
    /// # Panics
    ///
    /// When the plugin records none (the C++ twin does not).
    #[must_use]
    pub fn pool(&self) -> PoolSeen {
        self.pool
            .expect("the plugin records its thread-pool requests")
    }

    /// The transcript, refused when it is incomplete: a case that iterates a
    /// list the plugin truncated would otherwise pass on what is left.
    ///
    /// # Panics
    ///
    /// When the plugin's log overflowed.
    #[must_use]
    pub fn complete(self) -> Self {
        assert!(
            !self.overflow,
            "the plugin's log overflowed: the host sent more than it keeps"
        );
        self
    }

    /// The events of one kind, in arrival order.
    pub fn of(&self, kind: Kind) -> impl Iterator<Item = &Logged> {
        self.events.iter().filter(move |e| e.kind == kind)
    }
}
