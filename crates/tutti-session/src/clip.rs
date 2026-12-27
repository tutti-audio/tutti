//! Clips: recorded sound at a place in the song.

use std::any::Any;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_graph::{ChannelMap, Node};
use tutti_nodes_clip::tutti_dsp_stft::HopOffset;
use tutti_nodes_clip::{
    Clip, ClipAudio, ClipError, ClipFade, ClipFeeder, ClipHandle, ClipInterpolation, ClipMap,
    ClipValue, SampleLayout, StreamCapacity, StreamedClip, StreamedClipHandle, StretchedClip,
    StretchedClipHandle, StretchedStreamedClip, StretchedStreamedClipHandle, VocoderSettings,
};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_rt_metrics::Counter;
use tutti_timeline::tutti_units::{Beat, BeatDuration, Gain, Losses};

use crate::clip_node::{AnyClipHandle, ClipNodeHandle, plan_change};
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
    /// Which part of the sound is heard when, or `None` for the speed of the recording.
    pub map: Option<ClipMap>,
    /// How the sound is computed between its frames, where the [`map`](Self::map) changes its
    /// speed. It has no effect if the pitch is [kept](ClipPitch::Kept).
    pub interpolation: ClipInterpolation,
    /// How high the clip sounds where the [`map`](Self::map) changes its speed.
    pub pitch: ClipPitch,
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
            pitch: ClipPitch::default(),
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

    /// Sets how high the clip sounds where the [map](Self::map) changes its speed.
    ///
    /// # Examples
    ///
    /// Sound recorded at 100 beats a minute, which follows the tempo of the song and keeps its
    /// pitch:
    ///
    /// ```
    /// use tutti_session::tutti_buffers::AudioBuf;
    /// use tutti_session::tutti_graph::{SampleRate, Seconds};
    /// use tutti_session::tutti_timeline::tutti_units::{Beat, BeatDuration};
    /// use tutti_session::tutti_timeline::{SecondsPerBeat, Segment, TimeMap};
    /// use tutti_session::{ClipConfig, ClipPitch, Sound};
    ///
    /// # let sound = Sound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &[0.0; 1_000]));
    /// let one_speed = TimeMap::<Beat>::new([Segment {
    ///     start: BeatDuration::ZERO,
    ///     source: Seconds::ZERO,
    ///     slope: SecondsPerBeat::new(60.0 / 100.0).ok_or("not a speed")?,
    /// }])?;
    /// let config = ClipConfig::new(sound, Beat::ZERO)
    ///     .map(one_speed)
    ///     .pitch(ClipPitch::Kept);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub const fn pitch(mut self, pitch: ClipPitch) -> Self {
        self.pitch = pitch;
        self
    }

    fn to_layout(&self) -> Result<SampleLayout, ClipError> {
        let whole_sound = || SampleLayout::new(self.sound.frames());
        Ok(self.layout.map_or_else(whole_sound, Ok)?)
    }

    /// Adds the length, the gain, the fades and the map to `value`.
    fn with_settings<A>(&self, value: ClipValue<f32, A>) -> ClipValue<f32, A> {
        let mut value = value.with_gain(self.gain);
        // One that keeps its pitch does not use it, but would start again for another one.
        if self.pitch == ClipPitch::FollowsSpeed {
            value = value.with_interpolation(self.interpolation);
        }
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
/// two is [streamed](crate::Session::stream) or if it has other channels. So does another
/// [`pitch`](ClipConfig::pitch).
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
    let running = running.filter(|(old, _)| match config.sound.kind() {
        SoundKind::Loaded(_) => old.channels() == config.channels(),
        SoundKind::Streamed(_) => old.sound == config.sound,
    });
    let running = running.map(|(_, controls)| controls);
    let layout = config.to_layout()?;
    let (render_config, channels) = (&context.config, config.channels());
    let transport = context.transport.published();
    match config.sound.kind() {
        SoundKind::Loaded(audio) => {
            let audio = ClipAudio::Float(Arc::clone(audio));
            let value = config.with_settings(ClipValue::new(audio, layout, config.start));
            match config.pitch {
                ClipPitch::FollowsSpeed => {
                    if let Some(handle) = running.and_then(ClipControls::find_handle) {
                        return plan_change::<ClipHandle<f32>>(handle, value);
                    }
                    let (node, handle) = Clip::new(render_config, channels, transport);
                    plan_loaded(node, handle, value, context)
                }
                ClipPitch::Kept => {
                    let value = value.into();
                    if let Some(handle) = running.and_then(ClipControls::find_handle) {
                        return plan_change::<StretchedClipHandle<f32>>(handle, value);
                    }
                    let settings = next_vocoder_settings(context);
                    let (node, handle) =
                        StretchedClip::new(render_config, channels, transport, settings);
                    plan_loaded(node, handle, value, context)
                }
            }
        }
        SoundKind::Streamed(sound) => {
            let value = config.with_settings(ClipValue::streamed(layout, config.start));
            let source = ReopeningSource::new(Arc::clone(sound));
            let capacity = StreamCapacity::default();
            match config.pitch {
                ClipPitch::FollowsSpeed => {
                    if let Some(handle) = running.and_then(ClipControls::find_handle) {
                        return plan_change::<StreamedClipHandle<f32>>(handle, value);
                    }
                    let (node, handle, feeder) =
                        StreamedClip::new(render_config, channels, transport, source, capacity)?;
                    plan_streamed(node, handle, feeder, value, id, context)
                }
                ClipPitch::Kept => {
                    let value = value.into();
                    if let Some(handle) = running.and_then(ClipControls::find_handle) {
                        return plan_change::<StretchedStreamedClipHandle<f32>>(handle, value);
                    }
                    let settings = next_vocoder_settings(context);
                    let (node, handle, feeder) = StretchedStreamedClip::new(
                        render_config,
                        channels,
                        transport,
                        source,
                        settings,
                        capacity,
                    )?;
                    plan_streamed(node, handle, feeder, value, id, context)
                }
            }
        }
    }
}

