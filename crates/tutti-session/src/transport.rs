use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use tutti_audio_device::OutputClock;
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use tutti_audio_device::OutputStatus;
use tutti_audio_device::web_time::Instant;
use tutti_graph::{RenderConfig, Samples};
use tutti_nodes_control::{PublishedTransport, TransportPublisher, TransportSource};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_music::MeterMap;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::tutti_units::{Beat, Bpm, Frame, SampleRate, SampleSpan, Seconds};
use tutti_timeline::{
    At, Command, CommandError, CommandId, CommandResult, Locates, LoopRegion, Machine, Position,
    StopMode, Transport,
};

use crate::applied::{Applied, ChangeResult, PendingChange};
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use crate::midi_follow::DeviceFollower;
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use crate::midi_output::MidiOutputs;
use crate::recording::ActiveRecording;
use crate::streaming::StreamQueue;
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use tutti_midi_connection::InputEvent;
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use tutti_sync_midi::tutti_sync::{Intent, Status};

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
/// nodes render ahead of what is heard, so it is heard that much later. Patch first, and play then:
/// if a later patch adds latency, the frames in between are never rendered, and the start is lost.
///
/// # Errors
///
/// A command gives [`CommandError`] if it can never take effect: a play at a beat, which a stopped
/// transport does not reach, a beat that is infinite or not a number, or a loop that is shorter
/// than a block at the tempo of the song. It gives it, too, when [`Machine::CAPACITY`] commands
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

    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn transport(&self) -> &Arc<SessionTransport> {
        &self.0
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

    /// Returns where the song is in what is heard now: the beat, the bar, the tempo, and whether it
    /// plays.
    ///
    /// Sound takes some time from the program to the ear. While a device plays that tells its
    /// delay, a command shows here only once it is heard. When a device is lost, the song stands at
    /// the place where the next one goes on, and commands show at once. It is cheap enough to read
    /// for every frame of a user interface.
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
        state.heard_position()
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
    stream_queue: Arc<StreamQueue>,
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    midi_outputs: MidiOutputs,
    state: Mutex<TransportState>,
    source: TransportSource,
    /// An offline session, which has no sound card and follows no device.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    is_offline: bool,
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
    /// How much sound was on its way to the ear when the device was last looked at. It is lost with
    /// the device.
    output_delay: Samples,
    /// The transports of the frames up to `followed` that are not heard yet. `transport` has
    /// forgotten them.
    unheard_transports: VecDeque<(Range<Frame>, Transport)>,
    /// The first frame at which a command that is given now can take effect.
    earliest_frame: Frame,
    waiting_commands: BTreeMap<CommandId, PendingChange>,
    /// The changes that took effect, each until the sound before its frame is heard. That sound has
    /// the change at its end.
    reached_changes: Vec<(Frame, PendingChange)>,
    /// Tells what the device has rendered and what is heard by now, if the session plays on one.
    /// The driver knows it only from time to time.
    output_clock: Option<OutputClock>,
    recordings: Vec<Arc<ActiveRecording>>,
    /// The recordings know the beats of the frames before this one, and `unheard_transports` has
    /// their transports.
    followed: Frame,
    is_closed: bool,
    /// The device that the transport follows, and the number of that `follow`.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    follower: Option<(u64, DeviceFollower)>,
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    follow_count: u64,
}

