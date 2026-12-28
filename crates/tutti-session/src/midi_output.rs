//! MIDI devices, such as synthesizers, as nodes.

use std::fmt;
use std::pin::pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Wake, Waker};
use std::thread;

use tutti_audio_device::OutputTiming;
use tutti_graph::RenderMode;
use tutti_midi_connection::tutti_midi_os::{Error, Port};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{ConnectionState as MidiState, OutputConfig, OutputConnection, Ports};
use tutti_nodes_tap::{EventTap, EventTapReader, Pull};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_rt_notify::{Listener, Notifiers, Tick};
use tutti_timeline::tutti_units::Losses;
use tutti_ump::midi1::channel_voice::Message as Midi1;
use tutti_ump::midi1::control_change::ControllerNumber;
use tutti_ump::midi1::system::{Message as System, RealTime};
use tutti_ump::midi2::ChannelVoice as Midi2;
use tutti_ump::{Message, Ump};

use crate::events::Event;
use crate::key::{Key, NodeId};
use crate::midi_connection::{NodeConnection, event_sender};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::transport::SessionTransport;

/// The pedals that keep a note sounding after its Note Off: the damper, the sostenuto and Hold 2.
const PEDALS: [ControllerNumber; 3] = [
    ControllerNumber::DAMPER_PEDAL,
    ControllerNumber::SOSTENUTO,
    ControllerNumber::HOLD_2,
];

/// How many messages can wait to be sent. They wait only until the thread wakes up.
const CAPACITY: usize = 1024;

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
/// go when the node is taken out, and when the sound card is gone. No more than 1024 notes can
/// sound at once: the ones after them are not sent, and count as
/// [lost](MidiOutputControls::losses).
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
        id: key.id().clone(),
        config,
        ports: ports.clone(),
        sending: Mutex::new(None),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

struct MidiOutputSettings<Id> {
    id: Id,
    config: OutputConfig,
    ports: Ports,
    /// What sends for the node. The settings of a node that is kept share it.
    sending: Mutex<Option<Arc<Sending>>>,
}

/// Sends what the node gets. It ends with the node.
struct Sending {
    sender: Arc<Mutex<MessageSender>>,
    connection: NodeConnection<OutputConnection>,
    /// Dropping them ends the thread.
    _notifiers: Notifiers,
}

impl<Id> PartialEq for MidiOutputSettings<Id> {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

impl Drop for Sending {
    /// The node is gone: sends what has arrived, and closes the connection.
    fn drop(&mut self) {
        let mut sender = self.sender.lock();
        sender.send_waiting();
        let connections = [self.connection.remove(), sender.disconnect()];
        drop(sender);
        // The drop of the last one ends the notes that are down, and waits for a function that
        // runs, so it comes after the lock.
        drop(connections);
    }
}

/// Keeps the running node for another config on the same ports, which only its connection has to
/// know.
fn plan_node<Id: NodeId>(
    settings: &MidiOutputSettings<Id>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode, PlanError> {
    let running =
        running.and_then(RunningNode::downcast::<MidiOutputSettings<Id>, MidiOutputControls>);
    if let Some((old, controls)) = running
        && old.ports == settings.ports
        // A connection that ended takes no other config.
        && !matches!(controls.state(), Some(MidiState::Ended(_)))
    {
        settings.sending.lock().clone_from(&old.sending.lock());
        let (controls, config) = (controls.clone(), settings.config.clone());
        return Ok(PlannedNode::Kept(Box::new(move || {
            controls.set_config(config);
            true
        })));
    }
    let (tap, reader) = EventTap::<f32>::new(CAPACITY);
    let config = Arc::new(Mutex::new(settings.config.clone()));
    if context.config.mode() == RenderMode::Offline {
        let controls = MidiOutputControls {
            connection: NodeConnection::none(),
            config,
            sender: None,
            transport: Arc::clone(&context.transport),
        };
        return Ok(PlannedNode::New(BuiltNode::new(tap, controls)));
    }
    let connection = NodeConnection::new();
    let sender = Arc::new(Mutex::new(MessageSender {
        reader,
        connection: None,
        timing: context.transport.output_timing(),
        lost: Losses::default(),
        known_reader_losses: Losses::default(),
        thread_error: None,
    }));
    let controls = MidiOutputControls {
        connection: connection.clone(),
        config,
        sender: Some(Arc::clone(&sender)),
        transport: Arc::clone(&context.transport),
    };
    let (notifiers, tick) = Notifiers::new();
    let (notifier, listener) = notifiers.notifier();
    *settings.sending.lock() = Some(Arc::new(Sending {
        sender: Arc::clone(&sender),
        connection: connection.clone(),
        _notifiers: notifiers,
    }));
    let (ports, config) = (settings.ports.clone(), settings.config.clone());
    let transport = Arc::clone(&context.transport);
    let (id, events) = (settings.id.clone(), event_sender::<Id>(context));
    let built = BuiltNode::new(tap.with_notifier(notifier), controls);
    Ok(PlannedNode::New(built.when_accepted(move || {
        // Held until the connection is there, so that who reads an event finds it.
        let connecting = Arc::new(Mutex::new(()));
        let held = connecting.lock();
        let gate = Arc::clone(&connecting);
        // The connection ends by itself what was down when its device comes back.
        let new_connection = ports.connect_output(config, move |event| {
            drop(gate.lock());
            let id = id.clone();
            events.send(&Event::MidiOutput { id, event });
        });
        let new_connection = Arc::new(new_connection);
        {
            let mut sender = sender.lock();
            if connection.set(&new_connection) {
                sender.connection = Some(Arc::clone(&new_connection));
            }
        }
        drop(held);
        transport.midi_outputs().add(&sender);
        start_thread(tick, listener, &sender);
    })))
}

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
    /// What the last patch said.
    config: Arc<Mutex<OutputConfig>>,
    /// Empty in an offline session.
    sender: Option<Arc<Mutex<MessageSender>>>,
    transport: Arc<SessionTransport>,
}

impl MidiOutputControls {
    /// Returns where the connection of the node is: `None` if there is none, as in an
    /// [offline](crate::SessionBuilder::offline) session, once the session is closed, or once the
    /// node is out of the patch. Why one ended stays to be read.
    ///
    /// It also ends if the thread that sends cannot be started. After the MIDI system has failed,
    /// open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        let thread_error = self
            .sender
            .as_ref()
            .and_then(|sender| sender.lock().thread_error.clone());
        self.connection.state(&self.transport, |connection| {
            thread_error.map_or_else(|| connection.state(), MidiState::Ended)
        })
    }

