//! A transport that follows another device's MIDI Clock or MIDI Time Code.

use std::fmt;
use std::sync::Arc;

use tutti_midi_connection::tutti_midi_os::{Error, OsPortIdentity, Port, PortId};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{InputConfig, InputConnection, InputEvent, Ports};
use tutti_sync_midi::tutti_midi1::system::{Common, Message as SystemMessage};
use tutti_sync_midi::tutti_sync::tutti_timeline::{Command, Transport};
use tutti_sync_midi::tutti_sync::{
    FollowSettings, Follower, Following, Heard, Intent, SourceEvent, Status,
};
use tutti_sync_midi::tutti_universal_sysex::mtc::{self, Labels};
use tutti_sync_midi::tutti_universal_sysex::sample_dump;
use tutti_sync_midi::tutti_universal_sysex::universal::{NonRealTime, RealTime};
use tutti_sync_midi::tutti_universal_sysex::{self as universal_sysex, Read, Universal};
use tutti_sync_midi::{ClockReader, MtcReader};
use tutti_timeline::tutti_units::{Frame, Samples};
use tutti_ump::assembler::Step;
use tutti_ump::sysex7::Assembler;
use tutti_ump::{Message, Ump};

use crate::transport::{SessionTransport, TransportControls};

/// The longest System Exclusive message that time code is read from: a Full Message has 8 bytes.
const MAX_SYSTEM_EXCLUSIVE: usize = 16;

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
/// let mut config = FollowConfig::midi_clock(port.ok_or("plug it in")?.identity);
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
    pub port: OsPortIdentity,
    /// What the device sends.
    pub source: FollowSource,
    /// The delay of the input, and what a silent device means.
    pub settings: FollowSettings,
}

impl FollowConfig {
    /// Creates the configuration to follow the MIDI Clock of a port, with
    /// [`FollowSettings::MIDI_CLOCK`].
    ///
    /// [`TransportControls::follow`] has an example.
    #[must_use]
    pub const fn midi_clock(port: OsPortIdentity) -> Self {
        Self {
            port,
            source: FollowSource::MidiClock,
            settings: FollowSettings::MIDI_CLOCK,
        }
    }

    /// Creates the configuration to follow the MIDI Time Code of a port, with
    /// [`FollowSettings::TIME_CODE`]. `start` is the time code at beat 0.
    ///
    /// # Examples
    ///
    /// A tape whose song starts at one hour:
    ///
    /// ```no_run
    /// use tutti_session::FollowConfig;
    /// use tutti_session::tutti_sync_midi::tutti_universal_sysex::mtc::Labels;
    /// # use tutti_session::tutti_midi_connection::tutti_midi_os::OsPortIdentity;
    ///
    /// # fn choose(port: OsPortIdentity) {
    /// let start = Labels { hours: 1, minutes: 0, seconds: 0, frames: 0 };
    /// let config = FollowConfig::time_code(port, start);
    /// # }
    /// ```
    #[must_use]
    pub const fn time_code(port: OsPortIdentity, start: Labels) -> Self {
        Self {
            port,
            source: FollowSource::TimeCode { start },
            settings: FollowSettings::TIME_CODE,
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
        #[cfg_attr(feature = "serde", serde(with = "LabelsFields"))]
        start: Labels,
    },
}

/// [`Labels`] has no serde of its own.
#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "Labels")]
struct LabelsFields {
    hours: u8,
    minutes: u8,
    seconds: u8,
    frames: u8,
}

impl TransportControls {
    /// Follows another device: the transport plays, stops and moves with it, at its tempo or speed.
    ///
    /// It goes on until the [`FollowedDevice`] is dropped. The newest `follow` of a session wins:
    /// the handle of an earlier one says [`Following::Disarmed`] from then on.
    ///
    /// Meanwhile the device decides. [`play`](Self::play), [`seek`](Self::seek) and
    /// [`set_loop`](Self::set_loop) end as
    /// [`ChangeResult::LeftToDevice`](crate::ChangeResult::LeftToDevice), and so does
    /// [`set_tempo`](Self::set_tempo) with MIDI Clock. The tempo and the loop are kept, and given
    /// back when the following ends. A play arms again after a stop: the song starts when the
    /// device next does, or at once if it is playing.
    ///
    /// With MIDI Time Code, a tempo map says which beat a time of the device is, so
    /// [`set_tempo`](Self::set_tempo) is heard. It takes effect at the next block whatever its
    /// [`At`], and ends as it does without following, such as
    /// [`ChangeResult::Applied`](crate::ChangeResult::Applied). The song moves to the beat that the
    /// new map has at the time of the device, unless the app has stopped it. While the time code
    /// runs, the map plays at the speed of the device.
    ///
    /// [`stop`](Self::stop) always works, at the next block whatever its [`At`], and no start of
    /// the device is followed until the next play. [`set_meter`](Self::set_meter) does what it
    /// always does.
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
    /// // An app lets the user choose, and saves the identity.
    /// let port = list.find(|port| port.direction.is_input() && port.name.contains("Drum"));
    /// let config = FollowConfig::midi_clock(port.ok_or("plug it in")?.identity);
    /// let device = session.transport().follow(ports, config);
    /// println!("{:?}", device.status().following);
    /// // Later the app decides the tempo again.
    /// drop(device);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`At`]: tutti_timeline::At
    pub fn follow(&self, ports: &Ports, config: FollowConfig) -> FollowedDevice {
        let transport = Arc::clone(self.session_transport());
        let follower = DeviceFollower::new(config.source, config.settings);
        let id = transport.start_following(follower);
        let connection = id.map(|id| {
            let receiver = Arc::clone(&transport);
            let config = InputConfig::port(config.port);
            ports.connect_input(config, move |event| receiver.follow_input(id, event))
        });
        FollowedDevice {
            transport,
            id,
            connection,
        }
    }
}

/// A device that the transport follows, from [`TransportControls::follow`].
///
/// Dropping it ends the following, and gives the app's tempo and loop back. The song goes on or
/// stays stopped, as it is.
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
    #[must_use]
    pub fn open_port(&self) -> Option<Port> {
        if self.transport.is_closed() {
            return None;
        }
        self.connection.as_ref()?.open_ports().into_iter().next()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    /// They are tried again.
    #[must_use]
    pub fn refused_ports(&self) -> Vec<(Port, Error)> {
        let ports = self
            .connection
            .as_ref()
            .map(|connection| connection.refused_ports());
        ports.unwrap_or_default()
    }

    /// Returns why the whole MIDI system failed, or `None` while it works.
    ///
    /// After a failure, open new [`MidiPorts`](crate::MidiPorts) and follow with them.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.connection.as_ref()?.error()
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
            .field("error", &self.error())
            .finish_non_exhaustive()
    }
}

