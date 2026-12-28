//! The clip node: recorded sound at a place in the song.

use tutti_nodes_clip::{Clip, ClipConfig, ClipControls, ClipError};

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};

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
/// patch gives another value, on a new node too. So a patch with a streamed sound that has no
/// [room](crate::StreamCapacity::cues) for the cues is refused.
///
/// Frames of a streamed sound that are not read in time are silent, and
/// [`losses`](ClipControls::losses) counts them. A clip whose sound cannot be read says why in
/// [`fault`](ClipControls::fault) and in [`Event::ClipFailed`](crate::Event::ClipFailed). One that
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
pub fn clip<Id: NodeId>(key: Key<ClipControls, Id>, config: ClipConfig) -> Patch<Id> {
    Patch::with_node(key.id().clone(), config, plan_clip)
}

/// Changes the running clip if it can play `config`, and else makes a new one.
fn plan_clip(
    config: &ClipConfig,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode, PlanError> {
    let mut config = config.clone();
    if let Some((old, controls)) =
        running.and_then(RunningNode::downcast::<ClipConfig, ClipControls>)
    {
        config = keep_set_values(old, controls.config(), config);
        match controls.check(&config) {
            Ok(()) => {
                let controls = controls.clone();
                // It is refused only for what has changed since the check, such as the tempo.
                let change = move || controls.set(config).is_ok();
                return Ok(PlannedNode::Kept(Box::new(change)));
            }
            Err(ClipError::NeedsNewNode) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let (node, controls) = Clip::new(context.transport.source(), config)?;
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

/// Writes [`keep_set_values`] for `fields`, which are all that [`ClipConfig`] has. A test checks
/// that: the config is `non_exhaustive`, so the compiler cannot.
macro_rules! keep_set_values {
    ($($field:ident),*) => {
        /// Returns the config of the clip after a patch with `config` that follows one with
        /// `old`. What the patch did not change stays as the clip `running` has it, which can be
        /// what the app set through its controls.
        fn keep_set_values(old: &ClipConfig, running: ClipConfig, mut config: ClipConfig) -> ClipConfig {
            $(
                if config.$field == old.$field {
                    config.$field = running.$field;
                }
            )*
            config
        }

        #[cfg(test)]
        const KEPT_FIELDS: &[&str] = &[$(stringify!($field)),*];
    };
}

keep_set_values!(
    sound, start, length, layout, gain, fade_in, fade_out, map, pitch, cues
);

#[cfg(test)]
mod tests {
    use tutti_buffers::AudioBuf;
    use tutti_graph::SampleRate;
    use tutti_nodes_clip::{ClipConfig, ClipSound};
    use tutti_timeline::tutti_units::Beat;

    use super::KEPT_FIELDS;

    /// A field that is not kept goes back to what the patch says, over what the app set.
    #[test]
    fn every_field_of_a_config_is_kept() {
        let sound = ClipSound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &[0.5]));
        let printed = format!("{:#?}", ClipConfig::new(sound, Beat::ZERO));
        // The fields are the lines one step in.
        let mut fields: Vec<&str> = printed
            .lines()
            .filter_map(|line| line.strip_prefix("    "))
            .filter(|line| !line.starts_with(' '))
            .filter_map(|line| Some(line.split_once(':')?.0))
            .collect();
        let mut kept = KEPT_FIELDS.to_vec();
        fields.sort_unstable();
        kept.sort_unstable();
        assert_eq!(fields, kept);
    }
}
