//! A plugin node's parameter changes: one slot per parameter, sized at bind,
//! and **changes only**.
//!
//! Both plugin nodes deliver through it: the out-of-process node, whose
//! chunk is the pipeline's and is handed to the bridge, and the in-process
//! node (`node`), whose chunk is the block and is handed to the plugin's
//! Processor as the block's parameter changes. What follows says "the
//! bridge"; for the in-process node read "the plugin instance", and "no
//! free buffer" as "no Processor in hand".
//!
//! # Capacity
//!
//! The plugin's parameter list is read once, when the client is loaded
//! (`PluginClient::open`, which blocks on the plugin-server anyway), and
//! [`ParamDelivery::new`] sizes everything from it on the control thread:
//! one slot per parameter, plus [`ParameterChanges::SPARE_QUEUES`] for
//! addresses the list did not name (a plugin that grows a parameter later,
//! or a list the server could not give). A chunk's [`ParameterChanges`] has
//! room for a queue per slot, so every parameter can move in the same chunk.
//! The bridge's buffers are reserved with the same room
//! (`AudioBridge::reserve_param_changes`).
//!
//! **Points.** Each queue has room for [`points_for`] the chunk: one point
//! per 32 frames (a control lane's grid), one for the chunk's last frame,
//! and 256 more (a lane's corners in one block):
//! [`ParameterQueue::chunk_room`]. It is sized in
//! [`prepare`](ParamDelivery::prepare) once the chunk length is known
//! (`ParameterChanges::reserved_bridged`, here and in the bridge's buffers).
//! That room is logical: each queue owns
//! `ParameterChanges::FLOOR_POINTS` points, and a queue that needs more
//! takes a block of the full room from the chunk's shared pool
//! (`ParameterChanges::make_room`), so the memory follows the points a
//! chunk carries (any `ParameterChanges::POOLED_QUEUES` parameters at full
//! density at once), not the parameter count. The queues and the pool are
//! kept, emptied, from chunk to chunk, so their point storage is never
//! freed or rebuilt on the audio thread.
//!
//! A queue is **full** when it is at its room, or at its floor with the
//! pool spent (more than `POOLED_QUEUES` parameters past their floor in one
//! chunk). Then **grid points go before corners**: a point is a grid point
//! when the play clock's count on its frame is a multiple of 32 (the caller
//! says so; the plugin node reads its own `Cx::play_at`). A grid point that
//! finds its queue full is dropped; any other point evicts the queue's
//! earliest grid point. Both are counted
//! ([`ParamDeliveryStats::grid_points_dropped`]). Only a queue full of
//! corners keeps its latest value in place of its latest point (the one
//! full-queue policy, `PointBuf::replace_latest`), counted
//! ([`ParamDeliveryStats::points_merged`]); the chunk still ends on the
//! latest value, because a parameter's last point in a chunk is a corner
//! (the chunk's last frame, an arrival or a ramp).
//!
//! An address past every slot is the one bound left. Its points are refused
//! and counted ([`ParamDeliveryStats::points_dropped`]), never silently.
//!
//! **A closed list** (`ParamDelivery::closed`, the in-process node's)
//! has no spare slots: an in-process plugin's parameters are the ones it
//! declared at load, and its Processor refuses any other, so a spare slot
//! learning one would only stage a point the plugin never takes.
//! Such a point is refused here and counted dropped instead.
//!
//! # The sum
//!
//! A slot holds what the node's sources give a parameter: a **base**, an
//! **offset** and a **range** (`ParamKind::Offset`, `ParamKind::Range`; none
//! means 0 and the whole of 0 to 1). The value a point carries is the base
//! plus the offset, held to the range; with no base yet there is no point.
//! The range is a presence level: a lane sends it at frame 0 of every block
//! it runs, and a block whose events carry none for a parameter
//! ([`end_holds`](ParamDelivery::end_holds)) puts that parameter's offset
//! and range back. The base is never moved by an offset or a range.
//!
//! # Changes only
//!
//! Each slot remembers the last value the node **delivered** for its
//! parameter (handed to the bridge with its chunk). A point whose value
//! equals it, or equals the parameter's last point already in the chunk, is
//! not sent. A plugin is told a value once; what the host repeats every
//! block (an automation node samples every lane at every stride point, a
//! lane re-sends its segment each block) does not reach it again.
//!
//! **The rule for edits made in the plugin's own editor.** The comparison is
//! against what the node sent, never against the plugin's current value. So:
//!
//! - an unchanged host value is never re-sent, and cannot overwrite a value
//!   the user set in the plugin's editor (or a preset the plugin loaded);
//! - a host value that moves (automation running, a modulation moving) is
//!   sent, and replaces whatever the plugin holds, as a DAW's automation in
//!   read mode does.
//!
//! The plugin's own reports (`ParameterChanged`) deliberately do not update
//! the slot. If they did, an editor edit to 0.8 would make the host's
//! unchanged 0.5 look like a change, and the node would overwrite the edit.
//!
//! # The record's lifetime
//!
//! The record means **what the host last delivered to this plugin
//! instance**, so nothing clears it:
//!
//! - **a reset** (a stop or a seek) keeps it: clearing it would re-send
//!   every held host value on every stop and clobber the editor's edits;
//! - **a re-prepare** keeps it (the chunk in flight is owed, not lost);
//! - **a state or preset load** keeps it: the loaded values stay until the
//!   host's value actually moves;
//! - **a fork** starts from it: the live node's record is read just before
//!   the live state is saved, and the fork's delivery is seeded with it
//!   ([`seed`](ParamDelivery::seed), `fork.rs` and `node/fork.rs`), so a
//!   fork loaded with that state sends what the live one would, and an
//!   export renders what live playback plays (as a DAW's does). A value
//!   delivered between the read and the save is in the state and is sent to
//!   the fork once more, harmlessly.
//!
//! An editor edit also writes the lane's knob.
//!
//! # Delivered late, never lost
//!
//! A value counts as delivered only once its chunk is handed over
//! ([`handed_off`](ParamDelivery::handed_off)). When the bridge has no free
//! buffer for it (the plugin-server is that far behind) or refuses the
//! block, each parameter's latest value is **owed**, sent on the first frame
//! of the next chunk, and the chunk counted
//! ([`ParamDeliveryStats::chunks_deferred`]). Without this a dropped change
//! would never be re-sent, because the host's value no longer changes.
//!
//! Nothing here allocates on the audio thread: the slots and the staged list
//! are reserved in [`new`](ParamDelivery::new), the chunk's queues and their
//! points in [`prepare`](ParamDelivery::prepare), and a learned address is
//! inserted within that capacity.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::node_losses::{Count, LossCounts};
use tutti_graph_node::Offset;
#[cfg(test)]
use tutti_plugin_types::fake::at_frame;
use tutti_plugin_types::{ParameterChanges, ParameterQueue, epoch_before};
use tutti_rt::{CappedVec, Tally};
use tutti_units::ParamId;
use tutti_units::Samples;
use tutti_units::{LineRange, Normalized};

