//! [`VoiceNodeConfig`]: what a [`VoiceNode`] is built from.

use std::marker::PhantomData;
use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    ForkCause, HasParam, HasParams, HostValues, Initials, NodeConfig, RenderMode, Shared,
};
use tutti_rt::{AtomicCell, Mutex};
use tutti_units::{Amplitude, Cents, PlaybackRate, StretchFactor, UnitAddr, UnitParam};

use super::command::GainError;
use super::command::ask;
use super::disk_voice::DiskVoice;
use super::home::{Home, Seat};
use super::loop_span::Loop;
use super::memory_source::{MemorySource, MemorySourceConfig, PlacedWave, VoiceWindow};
use super::node::{
    DirectionKind, LoopingKind, SpeedKind, VoiceNode, VoiceNodeError, apply_loop, apply_speed,
};
use super::node_controls::{DriveCells, Steering, StreamHold};
use super::slot::stretch_wanted;
use super::types::{PlayDirection, Playback, Voice, VoiceSource};
use crate::SamplerFloat;
use crate::streamer::StreamHandle;

use super::node::sealed;

/// How a [`VoiceNodeConfig`] drives its voice, fixed by the type: [`Free`],
/// [`Placed`] or [`Streamed`]. The trait is sealed: it names the three, and no
/// downstream crate implements it.
#[expect(
    private_bounds,
    reason = "the sealed supertrait names crate-private values"
)]
pub trait VoiceDrive: sealed::Drive {}

impl<D: sealed::Drive> VoiceDrive for D {}

/// A drive that places the voice on the transport at a window: [`Placed`] or
/// [`Streamed`]. Sealed as [`VoiceDrive`] is.
///
/// A downstream type is no drive:
///
/// ```compile_fail,E0277
/// # use tutti_sampler::Windowed;
/// #[derive(Clone, Debug)]
/// struct Mine;
/// impl Windowed for Mine {}
/// ```
#[expect(
    private_bounds,
    reason = "the sealed supertrait names crate-private values"
)]
pub trait Windowed: sealed::Windowed {}

/// A voice on its own cursor, played and stopped through its steering.
#[derive(Clone, Copy, Debug)]
pub struct Free;
/// A resident voice on the transport, at a window.
#[derive(Clone, Copy, Debug)]
pub struct Placed;
/// A disk voice, on the transport at the window it was built at.
#[derive(Clone, Copy, Debug)]
pub struct Streamed;

impl sealed::Windowed for Placed {}
impl sealed::Windowed for Streamed {}
impl Windowed for Placed {}
impl Windowed for Streamed {}

/// What the voice reads.
#[derive(Clone)]
pub(crate) enum Form<F: SamplerFloat> {
    /// A resident wave.
    Memory(PlacedWave<F>),
    /// A stream, read through its voice. The voice has one ring reader, which
    /// the config's [`Home`] keeps: a node takes it at build, or waits for it, and hands it back
    /// when it drops. A stream is control-thread only (its drop sends on a
    /// bounded queue): the node's cells hold it until its controls take it, and
    /// the node holds none after.
    Streamed {
        home: Shared<Mutex<Home<F>>>,
        stream: Shared<Mutex<StreamHandle<F>>>,
    },
}

/// The same form: one wave allocation at one width and placement, or one stream.
/// The voice of a streamed form is the stream's own reader, so the stream is its
/// identity. Allocation-free: a pool asks it on the audio thread.
impl<F: SamplerFloat> PartialEq for Form<F> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Memory(a), Self::Memory(b)) => a == b,
            (Self::Streamed { stream: a, .. }, Self::Streamed { stream: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// The values of a node's drive that the controls write and the node applies: the
/// drive's own (a free voice's steering, a windowed voice's window), the loop,
/// the direction and the varispeed. Each lives here once; [`Playback`] is only
/// assembled from them.
pub(crate) struct DriveValues<D: VoiceDrive> {
    pub(crate) value: D::Value,
    pub(crate) looping: Option<Loop>,
    pub(crate) direction: PlayDirection,
    pub(crate) speed: PlaybackRate,
}

impl<D: VoiceDrive> DriveValues<D> {
    /// The drive's `value`, playing once forwards at normal speed.
    fn at(value: D::Value) -> Self {
        Self {
            value,
            looping: None,
            direction: PlayDirection::Forward,
            speed: PlaybackRate::UNITY,
        }
    }
}

impl<D: VoiceDrive> Clone for DriveValues<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D: VoiceDrive> Copy for DriveValues<D> {}

impl<D: VoiceDrive> PartialEq for DriveValues<D> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
            && self.looping == other.looping
            && self.direction == other.direction
            && self.speed == other.speed
    }
}

