//! The motion state machine and its published outputs.
//!
//! This is the *decision* half of the transport. The UI enqueues a
//! [`MotionCommand`] through the control handle, [`MotionFsm`]; the engine
//! owns the audio half, `MotionAudio`, and applies each command to its FSM,
//! which decides what actually happens (a `Play` while already rolling is a no-op,
//! a `Stop` while rolling becomes a declick fade) and publishes the result to
//! whoever needs it.
//!
//! Two published outputs, one per consumer:
//!
//! | output | consumer | why it can't be read from the FSM directly |
//! |---|---|---|
//! | `motion` (crate-private) | the transport's `Timeline`, and the session's playhead | the FSM is the engine's |
//! | `seek` ([`PendingSeek`]) | `TransportClock` | consumed once per buffer |
//!
//! The settings half — tempo — lives in
//! [`TransportSettings`] and is not routed through
//! this queue: nothing decides those, they are just values. The loop region
//! is the engine's: an edit is a scheduled
//! [`TransportCommand::Loop`], and
//! [`MotionFsm::loop_region`] reads what the engine published. The takes
//! recording are the engine's too: a take's start and stop are scheduled
//! [`TransportCommand::Recording`]s.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::command::MotionCommand;
use super::fsm::{DeclickOutcome, Settled, TransitionResult, TransportFsm};
use super::loop_region::{LoopOwner, LoopReader, LoopRegion};
use super::settings::TransportSettings;
use super::state::PendingSeek;
use super::timed::{
    CommandQueue, CommandQueueAudio, Half, Lent, RECORDING_CAPACITY, Recording, TakeId, TimedError,
    TransportCommand,
};
use std::sync::atomic::AtomicU8;
use tutti_rt::Mint;
use tutti_units::At;
use tutti_units::Beat;

pub use super::fsm::MotionState;

/// The control handle of the transport's motion machine: send and schedule
/// commands, read what the machine published.
///
/// Clone shares every field — this is a handle, not a value. The state
/// machine itself is the `Engine`'s while one runs over
/// this transport, and comes back here when that engine is dropped.
#[derive(Clone)]
pub struct MotionFsm {
    /// Published mirror of the FSM's motion, so the UI can read it without
    /// reaching the engine.
    motion: Arc<AtomicU8>,
    /// Pending absolute jump. Consumed by `TransportClock` once per buffer.
    pub(crate) seek: PendingSeek,
    /// The FSM writes the playhead on a locate, and pausedness tracks motion,
    /// so it needs the settings it publishes into.
    settings: TransportSettings,
    /// Every command, applied by the engine on its frame. See
    /// [`schedule`](Self::schedule).
    timed: CommandQueue,
    /// The one FSM and loop region, lent to the [`MotionAudio`] that holds
    /// them: [`audio`](Self::audio) borrows it, the audio half's drop returns
    /// it, so their state outlives the engine that ran them.
    home: Arc<Lent<Home>>,
    /// The read side of the loop region the engine publishes.
    loop_region: LoopReader,
    /// Numbers the takes recording on this transport, shared by every clone.
    takes: Arc<Mint>,
}

/// What outlives an engine: the FSM, the loop region and the takes recording.
struct Home {
    fsm: TransportFsm,
    owner: LoopOwner,
    recording: Recordings,
}

/// Where a take is between its count-in and its stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    CountingIn,
    Recording,
}

/// What the takes read as, together: the one reading of the set
/// ([`MotionFsm::takes`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TakesReading {
    /// Whether any take is recording.
    pub recording: bool,
    /// Whether any take is counting in, even while another records.
    pub counting_in: bool,
}

/// The takes recording or counting in, in a fixed set: no allocation, so it
/// is the audio thread's to edit.
#[derive(Clone, Copy, Debug, Default)]
struct Recordings {
    takes: [Option<(TakeId, Phase)>; RECORDING_CAPACITY],
}

