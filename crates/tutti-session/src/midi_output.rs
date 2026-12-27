//! MIDI devices, such as synthesizers, as nodes.

use std::fmt;
use std::pin::pin;
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, Weak};
use std::task::{Context, Wake, Waker};
use std::thread;

use tutti_graph::RenderMode;
use tutti_midi_connection::tutti_midi_os::{Error, Port};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{OutputConfig, OutputConnection, OutputEvent, Ports};
use tutti_nodes_clip::ClipError;
use tutti_nodes_tap::{EventTap, EventTapReader, Pull};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_rt_notify::{Listener, Notifiers, Tick};
use tutti_timeline::tutti_units::Losses;
use tutti_ump::midi1::system::{self, RealTime};
use tutti_ump::sender::Record;
use tutti_ump::{Message, Ump};

use crate::key::{Key, NodeId};
use crate::midi_connection::NodeConnection;
use crate::patch::{BuiltNode, NodeContext, Patch, PlannedNode, RunningNode};
use crate::transport::SessionTransport;

/// How many messages can wait to be sent. They wait only until the thread wakes up.
const CAPACITY: usize = 1024;

/// How many notes can be down on the device.
const MAX_NOTES: usize = 128;

/// Makes a patch with one node that sends notes to a MIDI device, such as a synthesizer.
///
/// It has one event input. [Wire](crate::wire) to it what plays the notes. `config` names the
/// device, and `ports` are the MIDI ports of the computer: open them once in a program, and use
/// them for all its nodes and sessions.
///
/// Each message is sent at the time at which the speakers play what belongs to it, so the device
/// is on the beat of the song. The device itself may need some milliseconds until it sounds.
///
/// The session keeps the connection while the node is in the patch. If the device is unplugged, it
/// is found again when it is back, and the notes that were down are let go then. They are also let
/// go when the node is taken out, and when the sound card is gone. No more than 128 notes can sound
/// at once: the ones after them are not sent, and count as [lost](MidiOutputControls::losses).
///
/// An [offline](crate::SessionBuilder::offline) session sends nothing.
///
/// If the app also calls `connect_output` or `connect_input` on these `ports` itself, its function
/// must not use the session or the controls of this node: they can wait for that function to
/// return.
///
/// # Examples
///
/// Playing a synthesizer that is plugged in, with all keyboards:
///
/// ```no_run
/// use tutti_session::{
///     Key, MidiInputConfig, MidiInputControls, MidiOutputConfig, MidiOutputControls, MidiPorts,
///     Session, midi_input, midi_output, wire,
/// };
///
/// const KEYBOARD: Key<MidiInputControls> = Key::new(1);
/// const SYNTH: Key<MidiOutputControls> = Key::new(2);
///
/// # fn start(session: &Session, ports: &MidiPorts) -> Result<(), Box<dyn std::error::Error>> {
/// let mut list = ports.list().into_iter();
/// // An app lets the user choose, and saves the identity.
/// let port = list.find(|port| port.direction.is_output() && port.name.contains("Synth"));
/// let config = MidiOutputConfig::port(port.ok_or("plug it in")?.identity);
/// session.patch((
///     midi_input(KEYBOARD, ports, MidiInputConfig::default()),
///     midi_output(SYNTH, ports, config),
///     wire(KEYBOARD, SYNTH),
/// ))?;
/// # Ok(())
/// # }
/// ```
///
/// Sending MIDI Clock, Start and Stop, so that a drum machine plays with the song:
///
/// ```
/// use tutti_nodes_midi::{ClockOut, ClockOutReadings};
/// use tutti_session::{
///     Key, MidiOutputConfig, MidiOutputControls, MidiPorts, Session, Uncompared, midi_output,
///     node, wire,
/// };
///
/// const CLOCK: Key<ClockOutReadings> = Key::new(1);
/// const DRUMS: Key<MidiOutputControls> = Key::new(2);
///
/// # fn start(session: &Session, ports: &MidiPorts, config: MidiOutputConfig)
/// #     -> Result<(), Box<dyn std::error::Error>> {
/// let transport = session.transport().source();
/// session.patch((
///     node(CLOCK, Uncompared(transport), |source| ClockOut::new(source.0.clone())),
///     midi_output(DRUMS, ports, config),
///     wire(CLOCK, DRUMS),
/// ))?;
/// # Ok(())
/// # }
/// ```
pub fn midi_output<Id: NodeId>(
    key: Key<MidiOutputControls, Id>,
    ports: &Ports,
    config: OutputConfig,
) -> Patch<Id> {
    let settings = MidiOutputSettings {
        config,
        ports: ports.clone(),
        sending: Mutex::new(None),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

/// It lives as long as the node, and ends the sending.
struct MidiOutputSettings {
    config: OutputConfig,
    ports: Ports,
    /// Empty until the node is made.
    sending: Mutex<Option<Sending>>,
}

/// What a node needs to send, besides its place in the graph.
struct Sending {
    sender: Arc<Mutex<MessageSender>>,
    connection: NodeConnection<OutputConnection>,
    /// Its drop ends the thread.
    _notifiers: Notifiers,
}

impl PartialEq for MidiOutputSettings {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

impl Drop for MidiOutputSettings {
    fn drop(&mut self) {
        let Some(sending) = self.sending.lock().take() else {
            return;
        };
        let mut sender = sending.sender.lock();
        sender.send_waiting();
        sender.release_all();
        let mut connections = [sending.connection.remove(), None];
        if sender.can_release_later {
            let transport = Arc::clone(&sender.transport);
            drop(sender);
            transport.midi_outputs().release_later(sending.sender);
        } else {
            connections[1] = sender.disconnect();
            drop(sender);
        }
        // The drop of the last one waits for a function that runs, so no lock is held.
        drop(connections);
    }
}

fn plan_node<Id>(
    settings: &MidiOutputSettings,
    _: Option<RunningNode<'_>>,
    context: &NodeContext<Id>,
) -> Result<PlannedNode, ClipError> {
    let (tap, reader) = EventTap::<f32>::new(CAPACITY);
    let connection = NodeConnection::new();
    if context.config.mode() == RenderMode::Offline {
        let controls = MidiOutputControls {
            connection,
            sender: None,
        };
        return Ok(PlannedNode::New(BuiltNode::new(tap, controls)));
    }
    let sender = Arc::new(Mutex::new(MessageSender {
        reader,
        transport: Arc::clone(&context.transport),
        connection: None,
        last_time: None,
        notes: Record::new(MAX_NOTES),
        must_release: false,
        can_release_later: false,
        lost: Losses::default(),
        known_reader_losses: Losses::default(),
        thread_error: None,
    }));
    let controls = MidiOutputControls {
        connection: connection.clone(),
        sender: Some(Arc::clone(&sender)),
    };
    let (notifiers, tick) = Notifiers::new();
    let (notifier, listener) = notifiers.notifier();
    *settings.sending.lock() = Some(Sending {
        sender: Arc::clone(&sender),
        connection: connection.clone(),
        _notifiers: notifiers,
    });
    let (ports, config) = (settings.ports.clone(), settings.config.clone());
    let transport = Arc::clone(&context.transport);
    let built = BuiltNode::new(tap.with_notify(notifier), controls);
    Ok(PlannedNode::New(built.when_accepted(move || {
        let sender_to_release = Arc::downgrade(&sender);
        let new_connection = ports.connect_output(config, move |event| {
            if let (OutputEvent::Opened(_), Some(sender)) = (event, sender_to_release.upgrade()) {
                // What was down when it was unplugged may still sound.
                sender.lock().release_all();
            }
        });
        let new_connection = Arc::new(new_connection);
        {
            let mut sender = sender.lock();
            if connection.set(&new_connection) {
                sender.connection = Some(Arc::clone(&new_connection));
            }
        }
        transport.midi_outputs().add(&sender);
        start_thread(tick, listener, &sender);
    })))
}

/// Starts the thread that sends what the node takes.
fn start_thread(tick: Option<Tick>, listener: Listener, sender: &Arc<Mutex<MessageSender>>) {
    let sending_task = Arc::new(SendingTask {
        listener: Mutex::new(listener),
        sender: Arc::downgrade(sender),
    });
    let Some(tick) = tick else {
        return;
    };
    let thread = thread::Builder::new().name("tutti-midi-output".to_owned());
    match thread.spawn(move || tick.run()) {
        Ok(_) => sending_task.wake(),
        Err(error) => sender.lock().thread_error = Some(Error::Thread(Arc::new(error))),
    }
}

/// Sends what the node has taken whenever the thread wakes it.
struct SendingTask {
    listener: Mutex<Listener>,
    sender: Weak<Mutex<MessageSender>>,
}

impl Wake for SendingTask {
    fn wake(self: Arc<Self>) {
        let waker = Waker::from(Arc::clone(&self));
        let mut listener = self.listener.lock();
        while pin!(listener.notified())
            .poll(&mut Context::from_waker(&waker))
            .is_ready()
        {
            let Some(sender) = self.sender.upgrade() else {
                return;
            };
            sender.lock().send_waiting();
        }
    }
}

/// The controls of a [`midi_output`]. It has no parameters, and says how the device is.
#[derive(Clone)]
pub struct MidiOutputControls {
    connection: NodeConnection<OutputConnection>,
    /// Empty in an offline session.
    sender: Option<Arc<Mutex<MessageSender>>>,
}

impl MidiOutputControls {
    /// Returns the port that the node sends to, or `None` while it is not there.
    #[must_use]
    pub fn open_port(&self) -> Option<Port> {
        self.connection.get()?.open_port()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    ///
    /// There is more than one only for equal devices. They are tried again.
    #[must_use]
    pub fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        let ports = self
            .connection
            .get()
            .map(|connection| connection.ports_not_opened());
        ports.unwrap_or_default()
    }

    /// Returns why nothing can be sent any more, or `None` while the MIDI system works.
    ///
    /// After a failure, open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        let connection = self.connection.get();
        let error = connection.and_then(|connection| connection.error());
        error.or_else(|| self.sender.as_ref()?.lock().thread_error.clone())
    }

    /// Returns how many messages were not sent, because too many came or the device was not there.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let Some(sender) = &self.sender else {
            return Losses::default();
        };
        let sender = sender.lock();
        let connection = sender.connection.as_ref();
        let unsent = connection.map_or(Losses::default(), |connection| connection.losses());
        sender.reader.losses() + sender.lost + unsent
    }
}

