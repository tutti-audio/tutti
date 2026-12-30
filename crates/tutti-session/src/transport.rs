#[cfg(feature = "midi")]
mod following;
#[cfg(feature = "midi")]
mod midi_devices;
#[cfg(not(feature = "midi"))]
mod without_midi;

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tutti_audio_device::OutputClock;
use tutti_audio_device::web_time::Instant;
use tutti_graph::{RenderConfig, Samples};
use tutti_graph_transport::{TransportPublisher, TransportSource};
use tutti_nodes_midi::tutti_midi_effects::InputId;
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_music::MeterMap;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::tutti_units::{Beat, Bpm, Frame};
use tutti_timeline::{
    At, Command, CommandError, CommandId, CommandResult, LoopRegion, Machine, Position, StopMode,
    Transport,
};
#[cfg(feature = "export")]
use tutti_timeline::{BeatRangeTracker, Pass};

use crate::applied::{Applied, ChangeResult, PendingChange};
use crate::recording::FollowedRecording;
#[cfg(feature = "midi")]
use following::DeviceFollowing;
#[cfg(feature = "midi")]
pub(crate) use following::status_of_no_follow;
#[cfg(feature = "midi")]
use midi_devices::SessionMidi;
#[cfg(not(feature = "midi"))]
use without_midi::{DeviceFollowing, SessionMidi};

/// Plays, stops and moves through the song, from [`Session::transport`](crate::Session::transport).
///
/// It is a handle: a clone controls the same transport. The transport starts stopped on beat 0, at
/// 120 beats per minute in 4/4.
///
/// Each command takes effect on an exact frame, which [`At`] chooses. The [`Applied`] of a command
/// is ready when that frame is heard, and can be ignored. If a stop takes effect before an earlier
/// play that still waits, the play never happens, and ends as [`ChangeResult::Replaced`]. A command
/// for a beat that is never reached waits for ever.
///
/// A control or a patch changes a node from the next block that is rendered, and is heard after
/// what lies behind that node. A command changes the song after the graph's latency
/// (`output_latency`), so that every node has it on the same beat. So a `stop` followed by a knob
/// is heard knob first.
///
/// While there is no sound card to open, or a web page waits for the user to click, the song stands
/// still: commands end as [`ChangeResult::NotHeard`], and take effect all the same. Until a card
/// plays, those that wait for a frame still count as waiting. While one card is changed for
/// another, commands wait. An [offline](crate::Offline) session stands still between two calls
/// that render, and its commands wait for the next one.
///
/// [`At::NextBlock`] is the first frame that no node has rendered. Behind a node with latency,
/// nodes render ahead of what is heard, so it is heard that much later.
/// It never comes before what it was for a command given earlier, so commands for the next block
/// take effect in the order given, also after a patch that takes latency out.
///
/// A command that follows a [patch](crate::Session::patch) or a [`record`](crate::Session::record),
/// or that follows the session taking a finished recording out of the graph, takes effect only once
/// the new graph is sure to run, up to three blocks of
/// [`max_block`](crate::SessionBuilder::max_block) later than otherwise: about 32 ms with 512
/// frames at 48 kHz, the default. So there is nothing to wait for between a patch and a play, and
/// the sound starts with its first frame. Patch first, and play then: if a later patch adds
/// latency, the frames in between are never rendered, and the start is lost.
///
/// # Errors
///
/// A command gives [`CommandError`] if it can never take effect: a play at a beat, which a stopped
/// transport does not reach, a beat that is infinite or not a number, or a loop that is shorter
/// than a block at the tempo of the song. It gives it, too, when
/// [`Machine::CAPACITY`](tutti_timeline::Machine::CAPACITY) commands
/// wait.
///
/// With the feature `midi`, `follow` hands the transport to another device, which then decides most
/// of this.
///
/// # Examples
///
/// ```
/// use tutti_session::tutti_graph::Samples;
/// use tutti_session::tutti_timeline::{At, StopMode};
/// use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
///
/// let (session, mut offline) = Session::builder().offline::<u32>()?;
/// let transport = session.transport();
/// transport.play(At::NextBlock)?;
/// transport.stop(StopMode::Pause, At::Beat(Beat::new(1.0)))?;
///
/// offline.render(Samples::new(12_000), |_| {});
/// assert_eq!(transport.position().beat, Beat::new(0.5));
/// offline.render(Samples::new(48_000), |_| {});
/// assert_eq!(transport.position().beat, Beat::new(1.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct TransportControls(Arc<SessionTransport>);