/// What a [`VoiceNode`] is built from: a voice. Its gain, speed and loop are its
/// source config's (a streamed voice's gain is a constructor argument), and
/// each lives in the config's own fields from then on. `VoiceNode::from` builds
/// it, and cannot fail: the constructor has checked the gain and the width.
///
/// The type says how the voice is driven, for the node's life.
/// [`free`](Self::free) is a [`Free`] voice on its own cursor, with a
/// [`stopped`](Self::stopped) option and no window; [`placed`](Self::placed) is
/// a [`Placed`] voice on the transport at its source's window, with a
/// [`window`](Self::window) option and no steering; [`streaming`](Self::streaming)
/// is a [`Streamed`] voice, placed at its voice's window. An option another
/// drive owns is not written.
///
/// The gain is the node's param ([`UnitParam::Volume`]), and the steering,
/// window, loop, direction and speed are its published values: a change of
/// any is a write to the running node. The wave (by identity), the placement,
/// the stream (by identity), the width, the stretch and the pitch are structure:
/// a change builds a new node.
///
/// ```
/// use std::sync::Arc;
/// use tutti_buffers::ChannelLayout;
/// use tutti_sampler::{MemorySourceConfig, VoiceNode, VoiceNodeConfig, Wave};
/// use tutti_units::{PlaybackRate, SampleRate};
///
/// let wave = Arc::new(Wave::<f32>::new(2, SampleRate::SR_48K));
/// let source = MemorySourceConfig::new(wave, ChannelLayout::STEREO).expect("a stereo wave places");
/// let config = VoiceNodeConfig::free(source)
///     .expect("a finite gain, and a source on its own cursor")
///     .speed(PlaybackRate::of(2.0));
/// let node = VoiceNode::from(config);
/// ```
pub struct VoiceNodeConfig<F: SamplerFloat, D: VoiceDrive = Free> {
    form: Form<F>,
    channels: ChannelLayout,
    gain: Amplitude,
    stretch: StretchFactor,
    pitch: Cents,
    values: DriveValues<D>,
    drive: PhantomData<fn() -> D>,
}

impl<F: SamplerFloat, D: VoiceDrive> Clone for VoiceNodeConfig<F, D> {
    fn clone(&self) -> Self {
        Self {
            form: self.form.clone(),
            channels: self.channels,
            gain: self.gain,
            stretch: self.stretch,
            pitch: self.pitch,
            values: self.values,
            drive: PhantomData,
        }
    }
}

impl<F: SamplerFloat, D: VoiceDrive> VoiceNodeConfig<F, D> {
    /// A config over `form` at `gain`, with the drive's `value` and every other
    /// value at its default.
    fn of(form: Form<F>, channels: ChannelLayout, gain: Amplitude, value: D::Value) -> Self {
        Self {
            form,
            channels,
            gain,
            stretch: StretchFactor::UNITY,
            pitch: Cents::new(0.0),
            values: DriveValues::at(value),
            drive: PhantomData,
        }
    }

    /// The voice's record of the config's gain, speed, loop, direction, stretch
    /// and pitch.
    pub(crate) fn playback(&self) -> Playback {
        Playback {
            gain: self.gain,
            speed: self.values.speed,
            direction: self.values.direction,
            loop_: self.values.looping,
            stretch: self.stretch,
            pitch: self.pitch,
        }
    }

    /// This config with its stretch and pitch at their defaults, and the
    /// stretch and pitch it asked for when they ask for a vocoder: what a
    /// pool's row keeps apart.
    pub(crate) fn split_stretch(mut self) -> (Self, Option<(StretchFactor, Cents)>) {
        let stretch = stretch_wanted(&self.playback()).then_some((self.stretch, self.pitch));
        self.stretch = StretchFactor::UNITY;
        self.pitch = Cents::new(0.0);
        (self, stretch)
    }

