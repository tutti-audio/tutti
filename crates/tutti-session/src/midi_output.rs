//! MIDI devices, such as synthesizers, as nodes.

use std::fmt;
use std::pin::pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Wake, Waker};
use std::thread;

use tutti_audio_device::OutputTiming;
use tutti_midi_connection::tutti_midi_os::{Error, Port};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{
    ConnectionState as MidiState, OutputConfig, OutputConnection, OutputEvent, Ports,
};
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

use crate::key::{Key, NodeId};
use crate::midi_connection::{MidiSettings, NodeConnection, Opening, TellEvent};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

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
/// // An app lets the user choose, and saves the port.
/// let port = list.find(|port| port.direction.is_output() && port.name.contains("Synth"));
/// let config = MidiOutputConfig::port(&port.ok_or("plug it in")?);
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
pub fn midi_output<Id: NodeId, F: SessionSample>(
    key: Key<MidiOutputControls, Id>,
    ports: &Ports,
    config: OutputConfig,
) -> Patch<Id, F> {
    MidiSettings::<Id, OutputConnection>::patch(key, ports, config, plan_node::<Id, F>)
}

fn plan_node<Id: NodeId, F: SessionSample>(
    settings: &MidiSettings<Id, OutputConnection>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let make = |connection: NodeConnection<OutputConnection>, is_offline: bool| {
        let (tap, reader) = EventTap::<F>::new(CAPACITY);
        if is_offline {
            let controls = MidiOutputControls {
                connection,
                sender: None,
            };
            return (BuiltNode::new(tap, controls), None);
        }
        let sender = Arc::new(Mutex::new(MessageSender {
            reader,
            connection: None,
            timing: context.transport.output_timing(),
            lost: Losses::default(),
            known_reader_losses: Losses::default(),
        }));
        let controls = MidiOutputControls {
            connection: connection.clone(),
            sender: Some(Arc::clone(&sender)),
        };
        let (notifiers, tick) = Notifiers::new();
        let (notifier, listener) = notifiers.notifier();
        let (ports, config) = (settings.ports.clone(), settings.config.clone());
        let transport = Arc::clone(&context.transport);
        let last_sender = Arc::clone(&sender);
        let opening = Opening {
            // The connection ends by itself what was down when its device comes back.
            open: Box::new(move |tell: TellEvent<OutputEvent>| {
                let new_connection = Arc::new(ports.connect_output(config, tell));
                {
                    let mut sender = sender.lock();
                    if connection.set(&new_connection) {
                        sender.connection = Some(Arc::clone(&new_connection));
                    }
                }
                transport.midi_outputs().add(&sender);
                let failure = start_thread(tick, listener, &sender);
                if failure.is_some() {
                    // The node's part of the connection, which is dropped outside the lock.
                    let part = sender.lock().disconnect();
                    drop(part);
                }
                (new_connection, failure)
            }),
            // Sends what has arrived.
            last: Some(Box::new(move || {
                // Dropping them ends the thread.
                let _notifiers = notifiers;
                let mut sender = last_sender.lock();
                sender.send_waiting();
                sender.disconnect()
            })),
        };
        let built = BuiltNode::new(tap.with_notifier(notifier), controls);
        (built, Some(opening))
    };
    Ok(settings.plan_node::<MidiOutputControls, F>(running, context, make))
}

/// Starts the thread that sends, and returns why it could not.
fn start_thread(
    tick: Option<Tick>,
    listener: Listener,
    sender: &Arc<Mutex<MessageSender>>,
) -> Option<Error> {
    let sending_task = Arc::new(SendingTask {
        listener: Mutex::new(listener),
        sender: Arc::downgrade(sender),
    });
    let tick = tick?;
    match spawn_sending_thread(move || tick.run()) {
        Ok(()) => {
            sending_task.wake();
            None
        }
        Err(error) => Some(Error::Thread(Arc::new(error))),
    }
}

#[cfg(test)]
thread_local! {
    /// Makes [`spawn_sending_thread`] fail on this thread, as a system with no room for one does.
    static HAS_NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn_sending_thread(run: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if HAS_NO_THREADS.get() {
        return Err(std::io::Error::other("no thread"));
    }
    let thread = thread::Builder::new().name("tutti-midi-output".to_owned());
    thread.spawn(run).map(drop)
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
    /// Returns where the connection of the node is: `None` if there is none, as in an
    /// [offline](crate::SessionBuilder::offline) session, once the session is closed, or once the
    /// node is out of the patch. Why one ended stays to be read.
    ///
    /// It also ends if the thread that sends cannot be started. After the MIDI system has failed,
    /// open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        self.connection.state()
    }

    /// Returns which device the node sends to, as the last patch said.
    #[must_use]
    pub fn config(&self) -> OutputConfig {
        self.connection.config()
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
        self.connection.ports_not_opened()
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

impl AsRef<NodeConnection<OutputConnection>> for MidiOutputControls {
    fn as_ref(&self) -> &NodeConnection<OutputConnection> {
        &self.connection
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

#[cfg(test)]
mod thread_tests {
    use tutti_audio_device::TestDevice;
    use tutti_midi_connection::tutti_midi_os::testing::TestSystem;
    use tutti_midi_connection::tutti_midi_os::{OsPortIdentity, PortDirection, SavedPort};

    use super::*;
    use crate::{Event, Session};

    #[test]
    fn a_thread_that_cannot_be_started_is_told() {
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(1);
        let system = TestSystem::new();
        let ports = Ports::open_with(system.builder()).unwrap();
        let builder = Session::builder().output_devices(|| [TestDevice::new("speakers")]);
        let (session, _driver) = builder.build::<u32>().unwrap();
        let mut events = session.events();
        let port = SavedPort::new(OsPortIdentity::Other("synth".to_owned()), "synth");
        HAS_NO_THREADS.set(true);
        let patch = midi_output(SYNTH, &ports, OutputConfig::port(port));
        session.patch(patch).unwrap();
        HAS_NO_THREADS.set(false);
        // Its port comes, and the closed connection is told nothing of it.
        let synth = system.plug_in("synth", PortDirection::Output);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(system.open_count(&synth), 0);
        let controls = session.controls(SYNTH).unwrap().now().clone();
        assert!(matches!(controls.state(), Some(MidiState::Ended(_))));
        let mut told = std::iter::from_fn(|| events.try_next());
        assert!(told.any(|event| matches!(
            event,
            Event::MidiOutput {
                id: 1,
                event: OutputEvent::Ended(Error::Thread(_)),
            }
        )));
        let after = told.filter(|event| matches!(event, Event::MidiOutput { .. }));
        assert_eq!(after.count(), 0);
    }
}