impl TransportState {
    /// Remembers which beats play up to frame `end`, and tells the recordings. Commands take effect
    /// from there on only, so what is before it does not change any more.
    fn follow(&mut self, end: Frame) {
        let frames = self.followed..end;
        self.followed = end.max(self.followed);
        for (span, transport) in self.transport.transport().spans(frames.clone()) {
            self.unheard_transports.push_back((span, transport.clone()));
        }
        let heard = self.heard;
        self.unheard_transports.retain(|(span, _)| span.end > heard);
        self.recordings.retain(|recording| !recording.is_finished());
        for recording in &self.recordings {
            recording.follow(self.transport.transport(), frames.clone());
            recording.follow_input(self.output_clock.as_ref());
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
        for command in self.transport.finished() {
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
            let clock_heard = clock.heard();
            self.rendered = clock.rendered();
            // Without a device, the clock counts all that is rendered as heard. The status comes
            // after `heard`, so that a device that is lost in between is noticed.
            let heard = if let Some(status) = clock.status() {
                let end = status.heard_at(status.rendered);
                let delay = end.map(|end| end.saturating_duration_since(Instant::now()));
                let sample_rate = self.transport.transport().sample_rate();
                self.output_delay = to_samples(delay.unwrap_or_default(), sample_rate);
                clock_heard
            } else {
                // `rendered - output_delay`, or zero.
                Frame::ZERO + samples_since(Frame::ZERO + self.output_delay, self.rendered)
            };
            // The clock goes back a little when the device has paused, but a song does not.
            self.heard = heard.max(self.heard);
            // `transport` adds the latency of the graph.
            self.earliest_frame = clock.earliest_frame(Samples::ZERO);
        }
    }

    /// Returns the first frame of the graph's outputs where what is sent now can still be heard.
    fn next_open_frame(&mut self) -> Frame {
        self.update_from_clock();
        self.earliest_frame + self.transport.latency()
    }

    /// Returns what of `command` is for the transport, or `None` if the device decides it.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn leave_to_device(&mut self, command: Command) -> Result<Option<Command>, CommandError> {
        let Some((_, follower)) = &mut self.follower else {
            return Ok(Some(command));
        };
        if matches!(command, Command::Meter { .. }) {
            return Ok(Some(command));
        }
        // A wrong command is refused all the same.
        let transport = self.transport.transport();
        Machine::new(transport.clone()).command(command.clone(), self.rendered)?;
        let (intent, command) = match command {
            Command::Play { .. } => (Intent::Play, None),
            // A stop always works, and does not wait for a time that the device may never reach.
            Command::Stop { mode, .. } => (
                Intent::Stop,
                Some(Command::Stop {
                    at: At::NextBlock,
                    mode,
                }),
            ),
            Command::Seek { to, .. } => (Intent::Seek(to), None),
            Command::Loop { region, .. } => (Intent::Loop(region), None),
            Command::Tempo { map, .. } => (Intent::Tempo(map), None),
            other => return Ok(Some(other)),
        };
        follower.intent(intent, transport, self.earliest_frame);
        Ok(command)
    }

    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn follower_with(&mut self, id: u64) -> Option<&mut DeviceFollower> {
        let follower = self.follower.as_mut().filter(|(current, _)| *current == id);
        follower.map(|(_, follower)| follower)
    }

    /// Gives the transport what the follower asks for. Returns whether there was anything.
    ///
    /// There is nothing to do while no sound card says what is heard.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn step_follower(&mut self) -> bool {
        let Some((_, follower)) = &mut self.follower else {
            return false;
        };
        let status = self.output_clock.as_ref().and_then(OutputClock::status);
        let now = Instant::now();
        let Some(frame) = status.and_then(|status| status.frame_at(now)) else {
            return false;
        };
        // The follower adds the latency to the first frame that can be reached, as the publisher
        // does to a command.
        let latency = self.transport.latency();
        let commands = follower.step(
            self.transport.transport(),
            frame,
            now,
            self.earliest_frame,
            latency,
        );
        self.give_commands(commands)
    }

    /// Gives the app its tempo and loop back, and follows nothing any more.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn unfollow(&mut self) {
        if let Some((_, follower)) = self.follower.take() {
            self.give_commands(follower.unfollow());
        }
    }

    /// Queues the commands of the follower, which nothing waits for.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn give_commands(&mut self, commands: impl IntoIterator<Item = Command>) -> bool {
        let mut has_commands = false;
        for command in commands {
            has_commands = true;
            // The follower looks at the transport again at the next step, and corrects what a
            // full queue left out.
            let _ = self.transport.command(command, self.earliest_frame);
        }
        has_commands
    }

    fn heard_position(&self) -> Position {
        let heard = self.heard;
        let unheard = self
            .unheard_transports
            .iter()
            .find(|(span, _)| span.contains(&heard));
        match unheard {
            Some((_, transport)) => transport.position_at(heard),
            None => self.transport.position_at(heard),
        }
    }
}

