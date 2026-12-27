//! MIDI keyboards and controllers as nodes.

use std::fmt;
use std::sync::Arc;

use tutti_graph::{Frame, RenderMode, Samples};
use tutti_midi_connection::tutti_midi_os::{Error, Port, PortId};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{InputConfig, InputConnection, InputEvent, Ports};
use tutti_midi_effects::SentNotes;
use tutti_nodes_clip::ClipError;
use tutti_nodes_inlet::{EventInlet, EventInletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;
use tutti_ump::Ump;

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlannedNode, RunningNode};
use crate::transport::SessionTransport;

/// How many messages can wait for the next block. A part of it is kept free, to end all notes.
const CAPACITY: usize = 1024;

/// How many notes can be down on each port.
const MAX_NOTES: usize = 128;

/// Makes a patch with one node that plays what comes from MIDI keyboards and other controllers.
///
/// It has one event output, to [wire](crate::wire) to a synthesizer or to a node that changes
/// notes. `config` chooses one device or all of them, also those that are plugged in later. `ports`
/// are the MIDI ports of the computer: open them once in a program, and use them for all its nodes
/// and sessions.
///
/// The session listens to the devices while the node is in the patch. If one is unplugged, the
/// notes and pedals that were down on it are let go. Another `config`, or other `ports`, does that
/// too, and connects again.
///
/// The distance between two messages stays as they were played, and does not depend on the size of
/// a block. Without a sound card, messages are not kept for later.
///
/// An [offline](crate::SessionBuilder::offline) session listens to no device.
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
pub fn midi_input<Id: NodeId>(
    key: Key<MidiInputControls, Id>,
    ports: &Ports,
    config: InputConfig,
) -> Patch<Id> {
    let settings = MidiInputSettings {
        config,
        ports: ports.clone(),
        connection: Arc::new(Mutex::new(None)),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

/// It lives as long as the node, and closes its connection.
struct MidiInputSettings {
    config: InputConfig,
    ports: Ports,
    connection: SharedConnection,
}

/// Empty until the patch is accepted, and after the node is gone.
type SharedConnection = Arc<Mutex<Option<InputConnection>>>;

impl PartialEq for MidiInputSettings {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

impl Drop for MidiInputSettings {
    fn drop(&mut self) {
        let connection = self.connection.lock().take();
        // It waits for a message that is being received, so no lock is held.
        drop(connection);
    }
}

fn plan_node<Id>(
    settings: &MidiInputSettings,
    _: Option<RunningNode<'_>>,
    context: &NodeContext<Id>,
) -> Result<PlannedNode, ClipError> {
    let (inlet, writer) = EventInlet::new(CAPACITY);
    let receiver = Arc::new(Mutex::new(MessageReceiver {
        writer,
        transport: Arc::clone(&context.transport),
        delay: Samples::ZERO,
        last_frame: Frame::ZERO,
        notes: Vec::new(),
        lost: Losses::default(),
        error: None,
    }));
    let connection = Arc::clone(&settings.connection);
    let controls = MidiInputControls {
        connection: Arc::clone(&connection),
        receiver: Arc::clone(&receiver),
    };
    let built = BuiltNode::new(inlet, controls);
    if context.config.mode() == RenderMode::Offline {
        return Ok(PlannedNode::New(built));
    }
    let (ports, config) = (settings.ports.clone(), settings.config.clone());
    Ok(PlannedNode::New(built.when_accepted(move || {
        let new_connection =
            ports.connect_input(config, move |event| receiver.lock().receive(event));
        *connection.lock() = Some(new_connection);
    })))
}

/// The controls of a [`midi_input`]. It has no parameters, and says how the devices are.
#[derive(Clone)]
pub struct MidiInputControls {
    connection: SharedConnection,
    receiver: Arc<Mutex<MessageReceiver>>,
}

impl MidiInputControls {
    /// Returns the ports that the node listens to now.
    #[must_use]
    pub fn open_ports(&self) -> Vec<Port> {
        let connection = self.connection.lock();
        let ports = connection.as_ref().map(InputConnection::open_ports);
        ports.unwrap_or_default()
    }

    /// Returns why a port could not be opened, such as one that another program uses, or why the
    /// whole MIDI system failed.
    ///
    /// It is `None` again once a port opens. After a failure of the system, open new
    /// [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.receiver.lock().error.clone()
    }

    /// Returns how many messages were lost, because too many came or the session had no sound card,
    /// and how many were played late.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let connection = self.connection.lock();
        let not_received = connection.as_ref().map(InputConnection::losses);
        drop(connection);
        let receiver = self.receiver.lock();
        receiver.writer.losses() + receiver.lost + not_received.unwrap_or_default()
    }
}

impl Controls for MidiInputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for MidiInputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MidiInputControls")
            .field("open_ports", &self.open_ports())
            .field("error", &self.error())
            .finish_non_exhaustive()
    }
}

