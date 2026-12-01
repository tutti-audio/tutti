//! [`Clip`]: one sample placed on the timeline, built in a line and added to a
//! graph as a node, resident in memory or streamed from disk.

use crate::SamplerFloat;
use std::sync::Arc;
use tutti_buffers::{AnyWave, ChannelLayout, ReadsAs, Wave, WrongFormat};
use tutti_graph::{HasParam, HasPublished, IntoNode, NodeParts, PublishedKind};
use tutti_units::{Amplitude, Beat, Cents, PlaybackRate, StretchFactor};

use crate::streamer::{StreamHandle, StreamReader};
use crate::{
    DiskVoice, GainError, Loop, MemorySourceConfig, PlaceError, VoiceDrive, VoiceNode,
    VoiceNodeConfig, VoiceNodeControls, VoiceWindow, voice_width,
};

/// A sample placed on the timeline: where it starts, how loud, and whether it
/// loops. It is a graph node as it stands, so a user never assembles a
/// [`Voice`](crate::Voice), a [`VoiceSource`](crate::VoiceSource) or a
/// [`VoiceWindow`]:
///
/// ```ignore
/// let kick = session.graph().add(
///     Clip::new(wave)?.at(Beat::new(4.0)).gain(Amplitude::new(0.8))?,
/// );
/// ```
///
/// It plays on the transport, from `at` (beat 0 until set) to the end of the
/// sample. A node over a clip places it by the tempo map its block is lent
/// (`Cx::tempo`).
///
/// # Two tiers, one clip
///
/// A clip is **resident** ([`new`](Self::new): the decoded wave, in memory)
/// or **streamed** ([`streaming`](Self::streaming): a stream the disk
/// streamer reads ahead, for a file too long to hold). Every builder method
/// reads the same on both, and both play what the file holds at the same
/// frames. The sampler never picks the tier: the caller does, by the
/// constructor it calls (the session's `load_audio` handle says which a file
/// was loaded as: a wave, or a header to stream).
///
/// A resident clip's width is the wave's own (placed by the wave's
/// [`topology`](tutti_buffers::Wave::topology), as every [`MemorySource`](crate::MemorySource) places it; at most
/// the sampler's widest), until [`channels`](Self::channels) places it at
/// another. A streamed clip's is its stream's, which its open chose.
///
/// A clip is a [`VoiceNode`]'s: its controls are the node's
/// [`VoiceNodeControls`], which also owns a streamed clip's stream, so the clip
/// sounds for as long as the node is in its graph.
///
/// `Clip` is a thin builder over [`VoiceNode`], which stays the doorway for
/// what a clip does not say (a pool of voices: [`VoicePool`](crate::VoicePool)).
#[derive(Debug)]
#[must_use = "a clip is a node: add it to a graph"]
pub struct Clip<F: SamplerFloat> {
    tier: Tier<F>,
    window: VoiceWindow,
    gain: Amplitude,
    speed: PlaybackRate,
    loop_: Option<Loop>,
}

/// What a clip plays.
#[derive(Debug)]
enum Tier<F: SamplerFloat> {
    /// The decoded wave, placed.
    Resident { config: Box<MemorySourceConfig<F>> },
    /// A stream and the reader the streamer feeds.
    Streamed {
        reader: Box<StreamReader<F>>,
        stream: StreamHandle<F>,
    },
}

impl<F: SamplerFloat> Clip<F> {
    fn over(tier: Tier<F>) -> Self {
        Self {
            tier,
            window: VoiceWindow::default(),
            gain: Amplitude::new(1.0),
            speed: PlaybackRate::UNITY,
            loop_: None,
        }
    }

    /// A resident clip of `wave`, at beat 0, at unit gain, playing once.
    ///
    /// The wave is a float wave at the clip's own width, or an integer wave
    /// (`i16`, [`I24`](tutti_buffers::I24), `i32`) held as it is and read into
    /// that width one value at a time ([`ReadsAs`]), so
    /// a 16-bit file takes the memory of a 16-bit file. A float wave of another
    /// width is the caller's to state, with `Wave::<f64>::from(&wave)` to widen
    /// or `wave.map(|x| x as f32)` to narrow:
    ///
    /// ```compile_fail
    /// use std::sync::Arc;
    /// use tutti_buffers::Wave;
    /// use tutti_sampler::Clip;
    /// use tutti_units::SampleRate;
    ///
    /// let wide = Arc::new(Wave::<f64>::new(1, SampleRate::SR_48K));
    /// let _clip = Clip::<f32>::new(wide);
    /// ```
    ///
    /// # Errors
    ///
    /// [`PlaceError`] for a wave with a channel no speaker names (a second
    /// LFE, a wide or high speaker): refused here, never played with a
    /// channel in the wrong place.
    pub fn new<S: ReadsAs<F>>(wave: Arc<Wave<S>>) -> Result<Self, PlaceError> {
        let width = voice_width(ChannelLayout::clamped(wave.channels()))?;
        Ok(Self::over(Tier::Resident {
            config: Box::new(MemorySourceConfig::new(wave, width)?),
        }))
    }

