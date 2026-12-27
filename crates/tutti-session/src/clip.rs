//! Clips: recorded sound at a place in the song.

use std::fmt;
use std::sync::Arc;

use tutti_graph::ChannelMap;
use tutti_nodes_clip::{
    Clip, ClipAudio, ClipError, ClipFade, ClipHandle, ClipInterpolation, ClipMap, ClipReadings,
    ClipValue, SampleLayout,
};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::{Beat, BeatDuration, Gain, Losses};

use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlannedNode, RunningNode};
use crate::sound::Sound;

/// What a [`clip`] plays, and where in the song.
///
/// The [`Sound`] and the start are enough. The other fields have defaults: the whole sound, once,
/// as it was recorded.
///
/// # Examples
///
/// The second half of a sound, from beat 8 on, half as loud and faded in:
///
/// ```
/// use tutti_session::tutti_buffers::AudioBuf;
/// use tutti_session::tutti_graph::{SampleRate, Samples, Seconds};
/// use tutti_session::tutti_nodes_clip::{ClipFade, Law, SampleLayout};
/// use tutti_session::tutti_timeline::tutti_units::{Beat, Gain};
/// use tutti_session::{ClipConfig, Sound};
///
/// # let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[0.0; 1_000]);
/// let sound = Sound::from(audio);
/// let frames = sound.frames();
/// let second_half = SampleLayout::new(frames)?.with_region(frames / 2..frames)?;
/// let config = ClipConfig::new(sound, Beat::new(8.0))
///     .layout(second_half)
///     .gain(Gain::new(0.5))
///     .fade_in(ClipFade::new(Seconds::new(0.01), Law::Linear));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ClipConfig {
    /// The sound, at the sample rate of the session.
    pub sound: Sound,
    /// Where in the song the clip starts.
    pub start: Beat,
    /// How long the clip plays, or `None` until the sound ends.
    pub length: Option<BeatDuration>,
    /// Which part of the sound plays, whether it repeats, and in which direction, or `None` for all
    /// of it, once and forward.
    pub layout: Option<SampleLayout>,
    /// How loud the clip is.
    pub gain: Gain,
    /// The fade at the start, or `None` for none.
    pub fade_in: Option<ClipFade>,
    /// The fade at the end, or `None` for none. It needs a [`length`](Self::length).
    pub fade_out: Option<ClipFade>,
    /// Which part of the sound is heard when, or `None` for the speed of the recording. Where it is
    /// faster, it is also higher, as with a tape.
    pub map: Option<ClipMap>,
    /// How the sound is computed between its frames, where the [`map`](Self::map) changes its
    /// speed.
    pub interpolation: ClipInterpolation,
}

impl ClipConfig {
    /// Creates the configuration of a clip that plays all of `sound` once, from beat `start` of the
    /// song on.
    #[must_use]
    pub fn new(sound: Sound, start: Beat) -> Self {
        Self {
            sound,
            start,
            length: None,
            layout: None,
            gain: Gain::UNITY,
            fade_in: None,
            fade_out: None,
            map: None,
            interpolation: ClipInterpolation::default(),
        }
    }

    /// Ends the clip after `length`, whether the sound is over or not. A sound that repeats needs
    /// one, or it goes on for ever.
    #[must_use]
    pub const fn length(mut self, length: BeatDuration) -> Self {
        self.length = Some(length);
        self
    }

    /// Sets which part of the sound plays, whether it repeats, and in which direction.
    ///
    /// The layout is made for the [length of the sound](Sound::frames).
    #[must_use]
    pub const fn layout(mut self, layout: SampleLayout) -> Self {
        self.layout = Some(layout);
        self
    }

    /// Sets how loud the clip is.
    #[must_use]
    pub const fn gain(mut self, gain: Gain) -> Self {
        self.gain = gain;
        self
    }

    /// Fades the clip in at its start.
    #[must_use]
    pub const fn fade_in(mut self, fade: ClipFade) -> Self {
        self.fade_in = Some(fade);
        self
    }

    /// Fades the clip out at its end, which needs a [`length`](Self::length).
    #[must_use]
    pub const fn fade_out(mut self, fade: ClipFade) -> Self {
        self.fade_out = Some(fade);
        self
    }

