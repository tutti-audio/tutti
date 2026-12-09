//! Transport commands: play, stop, seek, tempo and loop, each at an [`At`].
//!
//! A command meant to happen during playback says when:
//! [`MotionFsm::schedule`](super::MotionFsm::schedule) takes an `At` and
//! there is no untimed overload of it. [`MotionFsm::send`](super::MotionFsm::send)
//! is `schedule` at `At::NextBlock`, through the same queue, so commands due
//! on one frame apply in the order they were sent. The
//! [`TransportSettings`](super::TransportSettings) stores are values read
//! once per block, not commands.
//!
//! # The queue
//!
//! A preallocated MPMC ring and a
//! credit count beside it. A command holds one credit from `schedule` until
//! the engine applies it (or it is cancelled), so there are never more than
//! `SCHEDULE_CAPACITY` timed commands in flight, plus [`IMMEDIATE_RESERVE`]
//! more that only `At::NextBlock` may take (a stop is never refused by a
//! backlog of waiting commands): the ring's push cannot fail, and neither
//! can the audio thread's move into its pending list, which is allocated
//! at the sum up front. With every credit held, `schedule` refuses the
//! command and hands it back ([`TimedError::Full`]). That is the back-pressure:
//! nothing is dropped on either side. A beat-timed command holds its credit
//! while it waits for its beat, which is why
//! [`cancel_scheduled`](super::MotionFsm::cancel_scheduled) exists.
//!
//! # Where they are applied
//!
//! By `Engine::process`, on the command's frame:
//! the engine cuts the block's *transport* there (see the engine docs). Late
//! commands (a frame already past, a beat continuous playback already
//! crossed) land at the start of the next block and are counted, never
//! dropped. Nothing but an engine drains this queue.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crossbeam_queue::ArrayQueue;
use tutti_rt::{Handback, Handoff, Mutex, Rt, handoff};
use tutti_units::{At, Beat, Frame};

use super::command::MotionCommand;
use super::loop_region::LoopEdit;

/// One take of a session: the number its take events carry. Minted by the
/// transport whose recording it starts and stops
/// ([`MotionFsm::next_take_id`](super::MotionFsm::next_take_id)), so no two
/// takes on one transport share an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, tutti_rt::Id)]
pub struct TakeId(std::num::NonZeroU64);

/// The most takes recording at once: the audio side's set of
/// [`Recording`] ids has this many places, and a session's control side
/// admits no more.
pub const RECORDING_CAPACITY: usize = 16;

/// A take counting in, starting or ending its recording, as a timed transport
/// command: the transport is recording while any take is, and counting in
/// while any take is.
///
/// Only a take sends one, and only the session's control side does
/// ([`TransportCommand::Recording`]); an app records through a take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recording {
    /// The take's count-in begins: the transport reads as counting in from the
    /// command's frame until the take's `Start` or `Stop` is applied. A take
    /// already counting in or recording is left as it is.
    CountIn(TakeId),
    /// The take begins recording: the transport reads as recording from the
    /// command's frame. A take already recording is left as it is.
    Start(TakeId),
    /// The take stops recording and counting in. A take that is in neither is
    /// left alone, and a `CountIn` or `Start` of it still waiting for its
    /// frame is dropped, so a take stopped before its punch-in never records.
    Stop(TakeId),
}

/// Scheduled transport commands that may be in flight at once: sent and not
/// yet applied or cancelled.
pub const SCHEDULE_CAPACITY: usize = 64;

/// Credits only `At::NextBlock` commands (and so [`send`](super::MotionFsm::send))
/// may take beyond [`SCHEDULE_CAPACITY`], so a backlog of commands waiting
/// for a frame or a beat cannot refuse a stop button.
pub const IMMEDIATE_RESERVE: usize = 8;

/// Commands in flight at most: the ring and the pending list are sized to it.
const IN_FLIGHT_MAX: usize = SCHEDULE_CAPACITY + IMMEDIATE_RESERVE;

