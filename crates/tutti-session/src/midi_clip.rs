//! The MIDI clip node: notes at a place in the song.

use tutti_graph_controls::SetError;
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
/// `ClipTimeline` is made of one of its timelines. A clip takes a file of any length, at a cost in
/// memory and time. It keeps 24 bytes for each message of a note and 32 for each controller change.
/// On a desktop machine, making one of a million messages takes about 0.04 s for notes and 0.4 s
/// for controller changes, and up to about 80 MB while it is made, after reading the file. Make a
/// very long one on a thread that does not draw.
///
/// # Loops
///
/// A [`content_loop`](crate::MidiClipConfig::content_loop) in the config repeats a part of the
/// notes. It goes round until the clip's [`length`](crate::MidiClipConfig::length) is over. With no
/// length it goes round without end. The notes play from
/// [`content_start`](crate::MidiClipConfig::content_start) to the loop's end, and then the loop
/// again and again. The notes that sound end at each return. It is another loop than that of the
/// transport.
///
/// One bar that plays for eight:
///
/// ```
/// use tutti_session::tutti_timeline::LoopRegion;
/// use tutti_session::tutti_timeline::tutti_units::{Beat, BeatDuration};
/// use tutti_session::MidiClipConfig;
///
/// let bar = LoopRegion::new(Beat::ZERO, Beat::new(4.0)).ok_or("a bar")?;
/// let config = MidiClipConfig::new(Beat::new(16.0))
///     .with_content_loop(bar)
///     .with_length(BeatDuration::new(32.0));
/// # Ok::<(), &str>(())
/// ```
///
/// # Saving a clip
///
/// With the `serde` feature a [`MidiClipConfig`] is saved whole. The notes are saved beside it as
/// a MIDI Clip File (`.midi2`). [`ClipTimeline::to_clip`](crate::ClipTimeline::to_clip) makes that
/// file, and the config to save with it, of what the clip has now, which
/// [`notes_and_config`](crate::MidiClipControls::notes_and_config) returns.
/// [`tutti_midi_file`](crate::tutti_nodes_midi::tutti_midi_file) reads the file.
///
/// A file places each message on a tick, 61,440 to a quarter note here, and holds none before
/// beat 0. So save the config that `to_clip` returns, not the one of the clip:
///
/// * `content_start` and the end of the content are on ticks too, and a message stays on its side
///   of both in beats. For that it can move by a tick and a half, which is less than a frame at 48
///   kHz from 71 beats a minute on. Within a frame of the end it can still be played on the other
///   side.
/// * `length` can change by a tick. Compare a loaded config with the one returned, not with the
///   one the clip had.
/// * Where messages are before beat 0, all are moved later by whole beats, and `content_start`
///   with them.
///
/// Every message is saved, those outside the content too. The modes of a `ClipTimeline` are not in
/// the file: give a loaded one its own. What is set on the node itself, such as its tuning, is not
/// in the file either; a session sets none of it. An app that keeps the `Clip` it loaded its notes
/// from saves that, and loses nothing.
///
/// ```
/// # #[cfg(feature = "serde")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::Clip;
/// use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
/// use tutti_session::tutti_timeline::tutti_units::{Beat, BeatDuration};
/// use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
/// use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
/// use tutti_session::tutti_ump::{Message, Ump};
/// use tutti_session::{ClipTimeline, MidiClipConfig};
///
/// // A note before beat 0, in content that starts before it.
/// let key = NoteNumber::new(69).unwrap();
/// let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
/// let mut timeline = Timeline::default();
/// timeline.packets = vec![
///     (Beat::new(-1.0), message(ChannelVoice::note_on(key, Velocity::MAX))),
///     (Beat::new(1.0), message(ChannelVoice::note_off(key, Velocity::MAX))),
/// ];
/// let notes = ClipTimeline::try_from(&timeline)?;
/// let config = MidiClipConfig::new(Beat::new(0.0))
///     .with_content_start(Beat::new(-1.0))
///     .with_length(BeatDuration::new(4.0));
///
/// // Save.
/// let (clip, saved) = notes.to_clip(&config)?;
/// let file = clip.to_bytes();
/// let json = serde_json::to_string(&saved)?;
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
/// new or changed and its `config` has
///
/// * a start or a `content_start` that is not a finite beat,
/// * a length that is not above zero and finite, or
/// * a `content_loop` that ends at or before `content_start`, or is shorter than
///   [`MIN_CONTENT_LOOP`](crate::MidiClipConfig::MIN_CONTENT_LOOP), a 64th of a beat.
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
/// session.patch(midi_clip(MELODY, notes, MidiClipConfig::new(Beat::ZERO)))?;
/// offline.render(Samples::new(64), |_| {});
/// assert_eq!(session.transport().position().tempo.get().round(), 90.0);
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
