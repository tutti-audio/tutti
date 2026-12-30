//! MIDI keyboards and controllers as nodes.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;

use tutti_audio_device::InputTiming;
use tutti_graph::Frame;
use tutti_midi_connection::tutti_midi_os::{Error, Port, PortId};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{
    ConnectionState as MidiState, InputConfig, InputConnection, InputEvent, Ports,
};
use tutti_nodes_inlet::{EventInlet, EventInletWriter};
use tutti_nodes_midi::tutti_midi_effects::InputId;
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;
use tutti_ump::Ump;

use crate::event_recording::EventCapture;
use crate::key::{Key, NodeId};
use crate::midi_connection::{MidiSettings, NodeConnection, Opening, TellEvent, clone_unless_data};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;
use crate::transport::SessionTransport;

/// How many keyboards have a queue of their own into the node. More of them share.
const WRITERS: NonZeroUsize = NonZeroUsize::new(8).expect("not zero");

/// How many messages of a keyboard can wait for the next block. With this, the writers cost an
/// input about 370 kB.
const CAPACITY: usize = 128;

/// Makes a patch with one node that plays what comes from MIDI keyboards and other controllers.
///
/// It has one event output, to [wire](crate::wire) to a synthesizer or to a node that changes
/// notes. `config` chooses one device or all of them, also those that are plugged in later. `ports`
/// are the MIDI ports of the computer: open them once in a program, and use them for all its nodes
/// and sessions.
///
/// The session listens to the devices while the node is in the patch. If one is unplugged, the
/// notes and pedals that were down on it are let go. A patch with another `config` hands it to the
/// connection, which lets those go too of each port that it closes, and the node stays. Other
/// `ports` make a new node. [`Event::MidiInput`](crate::Event::MidiInput) tells what happens to the
/// connection.
///
/// The distance between two messages stays as they were played, and does not depend on the size of
/// a block. Only messages that the system delivers more than 10 ms late, or more than a buffer of
/// the sound card if that is longer, are played as soon as they come. Without a sound card,
/// messages are not kept for later.
///
/// If too many messages come and one is lost, all notes and pedals that are down on its device are
/// let go if it could have been the end of one. No more than 128 notes of a device can sound at
/// once: the ones after them are not played, and count as [lost](MidiInputControls::losses). Two
/// devices that hold the same key of the same channel sound one key, and the first that lets it go
/// ends it.
///
/// Eight devices have a queue of their own into the node. From the ninth on, two share one:
/// unplugging either of them, or a lost message of either, ends the notes of both.
///
/// If the app also calls `connect_input` on these `ports` itself, its function must not use the
/// session or the controls of this node: they can wait for that function to return.
///
/// An [offline](crate::SessionBuilder::offline) session listens to no device.
///
/// When the latency of the graph falls by some frames, as when a patch takes out a node that
/// has latency, what is pressed or released in that many frames after it lands on one frame,
/// and is counted as late. A key that is pressed and released inside them may not sound, a
/// longer note can be shortened by up to that much, and the notes of a chord stay together.
///
/// # Examples
///
/// Playing a synthesizer with all keyboards that are plugged in:
///
/// ```no_run
/// use tutti_nodes_instrument::tutti_voice_allocation::VoiceConfig;
/// use tutti_nodes_instrument::{Instrument, InstrumentControls, MelodicPatch, SynthVoice};
/// use tutti_session::{
///     Key, MidiInputConfig, MidiInputControls, MidiPorts, Session, Speakers, midi_input, node,
///     wire,
/// };
///
/// const KEYBOARD: Key<MidiInputControls> = Key::new(1);
/// const SYNTH: Key<InstrumentControls> = Key::new(2);
///
/// # fn start(session: &Session) -> Result<(), Box<dyn std::error::Error>> {
/// let ports = MidiPorts::open()?;
/// session.patch((
///     midi_input(KEYBOARD, &ports, MidiInputConfig::default()),
///     node(SYNTH, VoiceConfig::default(), |config| {
///         let (voice, _) = SynthVoice::new();
///         Instrument::new(*config, MelodicPatch, voice)
///     }),
///     wire(KEYBOARD, SYNTH),
///     wire(SYNTH, Speakers),
/// ))?;
/// # Ok(())
/// # }
/// ```
///
/// Playing with other programs through a port that this program publishes. What they send plays the
/// synthesizer here, and they get what the keys on the screen play. The port is read and written
/// with the same two nodes as a device. The others see the port until its value is dropped, so the
/// program keeps what `publish` returns.
///
/// ```no_run
/// use tutti_session::tutti_midi_connection::tutti_midi_os::Error;
/// use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::discovery::{
///     Capabilities, Endpoint, Protocols,
/// };
/// use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::midi1::device_inquiry::IdentityReply;
/// use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::stream::{
///     EndpointName, Protocol,
/// };
/// use tutti_session::{
///     IntoPatch, Key, MainThreadMarker, MidiInputConfig, MidiInputControls, MidiOutputConfig,
///     MidiOutputControls, MidiPorts, MidiVirtualPort, NotesControls, Session, midi_input,
///     midi_output, notes, wire,
/// };
///
/// const FROM_OTHERS: Key<MidiInputControls> = Key::new(1);
/// const SYNTH: Key<MidiOutputControls> = Key::new(2);
/// const KEYS: Key<NotesControls> = Key::new(3);
/// const TO_OTHERS: Key<MidiOutputControls> = Key::new(4);
///
/// /// Makes the port, on the main thread. There is `None` on Windows and in a web page, where a
/// /// program makes no port.
/// fn publish(ports: &MidiPorts) -> Result<Option<MidiVirtualPort>, Box<dyn std::error::Error>> {
///     // A page has no main thread to show.
///     if cfg!(target_family = "wasm") {
///         return Ok(None);
///     }
///     let main = MainThreadMarker::new().ok_or("not on the main thread")?;
///     // Who makes the port. This one is free software: a product that is sold needs its maker's
///     // own System Exclusive id.
///     let endpoint = Endpoint::builder(Capabilities::new(Protocols::Midi1), Protocol::Midi1)
///         .identity(IdentityReply::MIDI2_NON_COMMERCIAL)
///         .name(EndpointName::new("My Synth")?)
///         .build()?;
///     match ports.publish(main, &endpoint) {
///         Ok(port) => Ok(Some(port)),
///         Err(Error::Unsupported(_)) => Ok(None),
///         Err(error) => Err(error.into()),
///     }
/// }
///
/// /// Returns all that plays. Every patch has the nodes of the port, or they are taken out.
/// fn whole_patch(
///     ports: &MidiPorts,
///     synth: MidiOutputConfig,
///     port: Option<&MidiVirtualPort>,
/// ) -> impl IntoPatch<u32> {
///     (
///         midi_output(SYNTH, ports, synth),
///         notes(KEYS),
///         port.map(|port| {
///             (
///                 midi_input(FROM_OTHERS, ports, MidiInputConfig::port(port)),
///                 wire(FROM_OTHERS, SYNTH),
///                 midi_output(TO_OTHERS, ports, MidiOutputConfig::port(port)),
///                 wire(KEYS, TO_OTHERS),
///             )
///         }),
///     )
/// }
///
/// # fn start(session: &Session, synth: MidiOutputConfig)
/// #     -> Result<Option<MidiVirtualPort>, Box<dyn std::error::Error>> {
/// let ports = MidiPorts::open()?;
/// let port = publish(&ports)?; // to keep
/// session.patch(whole_patch(&ports, synth, port.as_ref()))?;
/// # Ok(port)
/// # }
/// ```
///
/// A saved config finds the port by its name, and waits until the program publishes it. A node for
/// all ports leaves the published ones out.
///
/// The nodes open a published port as they open a device, a moment after the patch. Until then an
/// output to it is `Disconnected`: [`open_port`](crate::MidiOutputControls::open_port) is `None`,
/// and what reaches the node is not sent, and counts as
/// [lost](crate::MidiOutputControls::losses). So wait for the port before playing what must be
/// heard.
pub fn midi_input<Id: NodeId, F: SessionSample>(
    key: Key<MidiInputControls, Id>,
    ports: &Ports,
    config: InputConfig,
) -> Patch<Id, F> {
    MidiSettings::<Id, InputConnection>::patch(key, ports, config, plan_node::<Id, F>)
}

