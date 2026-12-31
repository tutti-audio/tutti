//! Notes that the app plays.

use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::TrySendError;

use tutti_audio_device::web_time::Instant;
use tutti_nodes_inlet::{EventInlet, EventInletWriter};
use tutti_nodes_midi::tutti_midi_effects::InputId;
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;
use tutti_ump::Ump;

use crate::event_recording::EventCapture;
use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlannedNode, RunningNode};
use crate::sample::SessionSample;
use crate::transport::SessionTransport;

/// How many messages can wait for the next block.
const CAPACITY: usize = 256;

/// Makes a patch with one node that plays the notes that the app sends it.
///
/// The notes can come from keys on the screen, for example. The node has one event output, to
/// [wire](crate::wire) to a synthesizer or to a node that changes notes. [`NotesControls::send`]
/// plays a note, or sends any other MIDI message.
///
/// The notes that sound when the node or its wire is taken away are ended. No more than 128 notes
/// can sound at once: the ones after them are not played, and count as
/// [lost](NotesControls::losses).
///
/// # Examples
///
/// ```
/// use tutti_nodes_instrument::tutti_voice_allocation::VoiceConfig;
/// use tutti_nodes_instrument::{Instrument, InstrumentControls, MelodicPatch, SynthVoice};
/// use tutti_session::tutti_ump::Message;
/// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
/// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
/// use tutti_session::{Key, NotesControls, Session, Speakers, node, notes, wire};
///
/// const KEYS: Key<NotesControls> = Key::new(1);
/// const SYNTH: Key<InstrumentControls> = Key::new(2);
///
/// # let (session, mut offline) = Session::builder().offline()?;
/// session.patch((
///     notes(KEYS),
///     node(SYNTH, VoiceConfig::default(), |config| {
///         let (voice, _) = SynthVoice::new();
///         Instrument::new(*config, MelodicPatch, voice)
///     }),
///     wire(KEYS, SYNTH),
///     wire(SYNTH, Speakers),
/// ))?;
///
/// // Middle C goes down. It sounds until it is let go.
/// let keys = session.controls(KEYS)?;
/// let middle_c = NoteNumber::new(60).unwrap();
/// let pressed = ChannelVoice::note_on(middle_c, Velocity::MAX);
/// keys.now().send(Message::midi2(MidiChannel::MIN, pressed))?;
/// # let mut peak = 0.0_f32;
/// # offline.render(tutti_session::tutti_graph::Samples::new(4_800), |block| {
/// #     peak = block.plane(0).iter().fold(peak, |peak, sample| peak.max(sample.abs()));
/// # });
/// # assert!(peak > 0.01);
///
/// let released = ChannelVoice::note_off(middle_c, Velocity::MAX);
/// keys.now().send(Message::midi2(MidiChannel::MIN, released))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn notes<Id: NodeId, F: SessionSample>(key: Key<NotesControls, Id>) -> Patch<Id, F> {
    let plan = |(): &(), _: Option<RunningNode<'_>>, context: &NodeContext| {
        let (inlet, writer) = EventInlet::new(CAPACITY);
        let input = context.transport.new_input_id();
        let controls = NotesControls {
            writer: Arc::new(Mutex::new(writer)),
            transport: Arc::clone(&context.transport),
            input,
            capture: Arc::new(EventCapture::new(&[input])),
        };
        Ok(PlannedNode::New(BuiltNode::new(inlet, controls)))
    };
    Patch::with_node(key.id().clone(), (), plan)
}

/// The controls of a [`notes`] node. It has no parameters, and takes what it plays.
#[derive(Clone)]
pub struct NotesControls {
    writer: Arc<Mutex<EventInletWriter>>,
    transport: Arc<SessionTransport>,
    capture: Arc<EventCapture>,
    /// The input of the recordings that the app is.
    input: InputId,
}

impl NotesControls {
    /// Plays `message` as soon as possible, after those sent before it.
    ///
    /// A [`Message`](tutti_ump::Message) is one MIDI message. It can be of MIDI 1.0 or 2.0.
    ///
    /// Messages wait while the session renders nothing, such as without a sound card, and are
    /// played together when it goes on.
    ///
    /// When the latency of the graph falls by some frames, as when a patch takes out a node that
    /// has latency, what is pressed or released in that many frames after it lands on one frame,
    /// and is counted as late. A key that is pressed and released inside them may not sound, a
    /// longer note can be shortened by up to that much, and the notes of a chord stay together.
    ///
    /// # Errors
    ///
    /// The message comes back in the error.
    ///
    /// Returns [`TrySendError::Full`] if 256 messages wait already. If the message was to end a
    /// note, send it again, or the note sounds on.
    ///
    /// Returns [`TrySendError::Disconnected`] if the node is no longer in the session. That is
    /// known only when the session has rendered since, and until then a message is accepted and not
    /// played.
    ///
    /// # Panics
    ///
    /// In a debug build, on the audio thread, because it can wait for another thread.
    ///
    /// # Examples
    ///
    /// See [`notes`].
    pub fn send(&self, message: impl Into<Ump>) -> Result<(), TrySendError<Ump>> {
        let message = message.into();
        // The frame is read under the lock, so that the frames in the queue are in order.
        let mut writer = self.writer.lock();
        let frame = self.transport.next_open_frame();
        writer.push(frame, message).map_err(|error| match error {
            TrySendError::Full((_, message)) => TrySendError::Full(message),
            TrySendError::Disconnected((_, message)) => TrySendError::Disconnected(message),
        })?;
        // Still under the lock, so that a recording has the messages in the order of the node.
        let at = Instant::now();
        self.capture
            .receive(self.input, message, &self.transport, at);
        Ok(())
    }

    /// Returns how many messages were played late, or not at all because too many came in one block
    /// or too many notes sounded.
    ///
    /// It only grows. See [`notes`] for an example.
    ///
    /// # Panics
    ///
    /// As [`send`](Self::send).
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.writer.lock().losses()
    }
}

/// Returns what recordings of a node are told by, if `controls` are those of [`notes`].
pub(crate) fn find_capture(controls: &dyn std::any::Any) -> Option<Arc<EventCapture>> {
    let controls = controls.downcast_ref::<NotesControls>()?;
    Some(Arc::clone(&controls.capture))
}

impl Controls for NotesControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for NotesControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotesControls")
            .field("losses", &self.losses())
            .finish_non_exhaustive()
    }
}