impl Controls for MidiOutputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for MidiOutputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MidiOutputControls")
            .field("open_port", &self.open_port())
            .field("error", &self.error())
            .finish_non_exhaustive()
    }
}

/// The nodes of a session that send to MIDI devices.
#[derive(Default)]
pub(crate) struct MidiOutputs(Mutex<MidiOutputList>);

#[derive(Default)]
struct MidiOutputList {
    senders: Vec<Weak<Mutex<MessageSender>>>,
    /// Those of removed nodes whose device could not take the ends of the notes yet.
    removed: Vec<Arc<Mutex<MessageSender>>>,
    /// Whether the driver is gone, so that nothing is tried again.
    is_closed: bool,
}

impl MidiOutputs {
    fn add(&self, sender: &Arc<Mutex<MessageSender>>) {
        let mut list = self.0.lock();
        list.senders.retain(|sender| sender.strong_count() > 0);
        list.senders.push(Arc::downgrade(sender));
    }

    /// Keeps the sender of a removed node until its notes have ended.
    fn release_later(&self, sender: Arc<Mutex<MessageSender>>) {
        let mut list = self.0.lock();
        if !list.is_closed {
            list.removed.push(sender);
            return;
        }
        drop(list);
        let connection = sender.lock().disconnect();
        drop(connection);
    }

