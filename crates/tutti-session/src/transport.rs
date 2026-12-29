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
/// While no sound card plays, or a web page waits for the user to click, the song stands still:
/// commands end as [`ChangeResult::NotHeard`], and take effect all the same. Until a card plays,
/// those that wait for a frame still count as waiting. An [offline](crate::Offline) session stands
/// still between two calls that render, and its commands wait for the next one.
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
        state.update_from_clock();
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
        self.0.close_midi_outputs();
    }
}

struct TransportState {
    transport: TransportPublisher,
    /// The first frame that is not rendered yet.
    rendered: Frame,
    /// The frame that is heard. What is rendered from there on is still on its way to the ear.
    heard: Frame,
    /// The first frame at which a command that is given now can take effect.
    earliest_frame: Frame,
    /// The commands for the next block that were given while no device played and still wait, in
    /// the order they were given. One that was cancelled stays until the next is added.
    waiting_without_device: Vec<CommandId>,
    /// The latest frame on which one of those took effect.
    applied_without_device: Option<Frame>,
    /// The stops and seeks for now, with [`At::NextBlock`], that the app gave and that still
    /// wait, in the order given. One that was cancelled stays until the next is added. One for
    /// later is part of the song as commanded, and is not here.
    waiting_moves: Vec<CommandId>,
    /// The latest frame on which one of those took effect.
    moved_on: Frame,
    waiting_commands: BTreeMap<CommandId, PendingChange>,
    /// The changes that took effect, each until the sound before its frame is heard. That sound has
    /// the change at its end.
    reached_changes: Vec<(Frame, PendingChange)>,
    /// Tells what the device has rendered and what is heard by now, if the session plays on one.
    /// The driver knows it only from time to time.
    output_clock: Option<OutputClock>,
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
            recorded.recording.catch_up(self.output_clock.as_ref());
        }
    }

    /// Sets how far the sound is, and returns the commands that ended by then.
    fn advance(
        &mut self,
        rendered: Frame,
        earliest_frame: Frame,
    ) -> Vec<(PendingChange, ChangeResult)> {
        self.follow(rendered);
        self.rendered = rendered;
        self.earliest_frame = earliest_frame;
        self.transport.advance(rendered);
        let mut finished = Vec::new();
        let ended: Vec<_> = self.transport.finished().to_vec();
        for command in ended {
            if self.waiting_moves.contains(&command.id)
                && let CommandResult::Applied { frame } = command.result
            {
                self.moved_on = self.moved_on.max(frame);
            }
            let mut without_device = self.waiting_without_device.iter();
            if let Some(index) = without_device.position(|id| *id == command.id) {
                self.waiting_without_device.remove(index);
                if let CommandResult::Applied { frame } = command.result {
                    self.applied_without_device = self.applied_without_device.max(Some(frame));
                }
            }
            let Some(change) = self.waiting_commands.remove(&command.id) else {
                continue;
            };
            match command.result {
                CommandResult::Applied { frame } => {
                    let end = frame + Samples::new(1);
                    self.reached_changes.push((end, change));
                }
                CommandResult::Cancelled => finished.push((change, ChangeResult::Replaced)),
            }
        }
        let heard_frame = self.heard;
        let heard = self
            .reached_changes
            .extract_if(.., |(end, _)| *end <= heard_frame);
        finished.extend(heard.map(|(_, change)| (change, ChangeResult::Applied)));
        finished
    }

    fn update_from_clock(&mut self) {
        if let Some(clock) = &self.output_clock {
            self.heard = clock.heard();
            self.rendered = clock.rendered();
            // `transport` adds the latency of the graph.
            self.earliest_frame = clock.earliest_frame(Samples::ZERO);
        }
    }

    /// Returns the first frame of the graph's outputs where what is sent now can still be heard.
    fn next_open_frame(&mut self) -> Frame {
        self.update_from_clock();
        self.earliest_frame + self.transport.latency()
    }

    /// Adds `id`, a command for the next block given without a device, to those that wait. Those
    /// that a `follow` or a stop took back are forgotten here, so no more are kept than can wait.
    fn remember_without_device(&mut self, id: CommandId) {
        let machine = self.transport.machine();
        self.waiting_without_device
            .retain(|id| machine.is_waiting(*id));
        self.waiting_without_device.push(id);
    }

    /// Adds `id`, a stop or a seek for now, to those that wait.
    fn remember_move(&mut self, id: CommandId) {
        let machine = self.transport.machine();
        self.waiting_moves.retain(|id| machine.is_waiting(*id));
        self.waiting_moves.push(id);
    }

    /// Returns the position that is heard, but not one before the commands for the next block that
    /// were given without a device. So what was given then shows at once, and still does when a
    /// device comes and until what is heard has caught up.
    fn shown_position(&self) -> Position {
        let frame = self.shown_frame(self.heard);
        let position = self.transport.position_at(frame);
        // It is older than the past that is kept only if nothing has been rendered for long.
        position.unwrap_or_else(|| self.transport.transport().position_at(frame))
    }

    /// Returns the frame whose position is shown while frame `heard` is heard.
    fn shown_frame(&self, heard: Frame) -> Frame {
        // Commands for the next block take effect in the order given, so the last one that still
        // waits has the latest frame. A patch may move it, so it is asked for every time.
        let mut waiting = self.waiting_without_device.iter().rev();
        let waiting = waiting.find_map(|id| self.transport.command_frame(*id));
        let given = waiting.max(self.applied_without_device);
        given.map_or(heard, |given| heard.max(given))
    }
}