impl TransportControls {
    pub(crate) const fn new(transport: Arc<SessionTransport>) -> Self {
        Self(transport)
    }

    /// Starts to play from the position, if stopped.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_timeline::{At, PlayState};
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// transport.play(At::NextBlock)?;
    /// offline.render(Samples::new(64), |_| {});
    /// assert_eq!(transport.position().state, PlayState::Playing);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn play(&self, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Play { at })
    }

    /// Stops, and leaves the position where `mode` says.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    ///
    /// # Examples
    ///
    /// A stop button that goes back to where the song was started from:
    ///
    /// ```
    /// use tutti_session::tutti_timeline::{At, StopMode};
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// transport.seek(Beat::new(8.0), At::NextBlock)?;
    /// transport.play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    ///
    /// transport.stop(StopMode::ReturnToStart, At::NextBlock)?;
    /// offline.render(Samples::new(64), |_| {});
    /// assert_eq!(transport.position().beat, Beat::new(8.0));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn stop(&self, mode: StopMode, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Stop { at, mode })
    }

    /// Moves the position to the beat `to`, and plays on from there if playing.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_timeline::At;
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// transport.seek(Beat::new(16.0), At::NextBlock)?;
    /// offline.render(Samples::new(64), |_| {});
    /// assert_eq!(transport.position().beat, Beat::new(16.0));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn seek(&self, to: Beat, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Seek { to, at })
    }

    /// Sets the loop, or clears it. The position does not move.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    ///
    /// # Examples
    ///
    /// The first bar of a song in 4/4, over and over. Two and a half seconds are five beats:
    ///
    /// ```
    /// use tutti_session::tutti_timeline::{At, LoopRegion};
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// let bar = LoopRegion::new(Beat::ZERO, Beat::new(4.0));
    /// transport.set_loop(bar, At::NextBlock)?;
    /// transport.play(At::NextBlock)?;
    /// offline.render(Samples::new(120_000), |_| {});
    /// assert_eq!(transport.position().beat, Beat::new(1.0));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn set_loop(&self, region: Option<LoopRegion>, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Loop { region, at })
    }

    /// Sets the tempo of the whole song. The position does not move.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    ///
    /// # Examples
    ///
    /// At 60 beats per minute, a beat lasts a second:
    ///
    /// ```
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_session::tutti_timeline::tutti_units::Bpm;
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    /// transport.set_tempo(slow, At::NextBlock)?;
    /// transport.play(At::NextBlock)?;
    /// offline.render(Samples::new(48_000), |_| {});
    /// assert_eq!(transport.position().beat, Beat::new(1.0));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn set_tempo(&self, map: TempoMap, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Tempo { map, at })
    }

    /// Sets the time signatures of the whole song. The position does not move.
    ///
    /// It is used like [`set_tempo`](Self::set_tempo), which has an example.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn set_meter(&self, map: MeterMap, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Meter { map, at })
    }

    /// Returns the tempo of the whole song, with what was given for [`At::NextBlock`].
    ///
    /// Use it to give another session the same song, or to show the tempo at every beat. The tempo
    /// of the beat that is heard is in [`position`](Self::position).
    ///
    /// A change for [`At::NextBlock`] is in it at once: also while it waits for the graph of a
    /// patch, and while nothing renders, such as on a computer without a sound card. One that waits
    /// for a later frame, beat or bar is not.
    ///
    /// While the transport follows a device, it is the tempo that the device sets. The app's own
    /// is in `FollowedDevice::app_transport`: that is what an app saves.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_session::tutti_timeline::tutti_units::Bpm;
    /// # use tutti_session::Session;
    /// # let (session, _offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    /// transport.set_tempo(slow.clone(), At::NextBlock)?;
    /// assert_eq!(transport.tempo(), slow);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn tempo(&self) -> TempoMap {
        self.0.read_next(|transport| transport.tempo_map().clone())
    }

    /// Returns the time signatures of the whole song, with what was given for [`At::NextBlock`].
    ///
    /// It is used like [`tempo`](Self::tempo), which has an example.
    #[must_use]
    pub fn meter(&self) -> MeterMap {
        self.0.read_next(|transport| transport.meter_map().clone())
    }

    /// Returns the loop of the song, with what was given for [`At::NextBlock`].
    ///
    /// As with [`tempo`](Self::tempo), a change that waits for later is not in it, and while the
    /// transport follows a device the app's own loop is in `FollowedDevice::app_transport`.
    #[must_use]
    pub fn loop_region(&self) -> Option<LoopRegion> {
        self.0.read_next(Transport::loop_region)
    }

    /// Returns where the song is in what is heard now: the beat, the bar, the tempo, and whether it
    /// plays.
    ///
    /// Sound takes some time from the program to the ear. While a device plays that tells its
    /// delay, a command shows here only once it is heard. While no device plays, before the first
    /// and after one is lost, the song stands at the place where the next one goes on, and commands
    /// show at once. What shows then stays until the next device has played up to it. It is cheap
    /// enough to read for every frame of a user interface.
    ///
    /// # Examples
    ///
    /// A song starts stopped on beat 0, at 120 beats per minute:
    ///
    /// ```
    /// use tutti_session::tutti_timeline::PlayState;
    /// # use tutti_session::{Session, tutti_timeline::tutti_units::Beat};
    /// # use tutti_session::tutti_graph::Samples;
    /// # let (session, mut offline) = Session::builder().offline::<u32>()?;
    /// # let transport = session.transport();
    ///
    /// let position = transport.position();
    /// assert_eq!(position.beat, Beat::ZERO);
    /// assert_eq!(position.tempo.get(), 120.0);
    /// assert_eq!(position.state, PlayState::Stopped);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn position(&self) -> Position {
        let mut state = self.0.state.lock();
        state.mark_if_no_card();
        state.shown_position()
    }

    /// Returns what a node takes that follows the transport, such as a metronome or a clip.
    ///
    /// [`Uncompared`](crate::Uncompared) has an example.
    #[must_use]
    pub fn source(&self) -> TransportSource {
        self.0.source.clone()
    }
}