/// Returns settings that spread the work of the clips over different blocks, where blocks are
/// short.
fn next_vocoder_settings<Id>(context: &NodeContext<Id>) -> VocoderSettings {
    let number = context.next_stretched_clip.fetch_add(1, Ordering::Relaxed);
    VocoderSettings::new(HopOffset::spread(number))
}

/// Plans a new node whose sound is in memory.
fn plan_loaded<H: ClipNodeHandle, Id>(
    node: impl Node<f32> + 'static,
    mut handle: H,
    value: H::Value,
    context: &NodeContext<Id>,
) -> Result<PlannedNode, ClipError> {
    let value = handle.check(value)?;
    handle.set_checked(value);
    let controls = ClipControls::new(handle, None, context);
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

/// Plans a new node whose sound is read while it plays.
fn plan_streamed<H: ClipNodeHandle, Id: NodeId>(
    node: impl Node<f32> + 'static,
    mut handle: H,
    feeder: ClipFeeder<f32, ReopeningSource>,
    value: H::Value,
    id: &Id,
    context: &NodeContext<Id>,
) -> Result<PlannedNode, ClipError> {
    let value = handle.check(value)?;
    handle.set_checked(value);
    let status = Arc::new(Mutex::new(StreamStatus::default()));
    let (id, event_sender) = (id.clone(), Arc::clone(&context.event_sender));
    let report = move |error| {
        let clip = id.clone();
        event_sender.send(&Event::ClipFailed { clip, error });
    };
    let transport = Arc::downgrade(&context.transport);
    let reader = ClipReader::new(feeder, transport, Arc::clone(&status), report);
    let stream_queue = Arc::clone(&context.stream_queue);
    let controls = StreamControls {
        status,
        stream_queue: Arc::clone(&stream_queue),
    };
    let built = BuiltNode::new(node, ClipControls::new(handle, Some(controls), context));
    let built = built.when_accepted(move || stream_queue.add(reader));
    Ok(PlannedNode::New(built))
}

/// How high a clip sounds where its [`map`](ClipConfig::map) changes its speed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClipPitch {
    /// Faster is higher, and slower is lower, as with a tape.
    #[default]
    FollowsSpeed,
    /// As high as it was recorded, from a quarter of the speed to four times the speed, or twice
    /// the speed if the sound is [streamed](crate::Session::stream). The attacks of drums and
    /// plucked notes stay sharp.
    ///
    /// The clip computes ahead of what is heard, by about a tenth of a second at 48,000 frames a
    /// second. If it has to start without that time, because the song jumps or a patch has just
    /// added it, it plays at the speed of the recording for that moment. In a loop that is shorter,
    /// it does so all the time. A stopped song has the time, and [`ClipState::Ready`] says when it
    /// is over.
    ///
    /// It takes much more computing than the other one.
    Kept,
}