/// A slot with no queue in the chunk being filled.
const NO_QUEUE: u32 = u32::MAX;

/// A slot with no entry in the [`DeliveredRecord`] (a learned address).
const NO_MIRROR: u32 = u32::MAX;

/// A queue's point room before [`ParamDelivery::prepare`] sizes it for a
/// chunk ([`points_for`]): small, so a plugin with thousands of parameters
/// reserves little at bind, which `prepare` replaces before the node runs.
const UNPREPARED_POINTS: usize = 10;

/// The points one parameter can carry in a chunk of `chunk` frames:
/// [`ParameterQueue::chunk_room`] (`ceil(chunk / 32) + 1 + 256`), which the format hosts reserve for too.
pub(crate) fn points_for(chunk: usize) -> usize {
    ParameterQueue::chunk_room(chunk)
}

/// What the node's parameter delivery has done since the plugin was loaded.
/// Read with [`NodeControls::param_delivery`](super::NodeControls::param_delivery).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParamDeliveryStats {
    /// Parameter points handed to the plugin-server: changes only, so an
    /// automation lane holding still adds nothing here.
    pub points_sent: u64,
    /// Chunks whose parameter changes could not go with them (every
    /// parameter-change buffer was in flight, or the block was refused):
    /// their values were sent on the next chunk's first frame instead.
    pub chunks_deferred: u64,
    /// Points for a parameter the node has no slot for (an address the
    /// plugin's list did not name, once the spare slots are taken; on an
    /// in-process node, any parameter it did not declare): dropped.
    pub points_dropped: u64,
    /// Points that replaced the last point of a parameter's queue because
    /// the queue was full of corners: a chunk carries a point per 32 frames
    /// per parameter, its last frame and 256 corners, and a source with more
    /// corners than that loses the points between (the chunk still ends on
    /// the latest value). A queue past its own few points draws on the
    /// chunk's shared point pool (`ParameterChanges::POOLED_QUEUES`
    /// parameters at full room); with the pool spent it is full at its
    /// floor, and counted here the same way once it holds no grid point.
    pub points_merged: u64,
    /// Grid points (on a frame whose play count is a multiple of 32) dropped
    /// from a full queue, to make room for a corner or because the grid
    /// point itself found no room.
    pub grid_points_dropped: u64,
}

/// The counters behind [`ParamDeliveryStats`], shared between the node and
/// its controls, and the `DeliveredRecord`. Written on the audio thread,
/// read anywhere.
///
/// Public for `tutti-plugin`'s node of an out-of-process plugin, which drives the same piece.
#[derive(Debug)]
pub struct DeliveryCounters {
    sent: AtomicU64,
    deferred: AtomicU64,
    dropped: Count,
    merged: AtomicU64,
    grid_dropped: Count,
    /// MIDI events the node did not deliver (`midi_intake`).
    pub(super) midi_dropped: Count,
    /// Transport changes past the chunk's room (`transport_walk`).
    transport_dropped: Count,
    /// The bridge thread's count of the MIDI events it did not send, set
    /// once at bind (an out-of-process node only).
    pub(super) bridge_midi_dropped: OnceLock<Tally<u64>>,
    /// Set once, at bind ([`ParamDelivery::new`]).
    record: OnceLock<Arc<DeliveredRecord>>,
    /// What the node lost besides parameter points and MIDI input.
    pub(crate) losses: LossCounts,
}

/// What the node last delivered for each parameter the plugin listed at
/// load, readable off the audio thread: what a fork is seeded with
/// (`fork.rs`), so a fresh instance carrying the live one's state does not
/// receive a value the live one was never re-sent (module docs, "The
/// record's lifetime"). One `f64`'s bits per listed parameter, NaN for
/// never delivered. Addresses learned into spare slots are not mirrored.
///
/// **Ordering.** A value is stored with `Release` when its chunk is handed
/// over, which is after the chunk's `Process` command was pushed to the
/// bridge; [`snapshot`](Self::snapshot) loads with `Acquire`. So a
/// snapshot that sees a value also sees that push, and a `SaveState`
/// pushed after the snapshot is queued behind the command that delivered
/// it: every value the record shows is in the state saved after it.
/// (`Relaxed` would not give the push's visibility formally.)
#[derive(Debug)]
pub(crate) struct DeliveredRecord {
    /// Sorted, the same order as the node's listed slots.
    addresses: Box<[ParamId]>,
    values: Box<[AtomicU64]>,
}

impl DeliveredRecord {
    fn new(addresses: &[ParamId]) -> Self {
        Self {
            addresses: addresses.into(),
            values: addresses
                .iter()
                .map(|_| AtomicU64::new(f64::NAN.to_bits()))
                .collect(),
        }
    }

    /// Each listed parameter the node has delivered, with its value.
    fn snapshot(&self) -> Vec<(ParamId, f64)> {
        self.addresses
            .iter()
            .zip(self.values.iter())
            .filter_map(|(&a, v)| {
                let v = f64::from_bits(v.load(Ordering::Acquire));
                (!v.is_nan()).then_some((a, v))
            })
            .collect()
    }
}