impl fmt::Debug for TransportControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportControls")
            .field("position", &self.position())
            .finish_non_exhaustive()
    }
}

/// The transport of a session. Its lock is held only for moments, never while a patch is made.
pub(crate) struct SessionTransport {
    midi: SessionMidi,
    state: Mutex<TransportState>,
    source: TransportSource,
    /// The number of the next input of the recordings of this session. None is used twice, so what
    /// ends the keys of one never touches those of another.
    next_input: AtomicU32,
}

/// Ends the notes on MIDI devices when it is dropped.
pub(crate) struct SentNotesGuard(pub(crate) Arc<SessionTransport>);

impl Drop for SentNotesGuard {
    fn drop(&mut self) {
        self.0.close_midi_ports();
    }
}

/// Where the session reads which frames are rendered, heard and still open.
enum FrameClock {
    /// The clock of the sound card.
    Card(OutputClock),
    /// Without a sound card, what is rendered is heard.
    Offline { rendered: Frame, next: Frame },
}

impl FrameClock {
    fn card(&self) -> Option<&OutputClock> {
        match self {
            Self::Card(clock) => Some(clock),
            Self::Offline { .. } => None,
        }
    }

    /// The first frame that is not rendered yet.
    fn rendered(&self) -> Frame {
        match self {
            Self::Card(clock) => clock.rendered(),
            Self::Offline { rendered, .. } => *rendered,
        }
    }

    /// The frame that is heard. What is rendered from there on is still on its way to the ear.
    fn heard(&self) -> Frame {
        match self {
            Self::Card(clock) => clock.heard(),
            Self::Offline { rendered, .. } => *rendered,
        }
    }