    fn senders(&self) -> Vec<Arc<Mutex<MessageSender>>> {
        let list = self.0.lock();
        list.senders.iter().filter_map(Weak::upgrade).collect()
    }

    /// Lets all notes go, because nothing is rendered that could end them.
    pub(crate) fn release_all(&self) {
        for sender in self.senders() {
            let mut sender = sender.lock();
            sender.send_waiting();
            sender.release_all();
        }
    }

    /// Tries again to end the notes that a device could not take the ends of.
    pub(crate) fn retry_releases(&self) {
        for sender in self.senders() {
            // One that is sending is looked at the next time, so that the driver does not wait.
            if let Some(mut sender) = sender.try_lock()
                && sender.must_release
            {
                sender.release_all();
            }
        }
        let removed = std::mem::take(&mut self.0.lock().removed);
        for sender in removed {
            let mut sender_guard = sender.lock();
            sender_guard.release_all();
            if sender_guard.can_release_later {
                drop(sender_guard);
                self.release_later(sender);
            } else {
                let connection = sender_guard.disconnect();
                drop(sender_guard);
                drop(connection);
            }
        }
    }

    /// Lets all notes go for the last time, because the driver is gone.
    pub(crate) fn close(&self) {
        self.0.lock().is_closed = true;
        self.release_all();
        self.retry_releases();
    }
}