/// A transport change that can be scheduled for a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransportCommand {
    /// A motion change (play, stop, seek, scrub): the state machine decides
    /// whether it applies, exactly as for
    /// [`send`](super::MotionFsm::send).
    Motion(MotionCommand),
    /// Edit the loop region: move its bounds, or arm or disarm it
    /// ([`LoopEdit`]). The engine owns the region, so this is the only way
    /// to change it.
    Loop(LoopEdit),
    /// A take starts or stops recording ([`Recording`]). Unlike a loop edit
    /// it survives [`cancel_scheduled`](super::MotionFsm::cancel_scheduled),
    /// as an `At::NextBlock` command does: a take's end is never taken back.
    Recording(Recording),
}

impl From<Recording> for TransportCommand {
    fn from(recording: Recording) -> Self {
        Self::Recording(recording)
    }
}

impl From<LoopEdit> for TransportCommand {
    fn from(edit: LoopEdit) -> Self {
        Self::Loop(edit)
    }
}

impl From<MotionCommand> for TransportCommand {
    fn from(event: MotionCommand) -> Self {
        Self::Motion(event)
    }
}

/// Why a timed command was refused instead of queued for the timeline. Each
/// variant hands the command `E` back, so a caller can retry or reroute it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TimedError<E: std::fmt::Debug> {
    /// [`SCHEDULE_CAPACITY`] commands were in flight (or
    /// [`IMMEDIATE_RESERVE`] more, for one due at the next block), so the
    /// command was not sent, whatever time it was for. Retry it once the
    /// engine has applied some.
    #[error("transport command queue full; {0:?} not sent")]
    Full(E),
    /// A command that starts the transport rolling was timed at a beat while
    /// the transport is stopped. A beat has a frame only once the transport
    /// rolls, so the command would wait for a playback that only it can
    /// start, and never fire. Start the transport first, or time it at a
    /// frame or the next block. The session's `TransportHandle::schedule`
    /// returns it; [`MotionFsm`](super::MotionFsm)'s own sends never do.
    #[error("{0:?} cannot fire: a stopped transport never reaches a beat")]
    BeatWhileStopped(E),
}

impl<E: std::fmt::Debug> TimedError<E> {
    /// The command that was not sent.
    pub fn into_inner(self) -> E {
        match self {
            Self::Full(command) | Self::BeatWhileStopped(command) => command,
        }
    }

    /// The same refusal, with the command converted by `f`.
    pub fn map<F: std::fmt::Debug>(self, f: impl FnOnce(E) -> F) -> TimedError<F> {
        match self {
            Self::Full(command) => TimedError::Full(f(command)),
            Self::BeatWhileStopped(command) => TimedError::BeatWhileStopped(f(command)),
        }
    }
}

/// Every credit was held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoCredit;

/// When a command in flight is due.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Due {
    NextBlock,
    /// A frame, unrounded: a rate change moves it by `new / old`
    /// (`CommandQueueAudio::rescale`), and the frame it is due at is this
    /// rounded to the nearest, so two changes in a row round once rather
    /// than twice (the graph executor's `CommandRx::rescale` keeps the same
    /// figure).
    Frame {
        exact: f64,
    },
    Beat(Beat),
}

impl From<At> for Due {
    fn from(at: At) -> Self {
        match at {
            At::NextBlock => Self::NextBlock,
            At::Frame(frame) => Self::Frame {
                exact: frame.get() as f64,
            },
            At::Beat(beat) => Self::Beat(beat),
        }
    }
}

/// A rate change the control thread announced, as the audio side consumes it.
#[derive(Clone, Copy)]
struct RateChange {
    /// The first `seq` written in the new rate's frames.
    first_new: u64,
}

impl RateChange {
    /// Whether `command` was written in the old rate's frames.
    fn rescales(self, command: &Scheduled) -> bool {
        command.seq < self.first_new
    }
}

/// One command in flight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scheduled {
    due: Due,
    command: TransportCommand,
    /// Send order: the tie-break between commands due on one frame, and what
    /// a cancel compares against.
    seq: u64,
}

impl Scheduled {
    /// When the command applies.
    pub fn at(&self) -> At {
        match self.due {
            Due::NextBlock => At::NextBlock,
            Due::Frame { exact } => At::Frame(Frame::nearest(exact)),
            Due::Beat(beat) => At::Beat(beat),
        }
    }