fn plan_node<Id: NodeId, F: SessionSample>(
    settings: &MidiSettings<Id, InputConnection>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let make = |connection: NodeConnection<InputConnection>, is_offline: bool| {
        let (inlet, writers) = EventInlet::with_writers(WRITERS, CAPACITY);
        let capture = Arc::new(EventCapture::new(&[]));
        let receiver = Arc::new(Mutex::new(MessageReceiver {
            capture: Arc::clone(&capture),
            writers,
            transport: Arc::clone(&context.transport),
            timing: context.transport.input_timing(),
            ports: Vec::new(),
            lost: Losses::default(),
        }));
        let controls = MidiInputControls {
            connection: connection.clone(),
            receiver: Arc::clone(&receiver),
            capture,
        };
        let (ports, config) = (settings.ports.clone(), settings.config.clone());
        let opening = (!is_offline).then(|| Opening {
            open: Box::new(move |tell: TellEvent<InputEvent>| {
                let new_connection = ports.connect_input(config, move |event| {
                    let told = clone_unless_data(&event);
                    receiver.lock().receive(event);
                    if let Some(event) = told {
                        tell(event);
                    }
                });
                let new_connection = Arc::new(new_connection);
                connection.set(&new_connection);
                (new_connection, None)
            }),
            last: None,
        });
        (BuiltNode::new(inlet, controls), opening)
    };
    Ok(settings.plan_node::<MidiInputControls, F>(running, context, make))
}

