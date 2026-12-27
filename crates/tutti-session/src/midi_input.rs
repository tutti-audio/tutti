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
/// a block. Only messages that the system delivers more than 10 ms late, or more than a buffer of
/// the sound card if that is longer, are played as soon as they come. Without a sound card,
/// messages are not kept for later.
///
/// If too many messages come and one is lost, all notes and pedals that are down on its device are
/// let go, because it can have been the end of one. No more than 128 notes can sound at once: the
/// ones after them are not played, and count as [lost](MidiInputControls::losses). Devices share
/// the notes: if two of them hold the same key of the same channel, the first that lets it go ends
/// the note.
///
/// If the app also calls `connect_input` on these `ports` itself, its function must not use the
/// session or the controls of this node: they can wait for that function to return.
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
        connection: Arc::new(Mutex::new(NodeConnection::Waiting)),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

/// It lives as long as the node, and closes its connection.
struct MidiInputSettings {
    config: InputConfig,
    ports: Ports,
    connection: SharedConnection,
}

type SharedConnection = Arc<Mutex<NodeConnection>>;

enum NodeConnection {
    /// The patch is not accepted yet, or the session is offline.
    Waiting,
    Connected(InputConnection),
    /// The node is gone.
    Removed,
}

impl NodeConnection {
    fn get(&self) -> Option<&InputConnection> {
        match self {
            Self::Connected(connection) => Some(connection),
            Self::Waiting | Self::Removed => None,
        }
    }
}

impl PartialEq for MidiInputSettings {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

impl Drop for MidiInputSettings {
    fn drop(&mut self) {
        let connection = std::mem::replace(&mut *self.connection.lock(), NodeConnection::Removed);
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
        let new_connection = NodeConnection::Connected(new_connection);
        let mut connection = connection.lock();
        // Another thread can have removed the node in the meantime.
        let unused = if matches!(*connection, NodeConnection::Removed) {
            new_connection
        } else {
            std::mem::replace(&mut *connection, new_connection)
        };
        drop(connection);
        drop(unused);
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
        let ports = connection.get().map(InputConnection::open_ports);
        ports.unwrap_or_default()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    /// They are tried again.
    #[must_use]
    pub fn refused_ports(&self) -> Vec<(Port, Error)> {
        let connection = self.connection.lock();
        let ports = connection.get().map(InputConnection::refused_ports);
        ports.unwrap_or_default()
    }

    /// Returns why the whole MIDI system failed, or `None` while it works.
    ///
    /// After a failure, open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.connection.lock().get()?.error()
    }

    /// Returns how many messages were lost, because too many came or the session had no sound card,
    /// and how many were played late.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let receiver = self.receiver.lock();
        receiver.writer.losses() + receiver.lost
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
}

impl MessageReceiver {
    fn receive(&mut self, event: InputEvent) {
        match event {
            InputEvent::Opened(port) => self.notes.push((port.id, SentNotes::new(MAX_NOTES))),
            InputEvent::Received {
                port, packet, at, ..
            } => self.play(port, packet, at),
            InputEvent::Lost { port, losses, .. } => self.lose(port, losses),
            InputEvent::Closed { port, .. } => {
                self.release_notes(port.id);
                self.notes.retain(|(id, _)| *id != port.id);
            }
            _ => {}
        }
    }

    fn play(&mut self, port: PortId, packet: Ump, at: Instant) {
        let frame = self.transport.arrival_frame(at, &mut self.delay);
        // The message can start one more note, which has to end too.
        let needed = self.count_releases() + 2;
        let Some(frame) = frame.filter(|_| self.writer.remaining_capacity() >= needed) else {
            self.lose(port, Losses::lost(1));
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

    /// Counts messages of the port that were lost. One can have been the end of a note.
    fn lose(&mut self, port: PortId, losses: Losses) {
        self.lost += losses;
        self.release_notes(port);
    }

    fn release_notes(&mut self, port: PortId) {
        let frame = self.next_open_frame();
        let mut notes = self.notes.iter_mut();
        if let Some((_, notes)) = notes.find(|(id, _)| *id == port) {
            // It fails only if the node is gone, which ends the notes too.
            notes.releases(|packet| self.writer.push(frame, packet).is_ok());
            *notes = SentNotes::new(MAX_NOTES);
        }
    }

    fn next_open_frame(&mut self) -> Frame {
        self.last_frame = self.transport.next_open_frame().max(self.last_frame);
        self.last_frame
    }
}