    /// What it does.
    pub fn command(&self) -> TransportCommand {
        self.command
    }

    /// The send order, the tie-break between commands due on one frame.
    pub fn seq(&self) -> u64 {
        self.seq
    }
}

/// Both sides of the queue. Clone shares every field.
#[derive(Clone)]
pub(crate) struct CommandQueue {
    queue: Arc<ArrayQueue<Scheduled>>,
    /// Commands in flight: sent, not yet applied or cancelled.
    credit: Arc<AtomicUsize>,
    next_seq: Arc<AtomicU64>,
    /// Every command with a lower `seq` is cancelled.
    cancel_before: Arc<AtomicU64>,
    late: Arc<AtomicU64>,
    /// The first `seq` sent after the control thread announced a rate change
    /// ([`mark_rate_change`](Self::mark_rate_change)): a command below it was
    /// written in the old rate's frames, one at or above it in the new
    /// one's. `u64::MAX` when nothing was announced, so every command in
    /// flight is taken to be old (a graph re-rated without telling the
    /// transport).
    rescale_before: Arc<AtomicU64>,
    /// The pending list, lent to the [`CommandQueueAudio`] that holds it: it
    /// comes back when that drops, so a command still waiting (a beat not
    /// yet reached) outlives the engine that gathered it, with its credit.
    carry: Arc<Lent<Vec<Scheduled>>>,
}

/// The audio end of a [`Lent`] value, until it is handed back.
pub(crate) struct Half<T>(Option<Rt<T>>);

impl<T> Half<T> {
    /// The value, `None` once handed back.
    pub(crate) fn get(&mut self) -> Option<&mut T> {
        self.0.as_mut()?.held()
    }

    /// Drops the audio end now: the value goes back to its [`Lent`].
    /// Idempotent.
    pub(crate) fn hand_back(&mut self) {
        drop(self.0.take());
    }
}

/// A value lent to one audio half at a time, and back when that half drops.
///
/// The control end of a [`handoff`] whose audio end holds the value, or
/// holds it back in the handoff's orphan cell once dropped: the value is in
/// the handoff either way. [`borrow`](Self::borrow) takes it back from a
/// dropped half and lends it to a new pair, so a half that is alive keeps it
/// and a second borrow is refused. Control side: the audio end never
/// destroys the value.
pub(crate) struct Lent<T: Send>(Mutex<Handoff<T>>);

impl<T: Send> Lent<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Mutex::new(Self::seat(value).0))
    }

    /// A new pair whose audio end already holds `value`.
    pub(crate) fn seat(value: T) -> (Handoff<T>, Rt<T>) {
        let (mut end, mut rt) = handoff();
        if end.lend(value).is_err() {
            unreachable!("a new handoff is empty and its audio end is not gone");
        }
        let _ = rt.poll(|_| {});
        (end, rt)
    }

    /// The audio half holding the value, or `None` while another is alive.
    pub(crate) fn borrow(&self) -> Option<Half<T>> {
        let mut end = self.0.lock();
        let value = end
            .recall(())
            .or_else(|| end.take().map(Handback::into_inner))?;
        let (next, rt) = Self::seat(value);
        *end = next;
        Some(Half(Some(rt)))
    }
}

impl std::fmt::Debug for CommandQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandQueue").finish_non_exhaustive()
    }
}