    /// The first frame of a block that has not begun. A command takes effect no earlier than
    /// this and the latency of the graph, which the publisher adds.
    fn next(&self) -> Frame {
        match self {
            Self::Card(clock) => clock.earliest_frame(Samples::ZERO),
            Self::Offline { next, .. } => *next,
        }
    }
}

/// A change that the graph or the song has, until it is heard.
struct Reached {
    /// The sound before this frame has the change at its end: once that is heard, the change is.
    end: Frame,
    change: PendingChange,
    /// The `end` of the graph alone, for a patch that sent one.
    graph_end: Option<Frame>,
    /// A command changes the song, which a later graph does not undo.
    is_patch: bool,
    /// A later graph comes out before this one would, or interrupts its sound.
    is_replaced: bool,
}

/// Returns the number and frame of the newest command for the next block that takes effect, that
/// `is_wanted` returns `true` for and that is not newer than `through`.
fn newest_next_block(
    machine: &Machine,
    through: Option<CommandId>,
    is_wanted: impl Fn(&Command) -> bool,
) -> Option<(CommandId, Frame)> {
    let step = machine.steps().rfind(|step| {
        through.is_none_or(|through| step.id <= through)
            && matches!(step.result, CommandResult::Applied { .. })
            && matches!(step.command.at(), At::NextBlock)
            && is_wanted(step.command)
    });
    step.map(|step| (step.id, step.frame))
}

/// Whether `command` moves the song to another place or ends what plays.
fn is_move(command: &Command) -> bool {
    matches!(command, Command::Stop { .. } | Command::Seek { .. })
}

struct TransportState {
    transport: TransportPublisher,
    clock: FrameClock,
    /// The newest command for the next block that there was while no sound card played.
    newest_command: Option<CommandId>,
    waiting_commands: BTreeMap<CommandId, PendingChange>,
    /// The changes that took effect, each until it is heard.
    reached_changes: Vec<Reached>,
    recordings: Vec<Recorded>,
    /// The recordings know the beats of the frames before this one.
    followed: Frame,
    is_closed: bool,
    following: DeviceFollowing,
}

impl TransportState {
    /// Remembers which beats play up to frame `end`, and tells the recordings. Commands take effect
    /// from there on only, so what is before it does not change any more.
    fn follow(&mut self, end: Frame) {
        let frames = self.followed..end;
        self.followed = end.max(self.followed);
        self.recordings
            .retain(|recorded| !recorded.recording.is_finished());
        for recorded in &mut self.recordings {
            recorded.follow(&self.transport, frames.clone());
            recorded.recording.catch_up(self.clock.card());
        }
    }

    /// Lets the commands take effect up to `to`, or up to what is rendered, and returns the
    /// changes that ended.
    fn resolve(&mut self, to: Option<Frame>) -> Vec<(PendingChange, ChangeResult)> {
        let rendered = self.clock.rendered();
        self.follow(rendered);
        self.transport.advance(to.unwrap_or(rendered));
        let mut finished = Vec::new();
        for command in self.transport.finished() {
            let Some(change) = self.waiting_commands.remove(&command.id) else {
                continue;
            };
            match command.result {
                CommandResult::Applied { frame } => self.reached_changes.push(Reached {
                    end: frame + Samples::new(1),
                    change,
                    graph_end: None,
                    is_patch: false,
                    is_replaced: false,
                }),
                CommandResult::Cancelled => finished.push((change, ChangeResult::Replaced)),
            }
        }
        // What is heard is read first: a device that closes in between then says that it never
        // played a frame below it, and read the other way round that frame would look heard.
        let heard = self.clock.heard();
        let unheard = self.clock.card().map(OutputClock::unheard_frames);
        let is_unheard = |end: Frame| {
            let last = Frame::new(end.get().saturating_sub(1));
            unheard
                .as_ref()
                .is_some_and(|frames| frames.contains(&last))
        };
        let over = self.reached_changes.extract_if(.., |reached| {
            is_unheard(reached.end) || reached.end <= heard
        });
        finished.extend(over.map(|reached| {
            let result = if is_unheard(reached.end) {
                ChangeResult::NotHeard
            } else if reached.is_replaced {
                ChangeResult::Replaced
            } else {
                ChangeResult::Applied
            };
            (reached.change, result)
        }));
        finished
    }