/// Sends what the node takes from the graph.
struct MessageSender {
    reader: EventTapReader,
    transport: Arc<SessionTransport>,
    /// Empty before the patch is accepted, and after the node is gone.
    connection: Option<Arc<OutputConnection>>,
    /// The time of the newest message.
    last_time: Option<Instant>,
    /// The notes and pedals that are down on the device.
    notes: Record,
    /// Whether the end of a note may not have been sent.
    must_release: bool,
    /// Whether the device is there, but could not take the ends of the notes.
    can_release_later: bool,
    lost: Losses,
    /// The losses of `reader` after which all notes were let go.
    known_reader_losses: Losses,
    thread_error: Option<Error>,
}

impl MessageSender {
    fn send_waiting(&mut self) {
        // One look for all, so that their distance is right.
        let status = self.transport.output_status();
        while let Pull::Ready(event) = self.reader.pull() {
            if self.must_release {
                self.release_all();
            }
            // Without a sound card nothing is heard, and nothing has to be on its beat.
            let heard = status
                .as_ref()
                .and_then(|status| status.heard_at(event.frame));
            let time = self.next_time(heard);
            let is_sent = self.notes.send(event.event, |packet| {
                send(self.connection.as_deref(), time, packet).is_ok()
            });
            if !is_sent {
                self.lost += Losses::lost(1);
                // It may be the end of a note, or lift a pedal. A System Reset ends every note
                // of its Group; a clock or another message of the system changes none.
                self.must_release |= event.event.decode().is_ok_and(|message| match message {
                    Message::Midi1ChannelVoice(..) | Message::Midi2ChannelVoice(..) => {
                        message.started_note().is_none()
                    }
                    Message::System(_, system::Message::RealTime(RealTime::Reset)) => true,
                    _ => false,
                });
            }
        }
        let reader_losses = self.reader.losses();
        if reader_losses != self.known_reader_losses {
            // The end of a note may be among them.
            self.known_reader_losses = reader_losses;
            self.release_all();
        }
    }

    /// Lets all notes and pedals go, after what was sent before.
    fn release_all(&mut self) {
        let time = self.next_time(None);
        let mut result = Ok(());
        self.notes.release(|packet| {
            if result.is_ok() {
                result = send(self.connection.as_deref(), time, packet);
            }
            result.is_ok()
        });
        self.must_release = result.is_err();
        self.can_release_later = matches!(result, Err(TrySendError::Full(())));
    }

    /// Takes the connection out, and keeps its losses.
    #[must_use]
    fn disconnect(&mut self) -> Option<Arc<OutputConnection>> {
        let connection = self.connection.take()?;
        self.lost += connection.losses();
        Some(connection)
    }

    /// Returns when to send a message that is heard at `heard`, or now without that. It is never
    /// before the one that came last.
    fn next_time(&mut self, heard: Option<Instant>) -> Instant {
        let time = heard.unwrap_or_else(Instant::now);
        let time = self.last_time.map_or(time, |last| last.max(time));
        self.last_time = Some(time);
        time
    }
}

fn send(
    connection: Option<&OutputConnection>,
    time: Instant,
    packet: Ump,
) -> Result<(), TrySendError<()>> {
    let connection = connection.ok_or(TrySendError::Disconnected(()))?;
    connection
        .send_at(time, &[packet])
        .map_err(|error| match error {
            TrySendError::Full(_) => TrySendError::Full(()),
            TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
        })
}