impl Default for DeliveryCounters {
    fn default() -> Self {
        Self {
            sent: AtomicU64::default(),
            deferred: AtomicU64::default(),
            dropped: Count::default(),
            merged: AtomicU64::default(),
            grid_dropped: Count::default(),
            midi_dropped: Count::default(),
            transport_dropped: Count::default(),
            bridge_midi_dropped: OnceLock::new(),
            record: OnceLock::new(),
            losses: LossCounts::default(),
        }
    }
}

impl DeliveryCounters {
    /// What the node has delivered so far, per listed parameter: empty
    /// before bind. Control thread: allocates.
    pub(crate) fn delivered(&self) -> Vec<(ParamId, f64)> {
        self.record.get().map(|r| r.snapshot()).unwrap_or_default()
    }

    pub(crate) fn snapshot(&self) -> ParamDeliveryStats {
        ParamDeliveryStats {
            points_sent: self.sent.load(Ordering::Relaxed),
            chunks_deferred: self.deferred.load(Ordering::Relaxed),
            points_dropped: self.dropped.get(),
            points_merged: self.merged.load(Ordering::Relaxed),
            grid_points_dropped: self.grid_dropped.get(),
        }
    }
}

/// One parameter's delivery state.
#[derive(Clone, Copy, Debug)]
struct Slot {
    address: ParamId,
    /// The last value handed over with a chunk, normalized; `None` until one is.
    sent: Option<f64>,
    /// The last value placed in the chunk being filled (or, while `owed`,
    /// the value owed).
    staged: f64,
    /// Its queue's index in the chunk being filled, or [`NO_QUEUE`].
    queue: u32,
    /// A value whose chunk did not go: placed on the next chunk's first frame.
    owed: bool,
    /// The staged (or owed) value is a host write ([`ParamDelivery::write`]),
    /// not a value the node's own sources moved: it is sent, but is not the
    /// record of what this node delivered.
    host_write: bool,
    /// The latest value this node's own sources placed in the chunk being
    /// filled, beneath a host write that came after it: what the node's record
    /// of delivery becomes when the chunk goes, so a source holding that value
    /// still does not undo the write at the next chunk.
    node_value: Option<f64>,
    /// The epoch the host write on this slot was drained in
    /// ([`ParamDelivery::write`]).
    host_epoch: u32,
    /// Its index in the [`DeliveredRecord`], or [`NO_MIRROR`].
    mirror: u32,
    /// The walk and frame [`start`](Self::start) is for
    /// ([`ParamDelivery::frame_start`]).
    start_key: Option<(u64, usize)>,
    /// Where the parameter stood before that frame's first event.
    start: Option<f64>,
    /// The level the node's base source holds, `None` until it gives one.
    base: Option<f64>,
    /// What the node's offset source adds to the base, in the parameter's
    /// normalized range.
    offset: f64,
    /// The range the sum is clamped to; `None`: the whole of 0 to 1.
    range: Option<LineRange<Normalized>>,
    /// The walk whose events carried a range for this parameter
    /// ([`ParamDelivery::keep_hold`]).
    held: u64,
}

impl Slot {
    fn new(address: ParamId) -> Self {
        Self {
            address,
            sent: None,
            staged: 0.0,
            queue: NO_QUEUE,
            owed: false,
            host_write: false,
            node_value: None,
            host_epoch: 0,
            mirror: NO_MIRROR,
            start_key: None,
            start: None,
            base: None,
            offset: 0.0,
            range: None,
            held: 0,
        }
    }

    /// Moves the offset; a value that is not finite leaves it.
    fn set_offset(&mut self, value: f64) {
        if value.is_finite() {
            self.offset = value;
        }
    }

    /// The value this slot's sources give: the base plus the offset, held to
    /// the range; `None` before there is a base.
    fn sum(&self) -> Option<f64> {
        let (lo, hi) = self
            .range
            .map_or((0.0, 1.0), |r| (r.lo().get(), r.hi().get()));
        self.base
            .map(|b| Normalized::clamped((b + self.offset).clamp(lo, hi)).get())
    }
}

/// Which points of each queue in the chunk being filled are grid points: a
/// bit a point, stored the way the chunk stores its points: each queue's own bits for its floor, and a
/// block's bits for a queue that took one of the pool's blocks. So the bits
/// follow the points a chunk carries, as the points do, not the parameter
/// count times the room: 16 bytes a queue (a floor word and its span) and
/// `POOLED_QUEUES × ceil((room + 1) / 64)` words besides (2 064 × 16 +
/// 256 × 7 × 8 bytes = 47.4 KB for 2 064 queues at a 4096-frame chunk). Reserved in
/// [`ParamDelivery::prepare`]; allocation-free after.
#[derive(Debug)]
struct GridBits {
    words: Vec<u64>,
    /// Each queue's bits: its first word in `words`, and how many.
    span: Vec<(u32, u32)>,
    /// Words of a queue's own bits, and of a block's.
    own: usize,
    block: usize,
    /// The blocks' bits, and the next one not yet taken this chunk.
    blocks: usize,
    next: usize,
}

impl GridBits {
    /// Bits for `queues` queues of a chunk room of `room`, laid out as
    /// `ParameterChanges::reserved_bridged(queues, room)` lays out its
    /// points. Allocates.
    fn new(queues: usize, room: usize) -> Self {
        let (floor, blocks) = ParameterChanges::point_layout(queues, room);
        let own = floor.div_ceil(64);
        let block = room.saturating_add(1).div_ceil(64);
        Self {
            words: vec![0; queues * own + blocks * block],
            span: vec![(0, 0); queues],
            own,
            block,
            blocks,
            next: 0,
        }
    }

