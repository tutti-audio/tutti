//! The clip node: recorded sound at a place in the song.

use tutti_graph_controls::SetError;
use tutti_nodes_clip::{Clip, ClipConfig, ClipControls, ClipError, ClipSound};

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

/// Makes a patch with one node that plays recorded sound at a place in the song.
///
/// The `sound` is what it plays, and the `config` where and how. The node has one audio output,
/// with the channels of the sound. It plays while the [transport](crate::Session::transport) does.
///
/// A patch with another `sound` or `config` for the same key changes the clip that plays, with a
/// short crossfade where it sounds. A new node, without a crossfade, is made where the running one
/// cannot play them: for another sound that is [streamed](crate::Session::stream) or has other
/// channels, and for another kind of [`pitch`](ClipConfig::pitch).
///
/// What the app set through the controls, such as [cues](ClipControls::set_cues), stays until a
/// patch gives another value, on a new node too. That holds for what another thread sets while a
/// patch runs as well, unless the patch builds the clip again. So a patch with a streamed sound
/// that has no [room](crate::StreamCapacity::cues) for the cues is refused.
///
/// A loop in the [`layout`](ClipConfig::layout) goes round until its repeats are done or the clip's
/// [`length`](ClipConfig::length) is over. With neither it goes round without end.
///
/// Frames of a streamed sound that are not read in time are silent, and
/// [`losses`](ClipControls::losses) counts them and those they change around them, such as a fade.
/// A clip whose sound cannot be read says why in
/// [`fault`](ClipControls::fault) and in [`Event::NodeFailed`](crate::Event::NodeFailed). The
/// losses are not what tells of its silence: it counts the fade out of what it had, and nothing
/// after it.
///
/// # Saving a clip
///
/// With the `serde` feature a [`ClipConfig`] is saved whole, with its fades, map and cues. The
/// sound is not: it is a file or a recording of the app, so save its path, or a name that the app
/// knows it by, and load it again. Save what the clip has now, which
/// [`sound_and_config`](ClipControls::sound_and_config) returns.
///
/// ```
/// # #[cfg(feature = "serde")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use tutti_session::ClipConfig;
/// use tutti_session::tutti_timeline::tutti_units::{Beat, Gain};
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// struct SavedClip {
///     path: String,
///     config: ClipConfig,
/// }
///
/// let config = ClipConfig::new(Beat::new(4.0)).with_gain(Gain::new(0.5));
/// let saved = SavedClip { path: "drums.wav".into(), config };
/// let json = serde_json::to_string(&saved)?;
///
/// let loaded: SavedClip = serde_json::from_str(&json)?;
/// assert_eq!((loaded.path.as_str(), loaded.config), ("drums.wav", saved.config));
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "serde"))]
/// # fn main() {}
/// ```
///
/// # Errors
///
/// The patch is refused with [`PatchError::Clip`](crate::PatchError::Clip) if the clip is new or
/// changed and cannot play: for example, because the sound has another sample rate than the
/// session, or because its [`map`](ClipConfig::map) is too fast at the tempo that the song has now.
/// If the tempo changes later, the clip stays, and what it cannot play is silent.
///
/// A trim that was set through the controls, a [`layout`](ClipConfig::layout), stays when a patch
/// gives another sound but no other layout. The patch is refused if that sound does not have the
/// number of frames that the layout was made for.
///
/// # Examples
///
/// A sound at the second beat, which is then moved to the third:
///
/// ```
/// use tutti_session::tutti_buffers::AudioBuf;
/// use tutti_session::tutti_graph::SampleRate;
/// use tutti_session::tutti_timeline::tutti_units::Beat;
/// use tutti_session::{
///     ClipConfig, ClipControls, ClipSound, IntoPatch, Key, Session, Speakers, clip, wire,
/// };
///
/// const DRUM: Key<ClipControls> = Key::new(1);
///
/// fn song(drum: &ClipSound, beat: f64) -> impl IntoPatch<u32> {
///     let config = ClipConfig::new(Beat::new(beat));
///     (clip(DRUM, drum.clone(), config), wire(DRUM, Speakers))
/// }
///
/// let drum = ClipSound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &[0.5; 4_800]));
/// let (session, _offline) = Session::builder().offline()?;
/// session.patch(song(&drum, 1.0))?;
/// session.patch(song(&drum, 2.0))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn clip<Id: NodeId, F: SessionSample>(
    key: Key<ClipControls<F>, Id>,
    sound: impl Into<ClipSound<F>>,
    config: ClipConfig,
) -> Patch<Id, F> {
    Patch::with_node(key.id().clone(), (sound.into(), config), plan_clip)
}

/// Changes the running clip if it can play the sound and the config, and else makes a new one.
fn plan_clip<F: SessionSample>(
    described: &(ClipSound<F>, ClipConfig),
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let (mut sound, mut config) = described.clone();
    if let Some((old, controls)) =
        running.and_then(RunningNode::downcast::<(ClipSound<F>, ClipConfig), ClipControls<F>>)
    {
        match controls.check_changes(old, described) {
            Ok(()) => {
                let (controls, old, new) = (controls.clone(), old.clone(), described.clone());
                // In one step with a `set` from another thread. It is refused only for what has
                // changed since the check, such as the tempo.
                let change = move || controls.set_changes(&old, &new).is_ok();
                return Ok(PlannedNode::Kept(Box::new(change)));
            }
            // What the clip has with what this patch changes, so that what was set through its
            // controls stays on the new node.
            Err(SetError::RefusedByCheck {
                value,
                reason: ClipError::NeedsNewNode,
            }) => (sound, config) = value,
            Err(SetError::RefusedByCheck { reason, .. }) => return Err(reason.into()),
            // A check sets nothing, so it does not answer this.
            Err(SetError::ChangedMeanwhile { .. }) => {
                return Err(ClipError::NeedsNewNode.into());
            }
        }
    }
    let (node, controls) = Clip::new(context.transport.source(), sound, config)?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}