impl Recordings {
    /// Puts `id` in `phase`, adding it when it is not in. `false` when the
    /// set is full, which the session's control side keeps from happening.
    fn set(&mut self, id: TakeId, phase: Phase) -> bool {
        let index = self
            .takes
            .iter()
            .position(|place| place.is_some_and(|(taken, _)| taken == id))
            .or_else(|| self.takes.iter().position(Option::is_none));
        match index {
            Some(i) => {
                self.takes[i] = Some((id, phase));
                true
            }
            None => false,
        }
    }

    /// Starts `id`'s count-in; a take already in the set is left as it is.
    fn count_in(&mut self, id: TakeId) -> bool {
        self.takes.iter().flatten().any(|&(taken, _)| taken == id)
            || self.set(id, Phase::CountingIn)
    }

    /// Removes `id`; one not in is left alone.
    fn remove(&mut self, id: TakeId) {
        for place in &mut self.takes {
            if place.is_some_and(|(taken, _)| taken == id) {
                *place = None;
            }
        }
    }

    fn reading(&self) -> TakesReading {
        let any = |phase| self.takes.iter().flatten().any(|&(_, p)| p == phase);
        TakesReading {
            recording: any(Phase::Recording),
            counting_in: any(Phase::CountingIn),
        }
    }
}

/// Reports the *published* state only. The FSM is the engine's.
impl core::fmt::Debug for MotionFsm {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MotionFsm")
            .field("motion", &self.motion())
            .field("scheduled", &self.timed.outstanding())
            .field("seek_pending", &self.seek.is_pending())
            .finish_non_exhaustive()
    }
}

impl MotionFsm {
    /// Creates a stopped machine publishing into `settings`, with an empty queue.
    #[must_use]
    pub fn new(settings: TransportSettings) -> Self {
        let (owner, loop_region) = LoopOwner::new();
        let home = Arc::new(Lent::new(Home {
            fsm: TransportFsm::Stopped,
            owner,
            recording: Recordings::default(),
        }));
        Self {
            motion: Arc::new(AtomicU8::new(MotionState::Stopped.into())),
            seek: PendingSeek::new(),
            settings,
            timed: CommandQueue::new(),
            home,
            loop_region,
            takes: Arc::new(Mint::new()),
        }
    }

    /// The id of the next take to record on this transport: no two takes on
    /// it, from any clone of this handle, share one.
    #[must_use]
    pub fn next_take_id(&self) -> TakeId {
        TakeId::mint(&self.takes)
    }

    /// The loop region the engine holds, as of its last edit: the bounds
    /// (kept while disarmed) and whether looping is armed. A copy of one
    /// write, never the start of one edit and the end of another. Any
    /// thread; wait-free but for a retry while a write is in flight.
    ///
    /// An edit ([`schedule`](Self::schedule) a
    /// [`LoopEdit`](super::LoopEdit)) shows here once the engine has applied
    /// it, so a read right after the call can still see the old region.
    #[must_use]
    pub fn loop_region(&self) -> LoopRegion {
        self.loop_region.read()
    }

    /// The audio half: the FSM, taken out of this handle until the
    /// returned value is dropped. `None` while another holds it (on this
    /// handle or a clone), so there is one FSM per transport.
    pub(crate) fn audio(&self) -> Option<MotionAudio> {
        Some(MotionAudio {
            home: self.home.borrow()?,
            motion: Arc::clone(&self.motion),
            seek: self.seek.clone(),
            settings: self.settings.clone(),
        })
    }

