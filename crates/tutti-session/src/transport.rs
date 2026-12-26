use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_lend::Publisher;
use tutti_graph::{RenderConfig, Samples};
use tutti_nodes_control::TransportSource;
use tutti_timeline::tutti_music::MeterMap;
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::tutti_units::{Beat, Bpm, Frame};
use tutti_timeline::{
    At, Command, CommandError, CommandId, CommandResult, LoopRegion, Machine, Position, StopMode,
    Transport,
};

use crate::applied::{Applied, Change, ChangeResult};

/// Plays, stops and moves through the song, from [`Session::transport`](crate::Session::transport).
///
/// It is a handle: a clone controls the same transport. The transport starts stopped on beat 0, at
/// 120 beats per minute in 4/4.
///
/// Each command takes effect on an exact frame, which [`At`] chooses. The [`Applied`] of a command is
/// ready when that frame is heard, and can be ignored. If a stop takes effect before an earlier
/// play that still waits, the play never happens, and ends as [`ChangeResult::Replaced`]. A command
/// for a beat that is never reached waits for ever. While no sound card plays, the song stands still:
/// commands end as [`ChangeResult::NotHeard`], and take effect all the same. Until a card plays, those
/// that wait for a frame still count as waiting.
///
/// [`At::NextBlock`] is the first frame that no node has rendered. Behind a node with latency, nodes
/// render ahead of what is heard, so it is heard that much later. Patch first, and play then: if a
/// later patch adds latency, the frames in between are never rendered, and the start is lost.
///
/// # Errors
///
/// A command gives [`CommandError`] if it can never take effect: a play at a beat, which a stopped
/// transport does not reach, a beat that is not a number, or a loop shorter than a block. It gives
/// it, too, when [`Machine::CAPACITY`] commands wait.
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
pub struct TransportControls(Arc<SharedTransport>);

impl TransportControls {
    pub(crate) const fn new(shared: Arc<SharedTransport>) -> Self {
        Self(shared)
    }

    /// Starts to play from the position, if stopped.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn play(&self, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Play { at })
    }

    /// Stops, and leaves the position where `mode` says.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn stop(&self, mode: StopMode, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Stop { at, mode })
    }

    /// Moves the position to the beat `to`, and plays on from there if playing.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn seek(&self, to: Beat, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Seek { to, at })
    }

    /// Sets the loop, or clears it. The position does not move.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn set_loop(&self, region: Option<LoopRegion>, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Loop { region, at })
    }

    /// Sets the tempo of the whole song. The position does not move.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn set_tempo(&self, map: TempoMap, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Tempo { map, at })
    }

    /// Sets the time signatures of the whole song. The position does not move.
    ///
    /// # Errors
    ///
    /// [`CommandError`], if the command can never take effect or too many wait.
    pub fn set_meter(&self, map: MeterMap, at: At) -> Result<Applied, CommandError> {
        self.0.command(Command::Meter { map, at })
    }

    /// Returns the position in the song of the next frame that is heard: the beat, the bar, the
    /// tempo, and whether it plays.
    ///
    /// It is cheap enough to read for every frame of a user interface.
    #[must_use]
    pub fn position(&self) -> Position {
        let mut state = self.0.lock();
        state.read_clock();
        let transport = state.machine.transport().at(state.rendered);
        transport.position_at(state.rendered)
    }

    /// Returns what a node takes that follows the transport, such as a metronome or a clip.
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
pub(crate) struct SharedTransport {
    state: Mutex<State>,
    source: TransportSource,
}

struct State {
    machine: Machine,
    /// What the nodes read.
    published: Publisher<Transport>,
    /// The first frame that is not rendered yet: the next one heard.
    rendered: Frame,
    /// No frame from this one on is rendered before a command that is given now arrives.
    rendered_soon: Frame,
    /// How far a node may be ahead of what is heard.
    latency: Samples,
    changes: BTreeMap<CommandId, Change>,
    /// The commands that took effect on a frame that may not be rendered yet.
    reached: Vec<(Frame, Change)>,
    /// Reads what the sound card has rendered by now, while one plays. The driver knows it only from
    /// time to time.
    clock: Option<Clock>,
    closed: bool,
}

impl State {
    /// Sets how far the sound is, and returns the commands that ended by then.
    fn advance(&mut self, rendered: Frame, rendered_soon: Frame) -> Vec<(Change, ChangeResult)> {
        self.rendered = rendered;
        self.rendered_soon = rendered_soon;
        if let Some(transport) = self.machine.advance(rendered) {
            self.published.publish(transport.clone());
        }
        let mut ended = Vec::new();
        for command in self.machine.finished() {
            let Some(change) = self.changes.remove(&command.id) else {
                continue;
            };
            match command.result {
                CommandResult::Applied { frame } => self.reached.push((frame, change)),
                CommandResult::Cancelled => ended.push((change, ChangeResult::Replaced)),
            }
        }
        let heard = self.reached.extract_if(.., |(frame, _)| *frame < rendered);
        ended.extend(heard.map(|(_, change)| (change, ChangeResult::Applied)));
        ended
    }

