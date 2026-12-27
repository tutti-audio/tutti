//! Clips: recorded sound at a place in the song.

use std::fmt;
use std::sync::Arc;

use tutti_graph::ChannelMap;
use tutti_nodes_clip::{
    Clip, ClipAudio, ClipError, ClipFade, ClipHandle, ClipInterpolation, ClipMap, ClipReadings,
    ClipValue, SampleLayout, StreamCapacity, StreamedClip, StreamedClipHandle,
    StreamedClipReadings,
};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::{Beat, BeatDuration, Gain, Losses};

use crate::key::{Key, NodeId};
use crate::output::Event;
use crate::patch::{BuiltNode, NodeContext, Patch, PlannedNode, RunningNode};
use crate::sound::{Sound, SoundKind};
use crate::streaming::{ClipReader, ReopeningSource, StreamError, StreamQueue, StreamStatus};
use crate::transport::SessionTransport;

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
    ///
    /// A [streamed](crate::Session::stream) sound can be at most twice as fast as it was recorded.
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

    fn to_layout(&self) -> Result<SampleLayout, ClipError> {
        let whole_sound = || SampleLayout::new(self.sound.frames());
        Ok(self.layout.map_or_else(whole_sound, Ok)?)
    }

    /// Adds the length, the gain, the fades and the map to `value`.
    fn with_settings<A>(&self, value: ClipValue<f32, A>) -> ClipValue<f32, A> {
        let mut value = value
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
        value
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
/// crossfade where it sounds. Another sound makes a new node, without a crossfade, if one of the
/// two is [streamed](crate::Session::stream) or if it has other channels.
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
    let id = key.id().clone();
    let plan =
        move |config: &ClipConfig, running: Option<RunningNode<'_>>, context: &NodeContext<Id>| {
            plan_clip(&id, config, running, context)
        };
    Patch::with_node(key.id().clone(), config, plan)
}

/// Changes the running clip if it can play the sound of `config`, and else makes a new one.
fn plan_clip<Id: NodeId>(
    id: &Id,
    config: &ClipConfig,
    running: Option<RunningNode<'_>>,
    context: &NodeContext<Id>,
) -> Result<PlannedNode, ClipError> {
    let running = running.and_then(RunningNode::downcast::<ClipConfig, ClipControls>);
    let running = running.map(|(old, controls)| (old, &controls.0));
    let layout = config.to_layout()?;
    match config.sound.kind() {
        SoundKind::Loaded(audio) => {
            let audio = ClipAudio::Float(Arc::clone(audio));
            let value = config.with_settings(ClipValue::new(audio, layout, config.start));
            if let Some((old, ClipKind::Loaded { handle, .. })) = running
                && old.channels() == config.channels()
            {
                let value = handle.lock().check(value)?;
                let handle = Arc::clone(handle);
                return Ok(PlannedNode::Kept(Box::new(move || {
                    handle.lock().set_checked(value);
                })));
            }
            let transport = context.transport.published();
            let (node, mut handle) = Clip::new(&context.config, config.channels(), transport);
            handle.set(value)?;
            let controls = ClipControls(ClipKind::Loaded {
                readings: handle.readings.clone(),
                handle: Arc::new(Mutex::new(handle)),
            });
            Ok(PlannedNode::New(BuiltNode::new(node, controls)))
        }
        SoundKind::Streamed(sound) => {
            let value = config.with_settings(ClipValue::streamed(layout, config.start));
            if let Some((old, ClipKind::Streamed(clip))) = running
                && old.sound == config.sound
            {
                let value = clip.handle.lock().check(value)?;
                let clip = Arc::clone(clip);
                return Ok(PlannedNode::Kept(Box::new(move || {
                    clip.handle.lock().set_checked(value);
                })));
            }
            let (node, mut handle, feeder) = StreamedClip::new(
                &context.config,
                config.channels(),
                context.transport.published(),
                ReopeningSource::new(Arc::clone(sound)),
                StreamCapacity::default(),
            )?;
            handle.set(value)?;
            let status = Arc::new(Mutex::new(StreamStatus::default()));
            let (id, event_sender) = (id.clone(), Arc::clone(&context.event_sender));
            let report = move |error| {
                let clip = id.clone();
                event_sender.send(&Event::ClipFailed { clip, error });
            };
            let transport = Arc::downgrade(&context.transport);
            let reader = ClipReader::new(feeder, transport, Arc::clone(&status), report);
            let stream_queue = Arc::clone(&context.stream_queue);
            let controls = ClipControls(ClipKind::Streamed(Arc::new(StreamedClipControls {
                readings: handle.readings.clone(),
                handle: Mutex::new(handle),
                status,
                transport: Arc::clone(&context.transport),
                stream_queue: Arc::clone(&stream_queue),
            })));
            let built = BuiltNode::new(node, controls);
            Ok(PlannedNode::New(
                built.when_accepted(move || stream_queue.add(reader)),
            ))
        }
    }
}