    /// Requests a transport change **at a time**: a play, stop or seek
    /// ([`MotionCommand`]), a tempo or a loop edit ([`TransportCommand`]).
    /// Lock-free, callable from any thread, never allocates.
    ///
    /// The engine applies it on its frame, sample-accurately
    /// (`Engine::process`):
    ///
    /// - an [`At::Frame`] on the engine's frame clock, the executor's
    ///   (`tutti_graph::Executor::frame`): it tracks device time, advances
    ///   while a re-prepare has the graph suspended, and is rescaled to the
    ///   same wall-clock time on a rate change. A command still in flight
    ///   when the engine adopts a new rate moves to the same wall-clock time
    ///   (nearest frame); one sent after that is read at the new rate;
    /// - an [`At::Beat`] on the first frame at or after that beat once
    ///   playback reaches it;
    /// - an [`At::NextBlock`] at the next block's first frame.
    ///
    /// Commands due on one frame apply in the order they were sent.
    ///
    /// A **declicked** stop or seek (`FadeOut::Declick`) is where a time
    /// pays off: the engine sees it coming and fades the old audio out so it
    /// reaches zero exactly on the command's frame, then fades back in from
    /// there, with no gain step anywhere. The same command sent as `At::NextBlock` (or
    /// [`send`](Self::send), or late) has no lead: the old audio ends on the
    /// block's first frame and the new one fades in. See the engine's module
    /// docs. A frame
    /// already past, a beat continuous playback already crossed, or a
    /// command past a block's cut bound
    /// ([`MAX_TRANSPORT_CHANGES`](tutti_graph_node::MAX_TRANSPORT_CHANGES)) lands
    /// at the start of the next block and is counted
    /// ([`late_command_count`](Self::late_command_count)); an `At::NextBlock` needs no
    /// cut and is never late. A beat a seek or loop jumped over waits until
    /// playback reaches it, holding its credit;
    /// [`cancel_scheduled`](Self::cancel_scheduled) takes it back.
    ///
    /// [`send`](Self::send) is this method at `At::NextBlock`, and the
    /// two share one queue: commands apply in the order they were sent when
    /// they are due on the same frame. This method has no untimed form of its
    /// own, so "whenever" is spelled out as `At::NextBlock`.
    ///
    /// With no engine running over the transport, commands stay in flight,
    /// up to [`SCHEDULE_CAPACITY`](super::SCHEDULE_CAPACITY) (64), and past
    /// that this returns [`TimedError::Full`].
    /// Loop edits share those credits and are not coalesced: send a dragged
    /// brace's edit on release ([`LoopEdit`](super::LoopEdit)).
    ///
    /// # Errors
    ///
    /// Returns [`TimedError::Full`] when
    /// [`SCHEDULE_CAPACITY`](super::SCHEDULE_CAPACITY) commands are in flight:
    /// nothing was sent, and the command is handed back inside it.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_units::{At, Beat, Frame};
    /// use tutti_timeline::{MotionCommand, Transport};
    ///
    /// let transport = Transport::new(tutti_units::SampleRate::SR_48K);
    /// // Start rolling one second into the stream, stop at beat 16.
    /// transport.motion().schedule(At::Frame(Frame::new(48_000)), MotionCommand::Play)?;
    /// transport.motion().schedule(At::Beat(Beat::new(16.0)), MotionCommand::stop())?;
    /// assert_eq!(transport.motion().scheduled_outstanding(), 2);
    /// # Ok::<_, tutti_timeline::TimedError<MotionCommand>>(())
    /// ```
    pub fn schedule<C: Into<TransportCommand> + Copy + std::fmt::Debug>(
        &self,
        at: At,
        command: C,
    ) -> Result<(), TimedError<C>> {
        self.timed
            .send(at, command.into())
            .map_err(|_| TimedError::Full(command))
    }

    /// Takes back every command waiting for a frame or a beat that has not
    /// been applied, and frees their credit. [`At::NextBlock`] commands,
    /// [`send`](Self::send) among them, are not waiting for a time
    /// and stand: a stop sent just before a cancel still stops. A timed
    /// [`LoopEdit`](super::LoopEdit) is taken back too, so the loop region
    /// stays as the engine last applied it. (A rate change does not drop
    /// commands; it only moves `At::Frame` ones.) Takes effect at the
    /// engine's next block.
    ///
    /// A take's [`Recording`] command is not taken back either: a take's
    /// start or stop is never lost.
    pub fn cancel_scheduled(&self) {
        self.timed.cancel_all();
    }

    /// Scheduled commands in flight: sent, and not yet applied or cancelled.
    pub fn scheduled_outstanding(&self) -> usize {
        self.timed.outstanding()
    }

