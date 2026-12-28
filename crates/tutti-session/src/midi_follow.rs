//! A transport that follows another device's MIDI Clock or MIDI Time Code.

use std::fmt;
use std::sync::Arc;

use tutti_midi_connection::tutti_midi_os::tutti_midi_time::Clock;
use tutti_midi_connection::tutti_midi_os::{Error, Port, SavedPort};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{
    ConnectionState as MidiState, InputConfig, InputConnection, InputEvent, Ports,
};
use tutti_sync_midi::tutti_sync::tutti_timeline::{Command, Transport};
use tutti_sync_midi::tutti_sync::{
    AppTransport, FollowSettings, Follower, Following, Heard, Intent, Status,
};
use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
use tutti_sync_midi::{MIDI_CLOCK_FOLLOW, PacketReader, TIME_CODE_FOLLOW};
use tutti_timeline::tutti_units::{Frame, Losses, Samples};

use crate::transport::{SessionTransport, TransportControls};

/// Which device a transport follows, and how, for [`TransportControls::follow`].
///
/// # Examples
///
/// ```no_run
/// use tutti_session::tutti_sync::Freewheel;
/// use tutti_session::{FollowConfig, MidiPorts};
///
/// # fn choose(ports: &MidiPorts) -> Result<(), Box<dyn std::error::Error>> {
/// let mut list = ports.list().into_iter();
/// let port = list.find(|port| port.direction.is_input() && port.name.contains("Drum"));
/// let mut config = FollowConfig::midi_clock(&port.ok_or("plug it in")?);
/// // Roll on for as long as the clock is away.
/// config.settings.freewheel = Freewheel::Unlimited;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct FollowConfig {
    /// The port that the device sends on.
    pub port: SavedPort,
    /// Whether a port of the saved name takes the place of the saved one while no port has its
    /// [identity](SavedPort::identity), as
    /// [`MidiInputConfig::accepts_same_name`](crate::MidiInputConfig::accepts_same_name) says. It
    /// is `false` unless it is set.
    #[cfg_attr(feature = "serde", serde(default))]
    pub accepts_same_name: bool,
    /// What the device sends.
    pub source: FollowSource,
    /// The delay of the input, and what a silent device means.
    pub settings: FollowSettings,
}

impl FollowConfig {
    /// Creates the configuration to follow the MIDI Clock of a port, with
    /// [`MIDI_CLOCK_FOLLOW`].
    ///
    /// [`TransportControls::follow`] has an example.
    #[must_use]
    pub fn midi_clock(port: impl Into<SavedPort>) -> Self {
        Self {
            port: port.into(),
            accepts_same_name: false,
            source: FollowSource::MidiClock,
            settings: MIDI_CLOCK_FOLLOW,
        }
    }

    /// Creates the configuration to follow the MIDI Time Code of a port, with
    /// [`TIME_CODE_FOLLOW`]. `start` is the time code at beat 0.
    ///
    /// # Examples
    ///
    /// A tape whose song starts at one hour:
    ///
    /// ```no_run
    /// use tutti_session::FollowConfig;
    /// use tutti_session::tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    /// # use tutti_session::tutti_midi_connection::tutti_midi_os::SavedPort;
    ///
    /// # fn choose(port: SavedPort) {
    /// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
    /// let config = FollowConfig::time_code(port, start);
    /// # }
    /// ```
    #[must_use]
    pub fn time_code(port: impl Into<SavedPort>, start: Labels) -> Self {
        Self {
            port: port.into(),
            accepts_same_name: false,
            source: FollowSource::TimeCode { start },
            settings: TIME_CODE_FOLLOW,
        }
    }
}

/// What the device that a transport follows sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum FollowSource {
    /// MIDI Clock, with Start, Stop, Continue and Song Position Pointer. It states beats.
    MidiClock,
    /// MIDI Time Code: Quarter Frames, Full Messages, and the NAK that says the time code stopped.
    /// It states a time.
    TimeCode {
        /// The time code at beat 0.
        start: Labels,
    },
}