/// A recording that the transport tells what plays.
struct Recorded {
    recording: Arc<dyn FollowedRecording>,
    /// The stops and seeks for now that still waited when it was made. It begins where they have
    /// taken effect.
    waiting_moves: Vec<CommandId>,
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
        let machine = transport.machine();
        // Those that are gone took effect in frames that are followed by now.
        self.waiting_moves.retain(|id| machine.is_waiting(*id));
        for id in &self.waiting_moves {
            // It has no frame yet.
            let frame = transport.command_frame(*id)?;
            frames.start = frames.start.max(frame);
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
                rendered: Frame::ZERO,
                heard: Frame::ZERO,
                earliest_frame: Frame::ZERO,
                waiting_without_device: Vec::new(),
                applied_without_device: None,
                waiting_moves: Vec::new(),
                moved_on: Frame::ZERO,
                waiting_commands: BTreeMap::new(),
                reached_changes: Vec::new(),
                output_clock: None,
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
        state.update_from_clock();
        state.rendered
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
        state.update_from_clock();
        let from = state.transport.earliest_command_frame(state.earliest_frame);
        read(state.transport.transport().at(from))
    }

    /// Returns the frame of the position that
    /// [`position`](crate::TransportControls::position) showed at `at`, a moment just past.
    pub(crate) fn frame_shown_at(&self, at: Instant) -> Frame {
        let mut state = self.state.lock();
        state.update_from_clock();
        let clock = state.output_clock.as_ref();
        let then = clock.and_then(|clock| clock.frame_at(at));
        let heard = then.map_or(state.heard, |frame| frame.min(state.rendered));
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

    /// Ends the notes on MIDI devices for the last time, because the driver is gone.
    fn close_midi_outputs(&self) {
        self.midi.outputs.release_all();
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
        state.update_from_clock();
        let is_next_block = matches!(command.at(), At::NextBlock);
        let is_move = matches!(command, Command::Stop { .. } | Command::Seek { .. });
        let id = state.queue(command)?;
        let clock = state.output_clock.as_ref();
        // A command that is left to a followed device has no number: what was shown stays.
        if is_next_block
            && clock.is_some_and(|clock| clock.status().is_none())
            && let Some(id) = id
        {
            state.remember_without_device(id);
        }
        if is_move
            && is_next_block
            && let Some(id) = id
        {
            state.remember_move(id);
        }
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
        self.state.lock().output_clock = Some(clock);
    }

    /// Returns how long it takes until the next command takes effect, or until the next change is
    /// heard.
    pub(crate) fn time_to_next_change(&self) -> Option<Duration> {
        let state = self.state.lock();
        let deadline = state.transport.deadline();
        let to_command = deadline.map(|deadline| deadline.saturating_samples_since(state.rendered));
        let reached = state.reached_changes.iter().map(|(frame, _)| *frame).min();
        let to_heard = reached.map(|frame| frame.saturating_samples_since(state.heard));
        let frames = to_command.into_iter().chain(to_heard).min()?;
        let sample_rate = state.transport.transport().sample_rate();
        Duration::try_from_secs_f64(frames.to_seconds(sample_rate).get()).ok()
    }

    /// Sends a graph with `latency`, which `commit` does: no command that waits takes effect in a
    /// frame that the nodes of that graph have computed by then.
    pub(crate) fn change_latency<E>(
        &self,
        latency: Samples,
        commit: impl FnOnce() -> Result<tutti_graph::Commit, E>,
    ) -> Result<tutti_graph::Commit, E> {
        let mut state = self.state.lock();
        state.update_from_clock();
        let TransportState {
            transport,
            output_clock,
            earliest_frame,
            ..
        } = &mut *state;
        let reachable = || {
            let clock = output_clock.as_ref();
            // Without a device, the graph is sent for the first frame that a command reaches:
            // a patch from a block's function is sent behind that block.
            clock.map_or(*earliest_frame, |clock| clock.earliest_frame(Samples::ZERO))
        };
        transport.change_latency(latency, reachable, commit)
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
        state.update_from_clock();
        let (rendered, earliest_frame) = (state.rendered, state.earliest_frame);
        // A command is due behind the latency of the graph, and after a patch behind the blocks
        // that its graph may take, which nothing reaches by itself.
        let due = rendered.max(state.transport.earliest_command_frame(earliest_frame));
        drop(state);
        self.advance(due + Samples::new(1), earliest_frame);
    }

    /// Completes `change`, which the renderer has made by now, when what it renders next is heard.
    pub(crate) fn complete_when_heard(&self, change: PendingChange) {
        let mut state = self.state.lock();
        state.update_from_clock();
        let rendered = state.rendered;
        state.reached_changes.push((rendered, change));
    }

    /// Completes the changes that are heard by now.
    pub(crate) fn complete_heard(&self) {
        let mut state = self.state.lock();
        state.update_from_clock();
        let (rendered, earliest_frame) = (state.rendered, state.earliest_frame);
        drop(state);
        self.advance(rendered, earliest_frame);
    }

    /// Says that all frames before `rendered` are heard, and that a command given now can take
    /// effect from `earliest_frame` on. Completes the changes that took effect.
    pub(crate) fn advance_heard(&self, rendered: Frame, earliest_frame: Frame) {
        self.state.lock().heard = rendered;
        self.advance(rendered, earliest_frame);
    }

    fn advance(&self, rendered: Frame, earliest_frame: Frame) {
        let mut state = self.state.lock();
        let finished = state.advance(rendered, earliest_frame);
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

    /// Completes the changes that were heard before the device was lost.
    pub(crate) fn complete_before_loss(&self, heard: Frame) {
        let mut state = self.state.lock();
        state.update_from_clock();
        let (rendered, earliest_frame) = (heard, state.earliest_frame);
        drop(state);
        self.advance_heard(rendered, earliest_frame);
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
            .extract_if(.., |(_, change)| is_over(change));
        let mut changes: Vec<_> = reached.map(|(_, change)| change).collect();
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
        state.update_from_clock();
        let rendered = state.rendered;
        state.follow(rendered);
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
            state.update_from_clock();
            let rendered = state.rendered;
            state.follow(rendered);
            let is_heard_first = recording.begins_with_what_is_heard();
            let waiting_moves = if is_heard_first {
                state.waiting_moves.clone()
            } else {
                Vec::new()
            };
            let mut recorded = Recorded {
                recording,
                waiting_moves,
            };
            if is_heard_first {
                // Nothing from before a stop or a seek that took effect: it was given before this.
                let from = state.heard.max(state.moved_on);
                recorded.follow_past(&state.transport, from..state.followed);
            }
            state.recordings.push(recorded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command that is taken back ends in no `advance`, which is where the others are forgotten.
    #[test]
    fn a_command_taken_back_without_a_device_is_not_kept() {
        let parts = tutti_graph::Graph::<f32>::builder()
            .workers(0)
            .build()
            .expect("a graph");
        let running = parts.graph.running_reader();
        let transport = SessionTransport::new(&RenderConfig::default(), running);
        let mut state = transport.state.lock();
        for _ in 0..3 * Machine::CAPACITY {
            let seek = Command::Seek {
                to: Beat::new(8.0),
                at: At::NextBlock,
            };
            let id = state.transport.command(seek, Frame::ZERO).unwrap();
            state.remember_without_device(id);
            assert_eq!(state.waiting_without_device, [id]);
            let taken = state.transport.cancel_if(Frame::ZERO, |_, _| true);
            assert_eq!(taken.len(), 1);
        }
    }
}