    /// Queue `q` was opened, empty: its own bits, cleared. The first queue
    /// opened starts a chunk, and takes the blocks' bits back.
    fn open(&mut self, q: usize) {
        if q == 0 {
            self.next = 0;
        }
        let Some(span) = self.span.get_mut(q) else {
            return;
        };
        let start = q * self.own;
        *span = (
            u32::try_from(start).unwrap_or(u32::MAX),
            u32::try_from(self.own).unwrap_or(0),
        );
        if let Some(w) = self.words.get_mut(start..start + self.own) {
            w.fill(0);
        }
    }

    /// Queue `q`'s points have storage for `capacity` now: when that
    /// outgrew its bits (it took a pool block), its bits move to a block's.
    /// A block never outgrows a block's bits: every buffer this delivery
    /// fills is of its own room (`prepare`, and the bridge's pool, which
    /// drops a buffer of any other room: `PayloadPool::return_params`).
    fn fits(&mut self, q: usize, capacity: usize) {
        let Some(&(start, words)) = self.span.get(q) else {
            return;
        };
        let (start, words) = (start as usize, words as usize);
        let need = capacity.div_ceil(64);
        debug_assert!(
            need <= self.block,
            "a buffer of another point room reached the delivery"
        );
        // Kept in release: a buffer of another room would leave its marks
        // unmoved (misread as corners) rather than index past the words.
        if need <= words || self.next >= self.blocks || need > self.block {
            return;
        }
        let to = self.span.len() * self.own + self.next * self.block;
        self.next += 1;
        self.words.copy_within(start..start + words, to);
        self.words[to + words..to + self.block].fill(0);
        self.span[q] = (
            u32::try_from(to).unwrap_or(u32::MAX),
            u32::try_from(self.block).unwrap_or(0),
        );
    }

    /// Queue `q`'s bits, if it has any.
    fn of(&self, q: usize) -> &[u64] {
        match self.span.get(q) {
            Some(&(start, words)) => {
                let start = start as usize;
                self.words.get(start..start + words as usize).unwrap_or(&[])
            }
            None => &[],
        }
    }

    fn of_mut(&mut self, q: usize) -> &mut [u64] {
        match self.span.get(q) {
            Some(&(start, words)) => {
                let start = start as usize;
                self.words
                    .get_mut(start..start + words as usize)
                    .unwrap_or(&mut [])
            }
            None => &mut [],
        }
    }

    /// Marks point `k` of queue `q` a grid point or a corner.
    fn set(&mut self, q: usize, k: usize, grid: bool) {
        if let Some(w) = self.of_mut(q).get_mut(k / 64) {
            *w = (*w & !(1 << (k % 64))) | (u64::from(grid) << (k % 64));
        }
    }

    /// The earliest grid point among queue `q`'s first `len` points.
    fn first(&self, q: usize, len: usize) -> Option<usize> {
        self.of(q)
            .iter()
            .enumerate()
            .find(|&(_, &w)| w != 0)
            .map(|(i, w)| i * 64 + w.trailing_zeros() as usize)
            .filter(|&k| k < len)
    }

    /// Point `k` of queue `q`'s `len` was removed: the bits after it move
    /// down one, as the points did.
    /// Bits past `len` are always clear, so whole words shift.
    fn remove(&mut self, q: usize, k: usize, len: usize) {
        let bits = self.of_mut(q);
        let end = len.div_ceil(64).min(bits.len());
        let first = k / 64;
        if first >= end {
            return;
        }
        // In the first word, the bits below `k` stay and those above it
        // move down one; each later word moves down one, taking the next
        // word's lowest bit into its top.
        let below = (1u64 << (k % 64)) - 1;
        let w = bits[first];
        bits[first] = (w & below) | ((w >> 1) & !below);
        for i in first..end {
            if i > first {
                bits[i] >>= 1;
            }
            let carry = bits.get(i + 1).map_or(0, |n| n & 1);
            bits[i] |= carry << 63;
        }
    }
}

/// A plugin node's per-parameter delivery. See the module docs.
///
/// Public for `tutti-plugin`'s node of an out-of-process plugin, which drives the same piece.
pub struct ParamDelivery {
    /// Sorted by address; capped at `room` in [`new`](Self::new).
    slots: CappedVec<Slot>,
    /// The slots with a queue in `changes`, in queue order.
    staged: CappedVec<u32>,
    /// The chunk being filled: room for a queue per slot, each with room for
    /// the chunk's point budget ([`prepare`](Self::prepare)).
    changes: ParameterChanges,
    /// How many slots are `owed`.
    owed: usize,
    /// Which event walk is running ([`begin_walk`](Self::begin_walk)).
    walk: u64,
    /// The slots there is room for: the listed ones and the spares.
    room: usize,
    /// Points added to the chunk being filled.
    chunk_points: u64,
    /// Each queue's point room ([`prepare`](Self::prepare)).
    points: usize,
    /// Which points of each queue in the chunk being filled are grid
    /// points.
    grid: GridBits,
    counters: Arc<DeliveryCounters>,
    /// The mirror of `sent` for the listed slots.
    record: Arc<DeliveredRecord>,
}

impl std::fmt::Debug for ParamDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParamDelivery")
            .field("slots", &self.slots.len())
            .field("room", &self.room())
            .finish_non_exhaustive()
    }
}

impl ParamDelivery {
    /// Slots for `params` (the plugin's parameter list) and [`ParameterChanges::SPARE_QUEUES`]
    /// more, and a chunk with room for a queue in each. Control thread:
    /// allocates.
    pub fn new(params: impl IntoIterator<Item = ParamId>, counters: Arc<DeliveryCounters>) -> Self {
        Self::with_spares(params, counters, ParameterChanges::SPARE_QUEUES)
    }

    /// Slots for `params` only: an address the list does not name is
    /// refused and counted dropped, never learned (module docs, "A closed
    /// list"). Control thread: allocates.
    #[cfg(test)]
    pub(crate) fn closed(
        params: impl IntoIterator<Item = ParamId>,
        counters: Arc<DeliveryCounters>,
    ) -> Self {
        Self::with_spares(params, counters, 0)
    }