    /// Scheduled commands that were already past due when the engine first
    /// saw them, and so landed at the start of that block instead of on
    /// their frame. Never dropped.
    pub fn late_command_count(&self) -> u64 {
        self.timed.late()
    }

    /// The device rate is changing: every command scheduled from here on is
    /// in the new rate's frames ([`CommandQueue::mark_rate_change`]).
    pub(crate) fn mark_rate_change(&self) {
        self.timed.mark_rate_change();
    }

    /// The audio side's view of the command queue, for the engine: one
    /// holder at a time owns the pending list.
    pub(crate) fn queue_audio(&self) -> CommandQueueAudio {
        CommandQueueAudio::new(self.timed.clone())
    }

    /// Requests a transition on the next block:
    /// [`schedule`](Self::schedule) at [`At::NextBlock`], through the same
    /// queue and credits.
    ///
    /// `Ok` means only that the event was *queued* — the FSM decides on the
    /// audio thread whether it actually applies, and that decision is not
    /// available synchronously. Observe the outcome by reading
    /// the session's `playhead` on a later block.
    ///
    /// With no engine running over the transport, events stay queued. Past
    /// [`SCHEDULE_CAPACITY`](super::SCHEDULE_CAPACITY) in flight (timed
    /// commands waiting for their time count) it may still use the
    /// [`IMMEDIATE_RESERVE`](super::IMMEDIATE_RESERVE) credits only
    /// `At::NextBlock` commands take, so a backlog of waiting commands cannot
    /// refuse a stop; past those too this returns [`TimedError::Full`].
    ///
    /// RT-safe: lock-free, no allocation.
    ///
    /// # Errors
    ///
    /// Returns [`TimedError::Full`] when the command queue is full. The event was
    /// not queued, and is handed back inside the error so it can be retried.
    pub fn send(&self, event: MotionCommand) -> Result<(), TimedError<MotionCommand>> {
        self.schedule(At::NextBlock, event)
    }

    /// Requests several transitions, in order.
    ///
    /// # Errors
    ///
    /// Returns [`TimedError::Full`] for the first event the full queue refused, and
    /// sends none after it. Events queued before that point still stand, so
    /// the transport may be left partway through the batch.
    pub fn send_all(
        &self,
        events: impl IntoIterator<Item = MotionCommand>,
    ) -> Result<(), TimedError<MotionCommand>> {
        events.into_iter().try_for_each(|e| self.send(e))
    }

    /// The current motion, as published by the engine's last applied command.
    pub(crate) fn motion(&self) -> MotionState {
        MotionState::from(self.motion.load(Ordering::Acquire))
    }

    /// Whether the published motion is exactly [`MotionState::Rolling`] —
    /// `false` while scrubbing or mid-fade. The transport's own read
    /// ([`Timeline::is_rolling`](super::Timeline::is_rolling)); an app reads
    /// the session's playhead.
    #[must_use]
    pub(crate) fn is_playing(&self) -> bool {
        self.motion() == MotionState::Rolling
    }
}

/// The audio half of the motion machine: the FSM as a plain field, and the
/// outputs it publishes into. The engine owns it, in its render state, and
/// every method takes `&mut self`, so nothing else can be inside the FSM at
/// the same time.
///
/// Dropping it hands the FSM back to its [`MotionFsm`], so an engine built
/// later over the same transport resumes the same machine.
pub(crate) struct MotionAudio {
    /// The FSM, loop region and takes recording, until handed back.
    home: Half<Home>,
    motion: Arc<AtomicU8>,
    seek: PendingSeek,
    settings: TransportSettings,
}

impl std::fmt::Debug for MotionAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MotionAudio").finish_non_exhaustive()
    }
}

impl MotionAudio {
    /// Hands the FSM back to its [`MotionFsm`] now, rather than at drop.
    /// Only for a holder about to drop this, which must return the FSM
    /// before something else it owns is released (the engine, before its
    /// clock's playhead claim). Idempotent.
    pub(crate) fn hand_back(&mut self) {
        self.home.hand_back();
    }