    /// Sets which part of the sound is heard when. A `TimeMap` over beats makes it follow the
    /// tempo, and one over seconds does not.
    #[must_use]
    pub fn map(mut self, map: impl Into<ClipMap>) -> Self {
        self.map = Some(map.into());
        self
    }

    /// Sets how the sound is computed between its frames, where the [map](Self::map) changes its
    /// speed.
    #[must_use]
    pub const fn interpolation(mut self, interpolation: ClipInterpolation) -> Self {
        self.interpolation = interpolation;
        self
    }

    fn to_clip_value(&self) -> Result<ClipValue<f32>, ClipError> {
        let layout = match self.layout {
            Some(layout) => layout,
            None => SampleLayout::new(self.sound.frames())?,
        };
        let audio = ClipAudio::Float(self.sound.to_shared_audio());
        let mut value = ClipValue::new(audio, layout, self.start)
            .with_gain(self.gain)
            .with_interpolation(self.interpolation);
        if let Some(length) = self.length {
            value = value.with_length(length);
        }
        if let Some(fade) = self.fade_in {
            value = value.with_fade_in(fade);
        }
        if let Some(fade) = self.fade_out {
            value = value.with_fade_out(fade);
        }
        if let Some(map) = &self.map {
            value = value.with_map(map.clone());
        }
        Ok(value)
    }

    fn channels(&self) -> ChannelMap {
        self.sound.spec().channels
    }
}

/// Makes a patch with one node that plays recorded sound at a place in the song.
///
/// The node has one audio output, with the channels of the sound. It plays while the
/// [transport](crate::Session::transport) does.
///
/// A patch with another `config` for the same key changes the clip that plays, with a short
/// crossfade where it sounds. Only a sound with other channels makes a new node.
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
///     ClipConfig, ClipControls, IntoPatch, Key, Session, Sound, Speakers, clip, wire,
/// };
///
/// const DRUM: Key<ClipControls> = Key::new(1);
///
/// fn song(drum: &Sound, beat: f64) -> impl IntoPatch<u32> {
///     let config = ClipConfig::new(drum.clone(), Beat::new(beat));
///     (clip(DRUM, config), wire(DRUM, Speakers))
/// }
///
/// let drum = Sound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &[0.5; 4_800]));
/// let (session, _offline) = Session::builder().offline()?;
/// session.patch(song(&drum, 1.0))?;
/// session.patch(song(&drum, 2.0))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn clip<Id: NodeId>(key: Key<ClipControls, Id>, config: ClipConfig) -> Patch<Id> {
    Patch::with_node(key.id().clone(), config, plan_clip)
}

/// Changes the running clip if it can play the sound of `config`, and else makes a new one.
fn plan_clip(
    config: &ClipConfig,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode, ClipError> {
    let value = config.to_clip_value()?;
    let running = running.and_then(RunningNode::downcast::<ClipConfig, ClipControls>);
    if let Some((_, controls)) = running.filter(|(old, _)| old.channels() == config.channels()) {
        let value = controls.handle.lock().check(value)?;
        let handle = Arc::clone(&controls.handle);
        return Ok(PlannedNode::Kept(Box::new(move || {
            handle.lock().set_checked(value);
        })));
    }
    let (node, mut handle) = Clip::new(&context.config, config.channels(), &context.transport);
    handle.set(value)?;
    let controls = ClipControls {
        readings: handle.readings.clone(),
        handle: Arc::new(Mutex::new(handle)),
    };
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

/// The controls of a [`clip`]. It has no parameters: another [`ClipConfig`] in a patch changes it.
#[derive(Clone)]
pub struct ClipControls {
    handle: Arc<Mutex<ClipHandle<f32>>>,
    /// Those of the handle, which a patch may have locked.
    readings: ClipReadings,
}

impl ClipControls {
    /// Returns how many frames of the clip were silent because a change of the tempo made its
    /// [`map`](ClipConfig::map) too fast or too short to play.
    ///
    /// It only grows, until a patch makes a new node.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.readings.out_of_range.get()
    }
}

impl Controls for ClipControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for ClipControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipControls")
            .field("losses", &self.losses())
            .finish()
    }
}