    pub(crate) fn with_spares(
        params: impl IntoIterator<Item = ParamId>,
        counters: Arc<DeliveryCounters>,
        spares: usize,
    ) -> Self {
        let mut addresses: Vec<ParamId> = params.into_iter().collect();
        addresses.sort_unstable();
        addresses.dedup();
        let room = addresses.len() + spares;
        let record = Arc::new(DeliveredRecord::new(&addresses));
        // Once per controls: a client binds once. A second `new` on the same
        // counters (tests) keeps the first record for the controls' readers
        // and mirrors into its own.
        let _ = counters.record.set(Arc::clone(&record));
        let mut slots = CappedVec::with_capacity(room);
        slots.extend(addresses.into_iter().enumerate().map(|(i, a)| Slot {
            mirror: u32::try_from(i).unwrap_or(NO_MIRROR),
            ..Slot::new(a)
        }));
        Self {
            slots,
            staged: CappedVec::with_capacity(room),
            changes: ParameterChanges::reserved_bridged(room, UNPREPARED_POINTS),
            owed: 0,
            walk: 0,
            room,
            chunk_points: 0,
            points: UNPREPARED_POINTS,
            grid: GridBits::new(room, UNPREPARED_POINTS),
            counters,
            record,
        }
    }

    /// Take `delivered` (a live instance's `DeliveredRecord`, read before
    /// its state was saved) as already delivered to this instance: a fork
    /// loaded with that state then sends a parameter only once the host's
    /// value differs from it, as the live one does. Control thread, before
    /// the node runs.
    pub fn seed(&mut self, delivered: &[(ParamId, f64)]) {
        for &(address, value) in delivered {
            if let Some(i) = self.slot(address) {
                let slot = &mut self.slots[i];
                slot.sent = Some(value);
                slot.staged = value;
                if let Some(m) = self.record.values.get(slot.mirror as usize) {
                    m.store(value.to_bits(), Ordering::Release);
                }
            }
        }
    }

    /// Size the chunk's point room for chunks of `chunk` frames
    /// (`points_for`), dropping the chunk being filled (its values are
    /// owed to the next). Returns the points per queue, for the bridge's
    /// buffers. Control thread: allocates.
    pub fn prepare(&mut self, chunk: usize) -> usize {
        self.abandon();
        self.points = points_for(chunk);
        self.changes = ParameterChanges::reserved_bridged(self.room(), self.points);
        self.grid = GridBits::new(self.room(), self.points);
        self.points
    }

    /// `n` MIDI events the node did not deliver
    /// (`DeliveryCounters::count_midi_dropped`). RT-safe.
    pub(crate) fn count_midi_dropped(&self, n: u64) {
        self.counters.count_midi_dropped(n);
    }

    /// `n` transport changes the chunk had no room for
    /// (`DeliveryCounters::count_transport_dropped`). RT-safe.
    pub(crate) fn count_transport_dropped(&self, n: u64) {
        self.counters.count_transport_dropped(n);
    }

    /// The offset of chunk frame `frame` in a chunk of `len` frames. A frame
    /// outside the chunk is no point: `None`, counted in
    /// `LossCounts::outside_chunk`. Allocation-free.
    pub(crate) fn chunk_offset(&self, frame: usize, len: Samples) -> Option<Offset> {
        let offset = Offset::new(Samples::new(frame), len);
        if offset.is_none() {
            self.counters.losses.outside_chunk.add(1);
        }
        offset
    }

    /// What the node lost besides parameter points and MIDI input, counted by
    /// the audio thread.
    pub(crate) fn losses(&self) -> &LossCounts {
        &self.counters.losses
    }

    /// The counters and record this delivery writes, for the node's
    /// controls.
    pub(crate) fn counters(&self) -> Arc<DeliveryCounters> {
        Arc::clone(&self.counters)
    }

    /// Each queue's point room: what the bridge's buffers are reserved with.
    #[cfg(test)]
    pub(crate) fn points(&self) -> usize {
        self.points
    }

    /// The parameter queues a chunk has room for: what the bridge's buffers
    /// are reserved with.
    pub fn room(&self) -> usize {
        self.room
    }

    /// The chunk being filled, to read: the in-process node hands it to the
    /// plugin's Processor as the block's parameter changes.
    pub(crate) fn chunk(&self) -> &ParameterChanges {
        &self.changes
    }

    /// `n` points of a chunk already handed off that the plugin refused:
    /// counted dropped. Allocation-free.
    pub(crate) fn refused(&self, n: u64) {
        if n > 0 {
            self.counters.dropped.add(n);
        }
    }

    /// The slot for `address`, learning it into a spare slot when it is new
    /// and one is free. Allocation-free: a learned slot is inserted within
    /// the reserved capacity.
    fn slot(&mut self, address: ParamId) -> Option<usize> {
        match self.slots.binary_search_by(|s| s.address.cmp(&address)) {
            Ok(i) => Some(i),
            Err(i) => {
                self.slots
                    .insert_within_capacity(i, Slot::new(address))
                    .ok()?;
                // The slots after it moved up one.
                for s in self.staged.as_mut_slice() {
                    if *s as usize >= i {
                        *s += 1;
                    }
                }
                Some(i)
            }
        }
    }

    /// Whether `address` has a slot (learning it if there is room); counts
    /// a refusal as one dropped point.
    pub(crate) fn knows(&mut self, address: ParamId) -> bool {
        let known = self.slot(address).is_some();
        if !known {
            self.counters.dropped.add(1);
        }
        known
    }

    /// The value this node last gave `address`: the latest point placed in
    /// the chunk being filled (or owed to the next), else the last one
    /// handed over. `None` until the node has given it one. The host's
    /// value, not the plugin's: an edit in the plugin's editor is not in it
    /// (see the module docs). Allocation-free; learns no slot.
    pub(crate) fn current(&self, address: ParamId) -> Option<f64> {
        let i = self
            .slots
            .binary_search_by(|s| s.address.cmp(&address))
            .ok()?;
        let slot = &self.slots[i];
        if slot.queue != NO_QUEUE || slot.owed {
            Some(slot.staged)
        } else {
            slot.sent
        }
    }

