//! Logging from the audio thread: [`RtRecord`], what a node writes through
//! [`Io::log`](crate::Io::log), and the [`LogSlots`] it lands in.
//!
//! The audio thread never calls a logger: a subscriber may allocate, lock or
//! write to a file. A node hands `Io::log` a fixed-size record; the host moves
//! the records a node call left in its [`LogSlots`] into a ring after the call
//! returns ([`LogSlots::drain`]), and a control-side reader formats and emits
//! them.
//!
//! A record is `Copy` and fixed-size: a [`RtLevel`], a [`RtTarget`], the call
//! site's `&'static str`, the node it came from (filled by the host, never
//! by the node), the frame, up to [`MAX_FIELDS`] named [`RtValue`]s, an inline
//! text of at most [`TEXT_CAPACITY`] bytes (a plugin's own line) and the
//! number of times the same record fired again in the same run. A record
//! carries no pointer a reader dereferences other than its `&'static str`s.
//!
//! One `LogSlots` holds four records. A call that finds the same site, level
//! and field values in a filled slot adds to its `repeats`; a record with text
//! never coalesces; a fifth distinct record in one node call is counted lost.
//! The level gate is one [`LogFilter`] (the most verbose level per target)
//! the slots hold for the block; a call below its target's level returns at
//! once.

use std::cell::Cell;

use bytemuck::{Pod, Zeroable};
use tutti_rt::AtomicWord;
use tutti_units::{Frame, Samples};

use crate::NodeKey;

/// Fields a record holds.
pub const MAX_FIELDS: usize = 3;

/// Bytes of text a record holds.
pub const TEXT_CAPACITY: usize = 96;

/// Records one node call can log before the rest are counted lost.
const SLOTS: usize = 4;

/// How loud a record is, from [`Error`](Self::Error) to [`Trace`](Self::Trace).
/// A later variant is more verbose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum RtLevel {
    /// Something failed.
    Error = 1,
    /// Something is wrong but the node carried on.
    Warn = 2,
    /// Something a reader of the log wants to know happened.
    Info = 3,
    /// Detail for a developer.
    Debug = 4,
    /// More detail than that.
    Trace = 5,
}

impl RtLevel {
    /// The level with this raw value, `None` for 0 or past `Trace`.
    const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Error),
            2 => Some(Self::Warn),
            3 => Some(Self::Info),
            4 => Some(Self::Debug),
            5 => Some(Self::Trace),
            _ => None,
        }
    }
}

/// Whose record it is: the graph's own nodes, or a hosted plugin's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RtTarget {
    /// A node of tutti's (`Io::log`).
    Rt,
    /// A plugin's line, through its node (`Io::log_plugin`, `Io::log_line`).
    Plugin,
}

/// A value a record carries.
#[derive(Clone, Copy, Debug)]
pub enum RtValue {
    /// A signed integer.
    I64(i64),
    /// An unsigned integer.
    U64(u64),
    /// A float, compared by its bits (so a NaN equals itself).
    F64(f64),
    /// A flag.
    Bool(bool),
}

