//! A transport that follows another device's MIDI Clock or MIDI Time Code.

use std::fmt;
use std::sync::Arc;

use tutti_midi_connection::tutti_midi_os::{Error, Port, SavedPort};
use tutti_midi_connection::{
    ConnectionState as MidiState, InputConfig, InputConnection, OutputConfig, OutputConnection,
    Ports,
};
use tutti_sync_midi::tutti_sync::{AppTransport, Status};
use tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
use tutti_sync_midi::{FollowConfig as FollowerConfig, FollowerLosses};
use tutti_timeline::tutti_units::Losses;

use crate::transport::{SessionTransport, TransportControls, status_of_no_follow};

/// Which device a transport follows, and how, for [`TransportControls::follow`].
///
/// An app saves it as it is, with the feature `serde`.
///
/// # Examples
///
/// Following a tape machine, rolling on for as long as its time code is away, and asking it to
/// play when the app does:
///
/// ```no_run
/// use tutti_session::tutti_sync::Freewheel;
/// use tutti_session::tutti_sync_midi::tutti_universal_sysex::Recipient;
/// use tutti_session::tutti_sync_midi::tutti_universal_sysex::mtc::{Labels, Rate};
/// use tutti_session::tutti_ump::Group;
/// use tutti_session::{FollowConfig, MachineControl, MidiPorts};
///
/// # fn choose(ports: &MidiPorts) -> Result<(), Box<dyn std::error::Error>> {
/// let mut list = ports.list().into_iter();
/// let port = list.find(|port| port.direction.is_input() && port.name.contains("Tape"));
/// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
/// let mut config = FollowConfig::time_code(&port.ok_or("plug it in")?, start);
/// config.follow.settings.freewheel = Freewheel::Unlimited;
/// config.follow.control = Some(MachineControl::new(
///     Recipient::AllCall,
///     Group::MIN,
///     Rate::Fps25,
/// ));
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
    /// What the device sends, how it is followed, and whom the app's plays, stops and moves are
    /// sent to as MIDI Machine Control: see [`tutti_sync_midi::FollowConfig`].
    pub follow: FollowerConfig,
    /// The port on which the device is sent MIDI Machine Control, if
    /// [`follow.control`](tutti_sync_midi::FollowConfig::control) says to whom.
    ///
    /// `None` is the output of the same identity as [`port`](Self::port), or else the one output of
    /// its name, which is how it is found where the input and the output of a device share no
    /// identity. So with two devices of one name, choose the output here. If there is none, or
    /// there are several of that name, nothing is sent: the connection says
    /// [`Missing`](crate::MidiOutputEvent::Missing), in
    /// [`Event::ControlledDevice`](crate::Event::ControlledDevice), and
    /// [`FollowedDevice::control_state`] is lost until such a port comes.
    #[cfg_attr(feature = "serde", serde(default))]
    pub control_output: Option<OutputConfig>,
}

impl FollowConfig {
    /// Creates the configuration to follow the MIDI Clock of a port, with
    /// [`MIDI_CLOCK_FOLLOW`](tutti_sync_midi::MIDI_CLOCK_FOLLOW).
    ///
    /// [`TransportControls::follow`] has an example.
    #[must_use]
    pub fn midi_clock(port: impl Into<SavedPort>) -> Self {
        Self::new(port.into(), FollowerConfig::midi_clock())
    }

    /// Creates the configuration to follow the MIDI Time Code of a port, with
    /// [`TIME_CODE_FOLLOW`](tutti_sync_midi::TIME_CODE_FOLLOW). `start` is the time code at
    /// beat 0.
    ///
    /// The [type's example](Self#examples) uses it.
    #[must_use]
    pub fn time_code(port: impl Into<SavedPort>, start: Labels) -> Self {
        Self::new(port.into(), FollowerConfig::time_code(start))
    }

    fn new(port: SavedPort, follow: FollowerConfig) -> Self {
        Self {
            port,
            accepts_same_name: false,
            follow,
            control_output: None,
        }
    }

    /// Returns the output to connect, if the device is to be sent anything.
    fn output(&self) -> Option<OutputConfig> {
        self.follow.control?;
        let same = || {
            let mut output = OutputConfig::port(self.port.clone());
            output.accepts_same_name = true;
            output
        };
        Some(self.control_output.clone().unwrap_or_else(same))
    }
}

