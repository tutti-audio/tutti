//! The MIDI clip node: notes at a place in the song.

use tutti_nodes_midi::tutti_midi_effects::MidiClipConfig;
use tutti_nodes_midi::{MidiClip, MidiClipControls};

use crate::clip::{RefusedClipChange, RunningClipControls, change_running_clip};
use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

/// Makes a patch with one node that plays notes at a place in the song.
///
/// The notes are a [`ClipTimeline`](crate::ClipTimeline): MIDI messages, each on a beat. The node
/// has one event output, which a [`wire`](crate::wire) takes to an instrument. It plays while the
/// [transport](crate::Session::transport) does.
///
/// The beats follow the tempo of the transport, which is 120 beats a minute until the app sets
/// another with [`set_tempo`](crate::TransportControls::set_tempo). A clip has no tempo of its own,
/// so for a MIDI file that states one, give it to the transport too. Without that the file plays at
/// the wrong speed, and nothing reports it.
///
/// A patch with another `config` for the same key changes the clip that plays. What the app set
/// through the [controls](crate::MidiClipControls) stays until a patch gives another value.
///
/// Notes that are sounding end when the transport stops or seeks, when the clip is changed to have
/// other notes or to have them elsewhere in the song, and when the node or its wire is taken out.
///
/// # MIDI files
///
/// [`tutti_midi_file`](crate::tutti_nodes_midi::tutti_midi_file) reads a Standard MIDI File, and a
/// `ClipTimeline` is made of one of its timelines. A clip holds at most
/// [`ClipTimeline::CAPACITY`](crate::ClipTimeline::CAPACITY) messages. A longer file needs a clip
/// for each of its tracks, for example.
///
/// # Errors
///
/// The patch is refused with [`PatchError::MidiClip`](crate::PatchError::MidiClip) if the clip is
/// new or changed and its `config` has a start that is not a number, or a length that is not above
/// zero.
///
/// # Examples
///
/// One note on the second beat, played by a synthesizer:
///
/// ```
/// use tutti_nodes_instrument::tutti_voice_allocation::VoiceConfig;
/// use tutti_nodes_instrument::{Instrument, InstrumentControls, MelodicPatch, SynthVoice};
/// use tutti_session::tutti_graph::Samples;
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
/// use tutti_session::tutti_timeline::At;
/// use tutti_session::tutti_timeline::tutti_units::Beat;
/// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
/// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
/// use tutti_session::tutti_ump::{Message, Ump};
/// use tutti_session::{
///     ClipTimeline, Key, MidiClipConfig, MidiClipControls, Session, Speakers, midi_clip, node,
///     wire,
/// };
///
/// const MELODY: Key<MidiClipControls> = Key::new(1);
/// const SYNTH: Key<InstrumentControls> = Key::new(2);
///
/// let key = NoteNumber::new(69).unwrap();
/// let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
/// let mut timeline = Timeline::default();
/// timeline.packets = vec![
///     (Beat::ZERO, message(ChannelVoice::note_on(key, Velocity::MAX))),
///     (Beat::new(1.0), message(ChannelVoice::note_off(key, Velocity::MAX))),
/// ];
/// let notes = ClipTimeline::try_from(&timeline)?;
///
/// let (session, mut offline) = Session::builder().offline()?;
/// session.patch((
///     midi_clip(MELODY, MidiClipConfig::new(notes, Beat::new(1.0))),
///     node(SYNTH, (), |()| {
///         let (voice, _sound) = SynthVoice::new();
///         Instrument::new(VoiceConfig::default(), MelodicPatch, voice)
///     }),
///     wire(MELODY, SYNTH),
///     wire(SYNTH, Speakers),
/// ))?;
/// session.transport().play(At::NextBlock)?;
///
/// // The first beat is silent, and the note sounds on the second.
/// let mut left = Vec::new();
/// offline.render(Samples::new(48_000), |block| left.extend_from_slice(block.plane(0)));
/// assert!(left[..24_000].iter().all(|&value| value == 0.0));
/// assert!(left[24_000..].iter().any(|&value| value != 0.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn midi_clip<Id: NodeId, F: SessionSample>(
    key: Key<MidiClipControls, Id>,
    config: MidiClipConfig,
) -> Patch<Id, F> {
    Patch::with_node(key.id().clone(), config, plan_midi_clip)
}

/// Changes the running clip, or makes a new one.
fn plan_midi_clip<F: SessionSample>(
    config: &MidiClipConfig,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    if let Some((old, controls)) =
        running.and_then(RunningNode::downcast::<MidiClipConfig, MidiClipControls>)
    {
        return change_running_clip(controls, old, config)
            .map_err(|RefusedClipChange { error, .. }| error.into());
    }
    let (node, controls) = MidiClip::new(context.transport.source(), config.clone())?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

impl RunningClipControls for MidiClipControls {
    type Config = MidiClipConfig;
    type Error = tutti_nodes_midi::tutti_midi_effects::MidiClipError;

    fn config_with_changes(&self, from: &MidiClipConfig, to: &MidiClipConfig) -> MidiClipConfig {
        let mut config = self.config();
        config.apply_changes(from, to);
        config
    }

    fn check_config(&self, config: &MidiClipConfig) -> Result<(), Self::Error> {
        self.check(config)
    }

    fn apply_config_changes(&self, from: &MidiClipConfig, to: &MidiClipConfig) -> bool {
        self.set_changes(from, to).is_ok()
    }
}