    /// Apply one scheduled command now: a motion change goes through the
    /// state machine, a loop edit to the region, a take's start or stop to
    /// the set of takes recording.
    pub(crate) fn apply(&mut self, command: TransportCommand) {
        match command {
            TransportCommand::Motion(event) => self.step(event),
            TransportCommand::Loop(edit) => {
                if let Some(home) = self.home.get() {
                    home.owner.apply(edit);
                }
            }
            TransportCommand::Recording(Recording::CountIn(id)) => {
                let room = self
                    .home
                    .get()
                    .is_none_or(|home| home.recording.count_in(id));
                debug_assert!(room, "the control side admits at most RECORDING_CAPACITY");
            }
            TransportCommand::Recording(Recording::Start(id)) => {
                let room = self
                    .home
                    .get()
                    .is_none_or(|home| home.recording.set(id, Phase::Recording));
                debug_assert!(room, "the control side admits at most RECORDING_CAPACITY");
            }
            TransportCommand::Recording(Recording::Stop(id)) => {
                if let Some(home) = self.home.get() {
                    home.recording.remove(id);
                }
            }
        }
    }

    /// What the takes read as: whether any records and whether any counts in.
    pub(crate) fn takes(&mut self) -> TakesReading {
        self.home
            .get()
            .map_or_else(TakesReading::default, |home| home.recording.reading())
    }

    /// The loop region the engine renders under.
    pub(crate) fn loop_region(&mut self) -> LoopRegion {
        self.home
            .get()
            .map_or_else(LoopRegion::default, |home| home.owner.region())
    }

    fn step(&mut self, event: MotionCommand) {
        if let Some(result) = self.home.get().and_then(|home| home.fsm.transition(event)) {
            self.publish(result);
        }
    }

    fn set_motion(&self, motion: MotionState) {
        self.motion.store(motion.into(), Ordering::Release);
        self.hold(motion == MotionState::Stopped);
    }

    /// The clock holds position while `stopped`, and advances otherwise.
    fn hold(&self, stopped: bool) {
        if stopped {
            self.settings.pause();
        } else {
            self.settings.resume();
        }
    }

    fn locate_to(&self, pos: Beat) {
        self.settings.locate(pos);
        self.seek.request(pos);
    }

    fn publish(&self, result: TransitionResult) {
        match result {
            TransitionResult::Moved(motion) => self.set_motion(motion),
            TransitionResult::Located { pos, landing } => {
                self.locate_to(pos);
                self.set_motion(landing.into());
            }
            // The transport stops or jumps **now**, on the command's frame;
            // the fade is an audio-only concern, the engine's, and the mirror
            // reads the fade's state until it completes. A retargeted fade's
            // ramp keeps counting, and its new outcome takes effect now as a
            // fresh fade's does.
            TransitionResult::FadeStarted(outcome) | TransitionResult::Retargeted(outcome) => {
                self.set_mirror(result.motion());
                self.apply_outcome(outcome);
            }
        }
    }

    /// Put a fade's outcome into effect on the transport: stop the playhead,
    /// or jump it and leave it rolling or stopped as the outcome says.
    fn apply_outcome(&self, outcome: DeclickOutcome) {
        if let DeclickOutcome::Locate { pos, .. } = outcome {
            self.locate_to(pos);
        }
        self.hold(outcome.landing() == Settled::Stopped);
    }

    /// Publish `motion` to the UI mirror only, leaving the playhead's
    /// pausedness alone (a fade's state is not a playhead state).
    fn set_mirror(&self, motion: MotionState) {
        self.motion.store(motion.into(), Ordering::Release);
    }

    /// Called by the engine once it has planned a fade: settle the motion
    /// the fade was heading for. Returns whether a fade was in flight.
    ///
    /// The transport itself already stopped or jumped when the command was
    /// applied (see `publish`); what is left is the mirror.
    pub(crate) fn complete_declick(&mut self) -> bool {
        let Some(outcome) = self.home.get().and_then(|home| home.fsm.complete_declick()) else {
            return false;
        };
        self.set_motion(outcome.landing().into());
        true
    }
}