    /// This config with `factor` and `pitch` as its stretch and pitch: a pool's row
    /// keeps them apart from the config's.
    pub(crate) fn stretched_by(mut self, factor: StretchFactor, pitch: Cents) -> Self {
        self.stretch = factor;
        self.pitch = pitch;
        self
    }

    /// What the config asks of a voice that is a value: its gain, speed, loop,
    /// direction, stretch and pitch; the window of a placed resident voice (a
    /// streamed voice's is its stream's); and the play state of a free-running one.
    pub(crate) fn asks(&self) -> (Playback, Option<VoiceWindow>, Steering) {
        let (window, steering) = D::asks(self.values.value);
        let window = window.filter(|_| matches!(self.form, Form::Memory(_)));
        (self.playback(), window, steering)
    }

    /// Writes a streamed config's loop and direction to its stream's cells; nothing
    /// for a resident one.
    pub(crate) fn steer_stream(&self) {
        if let Form::Streamed { stream, .. } = &self.form {
            steer_stream(&stream.lock(), self.values.looping, self.values.direction);
        }
    }

    /// This config at varispeed `speed`.
    #[must_use]
    pub fn speed(mut self, speed: PlaybackRate) -> Self {
        self.values.speed = speed;
        self
    }

    /// This config looping over `looped`.
    #[must_use]
    pub fn looped(mut self, looped: Loop) -> Self {
        self.values.looping = Some(looped);
        self
    }

    /// This config reading in `direction`.
    #[must_use]
    pub fn direction(mut self, direction: PlayDirection) -> Self {
        self.values.direction = direction;
        self
    }
}

/// The stretch and pitch options of a memory voice: a streamed voice's are
/// arguments of its constructor, because they are part of its structure.
macro_rules! stretch_options {
    ($drive:ty) => {
        impl<F: SamplerFloat> VoiceNodeConfig<F, $drive> {
            /// This config time-stretched by `stretch`.
            #[must_use]
            pub fn stretch(mut self, stretch: StretchFactor) -> Self {
                self.stretch = stretch;
                self
            }

            /// This config pitch-shifted by `pitch`.
            #[must_use]
            pub fn pitch(mut self, pitch: Cents) -> Self {
                self.pitch = pitch;
                self
            }
        }
    };
}
stretch_options!(Free);
stretch_options!(Placed);

impl<F: SamplerFloat> VoiceNodeConfig<F, Free> {
    /// A config over `source`, free-running. The voice's gain, speed and loop are
    /// the source config's.
    ///
    /// # Errors
    ///
    /// [`VoiceNodeError::Gain`] for a source gain that is not finite, and
    /// [`VoiceNodeError::Placed`] for a source on the transport.
    pub fn free(source: MemorySourceConfig<F>) -> Result<Self, VoiceNodeError> {
        let (placed, gain, speed, looping, window) = source.into_parts();
        if window.is_some() {
            return Err(VoiceNodeError::Placed);
        }
        GainError::check(gain)?;
        let channels = placed.width();
        let mut config = Self::of(Form::Memory(placed), channels, gain, Steering::default());
        config.values.speed = speed;
        config.values.looping = looping;
        Ok(config)
    }

    /// This config starting stopped: the voice is silent until it is played.
    #[must_use]
    pub fn stopped(mut self) -> Self {
        self.values.value.stopped = true;
        self
    }
}

impl<F: SamplerFloat> VoiceNodeConfig<F, Placed> {
    /// A config over `source`, placed on the transport at its window. The voice's
    /// gain, speed and loop are the source config's.
    ///
    /// # Errors
    ///
    /// [`VoiceNodeError::Gain`] for a source gain that is not finite, and
    /// [`VoiceNodeError::Free`] for a source with no window.
    pub fn placed(source: MemorySourceConfig<F>) -> Result<Self, VoiceNodeError> {
        let (placed, gain, speed, looping, window) = source.into_parts();
        let window = window.ok_or(VoiceNodeError::Free)?;
        GainError::check(gain)?;
        let channels = placed.width();
        let mut config = Self::of(Form::Memory(placed), channels, gain, window);
        config.values.speed = speed;
        config.values.looping = looping;
        Ok(config)
    }

    /// This config at `window` of the timeline.
    #[must_use]
    pub fn window(mut self, window: VoiceWindow) -> Self {
        self.values.value = window;
        self
    }
}