impl TransportControls {
    /// Follows another device: the transport plays, stops and moves with it, at its tempo or speed.
    ///
    /// It goes on until the [`FollowedDevice`] is dropped. The newest `follow` of a session wins:
    /// the handle of an earlier one says
    /// [`Following::Disarmed`](tutti_sync_midi::tutti_sync::Following::Disarmed) from then on.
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
    /// If [`follow.control`](tutti_sync_midi::FollowConfig::control) says to whom, the device is
    /// also asked to do what the app's [`play`](Self::play), [`stop`](Self::stop) and
    /// [`seek`](Self::seek) say, by MIDI Machine Control, or by a Song Position Pointer for a
    /// move with MIDI Clock. See [`tutti_sync_midi::DeviceFollower`]. The session sends it on
    /// [`control_output`](FollowConfig::control_output) from the driver. Under
    /// [`start`](crate::SessionBuilder::start) and [`Driver::run`](crate::Driver::run) a command
    /// wakes it; with a loop of the app that calls [`Driver::poll`](crate::Driver::poll), it goes
    /// at the next call, as in a web page, where the call comes from a timer. A message that a full
    /// port refuses is tried again while the device is followed. Once the following has ended it is
    /// dropped, so that the device does not start long after. One for a port that is still being
    /// opened waits for it while the device is followed, and one for a port that is not there is
    /// dropped. What is dropped is counted in [`follower_losses`](FollowedDevice::follower_losses).
    /// What is still to be sent when another `follow` takes this one's place is tried once.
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
        let mut device = FollowedDevice {
            transport,
            id: None,
            connection: None,
            control: None,
            losses_before: FollowerLosses::default(),
        };
        if !device.transport.can_follow() {
            return device;
        }
        device.control = config.output().map(|output| {
            let receiver = Arc::clone(&device.transport);
            let on_event = move |event| receiver.controlled_event(event);
            Arc::new(ports.connect_output(output, on_event))
        });
        let started = device
            .transport
            .start_following(config.follow, device.control.clone());
        if let Some(started) = started {
            device.id = Some(started.id);
            device.losses_before = started.losses_before;
        } else {
            device.control = None;
        }
        // Made after the id, so that a panic of `connect_input` stops following.
        device.connection = device.id.map(|id| {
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
/// [`Event::FollowedDevice`](crate::Event::FollowedDevice) tells what happens to its connection,
/// and [`Event::ControlledDevice`](crate::Event::ControlledDevice) to the one for commands. A tempo
/// map or loop that could not be given back comes as
/// [`Event::RestoreRefused`](crate::Event::RestoreRefused).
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
    /// The output to the device, which the session holds too for as long as it sends.
    control: Option<Arc<OutputConnection>>,
    /// What the followers of the session had lost at this `follow`.
    losses_before: FollowerLosses,
}

impl FollowedDevice {
    /// Closes the port of the device, and the one for commands, and opens them again, also one
    /// that did not open before. Call it when the user asks to try again.
    ///
    /// The call does not wait. As the port closes, the device is lost, and it is followed again
    /// once it starts, as after it was unplugged.
    pub fn reopen(&self) {
        if let Some(connection) = self.connection() {
            connection.reopen();
        }
        if let Some(control) = self.control() {
            control.reopen();
        }
    }

    /// Returns where the transport is with the device.
    ///
    /// It is [`Following::Disarmed`](tutti_sync_midi::tutti_sync::Following::Disarmed) after a
    /// stop, after another `follow`, and in a session that follows nothing.
    ///
    /// [`FollowedDevice`] has an example.
    #[must_use]
    pub fn status(&self) -> Status {
        let status = self.id.and_then(|id| self.transport.follower_status(id));
        status.unwrap_or_else(status_of_no_follow)
    }

    /// Returns the tempo map and loop of the app, with what it gave while following: what comes
    /// back when the following ends, and what an app saves meanwhile. [`tempo`] and
    /// [`loop_region`] of the transport are those of the device then.
    ///
    /// It is `None` after another `follow`, and in a session that follows nothing: what the
    /// transport says is then the app's, or the newer handle has it.
    ///
    /// [`tempo`]: TransportControls::tempo
    /// [`loop_region`]: TransportControls::loop_region
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
    /// use tutti_session::{FollowedDevice, TransportControls};
    ///
    /// fn tempo_to_save(device: &FollowedDevice, transport: &TransportControls) -> TempoMap {
    ///     let app = device.app_transport();
    ///     app.map_or_else(|| transport.tempo(), |app| app.tempo_map)
    /// }
    /// ```
    #[must_use]
    pub fn app_transport(&self) -> Option<AppTransport> {
        self.transport.follower_app_transport(self.id?)
    }

    /// Returns what was lost in following since this `follow`: the commands that the
    /// transport's queue had no room for, and the messages for the device that were dropped, such
    /// as a move to a beat that MIDI Clock cannot state. It only grows.
    ///
    /// The session counts them for all its `follow`s together, so after a newer one this handle
    /// goes on counting, what the newer one loses too.
    ///
    /// [`losses`](Self::losses) counts what the input lost.
    #[must_use]
    pub fn follower_losses(&self) -> FollowerLosses {
        let losses = self
            .id
            .map(|_| self.transport.follower_losses_since(self.losses_before));
        losses.unwrap_or_default()
    }

    /// Returns the port on which the device is sent commands, or `None` while it is not there or
    /// [`follow.control`](tutti_sync_midi::FollowConfig::control) says to send none.
    #[must_use]
    pub fn open_control_port(&self) -> Option<Port> {
        self.control()?.open_port()
    }

    /// Returns the ports for commands that could not be opened, and why. They are tried again.
    #[must_use]
    pub fn control_ports_not_opened(&self) -> Vec<(Port, Error)> {
        let ports = self.control().map(OutputConnection::ports_not_opened);
        ports.unwrap_or_default()
    }

    /// Returns where the connection for commands is, as [`state`](Self::state) does for the
    /// input. It is `None` if the device is sent none.
    #[must_use]
    pub fn control_state(&self) -> Option<MidiState> {
        let state = self.control.as_ref()?.state();
        let is_over = self.transport.is_closed() && !matches!(state, MidiState::Ended(_));
        (!is_over).then_some(state)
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
    /// If `MidiPorts::open` then fails with
    /// [`ServiceExited`](crate::tutti_midi_connection::tutti_midi_os::Unavailable::ServiceExited),
    /// the program has to be started again. macOS gives it when it stops its MIDI service just as
    /// the program connects.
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

    fn control(&self) -> Option<&OutputConnection> {
        let control = self.control.as_deref()?;
        (!self.transport.is_closed()).then_some(control)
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