impl SessionTransport {
    pub(crate) fn new(config: &RenderConfig, stream_queue: Arc<StreamQueue>) -> Self {
        let tempo = TempoMap::constant(Bpm::new(120.0).expect("120 is a tempo"));
        let initial_transport = Transport::new(
            tempo,
            MeterMap::default(),
            config.sample_rate(),
            config.max_block().samples(),
        );
        let transport = TransportPublisher::new(initial_transport);
        Self {
            stream_queue,
            #[cfg(all(
                feature = "midi",
                not(all(target_arch = "wasm32", target_os = "unknown"))
            ))]
            midi_outputs: MidiOutputs::default(),
            source: transport.source(),
            #[cfg(all(
                feature = "midi",
                not(all(target_arch = "wasm32", target_os = "unknown"))
            ))]
            is_offline: config.mode() == tutti_graph::RenderMode::Offline,
            state: Mutex::new(TransportState {
                transport,
                rendered: Frame::ZERO,
                heard: Frame::ZERO,
                output_delay: Samples::ZERO,
                unheard_transports: VecDeque::new(),
                earliest_frame: Frame::ZERO,
                waiting_commands: BTreeMap::new(),
                reached_changes: Vec::new(),
                output_clock: None,
                recordings: Vec::new(),
                followed: Frame::ZERO,
                is_closed: false,
                #[cfg(all(
                    feature = "midi",
                    not(all(target_arch = "wasm32", target_os = "unknown"))
                ))]
                follower: None,
                #[cfg(all(
                    feature = "midi",
                    not(all(target_arch = "wasm32", target_os = "unknown"))
                ))]
                follow_count: 0,
            }),
        }
    }

    /// Returns what a clip follows.
    pub(crate) fn published(&self) -> PublishedTransport {
        self.state.lock().transport.published()
    }

    /// Returns the first frame that is not rendered yet.
    pub(crate) fn rendered(&self) -> Frame {
        let mut state = self.state.lock();
        state.update_from_clock();
        state.rendered
    }

    /// Returns the first frames in `frames`, which are the next to render, in which the song plays.
    #[cfg(feature = "export")]
    pub(crate) fn find_playing(&self, frames: Range<Frame>) -> Option<Range<Frame>> {
        let state = self.state.lock();
        let spans = state.transport.transport().spans(frames);
        let is_playing = |(_, transport): &(Range<Frame>, &Transport)| {
            matches!(
                transport.playback(),
                tutti_timeline::Playback::Playing { .. }
            )
        };
        let spans = spans.skip_while(|span| !is_playing(span));
        let spans = spans.take_while(is_playing).map(|(span, _)| span);
        spans.reduce(|first, last| first.start..last.end)
    }

    /// Returns the position on `frame`, which is one of the next to render.
    #[cfg(feature = "export")]
    pub(crate) fn position_at(&self, frame: Frame) -> Position {
        let state = self.state.lock();
        state.transport.transport().at(frame).position_at(frame)
    }

    /// Returns the count of the places that the song has gone to, once the commands for the next
    /// block have taken effect.
    pub(crate) fn next_locates(&self) -> Locates {
        let mut state = self.state.lock();
        let next_block = state.next_open_frame();
        state.transport.transport().at(next_block).locates()
    }

    /// Returns the first frame of the graph's outputs that an event sent now can still reach.
    pub(crate) fn next_open_frame(&self) -> Frame {
        self.state.lock().next_open_frame()
    }

    /// Returns the frame to play what a device sent at `at`, so that it is heard `delay` after it
    /// was played, or `None` if there is no sound card.
    ///
    /// `delay` is the caller's, and starts as zero. It is changed no more than it has to be, so
    /// that messages keep their distance.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn arrival_frame(&self, at: Instant, delay: &mut Samples) -> Option<Frame> {
        let mut state = self.state.lock();
        let earliest = state.next_open_frame();
        let status = state.output_clock.as_ref()?.status()?;
        let heard = status.frame_at(Instant::now());
        let Some((heard, heard_then)) = heard.zip(status.frame_at(at)) else {
            // Nothing is heard yet.
            return Some(earliest);
        };
        let sample_rate = state.transport.transport().sample_rate();
        let max_age = status
            .max_callback
            .max(to_samples(MIN_MESSAGE_AGE, sample_rate));
        // It grows with how long messages take to get here, up to `max_age`. One that took longer
        // was stuck, and does not delay those that come after it.
        let max_delay = samples_since(heard, earliest) + max_age;
        let needed = samples_since(heard_then, earliest);
        if needed <= max_delay {
            *delay = needed.max(*delay);
        }
        *delay = (*delay).min(max_delay);
        // While the sound card stalls, the clock runs on without it.
        let latest = earliest + max_age;
        Some((heard_then + *delay).clamp(earliest, latest))
    }

    /// Returns what the device has rendered and what is heard now, or `None` without a device.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn output_status(&self) -> Option<OutputStatus> {
        self.state.lock().output_clock.as_ref()?.status()
    }

    /// Returns the nodes that send to MIDI devices.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn midi_outputs(&self) -> &MidiOutputs {
        &self.midi_outputs
    }

    /// Ends the notes on MIDI devices, because nothing is rendered that could end them.
    pub(crate) fn release_sent_notes(&self) {
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        self.midi_outputs.release_all();
    }

    /// Tries again to end the notes that a MIDI device could not take the ends of.
    pub(crate) fn retry_releases(&self) {
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        self.midi_outputs.retry_releases();
    }

    /// Ends the notes on MIDI devices for the last time, because the driver is gone.
    fn close_midi_outputs(&self) {
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        self.midi_outputs.close();
    }

    pub(crate) fn command(&self, command: Command) -> Result<Applied, CommandError> {
        let (change, applied) = Applied::new();
        let mut state = self.state.lock();
        if state.is_closed {
            // A wrong command is refused all the same. The queue of the machine is not used, as it
            // would only fill up. The change is dropped, which ends it as closed.
            let transport = state.transport.transport().clone();
            Machine::new(transport).command(command, state.rendered)?;
            return Ok(applied);
        }
        state.update_from_clock();
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        let command = match state.leave_to_device(command)? {
            Some(command) => command,
            None => {
                drop(state);
                change.finish(Ok(ChangeResult::LeftToDevice));
                return Ok(applied);
            }
        };
        let earliest_frame = state.earliest_frame;
        let id = state.transport.command(command, earliest_frame)?;
        state.waiting_commands.insert(id, change);
        drop(state);
        // What a clip needs next depends on where the song is.
        self.stream_queue.wake();
        Ok(applied)
    }

    /// Follows a device with `follower` in place of any earlier one, and returns its number.
    /// Returns `None` if the session follows nothing.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn start_following(&self, follower: DeviceFollower) -> Option<u64> {
        let mut state = self.state.lock();
        if state.is_closed || self.is_offline {
            return None;
        }
        state.update_from_clock();
        state.unfollow();
        state.follow_count += 1;
        let id = state.follow_count;
        state.follower = Some((id, follower));
        drop(state);
        self.stream_queue.wake();
        Some(id)
    }

    /// Ends the following with the number `id`, unless a newer one has taken its place.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn stop_following(&self, id: u64) {
        let mut state = self.state.lock();
        if state.follower_with(id).is_none() {
            return;
        }
        state.update_from_clock();
        state.unfollow();
        drop(state);
        self.stream_queue.wake();
    }

    /// Takes what happened on the port of the following with the number `id`, and steps at once,
    /// so that a start is not late.
    ///
    /// The port's function calls it, under the lock of the connections. So no connection may be
    /// made, asked or dropped under the lock of the transport.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn follow_input(&self, id: u64, event: InputEvent) {
        let mut state = self.state.lock();
        let Some(follower) = state.follower_with(id) else {
            return;
        };
        if !follower.receive(event) {
            return;
        }
        state.update_from_clock();
        let has_commands = state.step_follower();
        drop(state);
        if has_commands {
            self.stream_queue.wake();
        }
    }

    /// Brings the transport to the device that it follows, if any. Returns whether it follows one.
    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn poll_follower(&self) -> bool {
        let mut state = self.state.lock();
        let Some((_, follower)) = &mut state.follower else {
            return false;
        };
        follower.check_silence(Instant::now());
        state.update_from_clock();
        let has_commands = state.step_follower();
        drop(state);
        if has_commands {
            self.stream_queue.wake();
        }
        true
    }

    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn follower_status(&self, id: u64) -> Option<Status> {
        let mut state = self.state.lock();
        state.follower_with(id).map(|follower| follower.status())
    }

    #[cfg(all(
        feature = "midi",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().is_closed
    }

    pub(crate) fn set_output_clock(&self, clock: OutputClock) {
        self.state.lock().output_clock = Some(clock);
    }

    /// Returns how long it takes until the next command takes effect, or until the next change is
    /// heard.
    pub(crate) fn time_to_next_change(&self) -> Option<Duration> {
        let state = self.state.lock();
        let deadline = state.transport.deadline();
        let to_command = deadline.map(|deadline| samples_since(state.rendered, deadline));
        let reached = state.reached_changes.iter().map(|(frame, _)| *frame).min();
        let to_heard = reached.map(|frame| samples_since(state.heard, frame));
        let frames = to_command.into_iter().chain(to_heard).min()?;
        let sample_rate = state.transport.transport().sample_rate();
        Duration::try_from_secs_f64(frames.to_seconds(sample_rate).get()).ok()
    }

    /// Sets how far a node may be ahead of what is heard.
    pub(crate) fn set_latency(&self, latency: Samples) {
        self.state.lock().transport.set_latency(latency);
    }

    /// Says that a graph with `latency` may run soon, beside the one that runs now.
    pub(crate) fn raise_latency(&self, latency: Samples) {
        let mut state = self.state.lock();
        let latency = state.transport.latency().max(latency);
        state.transport.set_latency(latency);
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
        let waiting_count = state.waiting_commands.len();
        let finished = state.advance(rendered, earliest_frame);
        let has_command_ended = state.waiting_commands.len() < waiting_count;
        let recordings = state.recordings.clone();
        drop(state);
        if has_command_ended {
            // The song is at another place now, which the clips have to get ready for.
            self.stream_queue.wake();
        }
        for recording in recordings {
            recording.wake_if_ready();
        }
        // A change that ends can run code of the app, which may call the session.
        for (change, result) in finished {
            change.finish(Ok(result));
        }
    }

    /// Goes on after the sound that was on its way to the ear when the device was lost. A command
    /// that is given now shows in the position, though no device plays it.
    pub(crate) fn skip_lost_sound(&self) {
        let mut state = self.state.lock();
        state.output_delay = Samples::ZERO;
        state.update_from_clock();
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
    pub(crate) fn close(&self) {
        let mut state = self.state.lock();
        state.is_closed = true;
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        {
            state.follower = None;
        }
        state.update_from_clock();
        let rendered = state.rendered;
        state.follow(rendered);
        let recordings = std::mem::take(&mut state.recordings);
        let changes = (
            std::mem::take(&mut state.waiting_commands),
            std::mem::take(&mut state.reached_changes),
        );
        drop(state);
        drop(changes);
        for recording in recordings {
            recording.close();
        }
    }

    pub(crate) fn add_recording(&self, recording: Arc<ActiveRecording>) {
        let mut state = self.state.lock();
        if state.is_closed {
            drop(state);
            recording.close();
        } else {
            // It must not start on a beat that was played before.
            state.update_from_clock();
            let rendered = state.rendered;
            state.follow(rendered);
            state.recordings.push(recording);
        }
    }
}

/// Messages from a device that are no older than this keep their distance, however small the buffer
/// of the sound card is.
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
const MIN_MESSAGE_AGE: Duration = Duration::from_millis(10);

/// Returns the whole frames in `time`.
fn to_samples(time: Duration, sample_rate: SampleRate) -> Samples {
    let span = SampleSpan::from_seconds(Seconds::new(time.as_secs_f64()), sample_rate);
    span.map_or(Samples::ZERO, SampleSpan::to_samples_floor)
}

/// Returns how many frames `frame` is after `earlier`, or zero if it is before.
pub(crate) fn samples_since(earlier: Frame, frame: Frame) -> Samples {
    Samples::saturating_from(frame.get().saturating_sub(earlier.get()))
}