/// The audio half as the engine's walk drives it, for tests of the machine
/// and of the handle over it.
#[cfg(test)]
pub(crate) mod harness {
    use super::*;

    /// The audio half the engine would own, with the queue its walk applies
    /// from: `drain` applies what was sent, in send order, as a block whose
    /// commands are all due at its first frame.
    pub(crate) struct Audio {
        motion: MotionAudio,
        queue: CommandQueueAudio,
    }

    impl Audio {
        pub(crate) fn of(m: &MotionFsm) -> Self {
            Self {
                motion: m.audio().expect("no engine holds it"),
                queue: m.queue_audio(),
            }
        }

        pub(crate) fn drain(&mut self) {
            self.queue.drain_commands();
            while let Some(i) =
                (0..self.queue.pending().len()).min_by_key(|&i| self.queue.pending()[i].seq())
            {
                let command = self.queue.take(i, false).command();
                self.motion.apply(command);
            }
        }
    }

    impl std::ops::Deref for Audio {
        type Target = MotionAudio;
        fn deref(&self) -> &MotionAudio {
            &self.motion
        }
    }

    impl std::ops::DerefMut for Audio {
        fn deref_mut(&mut self) -> &mut MotionAudio {
            &mut self.motion
        }
    }
}

#[cfg(test)]
mod tests {
    use super::harness::Audio;
    use super::*;
    use crate::loop_region::LoopEdit;
    use crate::timed::{IMMEDIATE_RESERVE, SCHEDULE_CAPACITY};
    use tutti_music::LoopRange;
    use tutti_units::Beat;

    /// The control handle and the audio half the engine would own.
    fn fsm() -> (MotionFsm, Audio) {
        let m = MotionFsm::new(TransportSettings::new());
        let a = Audio::of(&m);
        (m, a)
    }

    #[test]
    fn send_then_drain_applies_the_transition() {
        let (m, mut a) = fsm();
        assert!(m.motion() == MotionState::Stopped);

        assert!(m.send(MotionCommand::Play).is_ok());
        // Nothing happens until the audio thread drains.
        assert!(
            m.motion() == MotionState::Stopped,
            "send must not apply the transition itself"
        );

        a.drain();
        assert!(m.is_playing());
    }

    /// One FSM per machine: the audio half is out while held, by this
    /// handle or a clone, and dropping it hands the same FSM back, state and
    /// all.
    #[test]
    fn the_audio_half_is_one_and_comes_back_with_its_state() {
        let (m, mut a) = fsm();
        let clone = m.clone();
        assert!(m.audio().is_none(), "held: no second half");
        assert!(clone.audio().is_none(), "nor through a clone");

        let _ = m.send(MotionCommand::Play);
        a.drain();
        drop(a);

        let mut again = Audio::of(&clone);
        let _ = m.send(MotionCommand::stop_unfaded());
        again.drain();
        assert!(
            m.motion() == MotionState::Stopped,
            "the returned FSM knew it was rolling"
        );
    }