/// The controls of a [`midi_input`]. It has no parameters, and says how the devices are.
#[derive(Clone)]
pub struct MidiInputControls {
    connection: NodeConnection<InputConnection>,
    receiver: Arc<Mutex<MessageReceiver>>,
    capture: Arc<EventCapture>,
}

impl MidiInputControls {
    /// Returns where the connection of the node is: `None` if there is none, as in an
    /// [offline](crate::SessionBuilder::offline) session, once the session is closed, or once the
    /// node is out of the patch. Why one ended stays to be read.
    ///
    /// After the MIDI system has failed, open new [`MidiPorts`](crate::MidiPorts) and patch the
    /// node with them.
    ///
    /// If `MidiPorts::open` then fails with
    /// [`ServiceExited`](crate::tutti_midi_connection::tutti_midi_os::Unavailable::ServiceExited),
    /// the program has to be started again. macOS gives it when it stops its MIDI service just as
    /// the program connects.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        self.connection.state()
    }

    /// Returns which devices the node listens to, as the last patch said.
    #[must_use]
    pub fn config(&self) -> InputConfig {
        self.connection.config()
    }

    /// Closes the ports and opens them again, also those that did not open before. Call it when
    /// the user asks to try again.
    ///
    /// The call does not wait, and does nothing while there is no connection. The notes that are
    /// down are let go as the ports close.
    pub fn reopen(&self) {
        if let Some(connection) = self.connection.get() {
            connection.reopen();
        }
    }

    /// Returns the ports that the node listens to now.
    #[must_use]
    pub fn open_ports(&self) -> Vec<Port> {
        let ports = self
            .connection
            .get()
            .map(|connection| connection.open_ports());
        ports.unwrap_or_default()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    /// They are tried again.
    #[must_use]
    pub fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        self.connection.ports_not_opened()
    }

    /// Returns how many messages were lost, because too many came or the session had no sound card,
    /// and how many were played late.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let receiver = self.receiver.lock();
        let writers = receiver.writers.iter().map(EventInletWriter::losses);
        writers.fold(receiver.lost, |sum, losses| sum + losses)
    }
}

/// Returns what recordings of a node are told by, if `controls` are those of [`midi_input`].
pub(crate) fn find_capture(controls: &dyn std::any::Any) -> Option<Arc<EventCapture>> {
    let controls = controls.downcast_ref::<MidiInputControls>()?;
    Some(Arc::clone(&controls.capture))
}