impl<F: SamplerFloat> VoiceNodeConfig<F, Streamed> {
    /// A config over a streaming `voice` and the `stream` that feeds it, at
    /// `gain`: the node's controls keep the stream, so the voice sounds for as
    /// long as they live. The gain is an argument because a stream has no source
    /// config to carry one, and a constructor is where it is checked. The stream
    /// is the config's identity: a clone of the config, with its values moved, is
    /// the same structure, and a config over another stream is another node.
    /// `voice` is the one built from the stream's own reader. `stretch` and
    /// `pitch` are arguments rather than options: they are structure, so a
    /// config over one stream is always the same node.
    ///
    /// # Errors
    ///
    /// [`VoiceNodeError::Gain`] for a `gain` that is not finite, and
    /// [`VoiceNodeError::Width`] for a voice the sampler cannot run
    /// ([`voice_width`](crate::voice_width)).
    pub fn streaming(
        voice: DiskVoice<F>,
        stream: StreamHandle<F>,
        gain: Amplitude,
        stretch: StretchFactor,
        pitch: Cents,
    ) -> Result<Self, VoiceNodeError> {
        GainError::check(gain)?;
        let channels = crate::voice_width(ChannelLayout::from_count(voice.width() as u16))?;
        let home = Home::of(voice);
        let window = home.window;
        let config = Self::of(
            Form::Streamed {
                home: Shared::new(Mutex::new(home)),
                stream: Shared::new(Mutex::new(stream)),
            },
            channels,
            gain,
            window,
        );
        Ok(Self {
            stretch,
            pitch,
            ..config
        })
    }
}

// Hand-written: a memory source's config and a stream are not `Debug`. Prints the
// drive and the values.
impl<F: SamplerFloat, D: VoiceDrive> std::fmt::Debug for VoiceNodeConfig<F, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceNodeConfig")
            .field("drive", &std::any::type_name::<D>())
            .field("channels", &self.channels)
            .field("play", &self.playback())
            .finish_non_exhaustive()
    }
}

impl<F: SamplerFloat, D: VoiceDrive> PartialEq for VoiceNodeConfig<F, D> {
    fn eq(&self, other: &Self) -> bool {
        self.same_structure(other) && self.gain == other.gain && self.values == other.values
    }
}

impl<F: SamplerFloat, D: VoiceDrive> NodeConfig<F> for VoiceNodeConfig<F, D> {
    type Node = VoiceNode<F, D>;

    fn build(&self, _: &HostValues) -> VoiceNode<F, D> {
        VoiceNode::from(self.clone())
    }

    /// Compared field by field, without a copy: a pool asks it on the audio thread, where
    /// a copy of a folded source's matrix would allocate.
    fn same_structure(&self, other: &Self) -> bool {
        self.form == other.form
            && self.channels == other.channels
            && self.stretch == other.stretch
            && self.pitch == other.pitch
    }

    fn initials(&self) -> Initials {
        let initials = Initials::new()
            .param(UnitAddr::first(UnitParam::Volume), self.gain.get())
            .published::<LoopingKind>(self.values.looping)
            .published::<DirectionKind>(self.values.direction)
            .published::<SpeedKind>(self.values.speed);
        D::initial(self.values.value, initials)
    }
}

/// A voice's config has the params of the node it describes, in their units: the node's
/// declaration, which names no float.
impl<F: SamplerFloat, D: VoiceDrive, const P: u16> HasParam<P> for VoiceNodeConfig<F, D>
where
    VoiceNode<F, D>: HasParam<P>,
{
    type Unit = <VoiceNode<F, D> as HasParam<P>>::Unit;
}

impl<F: SamplerFloat, D: VoiceDrive, const P: u16> HasParams<P> for VoiceNodeConfig<F, D> where
    VoiceNode<F, D>: HasParams<P>
{
}

/// What a config builds: its voice at the config's values, and how the voice is
/// held.
pub(crate) struct Built<F: SamplerFloat> {
    pub(crate) voice: Voice<F>,
    pub(crate) channels: ChannelLayout,
    /// The stream and the seat of a streamed config's voice; `None` for a resident one.
    pub(crate) held: Option<Held<F>>,
}