/// Puts what the devices send into the queue of the node, on the thread that received it.
struct MessageReceiver {
    writer: EventInletWriter,
    transport: Arc<SessionTransport>,
    /// How much later than it was played a message is heard.
    delay: Samples,
    /// The frame of the newest message in the queue.
    last_frame: Frame,
    /// The notes and pedals that are down on each open port. There is always room in the queue to
    /// let all of them go.
    notes: Vec<(PortId, SentNotes)>,
    lost: Losses,
    error: Option<Error>,
}

impl MessageReceiver {
    fn receive(&mut self, event: InputEvent) {
        match event {
            InputEvent::Opened(port) => {
                self.error = None;
                self.notes.push((port.id, SentNotes::new(MAX_NOTES)));
            }
            InputEvent::Received {
                port, packet, at, ..
            } => self.play(port, packet, at),
            InputEvent::Closed { port, error, .. } => {
                if error.is_some() {
                    self.error = error;
                }
                let frame = self.next_open_frame();
                let closed = |(id, _): &mut (PortId, SentNotes)| *id == port.id;
                for (_, notes) in self.notes.extract_if(.., closed) {
                    release(&notes, &mut self.writer, frame);
                }
            }
            InputEvent::Refused { error, .. } | InputEvent::Ended(error) => {
                self.error = Some(error);
            }
            _ => {}
        }
    }

    fn play(&mut self, port: PortId, packet: Ump, at: Instant) {
        let frame = self.transport.arrival_frame(at, &mut self.delay);
        // The message can start one more note, which has to end too.
        let needed = self.count_releases() + 2;
        let Some(frame) = frame.filter(|_| self.writer.remaining_capacity() >= needed) else {
            self.lost += Losses::lost(1);
            // It may have ended a note.
            self.release_all();
            return;
        };
        let frame = frame.max(self.last_frame);
        self.last_frame = frame;
        let mut notes = self.notes.iter_mut();
        let is_sent = notes.find(|(id, _)| *id == port).is_some_and(|(_, notes)| {
            notes.send(packet, |packet| self.writer.push(frame, packet).is_ok())
        });
        if !is_sent {
            self.lost += Losses::lost(1);
        }
    }

    fn count_releases(&self) -> usize {
        let mut count = 0;
        for (_, notes) in &self.notes {
            notes.releases(|_| {
                count += 1;
                true
            });
        }
        count
    }

    fn release_all(&mut self) {
        let frame = self.next_open_frame();
        for (_, notes) in &mut self.notes {
            release(notes, &mut self.writer, frame);
            *notes = SentNotes::new(MAX_NOTES);
        }
    }

    fn next_open_frame(&mut self) -> Frame {
        self.last_frame = self.transport.next_open_frame().max(self.last_frame);
        self.last_frame
    }
}

fn release(notes: &SentNotes, writer: &mut EventInletWriter, frame: Frame) {
    // It fails only if the node is gone, which ends the notes too.
    notes.releases(|packet| writer.push(frame, packet).is_ok());
}