    /// Where no sound card plays, the commands for the next block that there are now show at
    /// once.
    fn mark_if_no_card(&mut self) {
        let card = self.clock.card();
        if card.is_some_and(|clock| clock.status().is_none()) {
            let newest = newest_next_block(self.transport.machine(), None, |_| true);
            self.newest_command = self.newest_command.max(newest.map(|(id, _)| id));
        }
    }

    /// Returns the first frame of the graph's outputs where what is sent now can still be heard.
    fn next_open_frame(&mut self) -> Frame {
        self.mark_if_no_card();
        self.clock.next() + self.transport.latency()
    }

    /// Returns the position that is heard, but not one before the commands for the next block that
    /// were given without a device. So what was given then shows at once, and still does when a
    /// device comes and until what is heard has caught up.
    fn shown_position(&self) -> Position {
        let frame = self.shown_frame(self.clock.heard());
        let position = self.transport.position_at(frame);
        // It is older than the past that is kept only if nothing has been rendered for long.
        position.unwrap_or_else(|| self.transport.transport().position_at(frame))
    }

    /// Returns the frame whose position is shown while frame `heard` is heard.
    fn shown_frame(&self, heard: Frame) -> Frame {
        // A patch may move a command that still waits, so its frame is asked for every time.
        let given = self
            .newest_command
            .and_then(|newest| newest_next_block(self.transport.machine(), Some(newest), |_| true));
        given.map_or(heard, |(_, frame)| heard.max(frame))
    }
}

/// A recording that the transport tells what plays.
struct Recorded {
    recording: Arc<dyn FollowedRecording>,
    /// The newest command for the next block when it was made. It begins where the stops and
    /// seeks up to that one have taken effect.
    last_command: Option<CommandId>,
}

impl Recorded {
    fn follow(&mut self, transport: &TransportPublisher, frames: Range<Frame>) {
        if let Some(frames) = self.after_moves(transport, frames) {
            self.recording.follow(transport.transport(), frames);
        }
    }

    /// Follows `frames`, which are followed already: each part with the song that played it, so
    /// that a change of tempo moves nothing.
    fn follow_past(&mut self, transport: &TransportPublisher, frames: Range<Frame>) {
        if let Some(frames) = self.after_moves(transport, frames) {
            for (frames, song) in transport.machine().spans(frames) {
                self.recording.follow(song, frames);
            }
        }
    }

    /// Returns what of `frames` comes after the moves that it waits for, or `None` if none of it
    /// does.
    fn after_moves(
        &mut self,
        transport: &TransportPublisher,
        mut frames: Range<Frame>,
    ) -> Option<Range<Frame>> {
        if let Some(last) = self.last_command {
            match newest_next_block(transport.machine(), Some(last), is_move) {
                Some((_, frame)) if frame >= frames.start => frames.start = frame,
                // It is behind: nothing to wait for any more.
                _ => self.last_command = None,
            }
        }
        (frames.start < frames.end).then_some(frames)
    }
}

impl SessionTransport {
    pub(crate) fn new(config: &RenderConfig, running: tutti_graph::RunningReader) -> Self {
        let tempo = TempoMap::constant(Bpm::new(120.0).expect("120 is a tempo"));
        let initial_transport = Transport::new(
            tempo,
            MeterMap::default(),
            config.sample_rate(),
            config.max_block().samples(),
        );
        let transport = TransportPublisher::with_graph(initial_transport, running);
        Self {
            midi: SessionMidi::default(),
            source: transport.source(),
            next_input: AtomicU32::new(0),
            state: Mutex::new(TransportState {
                transport,
                clock: FrameClock::Offline {
                    rendered: Frame::ZERO,
                    next: Frame::ZERO,
                },
                newest_command: None,
                waiting_commands: BTreeMap::new(),
                reached_changes: Vec::new(),
                recordings: Vec::new(),
                followed: Frame::ZERO,
                is_closed: false,
                following: DeviceFollowing::new(config.mode()),
            }),
        }
    }

