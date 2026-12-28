//! The clip node: recorded sound at a place in the song.

use tutti_nodes_clip::{Clip, ClipConfig, ClipControls, ClipError};

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

/// Makes a patch with one node that plays recorded sound at a place in the song.
///
/// The node has one audio output, with the channels of the sound. It plays while the
/// [transport](crate::Session::transport) does.
///
/// A patch with another `config` for the same key changes the clip that plays, with a short
/// crossfade where it sounds. A new node, without a crossfade, is made where the running one cannot
/// play the config: for another sound that is [streamed](crate::Session::stream) or has other
/// channels, and for another kind of [`pitch`](ClipConfig::pitch).
///
/// What the app set through the controls, such as [cues](ClipControls::set_cues), stays until a
/// patch gives another value, on a new node too. That holds for what another thread sets while a
/// patch runs as well, unless the patch builds the clip again. So a patch with a streamed sound
/// that has no [room](crate::StreamCapacity::cues) for the cues is refused.
///
/// Frames of a streamed sound that are not read in time are silent, and
/// [`losses`](ClipControls::losses) counts them. A clip whose sound cannot be read says why in
/// [`fault`](ClipControls::fault) and in [`Event::NodeFailed`](crate::Event::NodeFailed). One that
/// failed before it had loaded anything counts no further frames while it stays silent.
///
/// # Errors
///
/// The patch is refused with [`PatchError::Clip`](crate::PatchError::Clip) if the clip is new or
/// changed and cannot play: for example, because the sound has another sample rate than the
/// session, or because its [`map`](ClipConfig::map) is too fast at the tempo that the song has now.
/// If the tempo changes later, the clip stays, and what it cannot play is silent.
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
///     let config = ClipConfig::new(drum.clone(), Beat::new(beat));
///     (clip(DRUM, config), wire(DRUM, Speakers))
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
    config: ClipConfig<F>,
) -> Patch<Id, F> {
    Patch::with_node(key.id().clone(), config, plan_clip)
}

/// Changes the running clip if it can play `config`, and else makes a new one.
fn plan_clip<F: SessionSample>(
    config: &ClipConfig<F>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let mut config = config.clone();
    if let Some((old, controls)) =
        running.and_then(RunningNode::downcast::<ClipConfig<F>, ClipControls<F>>)
    {
        match change_running_clip(controls, old, &config) {
            Ok(planned) => return Ok(planned),
            Err(RefusedClipChange {
                error: ClipError::NeedsNewNode,
                changed_config,
            }) => config = changed_config,
            Err(refused) => return Err(refused.error.into()),
        }
    }
    let (node, controls) = Clip::new(context.transport.source(), config)?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

/// What [`clip`] and [`midi_clip`](crate::midi_clip()) ask of a running node's controls.
pub(crate) trait RunningClipControls: Clone + Send + 'static {
    type Config: Clone + Send + 'static;
    type Error;

    /// Returns what the node has, with what `to` changes of `from`.
    fn config_with_changes(&self, from: &Self::Config, to: &Self::Config) -> Self::Config;

    /// Returns whether the node can play `config`.
    fn check_config(&self, config: &Self::Config) -> Result<(), Self::Error>;

    /// Sets what `to` changes of `from` in one step, and returns whether the node took it.
    fn apply_config_changes(&self, from: &Self::Config, to: &Self::Config) -> bool;
}

/// Why a running clip cannot take a patch's config, and what it was asked to play.
pub(crate) struct RefusedClipChange<C: RunningClipControls> {
    pub(crate) error: C::Error,
    pub(crate) changed_config: C::Config,
}

/// Plans a change of a running clip from the config of the last patch, `old`, to `new`.
///
/// Only what the patch changes is set, so that what was set through the controls stays.
pub(crate) fn change_running_clip<C: RunningClipControls, F: SessionSample>(
    controls: &C,
    old: &C::Config,
    new: &C::Config,
) -> Result<PlannedNode<F>, RefusedClipChange<C>> {
    let changed_config = controls.config_with_changes(old, new);
    if let Err(error) = controls.check_config(&changed_config) {
        return Err(RefusedClipChange {
            error,
            changed_config,
        });
    }
    let (controls, old, new) = (controls.clone(), old.clone(), new.clone());
    // In one step with a `set` from another thread. It is refused only for what has changed since
    // the check, such as the tempo.
    let change = move || controls.apply_config_changes(&old, &new);
    Ok(PlannedNode::Kept(Box::new(change)))
}

impl<F: SessionSample> RunningClipControls for ClipControls<F> {
    type Config = ClipConfig<F>;
    type Error = ClipError;

    fn config_with_changes(&self, from: &ClipConfig<F>, to: &ClipConfig<F>) -> ClipConfig<F> {
        let mut config = self.config();
        config.apply_changes(from, to);
        config
    }

    fn check_config(&self, config: &ClipConfig<F>) -> Result<(), ClipError> {
        self.check(config)
    }

    fn apply_config_changes(&self, from: &ClipConfig<F>, to: &ClipConfig<F>) -> bool {
        self.set_changes(from, to).is_ok()
    }
}