impl TransportControls {
    /// Follows another device: the transport plays, stops and moves with it, at its tempo or speed.
    ///
    /// It goes on until the [`FollowedDevice`] is dropped. The newest `follow` of a session wins:
    /// the handle of an earlier one says [`Following::Disarmed`] from then on.
    ///
    /// Meanwhile the device decides. [`play`](Self::play), [`seek`](Self::seek) and
    /// [`set_loop`](Self::set_loop) end as
    /// [`ChangeResult::LeftToDevice`](crate::ChangeResult::LeftToDevice). So does
    /// [`set_tempo`](Self::set_tempo) with MIDI Clock. A play arms again after a stop: the song
    /// starts when the device next does, or at once if it is playing.
    ///
    /// The newest tempo and loop that the app gave are kept, and come back when the following
    /// ends. They come back at once, also one that still waited for its beat. A play, seek, tempo
    /// or loop that waits at the `follow` ends as `LeftToDevice`.
    ///
    /// With MIDI Time Code, a tempo map says which beat a time of the device is. So
    /// [`set_tempo`](Self::set_tempo) is heard. It takes effect at the next block whatever its
    /// [`At`], and ends as it does without following, such as
    /// [`ChangeResult::Applied`](crate::ChangeResult::Applied). The song moves to the beat that the
    /// new map has at the time of the device, unless the app has stopped it. While the time code
    /// runs, the map plays at the speed of the device.
    ///
    /// What has been played keeps its tempo while the device sets one.
    /// [`Follower`](tutti_sync_midi::tutti_sync::Follower) says how far that goes.
    ///
    /// [`stop`](Self::stop) always works, at the next block whatever its [`At`]. No start of the
    /// device is followed until the next play. [`set_meter`](Self::set_meter) does what it always
    /// does.
    ///
    /// When the following ends, what the follower has waiting to start, stop or move the song
    /// still happens. So an app that drops the handle as soon as the device stops gets the stop.
    /// A play, stop or seek of the app for the next block, or for a frame that is no later, takes
    /// back what would undo it.
    ///
    /// Of a port's 16 groups one is followed, as
    /// [`PacketReader`](tutti_sync_midi::PacketReader) says. A port that closes has lost the
    /// device.
    ///
    /// A session follows only while a sound card plays. An [offline](crate::Offline) or closed one
    /// follows nothing, and its handle has no port.
    ///
    /// If the app also calls `connect_input` or `connect_output` on these `ports` itself, its
    /// function must not use the session or the handle: they can wait for that function to return.
    ///
    /// # Examples
    ///
    /// Following the clock of a drum machine:
    ///
    /// ```no_run
    /// use tutti_session::{FollowConfig, MidiPorts, Session};
    ///
    /// # fn start(session: &Session, ports: &MidiPorts) -> Result<(), Box<dyn std::error::Error>> {
    /// let mut list = ports.list().into_iter();
    /// // An app lets the user choose, and saves the port.
    /// let port = list.find(|port| port.direction.is_input() && port.name.contains("Drum"));
    /// let config = FollowConfig::midi_clock(&port.ok_or("plug it in")?);
    /// let device = session.transport().follow(ports, config);
    /// println!("{:?}", device.status().following);
    /// // Later the app decides the tempo again.
    /// drop(device);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The device decides a play:
    ///
    /// ```no_run
    /// use tutti_session::tutti_timeline::At;
    /// use tutti_session::{ChangeResult, FollowConfig, MidiPorts, Session};
    ///
    /// # fn play(session: &Session, ports: &MidiPorts, config: FollowConfig)
    /// # -> Result<(), Box<dyn std::error::Error>> {
    /// let _device = session.transport().follow(ports, config);
    /// let play = session.transport().play(At::NextBlock)?;
    /// // The song starts when the device does.
    /// assert_eq!(play.wait()?, ChangeResult::LeftToDevice);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`At`]: tutti_timeline::At
    pub fn follow(&self, ports: &Ports, config: FollowConfig) -> FollowedDevice {
        let transport = Arc::clone(self.session_transport());
        let follower = DeviceFollower::new(config.source, config.settings);
        let id = transport.start_following(follower);
        // Made first, so that a panic of `connect_input` stops following.
        let mut device = FollowedDevice {
            transport,
            id,
            connection: None,
        };
        device.connection = id.map(|id| {
            let receiver = Arc::clone(&device.transport);
            let mut input = InputConfig::port(config.port);
            input.accepts_same_name = config.accepts_same_name;
            ports.connect_input(input, move |event| receiver.follow_input(id, event))
        });
        device
    }
}

/// A device that the transport follows, from [`TransportControls::follow`].
///
/// Dropping it ends the following, and gives the app's tempo and loop back. The song goes on or
/// stays stopped, as it is. If so many commands wait that there is no room for more, they come back
/// once there is.
///
/// [`Event::FollowedDevice`](crate::Event::FollowedDevice) tells what happens to its connection.
///
/// Once the session is closed, the handle has no port, no refused port and no state.
///
/// # Examples
///
/// What a settings window shows about the device:
///
/// ```no_run
/// use tutti_session::tutti_sync::Following;
/// use tutti_session::{FollowedDevice, MidiConnectionState};
///
/// fn show(device: &FollowedDevice) {
///     if let Some(MidiConnectionState::Ended(error)) = device.state() {
///         println!("MIDI failed: {error}");
///     } else if let Some((port, error)) = device.ports_not_opened().first() {
///         println!("{} cannot be opened: {error}", port.name);
///     } else if let Some(port) = device.open_port() {
///         let is_rolling = device.status().following == Following::Rolling;
///         println!("{}, rolling: {is_rolling}", port.name);
///     } else {
///         println!("plug it in");
///     }
/// }
/// ```
#[must_use = "dropping it ends the following"]
pub struct FollowedDevice {
    transport: Arc<SessionTransport>,
    /// `None` if the session follows nothing.
    id: Option<u64>,
    connection: Option<InputConnection>,
}

impl FollowedDevice {
    /// Returns where the transport is with the device.
    ///
    /// It is [`Following::Disarmed`] after a stop, after another `follow`, and in a session that
    /// follows nothing.
    ///
    /// [`FollowedDevice`] has an example.
    #[must_use]
    pub fn status(&self) -> Status {
        let status = self.id.and_then(|id| self.transport.follower_status(id));
        status.unwrap_or(Status {
            following: Following::Disarmed,
            error: None,
            tempo: None,
            speed: None,
            slips: 0,
        })
    }