impl CommandQueue {
    pub(crate) fn new() -> Self {
        Self {
            carry: Arc::new(Lent::new(Vec::with_capacity(IN_FLIGHT_MAX))),
            queue: Arc::new(ArrayQueue::new(IN_FLIGHT_MAX)),
            credit: Arc::new(AtomicUsize::new(0)),
            next_seq: Arc::new(AtomicU64::new(0)),
            cancel_before: Arc::new(AtomicU64::new(0)),
            late: Arc::new(AtomicU64::new(0)),
            rescale_before: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }

    /// Send, or refuse when every credit is held; the caller still owns the command.
    pub(crate) fn send(&self, at: At, command: TransportCommand) -> Result<(), NoCredit> {
        let mut held = self.credit.load(Ordering::Acquire);
        loop {
            let limit = match at {
                At::NextBlock => IN_FLIGHT_MAX,
                _ => SCHEDULE_CAPACITY,
            };
            if held >= limit {
                return Err(NoCredit);
            }
            match self.credit.compare_exchange_weak(
                held,
                held + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => held = now,
            }
        }
        let seq = self.next_seq.fetch_add(1, Ordering::AcqRel);
        // Cannot fail: the ring holds at most the commands in flight, and the
        // credit just taken keeps those at or under its capacity.
        self.queue
            .push(Scheduled {
                due: at.into(),
                command,
                seq,
            })
            .expect("credit bounds the ring");
        Ok(())
    }

    /// Cancel every timed command sent so far that has not been applied.
    /// `At::NextBlock` commands are not waiting for a time and stand, and so
    /// do [`Recording`] commands.
    pub(crate) fn cancel_all(&self) {
        self.cancel_before
            .store(self.next_seq.load(Ordering::Acquire), Ordering::Release);
    }

    /// Commands in flight.
    pub(crate) fn outstanding(&self) -> usize {
        self.credit.load(Ordering::Acquire)
    }

    /// Commands that landed late.
    pub(crate) fn late(&self) -> u64 {
        self.late.load(Ordering::Relaxed)
    }

    /// Control thread: the device rate is changing, and every command sent
    /// from here on is written in the new rate's frames. The boundary
    /// `CommandQueueAudio::rescale` keeps to — the same rule as the
    /// executor's own schedule (`Editor::reprepare`), where a commit's
    /// sequence number is the boundary; here it is the send order.
    pub(crate) fn mark_rate_change(&self) {
        self.rescale_before
            .store(self.next_seq.load(Ordering::Acquire), Ordering::Release);
    }
}

/// The audio thread's half of a [`CommandQueue`]: the commands pulled off the
/// ring and not yet due, in a list reserved at its in-flight maximum and owned
/// by the one value that walks them. Only a [`TransportAudio`](super::TransportAudio)
/// holds one, so nothing else can reach the list, and a command leaves it
/// only through [`take`](Self::take), which gives its credit back.
pub(crate) struct CommandQueueAudio {
    shared: CommandQueue,
    pending: Half<Vec<Scheduled>>,
}

impl Drop for CommandQueueAudio {
    fn drop(&mut self) {
        self.hand_back();
    }
}

impl CommandQueueAudio {
    /// Takes the pending list the last audio side handed back. Control
    /// thread: a second audio side over the same schedule (only a test
    /// builds one; the transport hands out one) starts with an empty list
    /// of its own, allocated here.
    pub(crate) fn new(shared: CommandQueue) -> Self {
        let pending = shared.borrow_pending();
        Self { shared, pending }
    }

    /// Hands the pending list back to the schedule, commands and credits
    /// together, for the next audio side. Idempotent; the list moves, so no
    /// allocation.
    pub(crate) fn hand_back(&mut self) {
        self.pending.hand_back();
    }

    /// Move what was sent into the pending list and drop what was cancelled.
    /// Never allocates: the list was reserved at its in-flight maximum, and
    /// the credit keeps it under that.
    pub(crate) fn drain_commands(&mut self) {
        let Some(pending) = self.pending.get() else {
            return;
        };
        while let Some(cmd) = self.shared.pop_sent() {
            debug_assert!(pending.len() < pending.capacity(), "credit bounds the list");
            pending.push(cmd);
        }
        let cancel_before = self.shared.cancel_before.load(Ordering::Acquire);
        let before = pending.len();
        // An `At::NextBlock` command is not waiting for a time, so a cancel
        // does not take it back (a `send(Stop)` stands); nor is a take's
        // `Recording`, which is never taken back.
        pending.retain(|c| {
            c.seq >= cancel_before
                || c.due == Due::NextBlock
                || matches!(c.command, TransportCommand::Recording(_))
        });
        self.shared.release(before - pending.len());
    }