    /// A completed fade settles the machine itself, not only the mirror: a
    /// declicked seek while rolling ends rolling, so the next scrub-bar seek
    /// (`AfterLocate::Keep`) keeps rolling too.
    #[test]
    fn a_seek_after_a_completed_declicked_seek_keeps_rolling() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::Play);
        a.drain();
        for beat in [4.0, 8.0] {
            let _ = m.send(MotionCommand::locate(Beat::new(beat)));
            a.drain();
            assert_eq!(m.motion(), MotionState::DeclickToLocate);
            a.complete_declick();
            assert!(m.is_playing(), "rolling after the seek to {beat}");
            assert!(!m.settings.is_paused());
        }
    }

    #[test]
    fn send_reports_a_full_queue() {
        let (m, _a) = fsm();
        for _ in 0..SCHEDULE_CAPACITY + IMMEDIATE_RESERVE {
            assert!(m.send(MotionCommand::Play).is_ok());
        }
        assert_eq!(
            m.send(MotionCommand::Play),
            Err(TimedError::Full(MotionCommand::Play)),
            "a full queue must report the drop, and hand the event back"
        );
    }

    /// A cancel takes back what waits for a time, never an immediate command:
    /// a stop sent with `send` just before it still stops.
    #[test]
    fn a_cancel_leaves_an_immediate_stop_standing() {
        let (m, mut a) = fsm();
        m.send(MotionCommand::Play).expect("room");
        a.drain();
        assert!(m.is_playing());
        m.schedule(At::Beat(Beat::new(1000.0)), MotionCommand::Play)
            .expect("room");
        m.send(MotionCommand::stop_unfaded()).expect("room");
        m.cancel_scheduled();
        a.drain();
        assert!(
            m.motion() == MotionState::Stopped,
            "the immediate stop stood"
        );
        assert_eq!(m.scheduled_outstanding(), 0, "the timed one was taken back");
    }

    /// A backlog of commands waiting for their time cannot refuse a stop:
    /// `send` has the immediate reserve past the timed limit, applies in
    /// send order after the waiting ones, and the reserve's own limit still
    /// hands the event back.
    #[test]
    fn a_backlog_of_timed_commands_does_not_refuse_a_stop() {
        let (m, mut a) = fsm();
        m.send(MotionCommand::Play).expect("room");
        a.drain();
        assert!(m.is_playing());
        for _ in 0..SCHEDULE_CAPACITY {
            m.schedule(At::Beat(Beat::new(1000.0)), MotionCommand::Play)
                .expect("room");
        }
        for _ in 1..IMMEDIATE_RESERVE {
            m.send(MotionCommand::Play).expect("reserve");
        }
        m.send(MotionCommand::stop_unfaded())
            .expect("the last reserve credit takes the stop");
        assert_eq!(
            m.send(MotionCommand::Play),
            Err(TimedError::Full(MotionCommand::Play))
        );
        a.drain();
        assert!(
            m.motion() == MotionState::Stopped,
            "the stop applied, last in send order"
        );
        m.send(MotionCommand::Play)
            .expect("the engine took the credits back");
    }

    #[test]
    fn stop_fades_and_stop_now_does_not() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::Play);
        a.drain();

        let _ = m.send(MotionCommand::stop());
        a.drain();
        assert_eq!(m.motion(), MotionState::DeclickToStop);

        // The fade completing is what actually stops it.
        a.complete_declick();
        assert!(m.motion() == MotionState::Stopped);

        let _ = m.send(MotionCommand::Play);
        a.drain();
        let _ = m.send(MotionCommand::stop_unfaded());
        a.drain();
        assert!(
            m.motion() == MotionState::Stopped,
            "StopNow stops immediately"
        );
    }

    #[test]
    fn locate_requests_a_seek_and_moves_the_beat() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::locate(Beat::new(8.0)));
        a.drain();

        assert_eq!(
            m.seek.take(),
            Some(Beat::new(8.0)),
            "the clock must see a seek"
        );
        assert_eq!(m.settings.beat().get(), 8.0);
    }

    #[test]
    fn locate_and_play_rolls_after_the_jump() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::play_from(Beat::new(4.0)));
        a.drain();

        assert_eq!(m.seek.take(), Some(Beat::new(4.0)));
        assert!(m.is_playing());

        // The assertion above passes even when the FSM is desynced from its
        // published mirror — a mirror reading `Rolling` over an FSM holding
        // `Stopped` sends both stop arms into their `None` case, and the
        // transport cannot be stopped at all. Proving it *stops* is what pins
        // the real property.
        let _ = m.send(MotionCommand::stop_unfaded());
        a.drain();
        assert!(
            m.motion() == MotionState::Stopped,
            "a transport that started rolling must be stoppable"
        );
    }

    /// The Stop button's fade and its return-to-zero are ONE event, and the
    /// transport acts on it at once: the playhead jumps (and stops) on the
    /// command's frame, and the fade only shapes the audio from there (a
    /// fade is an audio-only concern and never delays the transport state a
    /// graph sees; the seek does not wait for the fade). Completing the fade
    /// settles the motion mirror and does **not** jump again.
    #[test]
    fn stop_and_return_moves_the_playhead_at_once_and_fades_the_audio() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::Play);
        a.drain();
        m.settings.locate(Beat::new(12.0));

        let _ = m.send(MotionCommand::stop_then_locate(Beat::new(0.0)));
        a.drain();

        assert_eq!(m.motion(), MotionState::DeclickToLocate);
        assert_eq!(m.seek.take(), Some(Beat::new(0.0)), "the jump lands now");
        assert_eq!(m.settings.beat().get(), 0.0);
        assert!(m.settings.is_paused(), "and the playhead holds there");

        a.complete_declick();
        assert_eq!(m.seek.take(), None, "no second jump");
        assert!(m.motion() == MotionState::Stopped);
    }

    /// A declick stop pauses the playhead on its command; the motion mirror
    /// reads the fade until it completes.
    #[test]
    fn a_declick_stop_pauses_the_playhead_at_once() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::Play);
        a.drain();
        let _ = m.send(MotionCommand::stop());
        a.drain();
        assert_eq!(m.motion(), MotionState::DeclickToStop);
        assert!(m.settings.is_paused());
        a.complete_declick();
        assert!(m.motion() == MotionState::Stopped && m.settings.is_paused());
    }

    /// Pressing Stop while already stopped has nothing to fade, so it returns
    /// to zero immediately — the standard DAW second-press-rewinds idiom.
    #[test]
    fn stop_and_return_from_a_stop_jumps_immediately() {
        let (m, mut a) = fsm();
        m.settings.locate(Beat::new(9.0));

        let _ = m.send(MotionCommand::stop_then_locate(Beat::new(0.0)));
        a.drain();

        assert!(m.motion() == MotionState::Stopped);
        assert_eq!(m.seek.take(), Some(Beat::new(0.0)));
    }

    #[test]
    fn paused_tracks_motion() {
        let (m, mut a) = fsm();
        assert!(m.settings.is_paused());

        let _ = m.send(MotionCommand::Play);
        a.drain();
        assert!(
            !m.settings.is_paused(),
            "paused is derived from motion, not set separately"
        );
    }

    #[test]
    fn send_all_preserves_order() {
        let (m, mut a) = fsm();
        assert!(
            m.send_all([MotionCommand::locate(Beat::new(16.0)), MotionCommand::Play])
                .is_ok()
        );
        a.drain();

        assert_eq!(m.seek.take(), Some(Beat::new(16.0)));
        assert!(m.is_playing());
    }

    #[test]
    fn scrub_returns_to_the_previous_motion() {
        let (m, mut a) = fsm();
        let _ = m.send(MotionCommand::Play);
        a.drain();

        let _ = m.send(MotionCommand::FastForward);
        a.drain();
        assert_eq!(m.motion(), MotionState::FastForward);

        let _ = m.send(MotionCommand::EndScrub);
        a.drain();
        assert!(m.is_playing(), "EndScrub restores what was playing before");
    }

    /// The loop region and the machine's motion come back with the audio half,
    /// whether it hands back by hand, by drop, or both.
    #[test]
    fn the_loop_region_and_motion_return_once_however_the_half_goes() {
        let (m, mut a) = fsm();
        let bounds = LoopRange::new(Beat::new(2.0), Beat::new(6.0)).expect("ordered");
        m.schedule(At::NextBlock, LoopEdit::over(bounds))
            .expect("room");
        let _ = m.send(MotionCommand::Play);
        a.drain();
        let region = a.loop_region();
        assert_eq!(region.bounds(), bounds);

        a.hand_back();
        a.hand_back();
        drop(a);
        let mut again = Audio::of(&m);
        assert_eq!(again.loop_region(), region, "the region as it was");
        let _ = m.send(MotionCommand::stop_unfaded());
        again.drain();
        assert_eq!(m.motion(), MotionState::Stopped, "knew it was rolling");
    }
}