    /// Returns an input for the recordings that no other has or had.
    pub(crate) fn new_input_id(&self) -> InputId {
        InputId(self.next_input.fetch_add(1, Ordering::Relaxed))
    }

    /// Returns what a clip follows.
    pub(crate) fn source(&self) -> TransportSource {
        self.source.clone()
    }

    /// Returns the first frame that is not rendered yet.
    #[cfg(feature = "export")]
    pub(crate) fn rendered(&self) -> Frame {
        let mut state = self.state.lock();
        state.mark_if_no_card();
        state.clock.rendered()
    }

    /// Returns where the passes of `tracker` begin and end in `frames`, the next to render.
    #[cfg(feature = "export")]
    pub(crate) fn follow_range(
        &self,
        tracker: &mut BeatRangeTracker,
        frames: Range<Frame>,
    ) -> Vec<Pass> {
        let state = self.state.lock();
        let passes = tracker.follow(state.transport.transport(), frames);
        passes.collect()
    }

    /// Returns whether the song plays anywhere in `frames`, which are the next to render.
    #[cfg(feature = "export")]
    pub(crate) fn plays_in(&self, frames: Range<Frame>) -> bool {
        let state = self.state.lock();
        let mut spans = state.transport.transport().spans(frames);
        spans.any(|(_, transport)| {
            matches!(
                transport.playback(),
                tutti_timeline::Playback::Playing { .. }
            )
        })
    }

    /// Returns the position on `frame`, which is one of the next to render.
    #[cfg(feature = "export")]
    pub(crate) fn position_at(&self, frame: Frame) -> Position {
        let state = self.state.lock();
        let position = state.transport.position_at(frame);
        position.unwrap_or_else(|| state.transport.transport().position_at(frame))
    }

    /// Reads the transport as it is at the first frame that a command given now reaches, with
    /// the changes that are queued for it. It is the same with and without a sound card.
    fn read_next<R>(&self, read: impl FnOnce(&Transport) -> R) -> R {
        let mut state = self.state.lock();
        state.mark_if_no_card();
        let from = state.transport.earliest_command_frame(state.clock.next());
        read(state.transport.transport().at(from))
    }

    /// Returns the frame of the position that
    /// [`position`](crate::TransportControls::position) showed at `at`, a moment just past.
    pub(crate) fn frame_shown_at(&self, at: Instant) -> Frame {
        let mut state = self.state.lock();
        state.mark_if_no_card();
        let then = state.clock.card().and_then(|clock| clock.frame_at(at));
        let rendered = state.clock.rendered();
        let heard = then.map_or(state.clock.heard(), |frame| frame.min(rendered));
        state.shown_frame(heard)
    }

    /// Returns the first frame of the graph's outputs that an event sent now can still reach.
    pub(crate) fn next_open_frame(&self) -> Frame {
        self.state.lock().next_open_frame()
    }

    /// Ends the notes on MIDI devices, because nothing is rendered that could end them.
    pub(crate) fn release_sent_notes(&self) {
        self.midi.outputs.release_all();
    }

    /// Ends the notes on MIDI devices and closes all ports, because the driver is gone.
    fn close_midi_ports(&self) {
        self.midi.outputs.finish_retired(false);
        self.midi.outputs.close_all();
        #[cfg(feature = "midi")]
        self.midi.node_connections.close_all();
    }