    /// The pending command that comes first by `due`, as of the last
    /// [`drain_commands`](Self::drain_commands): `due` answers `Some((k, late))`
    /// for a command that is due `k` frames on (or `late`), and the least `k`
    /// wins, send order breaking ties. Returns `(k, index, late)`, the index
    /// [`take`](Self::take) removes.
    pub(crate) fn earliest(
        &mut self,
        mut due: impl FnMut(&Scheduled) -> Option<(usize, bool)>,
    ) -> Option<(usize, usize, bool)> {
        let pending = self.pending.get()?;
        let mut best: Option<(usize, usize, bool)> = None;
        for (i, cmd) in pending.iter().enumerate() {
            let Some((k, late)) = due(cmd) else { continue };
            let earlier = best.is_none_or(|(best_k, best_i, _)| {
                k < best_k || (k == best_k && cmd.seq < pending[best_i].seq)
            });
            if earlier {
                best = Some((k, i, late));
            }
        }
        best
    }

    /// The least of what `read` makes of each pending command that it reads
    /// one off.
    pub(crate) fn least<T: Ord>(&mut self, read: impl FnMut(&Scheduled) -> Option<T>) -> Option<T> {
        self.pending.get()?.iter().filter_map(read).min()
    }

    /// The commands sent and not yet applied, as of the last
    /// [`drain_commands`](Self::drain_commands).
    #[cfg(test)]
    pub(crate) fn pending(&mut self) -> &[Scheduled] {
        self.pending.get().map_or(&[], |list| list)
    }

    /// Removes command `i` to apply it, giving its credit back, and counts
    /// it late when it is. The one way out of the list, so a removal cannot
    /// leak its credit or forget the count. `i` is an index
    /// [`earliest`](Self::earliest) answered, so the list is not handed back.
    pub(crate) fn take(&mut self, i: usize, late: bool) -> Scheduled {
        let pending = self.pending.get().expect("an index names a held list");
        let command = pending.swap_remove(i);
        self.shared.release(1);
        if late {
            self.shared.count_late();
        }
        command
    }

    /// Drops every `CountIn(id)` and `Start(id)` still waiting for its time,
    /// giving each credit back without counting it late: a take stopped
    /// before its punch-in never counts in or records.
    pub(crate) fn drop_waiting(&mut self, id: TakeId) {
        let waiting = [
            TransportCommand::Recording(Recording::CountIn(id)),
            TransportCommand::Recording(Recording::Start(id)),
        ];
        // Backwards, so the element a removal swaps into place was visited.
        let len = self.pending.get().map_or(0, |pending| pending.len());
        for i in (0..len).rev() {
            if self
                .pending
                .get()
                .is_some_and(|p| waiting.contains(&p[i].command))
            {
                self.take(i, false);
            }
        }
    }

    /// The engine's frame clock moved to a rate `ratio` times the old one
    /// (new / old), so every `At::Frame` command written at the old rate
    /// moves to the same wall-clock time at the new rate, rounded to the
    /// nearest frame. `At::Beat` and `At::NextBlock` are not in frames and
    /// stay.
    ///
    /// "Written at the old rate" is a command sent before the last
    /// `mark_rate_change`; one sent after it is already in the new rate's
    /// frames and is left alone (rescaling it would move it twice). With no
    /// mark, every command in flight is taken to be old. The mark is consumed
    /// here. Never allocates.
    pub(crate) fn rescale(&mut self, ratio: f64) {
        let change = self.shared.take_rate_change();
        self.drain_commands();
        let Some(pending) = self.pending.get() else {
            return;
        };
        for cmd in pending.iter_mut() {
            if !change.rescales(cmd) {
                continue;
            }
            if let Due::Frame { exact } = &mut cmd.due {
                *exact *= ratio;
            }
        }
    }
}

impl CommandQueue {
    /// Audio thread: the oldest command sent and not yet taken off the ring.
    fn pop_sent(&self) -> Option<Scheduled> {
        self.queue.pop()
    }

    /// The pending list the last audio side handed back, or a fresh one
    /// allocated here (control thread) while another audio side holds it.
    fn borrow_pending(&self) -> Half<Vec<Scheduled>> {
        self.carry
            .borrow()
            .unwrap_or_else(|| Half(Some(Lent::seat(Vec::with_capacity(IN_FLIGHT_MAX)).1)))
    }