/// Whether a clip can play now, from [`ClipControls::state`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ClipState {
    /// The clip can go on, or start if the song is stopped. While the song plays, this says nothing
    /// yet about a clip that starts later.
    Ready,
    /// The clip still has to read its sound, which is silent until then, or to compute what it
    /// needs to keep its [pitch](ClipPitch::Kept).
    Preparing,
    /// The sound cannot be read. The clip is silent from there on, until
    /// [`ClipControls::retry`] succeeds.
    Failed(StreamError),
}

/// The controls of a [`clip`]. It has no parameters: another [`ClipConfig`] in a patch changes it.
#[derive(Clone)]
pub struct ClipControls {
    handle: Arc<dyn AnyClipHandle>,
    /// Those of the handle, which a patch may have locked.
    loss_counters: Arc<[Counter<Losses>]>,
    transport: Arc<SessionTransport>,
    /// `None` if the sound is in memory.
    stream: Option<StreamControls>,
}

#[derive(Clone)]
struct StreamControls {
    status: Arc<Mutex<StreamStatus>>,
    stream_queue: Arc<StreamQueue>,
}

impl ClipControls {
    fn new<H: ClipNodeHandle, Id>(
        handle: H,
        stream: Option<StreamControls>,
        context: &NodeContext<Id>,
    ) -> Self {
        Self {
            loss_counters: handle.loss_counters().into(),
            handle: Arc::new(Mutex::new(handle)),
            transport: Arc::clone(&context.transport),
            stream,
        }
    }

    /// Returns the handle of the node, if it is one of this kind.
    fn find_handle<H: ClipNodeHandle>(&self) -> Option<Arc<Mutex<H>>> {
        let handle: Arc<dyn Any + Send + Sync> = Arc::clone(&self.handle) as _;
        handle.downcast().ok()
    }

    /// Returns whether the clip can play now, and if not, why.
    ///
    /// If all clips of a stopped song are ready, it starts with all of them. A clip that is new,
    /// changed, or has to play from another place is not ready until a block is rendered. One that
    /// is [streamed](crate::Session::stream) or keeps its [pitch](ClipPitch::Kept) takes longer.
    #[must_use]
    pub fn state(&self) -> ClipState {
        let status = self.stream.as_ref().map(|stream| stream.status.lock());
        if let Some(error) = status.and_then(|status| status.error.clone()) {
            return ClipState::Failed(error);
        }
        let locates = self.transport.next_locates();
        if self.handle.prepared() == Some(locates) {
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
        if let Some(stream) = &self.stream {
            stream.status.lock().must_retry = true;
            stream.stream_queue.wake();
        }
    }

    /// Returns how many frames of the clip were silent although it had sound for them: because it
    /// was not read in time or could not be read, or because a change of the tempo made the
    /// [`map`](ClipConfig::map) too fast or too short to play.
    ///
    /// It only grows, until a patch makes a new node.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.loss_counters.iter().map(Counter::get).sum()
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
