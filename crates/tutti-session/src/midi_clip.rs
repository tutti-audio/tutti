//! The MIDI clip node: notes at a place in the song.

use tutti_nodes_control::SetError;
use tutti_nodes_midi::tutti_midi_effects::{ClipTimeline, MidiClipConfig};
use tutti_nodes_midi::{MidiClip, MidiClipControls};

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

/// Makes a patch with one node that plays notes at a place in the song.
///
/// The `notes` are a [`ClipTimeline`](crate::ClipTimeline): MIDI messages, each on a beat. The
/// `config` says where in the song they are. The node has one event output, which a
/// [`wire`](crate::wire) takes to an instrument. It plays while the
/// [transport](crate::Session::transport) does.
///
/// The beats follow the tempo of the transport, which is 120 beats a minute until the app sets
/// another with [`set_tempo`](crate::TransportControls::set_tempo). A clip has no tempo of its own,
/// so for a MIDI file that states one, give it to the transport too. Without that the file plays at
/// the wrong speed, and nothing reports it.
///
/// A patch with other `notes` or another `config` for the same key changes the clip that plays.
/// What the app set through the [controls](crate::MidiClipControls) stays until a patch gives
/// another value.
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
/// # Saving a clip
///
/// With the `serde` feature a [`MidiClipConfig`] is saved whole. The notes are saved beside it as
/// a MIDI Clip File (`.midi2`), which [`tutti_midi_file`](crate::tutti_nodes_midi::tutti_midi_file)
/// writes and reads. Save what the clip has now, which
/// [`notes_and_config`](crate::MidiClipControls::notes_and_config) returns.
///
/// A file places each message on a tick, so a beat is rounded to the nearest one. For notes that
/// the app made, use 61,440 ticks a quarter note. Halves, thirds and fifths of a beat, down to a
/// 4,096th of one, are then on a tick exactly, while sevenths and ninths are rounded. A tick is
/// shorter than a sample at 48 kHz from about 47 beats a minute on.
/// [`Clip::new`](crate::tutti_nodes_midi::tutti_midi_file::Clip::new) returns an error that names
/// what a file cannot hold.
///
/// A file cannot hold a note before beat 0 either. Move the notes `N` beats later, so that neither
/// a note nor `content_start` is before beat 0, and save `content_start + N`. Round
/// `content_start`, and the end of the content if the clip has a `length`, to the ticks as the
/// notes are. A note closer than a tick to either end of the content may fall on the other side.
/// An app that keeps the `Clip` it loaded its notes from saves that, and loses nothing.
///
/// What is set on the node itself, such as its tuning, is not in the file. A session sets none of
/// it.
///
/// ```
/// # #[cfg(feature = "serde")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::{ConfigurationHeader, SequenceData};
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::{Clip, Tick};
/// use tutti_session::tutti_timeline::tutti_units::{Beat, BeatDuration};
/// use tutti_session::tutti_ump::utility::TicksPerQuarterNote;
/// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
/// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
/// use tutti_session::tutti_ump::{Message, Ump};
/// use tutti_session::{ClipTimeline, MidiClipConfig};
///
/// // A note before beat 0, in content that starts before it.
/// let key = NoteNumber::new(69).unwrap();
/// let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
/// let notes = [
///     (-1.0, message(ChannelVoice::note_on(key, Velocity::MAX))),
///     (1.0, message(ChannelVoice::note_off(key, Velocity::MAX))),
/// ];
/// let length = BeatDuration::new(4.0);
/// let config = MidiClipConfig::new(Beat::new(0.0))
///     .with_content_start(Beat::new(-1.0))
///     .with_length(length);
///
/// // Save, all 4 beats later: the notes and the two ends of the content, on the same ticks.
/// let ticks = TicksPerQuarterNote::new(61_440).unwrap();
/// let tick = |beat: Beat| Tick::from_beat(Beat::new(beat.get() + 4.0), ticks);
/// let sequence = notes
///     .iter()
///     .map(|&(beat, note)| Some((tick(Beat::new(beat))?, note)))
///     .collect::<Option<SequenceData>>()
///     .expect("no note is before beat -4");
/// let start = tick(config.content_start).unwrap().to_beats(ticks);
/// let end = tick(config.content_start + length).unwrap().to_beats(ticks);
/// let file = Clip::new(ticks, ConfigurationHeader::new(), sequence)?.to_bytes();
/// let json = serde_json::to_string(&config.with_content_start(start).with_length(end - start))?;
///
/// // Load. The note is where the content starts, so it is heard as before.
/// let notes = ClipTimeline::try_from(&Clip::from_bytes(&file)?.timeline())?;
/// let config: MidiClipConfig = serde_json::from_str(&json)?;
/// assert_eq!(notes.packets()[0].0, config.content_start);
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "serde"))]
/// # fn main() {}
/// ```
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
///     midi_clip(MELODY, notes, MidiClipConfig::new(Beat::new(1.0))),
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
    notes: ClipTimeline,
    config: MidiClipConfig,
) -> Patch<Id, F> {
    Patch::with_node(key.id().clone(), (notes, config), plan_midi_clip)
}

/// Changes the running clip, or makes a new one.
fn plan_midi_clip<F: SessionSample>(
    described: &(ClipTimeline, MidiClipConfig),
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    if let Some((old, controls)) =
        running.and_then(RunningNode::downcast::<(ClipTimeline, MidiClipConfig), MidiClipControls>)
    {
        // As in `plan_clip`, whose comments say why. No config needs a new node.
        if let Err(SetError::RefusedByCheck { reason, .. }) = controls.check_changes(old, described)
        {
            return Err(reason.into());
        }
        let (controls, old, new) = (controls.clone(), old.clone(), described.clone());
        let change = move || controls.set_changes(&old, &new).is_ok();
        return Ok(PlannedNode::Kept(Box::new(change)));
    }
    let (notes, config) = described.clone();
    let (node, controls) = MidiClip::new(context.transport.source(), notes, config)?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}