    /// The rate change announced since the last call, consumed: whether a
    /// command was written before it, in the old rate's frames. With none
    /// announced, every command is taken to be old.
    fn take_rate_change(&self) -> RateChange {
        RateChange {
            first_new: self.rescale_before.swap(u64::MAX, Ordering::AcqRel),
        }
    }

    fn release(&self, n: usize) {
        if n > 0 {
            self.credit.fetch_sub(n, Ordering::AcqRel);
        }
    }

    fn count_late(&self) {
        self.late.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The credit is the back-pressure: with every one held the command is
    /// handed back, and applying one frees one.
    #[test]
    fn a_full_schedule_refuses_and_hands_the_command_back() {
        let s = CommandQueue::new();
        let play = TransportCommand::Motion(MotionCommand::Play);
        for i in 0..SCHEDULE_CAPACITY {
            s.send(At::Frame(Frame::new(i as u64)), play).expect("room");
        }
        let at = At::Frame(Frame::new(99));
        assert_eq!(s.send(at, play), Err(NoCredit));
        let mut audio = CommandQueueAudio::new(s.clone());
        audio.drain_commands();
        assert_eq!(audio.pending().len(), SCHEDULE_CAPACITY);
        audio.take(0, false);
        s.send(at, play).expect("one credit back");
    }

    /// Timed commands cannot use the immediate reserve: the 65th is refused
    /// while `IMMEDIATE_RESERVE` immediate commands still fit, and the next
    /// is handed back.
    #[test]
    fn immediate_commands_have_a_reserve_timed_ones_cannot_use() {
        let s = CommandQueue::new();
        let play = TransportCommand::Motion(MotionCommand::Play);
        for i in 0..SCHEDULE_CAPACITY {
            s.send(At::Beat(tutti_units::Beat::new(1000.0 + i as f64)), play)
                .expect("room");
        }
        assert!(s.send(At::Frame(Frame::new(0)), play).is_err());
        for _ in 0..IMMEDIATE_RESERVE {
            s.send(At::NextBlock, play).expect("reserve");
        }
        assert_eq!(s.send(At::NextBlock, play), Err(NoCredit));
        assert_eq!(s.outstanding(), SCHEDULE_CAPACITY + IMMEDIATE_RESERVE);
    }

    /// Cancelling drops what was sent before it, frees its credit, and
    /// leaves later commands alone.
    #[test]
    fn cancel_drops_what_was_sent_before_it() {
        let s = CommandQueue::new();
        let play = TransportCommand::Motion(MotionCommand::Play);
        s.send(At::Frame(Frame::new(10)), play).expect("room");
        s.send(At::Frame(Frame::new(20)), play).expect("room");
        s.cancel_all();
        s.send(At::Frame(Frame::new(30)), play).expect("room");
        let mut audio = CommandQueueAudio::new(s.clone());
        audio.drain_commands();
        assert_eq!(audio.pending().len(), 1);
        assert_eq!(audio.pending()[0].at(), At::Frame(Frame::new(30)));
        assert_eq!(s.outstanding(), 1);
    }

    /// A second audio side over a schedule whose list is out starts with a
    /// list of its own, and the first keeps its commands; once the list is
    /// handed back (twice, idempotently) the next side finds it, credit and
    /// all.
    #[test]
    fn the_pending_list_goes_to_one_audio_side_and_returns_once() {
        let s = CommandQueue::new();
        let play = TransportCommand::Motion(MotionCommand::Play);
        s.send(At::Frame(Frame::new(10)), play).expect("room");
        let mut first = CommandQueueAudio::new(s.clone());
        first.drain_commands();

        let mut stranger = CommandQueueAudio::new(s.clone());
        stranger.drain_commands();
        assert!(
            stranger.pending().is_empty(),
            "the list is out: a fresh one"
        );
        drop(stranger);
        assert_eq!(first.pending().len(), 1, "the holder keeps its commands");

        first.hand_back();
        first.hand_back();
        drop(first);
        let mut next = CommandQueueAudio::new(s.clone());
        assert_eq!(next.pending().len(), 1, "back, with its command");
        assert_eq!(s.outstanding(), 1, "and its credit");
        assert!(
            CommandQueueAudio::new(s).pending().is_empty(),
            "handed back once: the list is out again"
        );
    }
}