    /// Where `address` stands apart from the offset its sources add: a host
    /// write staged or owed (the wanted value), else the base the node's
    /// sources last gave it, `None` until it has either. Allocation-free;
    /// learns no slot.
    pub(crate) fn stands(&self, address: ParamId) -> Option<f64> {
        let i = self
            .slots
            .binary_search_by(|s| s.address.cmp(&address))
            .ok()?;
        let slot = &self.slots[i];
        if slot.host_write {
            Some(slot.staged)
        } else {
            slot.base
        }
    }

    /// A walk over one call's events begins (`param_input::take`): what
    /// [`frame_start`](Self::frame_start) remembers is for its frames only.
    pub(crate) fn begin_walk(&mut self) {
        self.walk = self.walk.wrapping_add(1);
    }

    /// Where `address` stood before any event on frame `frame` of this
    /// walk: `stood` at the first call for the address and frame, that same
    /// value at every later one, so an event earlier on the frame (a step,
    /// a segment) does not move a ramp's start. An address the delivery
    /// has not met learns a spare slot here, as its first point would, so
    /// its start is kept like a listed one's; with no slot free it gets
    /// `stood`, and its points are refused. Allocation-free.
    pub(crate) fn frame_start(
        &mut self,
        address: ParamId,
        frame: usize,
        stood: impl FnOnce(&Self) -> Option<f64>,
    ) -> Option<f64> {
        let Some(i) = self.slot(address) else {
            return stood(self);
        };
        let key = Some((self.walk, frame));
        if self.slots[i].start_key == key {
            return self.slots[i].start;
        }
        let value = stood(self);
        let slot = &mut self.slots[i];
        slot.start_key = key;
        slot.start = value;
        value
    }

    /// A point for `address` at chunk frame `offset`, unless the value is
    /// the one the plugin already has from this node (see the module docs).
    /// A corner: when the queue is full (its room, or its floor with the
    /// chunk's shared pool spent) it evicts a grid point
    /// ([`grid_point`](Self::grid_point)), and only a queue of corners has its
    /// latest point replaced, counted as merged: the latest value wins, so a
    /// chunk spanning several blocks ends exact. The value is the slot's base
    /// (one that is not finite leaves it): the point is its sum with the
    /// offset and range the sources hold. `false` when `address` has no slot
    /// (counted). Allocation-free.
    pub fn point(&mut self, address: ParamId, offset: Offset, value: f64) -> bool {
        self.moved(address, offset, false, |slot| {
            slot.base = value.is_finite().then_some(value).or(slot.base)
        })
    }

    /// [`point`](Self::point) for a grid point (a frame whose play count is
    /// a multiple of 32): dropped first when its queue is full, and counted.
    pub fn grid_point(&mut self, address: ParamId, offset: Offset, value: f64) -> bool {
        self.moved(address, offset, true, |slot| {
            slot.base = value.is_finite().then_some(value).or(slot.base)
        })
    }

    /// The node's offset source moves `address`'s offset to `value` at chunk
    /// frame `at`: a corner of the sum, as [`point`](Self::point), with no
    /// point while there is no base. A value that is not finite leaves the
    /// offset where it was. `false` when `address` has no slot (counted).
    /// Allocation-free.
    pub(crate) fn offset(&mut self, address: ParamId, at: Offset, value: f64) -> bool {
        self.moved(address, at, false, |slot| slot.set_offset(value))
    }

    /// The node's sources move `address`'s base to `base` and its offset to
    /// `offset` on one frame `at`: one point of the sum, a grid point or a
    /// corner as [`grid_point`](Self::grid_point) and [`point`](Self::point).
    /// `false` when `address` has no slot (counted). Allocation-free.
    pub(crate) fn base_and_offset(
        &mut self,
        address: ParamId,
        at: Offset,
        base: f64,
        offset: f64,
        grid: bool,
    ) -> bool {
        self.moved(address, at, grid, |slot| {
            slot.base = base.is_finite().then_some(base).or(slot.base);
            slot.set_offset(offset);
        })
    }

    /// The range the node's sources hold `address` to from chunk frame `at`:
    /// what the sum of its base and offset is clamped to. `false` when
    /// `address` has no slot, uncounted: a range arrives every block and
    /// holds no value, so the lane's own points are what a missing address
    /// loses. Allocation-free.
    pub(crate) fn range(
        &mut self,
        address: ParamId,
        at: Offset,
        range: LineRange<Normalized>,
    ) -> bool {
        let Some(i) = self.slot(address) else {
            return false;
        };
        self.slots[i].range = Some(range);
        self.sum_point(i, at, false);
        true
    }

    /// This walk's events carry a range for `address`: its hold lasts the
    /// block ([`end_holds`](Self::end_holds)). An address with no slot has no
    /// hold to keep.
    pub(crate) fn keep_hold(&mut self, address: ParamId) {
        if let Ok(i) = self.slots.binary_search_by(|s| s.address.cmp(&address)) {
            self.slots[i].held = self.walk;
        }
    }

    /// A block begins at chunk frame `at`: every parameter whose offset or
    /// range was not kept by this walk ([`keep_hold`](Self::keep_hold)) loses
    /// both, the base stays, and `ended` is told its address. Allocation-free.
    pub(crate) fn end_holds(&mut self, at: Offset, mut ended: impl FnMut(ParamId)) {
        for i in 0..self.slots.len() {
            let slot = &mut self.slots[i];
            if slot.held == self.walk || (slot.range.is_none() && slot.offset == 0.0) {
                continue;
            }
            slot.offset = 0.0;
            slot.range = None;
            ended(slot.address);
            self.sum_point(i, at, false);
        }
    }

    /// `edit` applied to `address`'s slot, then a point of its sum at chunk
    /// frame `at`, a grid point or a corner. `false` when `address` has no
    /// slot (counted).
    fn moved(
        &mut self,
        address: ParamId,
        at: Offset,
        grid: bool,
        edit: impl FnOnce(&mut Slot),
    ) -> bool {
        let Some(i) = self.slot(address) else {
            self.counters.dropped.add(1);
            return false;
        };
        edit(&mut self.slots[i]);
        self.sum_point(i, at, grid);
        true
    }

