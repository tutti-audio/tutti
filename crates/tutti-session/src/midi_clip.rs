//! The MIDI clip node: notes at a place in the song.

use tutti_nodes_midi::tutti_midi_effects::MidiClipConfig;
use tutti_nodes_midi::{MidiClip, MidiClipControls};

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
/// A note that began before the song got there, by a seek or such a change, is not started, also
/// one that the change left as it was: it is heard from its next start on. See
/// [`ClipPlayer`](crate::tutti_nodes_midi::tutti_midi_effects::ClipPlayer#jumping).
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
/// new or changed and its `config` has a start or a `content_start` that is not a finite beat, or a
/// length that is not above zero and finite.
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
///
/// A MIDI file, with its tempo given to the transport:
///
/// ```
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::header::{
///     Division, FirstTrack, Format,
/// };
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::meta;
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::track::Track;
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::tutti_midi1::{
///     MidiChannel, U7, channel_voice::NoteNumber,
/// };
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::{Smf, Tick};
/// use tutti_session::tutti_graph::Samples;
/// use tutti_session::tutti_timeline::At;
/// use tutti_session::tutti_timeline::tutti_units::{Beat, Bpm};
/// use tutti_session::{ClipTimeline, Key, MidiClipConfig, MidiClipControls, Session, midi_clip};
///
/// const MELODY: Key<MidiClipControls> = Key::new(1);
///
/// // A file of one note at 90 beats a minute. A program reads it with `std::fs::read`.
/// let key = NoteNumber::new(69).unwrap();
/// let tempo = meta::Event::tempo(Bpm::new(90.0).unwrap()).unwrap();
/// let track = Track::new()
///     .meta(Tick::new(0), tempo)
///     .note(Tick::new(0), Tick::new(480), MidiChannel::MIN, key, U7::new(100).unwrap());
/// let format = Format::Format0(FirstTrack::new(track));
/// let bytes = Smf::new(Division::per_quarter_note(480), format)?.to_bytes();
///
/// let file = Smf::from_bytes(&bytes)?;
/// let sequence = file.sequences().next().ok_or("the file has no music")?;
/// let tempo = sequence.tempo_map();
/// let notes = ClipTimeline::try_from(&sequence.timeline(&tempo))?;
/// assert_eq!(notes.end(), Beat::new(1.0));
///
/// let (session, mut offline) = Session::builder().offline::<u32>()?;
/// session.transport().set_tempo((*tempo).clone(), At::NextBlock)?;
/// session.patch(midi_clip(MELODY, MidiClipConfig::new(notes, Beat::ZERO)))?;
/// offline.render(Samples::new(64), |_| {});
/// assert_eq!(session.transport().position().tempo.get().round(), 90.0);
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
        // As in `plan_clip`, whose comments say why.
        let mut changed = controls.config();
        changed.apply_changes(old, config);
        controls.check(&changed)?;
        let (controls, old, config) = (controls.clone(), old.clone(), config.clone());
        let change = move || controls.set_changes(&old, &config).is_ok();
        return Ok(PlannedNode::Kept(Box::new(change)));
    }
    let (node, controls) = MidiClip::new(context.transport.source(), config.clone())?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}