    /// Returns the port that is listened to, or `None` while it is not there.
    ///
    /// [`FollowedDevice`] has an example.
    #[must_use]
    pub fn open_port(&self) -> Option<Port> {
        self.connection()?.open_ports().into_iter().next()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    /// They are tried again.
    ///
    /// [`FollowedDevice`] has an example.
    #[must_use]
    pub fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        let ports = self.connection().map(InputConnection::ports_not_opened);
        ports.unwrap_or_default()
    }

    /// Returns where the connection to the device is: `None` if there is none, as in a session
    /// that follows nothing, or once the session is closed. Why one ended stays to be read.
    ///
    /// After the MIDI system has failed, open new [`MidiPorts`](crate::MidiPorts) and follow with
    /// them.
    ///
    /// [`FollowedDevice`] has an example.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        let state = self.connection.as_ref()?.state();
        let is_over = self.transport.is_closed() && !matches!(state, MidiState::Ended(_));
        (!is_over).then_some(state)
    }

    /// Returns how many messages of the device were lost. It only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let losses = self.connection.as_ref().map(InputConnection::losses);
        losses.unwrap_or_default()
    }

    /// Returns the connection, unless the session is closed and hears nothing from it.
    fn connection(&self) -> Option<&InputConnection> {
        let connection = self.connection.as_ref()?;
        (!self.transport.is_closed()).then_some(connection)
    }
}

impl Drop for FollowedDevice {
    fn drop(&mut self) {
        // The connection is dropped after this, without the lock of the transport: dropping it
        // waits for its function, which takes that lock.
        if let Some(id) = self.id {
            self.transport.stop_following(id);
        }
    }
}

impl fmt::Debug for FollowedDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FollowedDevice")
            .field("status", &self.status())
            .field("open_port", &self.open_port())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// Reads what the device sends, and works out what the transport has to do.
pub(crate) struct DeviceFollower {
    follower: Follower,
    reader: PacketReader,
    /// The time of the messages and of the follower.
    clock: Clock,
    has_time_code: bool,
}

impl DeviceFollower {
    fn new(source: FollowSource, settings: FollowSettings) -> Self {
        let (reader, has_time_code) = match source {
            FollowSource::MidiClock => (PacketReader::midi_clock(), false),
            FollowSource::TimeCode { start } => (PacketReader::time_code(start), true),
        };
        Self {
            follower: Follower::new(settings),
            reader,
            clock: Clock::new(),
            has_time_code,
        }
    }

    /// Tells the follower the app's tempo map and loop, which the transport may not have yet.
    pub(crate) fn with_app(mut self, app: AppTransport) -> Self {
        self.follower = self.follower.with_app(app);
        self
    }

    /// Takes what happened on the port. Returns whether the device said something, so that a
    /// step is due.
    ///
    /// The connection is to one port: of two equal devices it opens one at a time.
    pub(crate) fn receive(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::Received { packet, at, .. } => {
                let at = self.clock.to_instant(at);
                let events = self.reader.receive(packet, at);
                let has_events = !events.is_empty();
                events
                    .into_iter()
                    .for_each(|event| self.follower.source(event));
                has_events
            }
            InputEvent::Closed { .. } => {
                let now = self.clock.now();
                let lost = self.reader.on_close(now);
                let is_lost = lost.is_some();
                lost.into_iter()
                    .for_each(|event| self.follower.source(event));
                is_lost
            }
            _ => false,
        }
    }

    /// Takes a silence that has lasted too long by `now`.
    pub(crate) fn check_silence(&mut self, now: Instant) {
        let now = self.clock.to_instant(now);
        if let Some(event) = self.reader.on_timeout(now) {
            self.follower.source(event);
        }
    }

    /// Returns the commands for the transport, when `frame` is heard at `now`. See
    /// [`Follower::step`].
    pub(crate) fn step(
        &mut self,
        transport: &Transport,
        frame: Frame,
        now: Instant,
        next_block: Frame,
        latency: Samples,
    ) -> impl IntoIterator<Item = Command> + use<> {
        let at = self.clock.to_instant(now);
        let heard = Heard { frame, at };
        self.follower.step(transport, heard, next_block, latency)
    }

    /// Takes what the app wants. See [`Follower::intent`].
    pub(crate) fn intent(&mut self, intent: Intent, transport: &Transport, next_block: Frame) {
        // A stop is the only one that answers commands, and the session gives the app's own.
        self.follower.intent(intent, transport, next_block);
    }

    /// Returns the app's tempo map and loop, with the edits made while following.
    pub(crate) fn app(&self) -> Option<&AppTransport> {
        self.follower.app()
    }

    pub(crate) fn status(&self) -> Status {
        self.follower.status()
    }

    /// Returns whether the device sends time code, which says a time, and not a clock, which says
    /// beats.
    pub(crate) fn has_time_code(&self) -> bool {
        self.has_time_code
    }
}