    /// A point of slot `i`'s sum, if it has one.
    fn sum_point(&mut self, i: usize, at: Offset, grid: bool) {
        if let Some(value) = self.slots[i].sum() {
            self.place(i, at, value, grid, None);
        }
    }

    /// A host write to `address` at chunk frame `offset`: a corner that is
    /// sent even when it equals what this node last delivered, because the
    /// plugin may have moved since (an edit in its editor, a preset), and the
    /// write says where it is to stand. It is not the node's record of what it
    /// delivered: a value the node's sources hold still stays unsent after it,
    /// so it cannot overwrite the write. `false` when `address` has no slot
    /// (counted). Allocation-free.
    pub(crate) fn write(
        &mut self,
        address: ParamId,
        offset: Offset,
        value: f64,
        epoch: u32,
    ) -> bool {
        let Some(i) = self.slot(address) else {
            self.counters.dropped.add(1);
            return false;
        };
        self.place(
            i,
            offset,
            Normalized::clamped(value).get(),
            false,
            Some(epoch),
        );
        true
    }

    /// Drops the host writes drained in an epoch before `current`: a state or a
    /// preset load made them stale after they were drained, and the chunk that
    /// holds them (or the one that owes them) has not gone. The write's point
    /// leaves its queue, and the parameter stands where this node's own
    /// sources, or the last delivery, left it. Allocation-free.
    pub(crate) fn void_writes_before(&mut self, current: u32) {
        for i in 0..self.slots.len() {
            let slot = &self.slots[i];
            if !slot.host_write || !epoch_before(slot.host_epoch, current) {
                continue;
            }
            if slot.queue == NO_QUEUE {
                // Owed to the next chunk, not placed yet.
                let slot = &mut self.slots[i];
                if let Some(under) = slot.node_value.take() {
                    slot.staged = under;
                    slot.host_write = false;
                } else {
                    slot.host_write = false;
                    if slot.owed {
                        slot.owed = false;
                        self.owed -= 1;
                    }
                }
                continue;
            }
            let q = slot.queue as usize;
            let len = self.changes.queues[q].points.len();
            if len > 0 {
                self.changes.queues[q].points.remove(len - 1);
                self.grid.remove(q, len - 1, len);
            }
            let slot = &mut self.slots[i];
            match slot.node_value.take() {
                Some(under) => {
                    slot.staged = under;
                    slot.host_write = false;
                }
                None => {
                    // No point of this node's beneath it: the slot ends the
                    // chunk on what it delivered before, and is not a
                    // delivery of its own (a marker, current for this epoch).
                    slot.staged = slot.sent.unwrap_or(slot.staged);
                    slot.host_epoch = current;
                }
            }
        }
    }

    /// `value` (already normalized) for slot `i` at chunk frame `offset`,
    /// a grid point or not; `forced` sends it though the plugin has it from
    /// this node already.
    fn place(&mut self, i: usize, offset: Offset, value: f64, grid: bool, host: Option<u32>) {
        let forced = host.is_some();
        if let Some(epoch) = host
            && self.slots[i].host_write
            && self.slots[i].queue != NO_QUEUE
            && let Some(point) = self.changes.queues[self.slots[i].queue as usize]
                .points
                .last_mut()
        {
            // A host write stands on the host write before it: one point.
            point.value = Normalized::clamped(value);
            point.sample_offset = point.sample_offset.max(offset);
            self.slots[i].staged = value;
            self.slots[i].host_epoch = epoch;
            return;
        }
        // What this node's own sources have put in the chunk so far, if a host
        // write is about to stand on it.
        let prior_node = (self.slots[i].queue != NO_QUEUE && !self.slots[i].host_write)
            .then_some(self.slots[i].staged);
        let q = match self.slots[i].queue {
            NO_QUEUE => {
                let slot = &self.slots[i];
                if !forced && slot.sent == Some(value) {
                    // Unchanged: the plugin has it from this node already.
                    return;
                }
                let queue = u32::try_from(self.changes.queues.len()).unwrap_or(NO_QUEUE);
                if !self.changes.open_queue(slot.address) {
                    // Impossible by construction: a queue per slot, and the
                    // chunk has room for every slot. Refused rather than
                    // grown.
                    self.counters.dropped.add(1);
                    return;
                }
                self.slots[i].queue = queue;
                if !self.staged.push(u32::try_from(i).unwrap_or(u32::MAX)) {
                    // Impossible by construction: a staged entry per slot.
                    self.counters.dropped.add(1);
                    return;
                }
                self.grid.open(queue as usize);
                queue as usize
            }
            q => {
                let q = q as usize;
                let slot = &self.slots[i];
                if !forced && slot.host_write && slot.node_value.or(slot.sent) == Some(value) {
                    // The sources hold the value still after a host write: as
                    // placed earlier in this chunk beneath it (`node_value`),
                    // or, when no node point sits beneath the write (the write
                    // opened the queue), as last sent. `sent` is stale once
                    // the node has moved in this chunk.
                    return;
                }
                if self.changes.queues[q]
                    .points
                    .last()
                    .is_some_and(|p| p.value.get() == value)
                {
                    // The chunk already ends on it.
                    return;
                }
                q
            }
        };
        // Room of its own, or a block from the chunk's shared pool
        // (`make_room`); never grown, which would allocate.
        let mut merged = false;
        if !self.changes.make_room(q) {
            // Full: at its room, or at its floor with the pool spent. Grid
            // points go first.
            if grid {
                self.counters.grid_dropped.add(1);
                return;
            }
            let len = self.changes.queues[q].points.len();
            match self.grid.first(q, len) {
                Some(k) => {
                    self.changes.queues[q].points.remove(k);
                    self.grid.remove(q, k, len);
                    self.counters.grid_dropped.add(1);
                }
                None => {
                    // A queue of corners: the latest value replaces the
                    // latest point (`push_point`'s full-queue policy).
                    self.counters.merged.fetch_add(1, Ordering::Relaxed);
                    merged = true;
                }
            }
        } else if !forced {
            // A host write is not a point this node's sources moved.
            self.chunk_points += 1;
        }
        self.grid.fits(q, self.changes.queues[q].points.capacity());
        // Room now (its own, a block, or a grid point's), or a queue of
        // corners keeping its latest value (counted above).
        let stored = self
            .changes
            .push_point(q, offset, Normalized::clamped(value));
        if stored {
            let k = self.changes.queues[q].points.len() - 1;
            self.grid.set(q, k, grid);
        }
        // Staged only where the chunk now ends on it: stored, or merged into
        // the latest point (a queue that freed a grid point's slot always stores).
        if stored || merged {
            if forced {
                // The node's own latest value in the chunk, beneath the write;
                // when the write replaced the latest point (`merged`) that
                // value is not in the chunk and was never delivered.
                if prior_node.is_some() && !merged {
                    self.slots[i].node_value = prior_node;
                }
            } else {
                self.slots[i].node_value = None;
            }
            self.slots[i].staged = value;
            self.slots[i].host_write = forced;
            if let Some(epoch) = host {
                self.slots[i].host_epoch = epoch;
            }
        }
    }