/// Reads what the device sends, and works out what the transport has to do.
pub(crate) struct DeviceFollower {
    follower: Follower,
    reader: MessageReader,
    /// The messages and the follower count microseconds from here.
    origin: Instant,
    /// The first port that sent. Another one with the same identity is not mixed in.
    port: Option<PortId>,
}

enum MessageReader {
    Clock(Box<ClockReader>),
    TimeCode {
        reader: Box<MtcReader>,
        /// Joins the packets of a Full Message or a NAK.
        assembler: Box<Assembler<Box<[u8]>>>,
    },
}

impl DeviceFollower {
    fn new(source: FollowSource, settings: FollowSettings) -> Self {
        let reader = match source {
            FollowSource::MidiClock => MessageReader::Clock(Box::new(ClockReader::new())),
            FollowSource::TimeCode { start } => MessageReader::TimeCode {
                reader: Box::new(MtcReader::new(start)),
                assembler: Box::new(
                    Assembler::boxed(MAX_SYSTEM_EXCLUSIVE, 1)
                        .expect("one short message is a valid capacity"),
                ),
            },
        };
        Self {
            follower: Follower::new(settings),
            reader,
            origin: Instant::now(),
            port: None,
        }
    }

    /// Takes what happened on the port. Returns whether the device said something, so that a
    /// step is due.
    pub(crate) fn receive(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::Received {
                port, packet, at, ..
            } if *self.port.get_or_insert(port) == port => {
                let at = self.time(at);
                self.read(packet, at);
                true
            }
            InputEvent::Closed { port, .. } if self.port == Some(port.id) => {
                self.port = None;
                false
            }
            _ => false,
        }
    }

    fn read(&mut self, packet: Ump, at: tutti_ump::Instant) {
        let message = packet.decode();
        let follower = &mut self.follower;
        match &mut self.reader {
            MessageReader::Clock(reader) => {
                if let Ok(Message::System(_, message)) = message {
                    let events = reader.read(message, at);
                    events.into_iter().for_each(|event| follower.source(event));
                }
            }
            MessageReader::TimeCode { reader, assembler } => {
                let events = if let Ok(Message::System(_, message)) = message {
                    let SystemMessage::Common(Common::QuarterFrame(frame)) = message else {
                        return;
                    };
                    reader.quarter_frame(frame, at)
                } else {
                    let Step::Complete(payload) = assembler.push(packet) else {
                        return;
                    };
                    let Read::Universal(addressed) = universal_sysex::read(payload) else {
                        return;
                    };
                    match addressed.message {
                        Universal::RealTime(RealTime::MidiTimeCode(mtc::Message::FullMessage(
                            time,
                        ))) => reader.full_message(time, at),
                        Universal::NonRealTime(NonRealTime::SampleDump(
                            sample_dump::Message::Handshake(handshake),
                        )) => reader.handshake(handshake, at),
                        _ => return,
                    }
                };
                events.into_iter().for_each(|event| follower.source(event));
            }
        }
    }

    /// Takes a silence that has lasted too long by `now`.
    pub(crate) fn check_silence(&mut self, now: Instant) {
        let now = self.time(now);
        let event: Option<SourceEvent> = match &mut self.reader {
            MessageReader::Clock(reader) => reader.on_timeout(now),
            MessageReader::TimeCode { reader, .. } => reader.on_timeout(now),
        };
        if let Some(event) = event {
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
        let at = self.time(now);
        let heard = Heard { frame, at };
        self.follower.step(transport, heard, next_block, latency)
    }

    /// Takes what the app wants. See [`Follower::intent`].
    pub(crate) fn intent(&mut self, intent: Intent, transport: &Transport, next_block: Frame) {
        // A stop is the only one that answers commands, and the session gives the app's own.
        self.follower.intent(intent, transport, next_block);
    }

    /// Returns the commands that give the app its tempo and loop back.
    pub(crate) fn unfollow(self) -> impl IntoIterator<Item = Command> {
        self.follower.unfollow()
    }

    pub(crate) fn status(&self) -> Status {
        self.follower.status()
    }

    /// Returns whether the device sends time code, which says a time, and not a clock, which says
    /// beats.
    pub(crate) fn has_time_code(&self) -> bool {
        matches!(self.reader, MessageReader::TimeCode { .. })
    }

    fn time(&self, at: Instant) -> tutti_ump::Instant {
        let since = at.saturating_duration_since(self.origin).as_micros();
        tutti_ump::Instant::from_micros(u64::try_from(since).unwrap_or(u64::MAX))
    }
}