impl AsRef<NodeConnection<InputConnection>> for MidiInputControls {
    fn as_ref(&self) -> &NodeConnection<InputConnection> {
        &self.connection
    }
}

impl Controls for MidiInputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for MidiInputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MidiInputControls")
            .field("open_ports", &self.open_ports())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// Puts what the devices send into the queues of the node, on the thread that received it.
struct MessageReceiver {
    /// Each knows the notes and pedals that are down on what it has written, and ends them.
    writers: Vec<EventInletWriter>,
    transport: Arc<SessionTransport>,
    /// Says when to play a message, unless the session plays on no device.
    timing: Option<InputTiming>,
    /// Each open port, the writer that it writes with and its input of a recording.
    ports: Vec<(PortId, usize, InputId)>,
    /// What recordings are told by.
    capture: Arc<EventCapture>,
    lost: Losses,
}

impl MessageReceiver {
    fn receive(&mut self, event: InputEvent) {
        match event {
            InputEvent::Opened(port) => {
                let writer = self.find_free_writer();
                let input = self.transport.new_input_id();
                self.ports.push((port.id, writer, input));
                self.capture.open(input);
            }
            InputEvent::Received {
                port, packet, at, ..
            } => {
                if let Some(input) = self.find_recorded_input(port) {
                    self.capture.receive(input, packet, &self.transport, at);
                }
                self.play(port, packet, at);
            }
            // The end of a note can have been among them.
            InputEvent::PacketsLost { port, losses, .. } => {
                self.lost += losses;
                self.capture.add_losses(losses);
                if let Some(input) = self.find_recorded_input(port) {
                    self.capture.release_all(input, &self.transport);
                }
                self.end_notes(port);
            }
            InputEvent::Closed { port, .. } => {
                self.end_notes(port.id);
                if let Some(input) = self.find_recorded_input(port.id) {
                    self.capture.close(input, &self.transport);
                }
                self.ports.retain(|(id, ..)| *id != port.id);
            }
            _ => {}
        }
    }

    /// Returns a writer that no open port has, or else one that the fewest have.
    fn find_free_writer(&self) -> usize {
        let count_ports = |writer: &usize| {
            let ports = self.ports.iter();
            ports.filter(|(_, taken, _)| taken == writer).count()
        };
        (0..self.writers.len())
            .min_by_key(count_ports)
            .expect("there is at least one")
    }

    fn play(&mut self, port: PortId, packet: Ump, at: Instant) {
        let latency = self.transport.graph_latency();
        let timing = self.timing.as_mut();
        let frame = timing.and_then(|timing| timing.frame(at, latency));
        let writer = self.find_writer(port);
        let is_sent = match (frame, writer) {
            (Some(frame), Some(writer)) => writer.push(frame, packet).is_ok(),
            _ => false,
        };
        if !is_sent {
            self.lost += Losses::lost(1);
            // The message is not sent again. If it could have ended a note, the writer ends its
            // notes, so that none sticks.
            let frame = frame.unwrap_or_else(|| self.next_open_frame());
            if let Some(writer) = self.find_writer(port) {
                writer.give_up(frame, packet);
            }
        }
    }

    fn find_writer(&mut self, port: PortId) -> Option<&mut EventInletWriter> {
        let (_, writer, _) = *self.ports.iter().find(|(id, ..)| *id == port)?;
        self.writers.get_mut(writer)
    }

    fn find_recorded_input(&self, port: PortId) -> Option<InputId> {
        let (.., input) = *self.ports.iter().find(|(id, ..)| *id == port)?;
        Some(input)
    }

    /// Lets go the notes and pedals of the port, and of those that share its writer.
    fn end_notes(&mut self, port: PortId) {
        let frame = self.next_open_frame();
        if let Some(writer) = self.find_writer(port) {
            writer.end_notes(frame);
        }
    }

    fn next_open_frame(&mut self) -> Frame {
        let latency = self.transport.graph_latency();
        match &mut self.timing {
            Some(timing) => timing.earliest_frame(latency),
            None => self.transport.next_open_frame(),
        }
    }
}