    fn read_clock(&mut self) {
        if let Some(clock) = &self.clock {
            let Rendered { done, soon } = clock();
            self.rendered = done;
            self.rendered_soon = soon;
        }
    }
}

/// The frames before `done` are rendered, and those before `soon` can be before a command arrives.
pub(crate) struct Rendered {
    pub(crate) done: Frame,
    pub(crate) soon: Frame,
}

pub(crate) type Clock = Box<dyn Fn() -> Rendered + Send>;

impl SharedTransport {
    pub(crate) fn new(config: &RenderConfig) -> Self {
        let tempo = TempoMap::constant(Bpm::new(120.0).expect("120 is a tempo"));
        let start = Transport::new(
            tempo,
            MeterMap::default(),
            config.sample_rate(),
            config.max_block().samples(),
        );
        let published = Publisher::new(start.clone());
        Self {
            source: TransportSource::from(&published),
            state: Mutex::new(State {
                machine: Machine::new(start),
                published,
                rendered: Frame::ZERO,
                rendered_soon: Frame::ZERO,
                latency: Samples::ZERO,
                changes: BTreeMap::new(),
                reached: Vec::new(),
                clock: None,
                closed: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn command(&self, command: Command) -> Result<Applied, CommandError> {
        let (change, applied) = Applied::new();
        let mut state = self.lock();
        if state.closed {
            // A wrong command is refused all the same. The queue of the machine is not used, as it
            // would only fill up. The change is dropped, which ends it as closed.
            let transport = state.machine.transport().clone();
            Machine::new(transport).command(command, state.rendered)?;
            return Ok(applied);
        }
        state.read_clock();
        // The first frame that no node has rendered or is rendering.
        let from = state.rendered_soon + state.latency;
        let State {
            machine, published, ..
        } = &mut *state;
        let queued = machine.command(command, from)?;
        if let Some(transport) = queued.transport {
            published.publish(transport.clone());
        }
        let id = queued.id;
        state.changes.insert(id, change);
        Ok(applied)
    }

    #[cfg(feature = "cpal")]
    pub(crate) fn set_clock(&self, clock: Option<Clock>) {
        let mut state = self.lock();
        // Closing a device takes a while, and a command can come in between.
        state.read_clock();
        let old = std::mem::replace(&mut state.clock, clock);
        drop(state);
        drop(old);
    }

    /// Returns how long it takes until the next command takes effect.
    #[cfg(feature = "cpal")]
    pub(crate) fn next_command(&self) -> Option<std::time::Duration> {
        let state = self.lock();
        let deadline = state.machine.deadline()?;
        let frames = deadline.get().saturating_sub(state.rendered.get());
        let rate = state.machine.transport().sample_rate().get();
        std::time::Duration::try_from_secs_f64(frames as f64 / rate).ok()
    }

    /// Sets how far a node may be ahead of what is heard.
    pub(crate) fn set_latency(&self, latency: Samples) {
        self.lock().latency = latency;
    }

    /// Says that a graph with `latency` may run soon, beside the one that runs now.
    pub(crate) fn raise_latency(&self, latency: Samples) {
        let mut state = self.lock();
        state.latency = state.latency.max(latency);
    }

    /// Says that the frames before `rendered` are heard, and those before `rendered_soon` are
    /// about to be. Ends the commands that took effect.
    pub(crate) fn advance(&self, rendered: Frame, rendered_soon: Frame) {
        let ended = self.lock().advance(rendered, rendered_soon);
        // A change that ends can run code of the app, which may call the session.
        for (change, result) in ended {
            change.finish(Ok(result));
        }
    }

    /// Says that no sound card plays, and that the frames before `rendered` were heard. Ends every
    /// command. Those for later frames take effect all the same when a card plays.
    #[cfg(feature = "cpal")]
    pub(crate) fn end_unheard(&self, rendered: Frame) {
        let mut state = self.lock();
        let mut ended = state.advance(rendered, rendered);
        let reached = std::mem::take(&mut state.reached).into_iter();
        let waiting = std::mem::take(&mut state.changes).into_values();
        let unheard = reached.map(|(_, change)| change).chain(waiting);
        ended.extend(unheard.map(|change| (change, ChangeResult::NotHeard)));
        drop(state);
        for (change, result) in ended {
            change.finish(Ok(result));
        }
    }

    /// Says that a device has rendered the frames before `rendered`, and stopped.
    #[cfg(feature = "cpal")]
    pub(crate) fn set_rendered(&self, rendered: Frame) {
        let mut state = self.lock();
        state.rendered = rendered;
        state.rendered_soon = rendered;
    }

    /// Ends every command: nothing is rendered any more.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        let changes = (
            std::mem::take(&mut state.changes),
            std::mem::take(&mut state.reached),
        );
        drop(state);
        drop(changes);
    }
}