    /// A chunk begins: what earlier chunks owe goes on its first frame.
    pub fn begin(&mut self) {
        if self.owed == 0 {
            return;
        }
        for i in 0..self.slots.len() {
            if self.slots[i].owed {
                self.slots[i].owed = false;
                let (value, host) = (self.slots[i].staged, self.slots[i].host_write);
                let epoch = self.slots[i].host_epoch;
                self.place(i, Offset::ZERO, value, false, host.then_some(epoch));
            }
        }
        self.owed = 0;
    }

    /// The chunk's changes, for the bridge to take: it swaps in a free buffer
    /// of the same room when they go.
    pub fn changes(&mut self) -> &mut ParameterChanges {
        &mut self.changes
    }

    /// What this node's own sources set in the chunk being filled, the newest
    /// value of each parameter: not a host write, which its own path tells the
    /// plugin's edit controller ([`ParamDelivery::write`]). Read before
    /// [`handed_off`](Self::handed_off) settles the chunk. Allocation-free.
    pub(crate) fn driven(&self) -> impl Iterator<Item = (ParamId, f64)> + '_ {
        self.staged.iter().filter_map(|&i| {
            let slot = &self.slots[i as usize];
            (!slot.host_write).then_some((slot.address, slot.staged))
        })
    }

    /// The chunk was submitted: its changes went with it (`delivered`), and
    /// each parameter's value is now the plugin's; or they did not, and
    /// each one's latest value is owed to the next chunk (counted as a
    /// deferred chunk). Allocation-free.
    pub fn handed_off(&mut self, delivered: bool) {
        if delivered {
            self.counters
                .sent
                .fetch_add(self.chunk_points, Ordering::Relaxed);
        } else if !self.staged.is_empty() {
            self.counters.deferred.fetch_add(1, Ordering::Relaxed);
        }
        self.settle(delivered);
    }

    /// The chunk being filled will never be submitted (a reset or a
    /// re-prepare drops it): its values are owed to the next chunk.
    pub(crate) fn abandon(&mut self) {
        self.settle(false);
    }

    fn settle(&mut self, delivered: bool) {
        for &i in &self.staged {
            let slot = &mut self.slots[i as usize];
            slot.queue = NO_QUEUE;
            if delivered {
                // What the node delivered: the value its own sources ended the
                // chunk on, which a host write after it does not replace.
                let delivered_value = slot
                    .node_value
                    .take()
                    .or_else(|| (!slot.host_write).then_some(slot.staged));
                if let Some(value) = delivered_value {
                    slot.sent = Some(value);
                    if let Some(m) = self.record.values.get(slot.mirror as usize) {
                        m.store(value.to_bits(), Ordering::Release);
                    }
                }
                slot.host_write = false;
            } else if !slot.owed {
                slot.owed = true;
                self.owed += 1;
            }
        }
        self.staged.clear();
        self.chunk_points = 0;
        // After a hand-off this is the free buffer swapped in, already
        // empty; otherwise it still holds the chunk. Keeps its capacity.
        self.changes.clear();
    }
}

impl DeliveryCounters {
    /// `n` MIDI events the node did not deliver. RT-safe: one relaxed add
    /// through the stored writer.
    pub(crate) fn count_midi_dropped(&self, n: u64) {
        self.midi_dropped.add(n);
    }

    /// `n` transport changes the chunk had no room for. RT-safe: one relaxed
    /// add.
    pub(crate) fn count_transport_dropped(&self, n: u64) {
        self.transport_dropped.add(n);
    }

    /// Transport changes since the plugin was bound that did not fit in a
    /// chunk: see
    /// [`NodeControls::dropped_transport_changes`](super::NodeControls::dropped_transport_changes).
    /// RT-safe: one relaxed load.
    pub fn dropped_transport_changes(&self) -> u64 {
        self.transport_dropped.get()
    }

    /// Add the bridge thread's count to
    /// [`dropped_midi_in`](Self::dropped_midi_in). Once, at bind;
    /// a second call is ignored.
    pub fn attach_bridge_midi(&self, cell: Tally<u64>) {
        let _ = self.bridge_midi_dropped.set(cell);
    }

    /// MIDI events on the node's event input that never reached the
    /// plugin's host, since the plugin was bound: see
    /// [`NodeControls::dropped_midi_in`](super::NodeControls::dropped_midi_in).
    /// RT-safe: two relaxed loads.
    pub fn dropped_midi_in(&self) -> u64 {
        let bridge = self.bridge_midi_dropped.get().map_or(0, Tally::get);
        self.midi_dropped.get() + bridge
    }
}

#[cfg(test)]
mod tests;
