//! MIDI keyboards and controllers as nodes.

use std::fmt;
use std::sync::Arc;

use tutti_audio_device::InputTiming;
use tutti_graph::{Frame, RenderMode};
use tutti_midi_connection::tutti_midi_os::{Error, Port, PortId};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{InputConfig, InputConnection, InputEvent, Ports};
use tutti_nodes_clip::ClipError;
use tutti_nodes_inlet::{EventInlet, EventInletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;
use tutti_ump::Ump;
use tutti_ump::sender::Record;

use crate::key::{Key, NodeId};
use crate::midi_connection::NodeConnection;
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
        connection: NodeConnection::new(),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

/// It lives as long as the node, and closes its connection.
struct MidiInputSettings {
    config: InputConfig,
    ports: Ports,
    connection: NodeConnection<InputConnection>,
}

impl PartialEq for MidiInputSettings {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

impl Drop for MidiInputSettings {
    fn drop(&mut self) {
        drop(self.connection.remove());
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
        timing: context.transport.input_timing(),
        notes: Vec::new(),
        lost: Losses::default(),
    }));
    let connection = settings.connection.clone();
    let controls = MidiInputControls {
        connection: connection.clone(),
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
        connection.set(&Arc::new(new_connection));
    })))
}

/// The controls of a [`midi_input`]. It has no parameters, and says how the devices are.
#[derive(Clone)]
pub struct MidiInputControls {
    connection: NodeConnection<InputConnection>,
    receiver: Arc<Mutex<MessageReceiver>>,
}

impl MidiInputControls {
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
        let ports = self
            .connection
            .get()
            .map(|connection| connection.ports_not_opened());
        ports.unwrap_or_default()
    }

    /// Returns why the whole MIDI system failed, or `None` while it works.
    ///
    /// After a failure, open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    #[must_use]
    pub fn error(&self) -> Option<Error> {
        self.connection.get()?.error()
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
    /// Says when to play a message, unless the session plays on no device.
    timing: Option<InputTiming>,
    /// The notes and pedals that are down on each open port. There is always room in the queue to
    /// let all of them go.
    notes: Vec<(PortId, Record)>,
    lost: Losses,
}

impl MessageReceiver {
    fn receive(&mut self, event: InputEvent) {
        match event {
            InputEvent::Opened(port) => self.notes.push((port.id, Record::new(MAX_NOTES))),
            InputEvent::Received {
                port, packet, at, ..
            } => self.play(port, packet, at),
            InputEvent::PacketsLost { port, losses, .. } => self.lose(port, losses),
            InputEvent::Closed { port, .. } => {
                self.release_notes(port.id);
                self.notes.retain(|(id, _)| *id != port.id);
            }
            _ => {}
        }
    }

    fn play(&mut self, port: PortId, packet: Ump, at: Instant) {
        let latency = self.transport.graph_latency();
        let timing = self.timing.as_mut();
        let frame = timing.and_then(|timing| timing.frame(at, latency));
        // The message can start one more note, which has to end too.
        let needed = self.count_releases() + 2;
        let Some(frame) = frame.filter(|_| self.writer.remaining_capacity() >= needed) else {
            self.refuse(port, packet);
            return;
        };
        let mut notes = self.notes.iter_mut();
        let is_sent = notes.find(|(id, _)| *id == port).is_some_and(|(_, notes)| {
            notes.send(packet, |packet| self.writer.push(frame, packet).is_ok())
        });
        if !is_sent {
            self.lost += Losses::lost(1);
        }
    }

    /// Counts a message of the port that the queue does not take, and lets the port's notes go if
    /// it would have ended one or lifted a pedal.
    fn refuse(&mut self, port: PortId, packet: Ump) {
        self.lost += Losses::lost(1);
        let mut notes = self.notes.iter_mut();
        let is_pending = notes.find(|(id, _)| *id == port).is_some_and(|(_, notes)| {
            // Refused, so that the record counts what it would have ended.
            let _ = notes.send(packet, |_| false);
            notes.pending() != 0
        });
        if is_pending {
            self.release_notes(port);
        }
    }

    fn count_releases(&self) -> usize {
        self.notes
            .iter()
            .map(|(_, notes)| notes.release_count())
            .sum()
    }

    /// Counts messages of the port that were lost unseen. One can have been the end of a note.
    fn lose(&mut self, port: PortId, losses: Losses) {
        self.lost += losses;
        self.release_notes(port);
    }

    fn release_notes(&mut self, port: PortId) {
        let frame = self.next_open_frame();
        let mut notes = self.notes.iter_mut();
        if let Some((_, notes)) = notes.find(|(id, _)| *id == port) {
            // It fails only if the node is gone, which ends the notes too.
            notes.release(|packet| self.writer.push(frame, packet).is_ok());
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