    pub(crate) fn command(&self, command: Command) -> Result<Applied, CommandError> {
        let (change, applied) = Applied::new();
        let mut state = self.state.lock();
        if state.is_closed {
            // A wrong command is refused all the same. It is not queued, as the queue would only
            // fill up. The change is dropped, which ends it as closed.
            state.transport.check(&command)?;
            return Ok(applied);
        }
        state.mark_if_no_card();
        let id = state.queue(command)?;
        state.mark_if_no_card();
        let left = match id {
            Some(id) => {
                state.waiting_commands.insert(id, change);
                None
            }
            None => Some(change),
        };
        let has_outgoing = state.has_outgoing();
        drop(state);
        if has_outgoing {
            self.wake_driver();
        }
        if let Some(change) = left {
            change.finish(Ok(ChangeResult::LeftToDevice));
        }
        Ok(applied)
    }

    pub(crate) fn set_output_clock(&self, clock: OutputClock) {
        self.state.lock().clock = FrameClock::Card(clock);
    }

    /// Returns the first frame of a block that begins after this call.
    pub(crate) fn next_frame(&self) -> Frame {
        let mut state = self.state.lock();
        state.mark_if_no_card();
        state.clock.next()
    }

    /// Returns how long it takes until the next command takes effect, or until the next change is
    /// heard.
    pub(crate) fn time_to_next_change(&self, now: Instant) -> Option<Duration> {
        let state = self.state.lock();
        let sample_rate = state.transport.transport().sample_rate();
        let until = |frame: Frame, from: Frame| {
            let frames = frame.saturating_samples_since(from);
            Duration::try_from_secs_f64(frames.to_seconds(sample_rate).get()).ok()
        };
        let deadline = state.transport.deadline();
        let to_command = deadline.and_then(|deadline| until(deadline, state.clock.rendered()));
        let end = state
            .reached_changes
            .iter()
            .map(|reached| reached.end)
            .min();
        let to_heard = end.and_then(|end| {
            // The card says when. What it has heard may stand well behind.
            let at = state.clock.card().and_then(|clock| clock.heard_at(end));
            at.map_or_else(
                || until(end, state.clock.heard()),
                |at| Some(at.saturating_duration_since(now)),
            )
        });
        to_command.into_iter().chain(to_heard).min()
    }

    /// Sends a graph with `latency`, which `commit` does: no command that waits takes effect in a
    /// frame that the nodes of that graph have computed by then.
    pub(crate) fn change_latency<E>(
        &self,
        latency: Samples,
        commit: impl FnOnce() -> Result<tutti_graph::Commit, E>,
    ) -> Result<tutti_graph::Commit, E> {
        let mut state = self.state.lock();
        state.mark_if_no_card();
        let TransportState {
            transport, clock, ..
        } = &mut *state;
        // Without a device, the graph is sent for the first frame that a command reaches: a patch
        // from a block's function is sent behind that block.
        transport.change_latency(latency, || clock.next(), commit)
    }

    /// Ends commands that wait while nothing renders, once they take up half of the room. The
    /// song is then where they put it when a device comes.
    ///
    /// Before that they wait, so that a graph that is sent first can still move them behind its
    /// latency.
    pub(crate) fn end_commands_without_device(&self) {
        let mut state = self.state.lock();
        if state.transport.pending() <= Machine::CAPACITY / 2 {
            return;
        }
        state.mark_if_no_card();
        let (rendered, next) = (state.clock.rendered(), state.clock.next());
        // A command is due behind the latency of the graph, and after a patch behind the blocks
        // that its graph may take, which nothing reaches by itself.
        let due = rendered.max(state.transport.earliest_command_frame(next));
        drop(state);
        self.resolve(Some(due + Samples::new(1)));
    }

    /// Completes `change`, a patch that the renderer has taken, when the sound before `end` is
    /// heard. `graph_end` is that of its graph alone, if it sent one: a patch whose graph would
    /// come out later than that ends with this one, as it is never heard by itself. So does every
    /// patch that is not heard by `interrupts_from`, the first frame of a graph that interrupts
    /// sound that is on its way.
    pub(crate) fn complete_when_heard(
        &self,
        end: Frame,
        graph_end: Option<Frame>,
        interrupts_from: Option<Frame>,
        change: PendingChange,
    ) {
        let mut state = self.state.lock();
        for reached in &mut state.reached_changes {
            let is_overtaken = reached
                .graph_end
                .zip(graph_end)
                .is_some_and(|(earlier, later)| later < earlier);
            let is_interrupted =
                reached.is_patch && interrupts_from.is_some_and(|from| from < reached.end);
            if is_overtaken || is_interrupted {
                reached.end = reached.end.min(end);
                reached.is_replaced = true;
            }
        }
        state.reached_changes.push(Reached {
            end,
            change,
            graph_end,
            is_patch: true,
            is_replaced: false,
        });
    }