    /// A streamed clip over `stream` and the `reader` it opened with (a
    /// [`DiskStreamer::adopt`](crate::DiskStreamer::adopt) or
    /// `Session::open_stream`), at beat 0, at unit gain, playing once. The
    /// clip owns the stream: it ends when the clip's node leaves the graph.
    pub fn streaming(reader: StreamReader<F>, stream: StreamHandle<F>) -> Self {
        Self::over(Tier::Streamed {
            reader: Box::new(reader),
            stream,
        })
    }

    /// Whether the clip streams from disk (`false`: it is resident).
    #[must_use]
    pub fn is_streamed(&self) -> bool {
        matches!(self.tier, Tier::Streamed { .. })
    }

    /// Places a resident clip at `channels` wide, through the wave's topology
    /// (a mono wave into stereo plays on the centre of both, a stereo wave
    /// into mono folds). Gain, speed and loop set so far are kept.
    ///
    /// # Errors
    ///
    /// [`PlaceError`] when the wave has no place in that width (a channel no
    /// speaker names), or [`PlaceError::Streamed`] for a streamed clip, whose
    /// width is its stream's (`DiskStreamer::open_stream_into` chooses it).
    pub fn channels(mut self, channels: impl Into<ChannelLayout>) -> Result<Self, PlaceError> {
        let Tier::Resident { config } = &mut self.tier else {
            return Err(PlaceError::Streamed);
        };
        **config = MemorySourceConfig::over(config.wave.clone(), channels)?;
        Ok(self)
    }

    /// Starts the clip at `start` on the timeline. A clip's node is placed for
    /// its life; its window can be moved
    /// ([`VoiceNodeControls::window_cell`]), never taken away.
    pub fn at(mut self, start: Beat) -> Self {
        self.window.start = start;
        self
    }

    /// The clip's level, linear (unity is `Amplitude::new(1.0)`).
    ///
    /// # Errors
    ///
    /// [`GainError::NotFinite`] for a NaN or infinite gain.
    pub fn gain(mut self, gain: Amplitude) -> Result<Self, GainError> {
        GainError::check(gain)?;
        self.gain = gain;
        Ok(self)
    }

    /// The clip's varispeed (pitch follows the rate).
    pub fn speed(mut self, speed: PlaybackRate) -> Self {
        self.speed = speed;
        self
    }

    /// Loops the clip over `looped`; a clip plays once without it.
    pub fn looped(mut self, looped: Loop) -> Self {
        self.loop_ = Some(looped);
        self
    }

    /// The node this clip is, placed and set.
    fn into_node(self) -> VoiceNode<F> {
        let Self {
            tier,
            window,
            gain,
            speed,
            loop_,
        } = self;
        fn looped<F: SamplerFloat, D: VoiceDrive>(
            config: VoiceNodeConfig<F, D>,
            setting: Option<Loop>,
        ) -> VoiceNodeConfig<F, D> {
            match setting {
                Some(looped) => config.looped(looped),
                None => config,
            }
        }
        match tier {
            Tier::Resident { config } => {
                let source = config.window(window).gain(gain).speed(speed);
                let config = VoiceNodeConfig::placed(source)
                    .expect("a clip's gain is checked at the call that sets it");
                VoiceNode::from(looped(config, loop_))
            }
            Tier::Streamed { reader, stream } => {
                let voice = DiskVoice::from_reader(*reader, window);
                let config = VoiceNodeConfig::streaming(voice, stream, gain, StretchFactor::UNITY, Cents::new(0.0))
                    .expect("a clip's gain is checked at the call that sets it, and its width when it was opened")
                    .speed(speed);
                VoiceNode::from(looped(config, loop_))
            }
        }
    }
}

/// A clip has the params of the node it builds.
/// A resident clip of a wave whose format was chosen at run time, such as a decoded file's:
/// [`Clip::new`] of the wave in its own format.
///
/// The format is `F`'s own or `i16`, `I24` or `i32` ([`ReadsAs`]); a float wave of `F`'s
/// format is moved into an `Arc`, copying its samples once.
///
/// # Errors
///
/// [`PlaceError::Format`] for any other format (the float of the other width, `i8`, an
/// offset-binary format), and [`Clip::new`]'s errors.
impl<F: SamplerFloat> TryFrom<AnyWave> for Clip<F> {
    type Error = PlaceError;

    fn try_from(any: AnyWave) -> Result<Self, PlaceError> {
        match any {
            AnyWave::I16(w) => Self::new(Arc::new(w)),
            AnyWave::I24(w) => Self::new(Arc::new(w)),
            AnyWave::I32(w) => Self::new(Arc::new(w)),
            other if other.format() == F::FORMAT => Self::new(Arc::new(other.into_wave::<F>())),
            other => Err(WrongFormat {
                expected: F::FORMAT,
                found: other.format(),
            }
            .into()),
        }
    }
}

impl<F: SamplerFloat, const P: u16> HasParam<P> for Clip<F>
where
    VoiceNode<F>: HasParam<P>,
{
    type Unit = <VoiceNode<F> as HasParam<P>>::Unit;
}

/// A clip publishes the values of the node it builds.
impl<F: SamplerFloat, K: PublishedKind> HasPublished<K> for Clip<F> where
    VoiceNode<F>: HasPublished<K>
{
}

impl<F: SamplerFloat> IntoNode<F> for Clip<F> {
    type Controls = VoiceNodeControls<F>;

    fn into_parts(self) -> NodeParts<VoiceNodeControls<F>, F> {
        self.into_node().into_parts()
    }
}