    /// Returns which device the node sends to, as the last patch said.
    #[must_use]
    pub fn config(&self) -> OutputConfig {
        self.config.lock().clone()
    }

    fn set_config(&self, config: OutputConfig) {
        self.config.lock().clone_from(&config);
        if let Some(connection) = self.connection.get() {
            connection.set_config(config);
        }
    }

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
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// The nodes of a session that send to MIDI devices.
#[derive(Default)]
pub(crate) struct MidiOutputs(Mutex<Vec<Weak<Mutex<MessageSender>>>>);

impl MidiOutputs {
    fn add(&self, sender: &Arc<Mutex<MessageSender>>) {
        let mut senders = self.0.lock();
        senders.retain(|sender| sender.strong_count() > 0);
        senders.push(Arc::downgrade(sender));
    }

    /// Lets all notes go, because nothing is rendered that could end them.
    pub(crate) fn release_all(&self) {
        let senders: Vec<_> = self.0.lock().iter().filter_map(Weak::upgrade).collect();
        for sender in senders {
            let mut sender = sender.lock();
            sender.send_waiting();
            sender.release();
        }
    }
}

/// Sends what the node takes from the graph.
struct MessageSender {
    reader: EventTapReader,
    /// Empty before the patch is accepted, and after the node is gone.
    connection: Option<Arc<OutputConnection>>,
    /// Says when to send a message, unless the session plays on no device.
    timing: Option<OutputTiming>,
    lost: Losses,
    /// The losses of `reader` after which all notes were let go.
    known_reader_losses: Losses,
    thread_error: Option<Error>,
}

impl MessageSender {
    fn send_waiting(&mut self) {
        while let Pull::Ready(event) = self.reader.pull() {
            // Without a sound card nothing is heard, and nothing has to be on its beat.
            let timing = self.timing.as_mut();
            let heard = timing.and_then(|timing| timing.instant(event.frame));
            let time = heard.unwrap_or_else(|| self.now());
            let connection = self.connection.as_ref();
            let is_sent = connection
                .is_some_and(|connection| connection.send_at(time, &[event.event]).is_ok());
            if !is_sent {
                self.lost += Losses::lost(1);
                if may_end_a_note(event.event) {
                    self.release();
                }
            }
        }
        let reader_losses = self.reader.losses();
        if reader_losses != self.known_reader_losses {
            // The end of a note may be among them.
            self.known_reader_losses = reader_losses;
            self.release();
        }
    }

    /// Lets all notes and pedals go, after what was sent before.
    fn release(&self) {
        if let Some(connection) = &self.connection {
            connection.release();
        }
    }

    /// Takes the connection out, and keeps its losses.
    #[must_use]
    fn disconnect(&mut self) -> Option<Arc<OutputConnection>> {
        let connection = self.connection.take()?;
        self.lost += connection.losses();
        Some(connection)
    }

    /// Returns the time now, not before that of the newest message.
    fn now(&mut self) -> Instant {
        self.timing
            .as_mut()
            .map_or_else(Instant::now, OutputTiming::now)
    }
}

/// Returns whether a receiver that does not get `packet` may go on sounding: it is a Note Off, a
/// pedal lift, a Channel Mode message or the System Reset. A pedal press, a controller of any
/// other kind, a bend, a pressure and a program change end nothing, so the notes go on.
pub(crate) fn may_end_a_note(packet: Ump) -> bool {
    match packet.decode() {
        Ok(Message::System(_, message)) => message == System::RealTime(RealTime::Reset),
        Ok(Message::Midi1ChannelVoice(_, Midi1::ControlChange { controller, value })) => {
            controller.is_channel_mode() || PEDALS.contains(&controller) && !value.is_on()
        }
        Ok(Message::Midi2ChannelVoice(_, Midi2::ControlChange { controller, value })) => {
            controller.is_channel_mode() || PEDALS.contains(&controller) && !value.is_on()
        }
        Ok(message) => message.ended_note().is_some(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use tutti_ump::midi1::{MidiChannel, U7};
    use tutti_ump::midi2::ControlValue;

    use super::*;

    /// A port has one protocol, so the two are not both met through a session here.
    #[test]
    fn a_pedal_may_end_a_note_only_as_it_is_lifted_in_either_protocol() {
        for (value, is_lift) in [(63, true), (64, false)] {
            let value = U7::new(value).unwrap();
            for pedal in PEDALS {
                let one = Midi1::control_change(pedal, value);
                let two = Midi2::control_change(pedal, ControlValue::from(value));
                let messages = [
                    Message::midi1(MidiChannel::MIN, one),
                    Message::midi2(MidiChannel::MIN, two),
                ];
                for message in messages {
                    assert_eq!(may_end_a_note(message.into()), is_lift, "{message:?}");
                }
            }
        }
    }
}