/// Whether a clip can play now, from [`ClipControls::state`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ClipState {
    /// The clip can go on, or start if the song is stopped. A [loaded](crate::Session::load) sound
    /// always is. While the song plays, this says nothing yet about a clip that starts later.
    Ready,
    /// The clip has to read before it can go on. What is not read in time is silent.
    Preparing,
    /// The sound cannot be read. The clip is silent from there on, until
    /// [`ClipControls::retry`] succeeds.
    Failed(StreamError),
}

/// The controls of a [`clip`]. It has no parameters: another [`ClipConfig`] in a patch changes it.
#[derive(Clone)]
pub struct ClipControls(ClipKind);

#[derive(Clone)]
enum ClipKind {
    Loaded {
        handle: Arc<Mutex<ClipHandle<f32>>>,
        /// Those of the handle, which a patch may have locked.
        readings: ClipReadings,
    },
    Streamed(Arc<StreamedClipControls>),
}

struct StreamedClipControls {
    handle: Mutex<StreamedClipHandle<f32>>,
    readings: StreamedClipReadings,
    status: Arc<Mutex<StreamStatus>>,
    transport: Arc<SessionTransport>,
    stream_queue: Arc<StreamQueue>,
}

impl ClipControls {
    /// Returns whether the clip can play now, and if not, why.
    ///
    /// A song that is stopped starts with a [streamed](crate::Session::stream) clip once it is
    /// ready. One that is new, changed, or has to play from another place is not, until a block has
    /// been rendered and the sound there is read.
    #[must_use]
    pub fn state(&self) -> ClipState {
        let ClipKind::Streamed(clip) = &self.0 else {
            return ClipState::Ready;
        };
        if let Some(error) = clip.status.lock().error.clone() {
            return ClipState::Failed(error);
        }
        let locates = clip.transport.next_locates();
        if clip.handle.lock().prepared() == Some(locates) {
            ClipState::Ready
        } else {
            ClipState::Preparing
        }
    }

    /// Reads on after a [failure](ClipState::Failed), for example when the disk is back. It opens
    /// the file again. If that fails too, there is another
    /// [`Event::ClipFailed`](crate::Event::ClipFailed).
    ///
    /// It does nothing for a clip that has not failed.
    pub fn retry(&self) {
        if let ClipKind::Streamed(clip) = &self.0 {
            clip.status.lock().must_retry = true;
            clip.stream_queue.wake();
        }
    }

    /// Returns how many frames of the clip were silent although it had sound for them: because it
    /// was not read in time or could not be read, or because a change of the tempo made the
    /// [`map`](ClipConfig::map) too fast or too short to play.
    ///
    /// It only grows, until a patch makes a new node.
    #[must_use]
    pub fn losses(&self) -> Losses {
        match &self.0 {
            ClipKind::Loaded { readings, .. } => readings.out_of_range.get(),
            ClipKind::Streamed(clip) => {
                clip.readings.out_of_range.get() + clip.readings.missing.get()
            }
        }
    }
}

impl Controls for ClipControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for ClipControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipControls")
            .field("state", &self.state())
            .field("losses", &self.losses())
            .finish()
    }
}