    /// Completes the changes that are heard by now.
    pub(crate) fn complete_heard(&self) {
        self.state.lock().mark_if_no_card();
        self.resolve(None);
    }

    /// Says, without a sound card, that all frames before `rendered` are heard, and that a command
    /// given now can take effect from `next` on. Completes the changes that took effect.
    pub(crate) fn advance_offline(&self, rendered: Frame, next: Frame) {
        let mut state = self.state.lock();
        if let FrameClock::Offline { .. } = state.clock {
            state.clock = FrameClock::Offline { rendered, next };
        }
        drop(state);
        self.resolve(None);
    }

    fn resolve(&self, to: Option<Frame>) {
        let mut state = self.state.lock();
        let finished = state.resolve(to);
        let recordings = state.recordings.iter();
        let recordings: Vec<_> = recordings.map(|r| Arc::clone(&r.recording)).collect();
        drop(state);
        for recording in recordings {
            recording.wake_if_ready();
        }
        // A change that ends can run code of the app, which may call the session.
        for (change, result) in finished {
            change.finish(Ok(result));
        }
    }

    /// Completes the changes that are not heard yet and that `is_over` returns `true` for. Those
    /// for later frames take effect all the same when a device plays.
    pub(crate) fn complete_as_not_heard(
        &self,
        mut is_over: impl FnMut(&mut PendingChange) -> bool,
    ) {
        let mut state_guard = self.state.lock();
        let state = &mut *state_guard;
        let reached = state
            .reached_changes
            .extract_if(.., |reached| is_over(&mut reached.change));
        let mut changes: Vec<_> = reached.map(|reached| reached.change).collect();
        let waiting = state
            .waiting_commands
            .extract_if(.., |_, change| is_over(change));
        changes.extend(waiting.map(|(_, change)| change));
        drop(state_guard);
        for change in changes {
            change.finish(Ok(ChangeResult::NotHeard));
        }
    }

    /// Ends every command: nothing is rendered any more.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().is_closed
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock();
        state.is_closed = true;
        state.mark_if_no_card();
        let rendered = state.clock.rendered();
        state.follow(rendered);
        // Nothing is rendered any more, so the outputs that were taken out are closed at once.
        let recordings = std::mem::take(&mut state.recordings);
        // Dropped without the lock: a change runs code of the app as it ends, and a connection
        // waits for its functions.
        let closed = (
            std::mem::take(&mut state.waiting_commands),
            std::mem::take(&mut state.reached_changes),
            state.following.close(),
        );
        drop(state);
        drop(closed);
        self.midi.outputs.finish_retired(false);
        for recorded in recordings {
            recorded.recording.close();
        }
    }

    pub(crate) fn add_recording(&self, recording: Arc<dyn FollowedRecording>) {
        let mut state = self.state.lock();
        if state.is_closed {
            drop(state);
            recording.close();
        } else {
            // It must not start on a beat that was played before.
            state.mark_if_no_card();
            let rendered = state.clock.rendered();
            state.follow(rendered);
            let is_heard_first = recording.begins_with_what_is_heard();
            let machine = state.transport.machine();
            let newest = newest_next_block(machine, None, |_| true);
            let moved = newest_next_block(machine, None, is_move);
            let mut recorded = Recorded {
                recording,
                last_command: newest.map(|(id, _)| id),
            };
            if is_heard_first {
                // Nothing from before a stop or a seek that took effect: it was given before this.
                let heard = state.clock.heard();
                let from = moved.map_or(heard, |(_, frame)| heard.max(frame));
                recorded.follow_past(&state.transport, from..state.followed);
            }
            state.recordings.push(recorded);
        }
    }
}