/// A streamed voice's hold on its stream's reader.
pub(crate) struct Held<F: SamplerFloat> {
    pub(crate) seat: Seat<F>,
    pub(crate) stream: Arc<Mutex<StreamHandle<F>>>,
    /// Whether the voice has the reader yet; the audio end writes it when it takes it.
    pub(crate) hold: Arc<AtomicCell<StreamHold>>,
}

/// Requests `looped` and `direction` of `stream`, which its streamer reads.
pub(crate) fn steer_stream<F: SamplerFloat>(
    stream: &StreamHandle<F>,
    looped: Option<Loop>,
    direction: PlayDirection,
) {
    ask(stream.looping_cell(), looped);
    ask(stream.direction_cell(), direction);
}

impl<F: SamplerFloat, D: VoiceDrive> VoiceNodeConfig<F, D> {
    /// The voice this config describes. The values start at the config's: a
    /// resident voice takes `play`'s gain, speed and loop over its source's, and a
    /// disk voice's loop and direction are first requested of its stream. A streamed
    /// config's reader is taken, or waited for ([`Home::seat`]). Control side.
    pub(crate) fn built(self) -> Built<F> {
        let (play, window, _) = self.asks();
        let Self { form, channels, .. } = self;
        match form {
            Form::Memory(placed) => Built {
                voice: memory_voice_at(placed, play, window),
                channels,
                held: None,
            },
            Form::Streamed { home, stream } => {
                let (mut disk, seat) = Home::seat(home.arc());
                steer_stream(&stream.lock(), play.loop_, play.direction);
                disk.store_gain(play.gain);
                disk.set_speed(play.speed);
                let hold = Arc::new(AtomicCell::new(if seat.holds() == Some(true) {
                    StreamHold::Holding
                } else {
                    StreamHold::Waiting
                }));
                Built {
                    voice: Voice {
                        source: VoiceSource::Disk(disk),
                        play,
                    },
                    channels,
                    held: Some(Held {
                        seat,
                        stream: Arc::clone(stream.arc()),
                        hold,
                    }),
                }
            }
        }
    }

    /// The voice a fork of a node over this config plays: a copy that shares nothing
    /// with the live one ([`Voice::fork_copy`]), at the config's values.
    pub(crate) fn forked(&self, mode: RenderMode) -> Result<Voice<F>, ForkCause> {
        let (play, window, _) = self.asks();
        match &self.form {
            Form::Memory(placed) => memory_voice_at(placed.clone(), play, window).fork_copy(mode),
            Form::Streamed { home, .. } => {
                let mut voice = Voice {
                    source: VoiceSource::Disk(home.lock().template()),
                    play,
                }
                .fork_copy(mode)?;
                // The fork's detached cells hold what the live cells hold now, which
                // the audio thread writes at its next block: the config's values
                // are the ones in force (the stretch rate is the slot's, per block).
                voice.source.apply_gain(play.gain);
                apply_speed(&mut voice, play.speed);
                Ok(voice)
            }
        }
    }
}

/// A resident voice over `placed` at `play`'s gain, speed and loop, on the transport
/// at `window` when it has one.
fn memory_voice_at<F: SamplerFloat>(
    placed: PlacedWave<F>,
    play: Playback,
    window: Option<VoiceWindow>,
) -> Voice<F> {
    let source = MemorySourceConfig::over(placed);
    let source = match window {
        Some(window) => source.window(window),
        None => source,
    };
    let mut voice = Voice {
        source: VoiceSource::Memory(MemorySource::from(source)),
        play,
    };
    voice.source.apply_gain(play.gain);
    apply_speed(&mut voice, play.speed);
    apply_loop(&mut voice, play.loop_);
    voice
}

/// The node a config describes: its voice, at the config's values. A streamed
/// config's stream waits in the node's cells for its controls to take it.
impl<F: SamplerFloat, D: VoiceDrive> From<VoiceNodeConfig<F, D>> for VoiceNode<F, D> {
    fn from(config: VoiceNodeConfig<F, D>) -> Self {
        let values = config.values;
        let Built {
            voice,
            channels,
            held,
        } = config.built();
        let (stream, seat, hold) = match held {
            Some(Held { seat, stream, hold }) => (Some(stream), seat, Some(hold)),
            None => (None, Seat::Detached, None),
        };
        let mut node = Self::of_voice(voice, channels, DriveCells::new(values, stream));
        node.seat = seat;
        node.hold = hold;
        node
    }
}