impl PartialEq for RtValue {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::I64(a), Self::I64(b)) => a == b,
            (Self::U64(a), Self::U64(b)) => a == b,
            (Self::F64(a), Self::F64(b)) => a.to_bits() == b.to_bits(),
            (Self::Bool(a), Self::Bool(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for RtValue {}

macro_rules! value_from {
    ($($t:ty => $variant:ident as $wide:ty),* $(,)?) => {$(
        impl From<$t> for RtValue {
            fn from(v: $t) -> Self {
                Self::$variant(<$wide>::from(v))
            }
        }
    )*};
}

value_from! {
    i8 => I64 as i64, i16 => I64 as i64, i32 => I64 as i64, i64 => I64 as i64,
    u8 => U64 as u64, u16 => U64 as u64, u32 => U64 as u64, u64 => U64 as u64,
    f32 => F64 as f64, f64 => F64 as f64, bool => Bool as bool,
}

impl From<usize> for RtValue {
    fn from(v: usize) -> Self {
        Self::U64(v as u64)
    }
}

/// One line from the audio thread.
///
/// Built by [`Io::log`](crate::Io::log) (and its siblings) and read back by
/// `RtLogReaders`; a plugin's own line is built with [`line`](Self::line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtRecord {
    level: RtLevel,
    target: RtTarget,
    message: &'static str,
    source: NodeKey,
    /// The offset inside the block until the executor flushes the record,
    /// then the frame on the graph's clock.
    frame: Frame,
    fields: [(&'static str, RtValue); MAX_FIELDS],
    field_count: u8,
    text: [u8; TEXT_CAPACITY],
    text_len: u8,
    /// Whether it is a line (`RtRecord::line`), empty or not.
    line: bool,
    repeats: u32,
}

impl RtRecord {
    /// A record of `level` for `target`: the call site's `message` and up to
    /// [`MAX_FIELDS`] of `fields` (the rest are not kept).
    #[must_use]
    pub fn new(
        level: RtLevel,
        target: RtTarget,
        message: &'static str,
        fields: &[(&'static str, RtValue)],
    ) -> Self {
        let mut record = Self {
            level,
            target,
            message,
            source: NodeKey(0),
            frame: Frame::ZERO,
            fields: [("", RtValue::Bool(false)); MAX_FIELDS],
            field_count: 0,
            text: [0; TEXT_CAPACITY],
            text_len: 0,
            line: false,
            repeats: 0,
        };
        let kept = fields.len().min(MAX_FIELDS);
        record.fields[..kept].copy_from_slice(&fields[..kept]);
        record.field_count = kept as u8;
        record
    }

    /// A line of `text` for `target`, cut at the last character boundary
    /// within [`TEXT_CAPACITY`] bytes. A record with text never coalesces.
    #[must_use]
    pub fn line(level: RtLevel, target: RtTarget, text: &str) -> Self {
        let mut record = Self::new(level, target, "", &[]);
        let mut end = text.len().min(TEXT_CAPACITY);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        record.text[..end].copy_from_slice(&text.as_bytes()[..end]);
        record.text_len = end as u8;
        record.line = true;
        record
    }

    /// How loud it is.
    #[must_use]
    pub fn level(&self) -> RtLevel {
        self.level
    }

    /// Whose it is.
    #[must_use]
    pub fn target(&self) -> RtTarget {
        self.target
    }

    /// The call site's text; empty for a record with [`text`](Self::text).
    #[must_use]
    pub fn message(&self) -> &'static str {
        self.message
    }

    /// The node that logged it: set by the executor, never by the node.
    #[must_use]
    pub fn source(&self) -> NodeKey {
        self.source
    }

    /// Where it was logged on the graph's clock: the block's first frame
    /// plus the offset the call gave. Before the executor has flushed the
    /// record, the offset alone.
    #[must_use]
    pub fn frame(&self) -> Frame {
        self.frame
    }

    /// The named values, in call order.
    #[must_use]
    pub fn fields(&self) -> &[(&'static str, RtValue)] {
        &self.fields[..usize::from(self.field_count)]
    }

    /// The inline text of a plugin's line (empty for an empty line).
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        if !self.line {
            return None;
        }
        std::str::from_utf8(&self.text[..usize::from(self.text_len)]).ok()
    }

    /// How many more times the same record fired in the same run.
    #[must_use]
    pub fn repeats(&self) -> u32 {
        self.repeats
    }

    /// Whether a second call of the same record adds to this one's repeats.
    fn coalesces_with(&self, other: &Self) -> bool {
        !self.line
            && !other.line
            && std::ptr::eq(self.message, other.message)
            && self.level == other.level
            && self.target == other.target
            && self.fields() == other.fields()
    }
}

/// The most verbose level a target logs at, `None` for off: the control
/// side's view of what `tracing` would emit, stored where the executor loads
/// it once per block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct LogFilter {
    rt: u8,
    plugin: u8,
}

impl LogFilter {
    /// Nothing is logged.
    pub const OFF: Self = Self::new(None, None);

    /// Every record at or below `rt` for [`RtTarget::Rt`] and `plugin` for
    /// [`RtTarget::Plugin`].
    #[must_use]
    pub const fn new(rt: Option<RtLevel>, plugin: Option<RtLevel>) -> Self {
        Self {
            rt: match rt {
                Some(l) => l as u8,
                None => 0,
            },
            plugin: match plugin {
                Some(l) => l as u8,
                None => 0,
            },
        }
    }

    /// The most verbose level `target` logs at.
    #[must_use]
    pub const fn level(self, target: RtTarget) -> Option<RtLevel> {
        RtLevel::from_raw(match target {
            RtTarget::Rt => self.rt,
            RtTarget::Plugin => self.plugin,
        })
    }

    fn allows(self, target: RtTarget, level: RtLevel) -> bool {
        let max = match target {
            RtTarget::Rt => self.rt,
            RtTarget::Plugin => self.plugin,
        };
        (level as u8) <= max
    }
}

/// The `rt` level in the low byte of the word and the `plugin` level in the
/// next; a word past two bytes is no filter.
impl AtomicWord for LogFilter {
    fn to_word(self) -> u64 {
        u64::from(self.rt) | u64::from(self.plugin) << 8
    }

    fn from_word(word: u64) -> Option<Self> {
        let [rt, plugin, 0, 0, 0, 0, 0, 0] = word.to_le_bytes() else {
            return None;
        };
        Some(Self { rt, plugin })
    }
}

/// One participant's slots, filled by [`Io::log`](crate::Io::log) while a node
/// runs and emptied by [`drain`](Self::drain) after it. Not `Sync`: one
/// participant owns it.
#[derive(Debug)]
pub struct LogSlots {
    slots: [Cell<RtRecord>; SLOTS],
    len: Cell<u8>,
    /// Records past the fourth, since the last drain.
    lost: Cell<u32>,
    /// The block's filter, copied from the host's gate at its start.
    filter: Cell<LogFilter>,
}

impl Default for LogSlots {
    fn default() -> Self {
        Self::new()
    }
}

impl LogSlots {
    /// Empty slots under [`LogFilter::OFF`].
    #[must_use]
    pub fn new() -> Self {
        let blank = RtRecord::new(RtLevel::Error, RtTarget::Rt, "", &[]);
        Self {
            slots: std::array::from_fn(|_| Cell::new(blank)),
            len: Cell::new(0),
            lost: Cell::new(0),
            filter: Cell::new(LogFilter::OFF),
        }
    }

    /// Whether the block's filter lets a record of `level` for `target` in.
    #[inline]
    pub(crate) fn allows(&self, target: RtTarget, level: RtLevel) -> bool {
        self.filter.get().allows(target, level)
    }

    /// Takes `record` at `offset`: onto a slot it coalesces with, else the
    /// next free one, else counted lost. Below the filter, nothing.
    #[inline]
    pub(crate) fn push(&self, mut record: RtRecord, offset: u32) {
        if !self.allows(record.target, record.level) {
            return;
        }
        record.frame = Frame::new(u64::from(offset));
        let len = usize::from(self.len.get());
        for slot in &self.slots[..len] {
            let mut held = slot.get();
            if held.coalesces_with(&record) {
                held.repeats = held.repeats.saturating_add(1);
                slot.set(held);
                return;
            }
        }
        if len == SLOTS {
            self.lost.set(self.lost.get().saturating_add(1));
            return;
        }
        self.slots[len].set(record);
        self.len.set(len as u8 + 1);
    }

    /// Counts `n` records of `level` for `target` lost, as a push past the
    /// last slot is: records their node could not hand over. Below the
    /// filter, nothing.
    #[inline]
    pub(crate) fn lose(&self, target: RtTarget, level: RtLevel, n: u64) {
        if self.allows(target, level) {
            let n = u32::try_from(n).unwrap_or(u32::MAX);
            self.lost.set(self.lost.get().saturating_add(n));
        }
    }

    /// Whether a flush has anything to move.
    #[inline]
    fn is_idle(&self) -> bool {
        self.len.get() == 0 && self.lost.get() == 0
    }

    /// Hands each held record to `each`, as a record of `source` in the block
    /// that starts at `block`, clears the slots and returns how many records
    /// were counted lost since the last drain (a push past the fourth slot).
    #[inline]
    pub fn drain(&self, source: NodeKey, block: Frame, each: impl FnMut(RtRecord)) -> u64 {
        if self.is_idle() {
            return 0;
        }
        self.drain_filled(source, block, each)
    }

    #[inline(never)]
    fn drain_filled(&self, source: NodeKey, block: Frame, mut each: impl FnMut(RtRecord)) -> u64 {
        for slot in &self.slots[..usize::from(self.len.get())] {
            let mut record = slot.get();
            record.source = source;
            record.frame = block + Samples::new(record.frame.get() as usize);
            each(record);
        }
        self.len.set(0);
        u64::from(self.lost.replace(0))
    }

    /// Takes the block's filter.
    #[inline]
    pub fn begin_block(&self, filter: LogFilter) {
        self.filter.set(filter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(filter: LogFilter) -> LogSlots {
        let s = LogSlots::new();
        s.begin_block(filter);
        s
    }

    const ALL: LogFilter = LogFilter::new(Some(RtLevel::Trace), Some(RtLevel::Trace));

    fn rec(message: &'static str, v: i64) -> RtRecord {
        RtRecord::new(
            RtLevel::Warn,
            RtTarget::Rt,
            message,
            &[("channel", RtValue::I64(v))],
        )
    }

    #[test]
    fn a_line_is_cut_at_a_character_boundary_within_the_capacity() {
        // 95 ASCII bytes then a two-byte character straddling the 96-byte limit.
        let text = format!("{}é tail", "a".repeat(95));
        let r = RtRecord::line(RtLevel::Info, RtTarget::Plugin, &text);
        assert_eq!(r.text(), Some("a".repeat(95).as_str()));
    }

    #[test]
    fn a_line_within_the_capacity_is_kept_whole() {
        let r = RtRecord::line(RtLevel::Info, RtTarget::Plugin, "héllo");
        assert_eq!(r.text(), Some("héllo"));
    }

    #[test]
    fn a_float_field_equals_itself_by_bits_even_as_a_nan() {
        assert_eq!(RtValue::F64(f64::NAN), RtValue::F64(f64::NAN));
        assert_ne!(RtValue::F64(0.0), RtValue::F64(-0.0));
    }

    #[test]
    fn the_same_site_and_values_add_to_one_slots_repeats() {
        let s = slots(ALL);
        static SITE: &str = "non-finite sample";
        for _ in 0..3 {
            s.push(rec(SITE, 1), 7);
        }
        assert_eq!(s.len.get(), 1);
        assert_eq!(s.slots[0].get().repeats(), 2);
    }

    #[test]
    fn a_differing_field_value_takes_another_slot() {
        let s = slots(ALL);
        static SITE: &str = "non-finite sample";
        s.push(rec(SITE, 1), 0);
        s.push(rec(SITE, 2), 0);
        assert_eq!(s.len.get(), 2);
        assert_eq!(s.slots[1].get().repeats(), 0);
    }

    #[test]
    fn a_record_with_text_never_coalesces() {
        let s = slots(ALL);
        let line = RtRecord::line(RtLevel::Warn, RtTarget::Plugin, "same line");
        s.push(line, 0);
        s.push(line, 0);
        assert_eq!(s.len.get(), 2);
    }

    #[test]
    fn a_fifth_distinct_record_is_counted_lost_and_a_repeat_of_a_held_one_is_not() {
        let s = slots(ALL);
        static SITE: &str = "x";
        for v in 0..5 {
            s.push(rec(SITE, v), 0);
        }
        assert_eq!((s.len.get(), s.lost.get()), (4, 1));
        s.push(rec(SITE, 0), 0);
        assert_eq!((s.len.get(), s.lost.get()), (4, 1));
        assert_eq!(s.slots[0].get().repeats(), 1);
    }

    #[test]
    fn the_same_site_at_another_level_or_target_takes_another_slot() {
        static SITE: &str = "site";
        let s = slots(ALL);
        let at = |level, target| RtRecord::new(level, target, SITE, &[]);
        s.push(at(RtLevel::Warn, RtTarget::Rt), 0);
        s.push(at(RtLevel::Error, RtTarget::Rt), 0);
        s.push(at(RtLevel::Warn, RtTarget::Plugin), 0);
        assert_eq!(s.len.get(), 3);
    }

    #[test]
    fn equal_fields_at_another_message_address_take_another_slot() {
        // Two statics of different text: the compiler cannot merge them.
        static ONE: &str = "one";
        static TWO: &str = "two";
        let s = slots(ALL);
        s.push(rec(ONE, 1), 0);
        s.push(rec(TWO, 1), 0);
        assert_eq!(s.len.get(), 2);
    }

    #[test]
    fn an_empty_line_is_a_line_that_never_coalesces() {
        let s = slots(ALL);
        let empty = RtRecord::line(RtLevel::Info, RtTarget::Plugin, "");
        assert_eq!(empty.text(), Some(""));
        s.push(empty, 0);
        s.push(empty, 0);
        assert_eq!(s.len.get(), 2);
    }

    #[test]
    fn a_record_below_its_targets_level_writes_nothing() {
        let s = slots(LogFilter::new(Some(RtLevel::Error), None));
        s.push(rec("x", 0), 0);
        s.push(RtRecord::line(RtLevel::Error, RtTarget::Plugin, "p"), 0);
        assert!(s.is_idle());
    }

    #[test]
    fn lost_lines_are_counted_only_where_the_filter_takes_them() {
        let s = slots(LogFilter::new(None, Some(RtLevel::Warn)));
        s.lose(RtTarget::Plugin, RtLevel::Warn, 3);
        s.lose(RtTarget::Plugin, RtLevel::Info, 5);
        s.lose(RtTarget::Rt, RtLevel::Error, 7);
        assert_eq!((s.len.get(), s.lost.get()), (0, 3));
    }

    #[test]
    fn the_filter_gates_each_target_by_its_own_level() {
        let f = LogFilter::new(Some(RtLevel::Warn), Some(RtLevel::Trace));
        assert!(f.allows(RtTarget::Rt, RtLevel::Warn));
        assert!(!f.allows(RtTarget::Rt, RtLevel::Info));
        assert!(f.allows(RtTarget::Plugin, RtLevel::Trace));
        assert_eq!(f.level(RtTarget::Rt), Some(RtLevel::Warn));
        assert_eq!(LogFilter::OFF.level(RtTarget::Plugin), None);
    }

    #[test]
    fn drain_hands_over_what_push_wrote_in_order_and_counts_a_lost_record_once() {
        static SITE: &str = "site";
        let s = slots(ALL);
        for v in 0..5 {
            s.push(rec(SITE, v), 3 + v as u32);
        }
        let mut got = Vec::new();
        let lost = s.drain(NodeKey(9), Frame::new(100), |r| got.push(r));
        assert_eq!(lost, 1, "the fifth distinct record is the one lost");
        let frames: Vec<_> = got.iter().map(|r| r.frame()).collect();
        assert_eq!(
            frames,
            [103, 104, 105, 106].map(Frame::new),
            "each record sits at its block offset past the block start, in push order"
        );
        assert!(got.iter().all(|r| r.source() == NodeKey(9)));
        let fields: Vec<_> = got.iter().map(|r| r.fields()[0].1).collect();
        assert_eq!(fields, (0..4).map(RtValue::I64).collect::<Vec<_>>());
        assert_eq!(
            s.drain(NodeKey(9), Frame::new(200), |_| unreachable!("emptied")),
            0,
            "a second drain finds nothing and no loss"
        );
    }
}
