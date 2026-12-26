//! Which sound card a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::Thread;

use tutti_audio_device::{
    DeviceError, DeviceErrorKind, OpenError, OpenErrorKind, Output, OutputDevice, Routing,
    StopError, StreamConfig,
};
use tutti_buffers::{ChannelCount, ChannelMap, Speaker};
use tutti_graph::{Renderer, SampleRate, Samples};

use crate::events::Listeners;
use crate::speakers::SpeakerOutput;

/// The sound card that a session plays on, and how, for [`SessionBuilder::output`](crate::SessionBuilder::output).
///
/// The device plays at the session's sample rate if it can. If it cannot, it plays at its own rate and
/// the sound is converted. That takes a little work, delays it by about 130 frames of the lower rate
/// (3 ms at 44.1 kHz, 16 ms at 8 kHz), and removes what is above half of that rate or close to it.
///
/// [`OutputState::Playing`] and [`Event::OutputOpened`] say which rate it is, and
/// [`exact_sample_rate`](Self::exact_sample_rate) refuses such a device instead.
#[derive(Clone)]
pub struct OutputConfig {
    device: Arc<dyn AnyDevice>,
    buffer_size: Option<Samples>,
    /// Whether the device has to play at the session's sample rate.
    is_exact: bool,
}

impl OutputConfig {
    /// Creates the configuration for `device`, with a buffer of the session's largest block.
    ///
    /// The devices of the system are a `tutti_cpal::Device`. Any other kind can implement
    /// [`OutputDevice`].
    #[must_use]
    pub fn new(device: impl OutputDevice + Send + Sync + 'static) -> Self {
        Self {
            device: Arc::new(device),
            buffer_size: None,
            is_exact: false,
        }
    }

    /// Returns the configuration for the default output of the system, or `None` if there is none.
    ///
    /// Some systems move the sound along when the user chooses another default. On the others it stays
    /// on this device until the device is lost or the app calls
    /// [`Session::reopen_output`](crate::Session::reopen_output).
    #[cfg(feature = "cpal")]
    #[must_use]
    pub fn default_device() -> Option<Self> {
        tutti_cpal::Device::default_output().map(Self::new)
    }

    /// Sets how many frames the device asks for at once. Fewer mean less delay, and more risk of
    /// dropouts.
    ///
    /// The device gets the closest size it says it supports, and its own if it refuses that.
    #[must_use]
    pub const fn buffer_size(mut self, frames: Samples) -> Self {
        self.buffer_size = Some(frames);
        self
    }

    /// Refuses a device that cannot play at the session's sample rate, with
    /// [`OutputError::SampleRate`], instead of converting the sound.
    ///
    /// Use it to choose the rate of the session by the device, for example.
    #[must_use]
    pub const fn exact_sample_rate(mut self) -> Self {
        self.is_exact = true;
        self
    }

    /// Opens the device for `renderer`, without playing yet, and returns how it plays too. An error
    /// leaves the renderer there.
    pub(crate) fn open(
        &self,
        renderer: &mut Option<Renderer<f32>>,
        speakers: &[SpeakerOutput],
    ) -> Result<(Output<f32>, StreamConfig), OutputError> {
        let graph = renderer.as_ref().expect("a renderer to play").config();
        let session = graph.sample_rate();
        let frames = self.buffer_size.unwrap_or(graph.max_block().samples());
        let mut config = self.device.config(session)?;
        let device = config.sample_rate;
        if self.is_exact && device != session {
            return Err(OutputError::SampleRate { device, session });
        }
        // At most as long as those of the session.
        let frames = (frames.get() as f64 * device.get() / session.get()) as usize;
        config.buffer_size = Some(Samples::new(frames.max(1)));
        let Some(routing) = routing(speakers, config.channels) else {
            return Err(OutputError::Channels {
                device: config.channels,
                speakers: speakers[0].channels.channels(),
            });
        };
        let taken = renderer.take().expect("a renderer to play");
        match self.device.open(config, routing, taken) {
            Ok(output) => Ok((output, config)),
            Err(refused) => {
                let error = OutputError::from_open(refused.kind());
                *renderer = Some(refused.into_inner());
                Err(error)
            }
        }
    }

    /// Returns the state of a session that plays on this device as `config` says.
    pub(crate) fn playing(&self, config: &StreamConfig) -> OutputState {
        OutputState::Playing {
            device: self.device.to_string(),
            sample_rate: config.sample_rate,
            channels: config.channels,
        }
    }
}

impl fmt::Debug for OutputConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputConfig")
            .field("device", &self.device.to_string())
            .field("buffer_size", &self.buffer_size)
            .field("exact_sample_rate", &self.is_exact)
            .finish()
    }
}

/// An [`OutputDevice`] of any type, which plays what a session renders.
trait AnyDevice: fmt::Display + Send + Sync {
    fn config(&self, sample_rate: SampleRate) -> Result<StreamConfig, DeviceError>;

    fn open(
        &self,
        config: StreamConfig,
        routing: Routing,
        renderer: Renderer<f32>,
    ) -> Result<Output<f32>, OpenError<Renderer<f32>>>;
}

impl<D: OutputDevice + Send + Sync> AnyDevice for D {
    fn config(&self, sample_rate: SampleRate) -> Result<StreamConfig, DeviceError> {
        self.output_config(Some(sample_rate))
    }

    fn open(
        &self,
        config: StreamConfig,
        routing: Routing,
        renderer: Renderer<f32>,
    ) -> Result<Output<f32>, OpenError<Renderer<f32>>> {
        Output::open_resampled(self, config, routing, renderer)
    }
}

/// Returns what plays on a device with `width` channels: the output with the most channels that has
/// a place for each of them. Returns `None` if there is none.
fn routing(outputs: &[SpeakerOutput], width: ChannelCount) -> Option<Routing> {
    let placed = outputs
        .iter()
        .filter_map(|output| Some((output, places(output.channels, width)?)));
    let best = placed.max_by_key(|(output, _)| output.channels.channels());
    // The session's own channels, if nothing says where they belong.
    let straight = outputs
        .first()
        .filter(|own| own.channels.channels() <= width);
    let (output, places) =
        best.or_else(|| straight.map(|own| (own, in_order(own.channels.channels()))))?;
    let mut routing = Routing::new();
    for (from, to) in places {
        routing = routing.connect(output.key, from, to);
    }
    Some(routing)
}

/// Returns the channel of a device with `width` channels for each of `channels`, or `None` if it has
/// no speaker for one.
fn places(channels: ChannelMap, width: ChannelCount) -> Option<Vec<(u16, u16)>> {
    let count = channels.channels();
    if channels == ChannelMap::MONO {
        // Both front speakers.
        return Some((0..u16::from(width).min(2)).map(|to| (0, to)).collect());
    }
    if count >= width {
        return (count == width).then(|| in_order(count));
    }
    // A device does not say which speakers it has, so they are the usual ones for its width.
    let (ChannelMap::Speakers(from), ChannelMap::Speakers(device)) =
        (channels, ChannelMap::default_for(width))
    else {
        return Some(in_order(count));
    };
    let place = |&speaker: &Speaker| {
        // One pair behind the listener is that at the sides or at the back.
        let other = speaker.counterpart();
        let other = other.filter(|&other| from.index_of(other).is_none());
        let to = device.index_of(speaker);
        to.or_else(|| device.index_of(other?))
    };
    let places: Option<Vec<_>> = from.as_slice().iter().map(place).collect();
    let places = places?.into_iter().map(|to| to.get() as u16);
    Some((0..).zip(places).collect())
}

/// Returns each channel at the same place.
fn in_order(channels: ChannelCount) -> Vec<(u16, u16)> {
    (0..u16::from(channels))
        .map(|channel| (channel, channel))
        .collect()
}

/// Why a session does not play on a sound card.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputError {
    /// There is no output device, or the app gave none.
    #[error("there is no output device")]
    NoDevice,
    /// The function given to [`SessionBuilder::output`](crate::SessionBuilder::output) panicked.
    #[error("the function that chooses the output device panicked")]
    FindPanicked,
    /// The device cannot play at the sample rate of the session, and
    /// [`OutputConfig::exact_sample_rate`] asks for it or the two cannot be converted: the session's
    /// rate is not a whole number of hertz, or more than 64 times the device's.
    #[error("the device plays at {} Hz, and the session at {} Hz", .device.get(), .session.get())]
    SampleRate {
        /// The rate that the device has by default.
        device: SampleRate,
        /// The rate of the session.
        session: SampleRate,
    },
    /// The device has fewer channels than the speakers, and theirs are numbered or ambisonic, or of an
    /// unknown speaker: nothing says how to mix them down. A node can, before the [`Speakers`](crate::Speakers).
    #[error("the device has {} channels, and the speakers {}, which cannot be mixed down", .device.count(), .speakers.count())]
    Channels {
        /// The channels of the device.
        device: ChannelCount,
        /// The channels of the speakers.
        speakers: ChannelCount,
    },
    /// The device could not be opened, or is gone.
    #[error("the output device failed")]
    Device(#[from] DeviceError),
    /// The device has not asked for sound for two seconds.
    #[error("the output device has stopped")]
    Stalled,
    /// The code that renders panicked.
    #[error("the code that renders the sound panicked")]
    Panicked,
    /// The system did not let go of a device that was to be closed.
    #[error("the system did not close the output device")]
    NotClosed,
}

impl OutputError {
    fn from_open(kind: &OpenErrorKind) -> Self {
        match kind {
            OpenErrorKind::Device(error) => Self::Device(error.clone()),
            OpenErrorKind::Rate { device, graph } => Self::SampleRate {
                device: *device,
                session: *graph,
            },
            other => {
                let error = DeviceError::new(DeviceErrorKind::UnsupportedConfig);
                Self::Device(error.with_message(other.to_string()))
            }
        }
    }
}

impl From<StopError> for OutputError {
    fn from(error: StopError) -> Self {
        match error {
            StopError::Panicked => Self::Panicked,
            _ => Self::NotClosed,
        }
    }
}

/// What a session plays on now, from [`Session::output_state`](crate::Session::output_state).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum OutputState {
    /// The session renders [offline](crate::SessionBuilder::offline), and plays on no device.
    Offline,
    /// A device is being opened: the first one, or another one that the app asked for.
    Opening,
    /// The session plays.
    #[non_exhaustive]
    Playing {
        /// The name of the device.
        device: String,
        /// The sample rate of the device. If it is not the session's, the sound is converted.
        sample_rate: SampleRate,
        /// The channels of the device. If they are fewer than those of the speakers, the sound is mixed
        /// down.
        channels: ChannelCount,
    },
    /// Nothing is heard. The session tries again every second, and goes on from where it was.
    /// A patch that was on its way to the lost device is heard first, for one block.
    #[non_exhaustive]
    Lost {
        /// Why.
        error: OutputError,
    },
    /// Nothing is heard any more: the session is closed. Start another one.
    #[non_exhaustive]
    Ended {
        /// Why.
        error: OutputError,
    },
    /// Nothing is heard any more: the [`Driver`](crate::Driver) of the session was dropped.
    Closed,
}

/// Something that happened to a session, from [`Session::events`](crate::Session::events).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// The session plays on a device from now on: the first one, or the next after a loss.
    #[non_exhaustive]
    OutputOpened {
        /// The name of the device.
        device: String,
        /// The sample rate of the device. If it is not the session's, the sound is converted.
        sample_rate: SampleRate,
        /// The channels of the device. If they are fewer than those of the speakers, the sound is mixed
        /// down.
        channels: ChannelCount,
    },
    /// Nothing is heard. The session tries again every second, and goes on from where it was. This is
    /// reported again when the reason changes.
    #[non_exhaustive]
    OutputLost {
        /// Why.
        error: OutputError,
    },
    /// Nothing is heard any more: the session is closed. Start another one.
    #[non_exhaustive]
    OutputEnded {
        /// Why.
        error: OutputError,
    },
    /// The system reported something about the device, which plays on. For example, the sound moved to
    /// another device, or the audio thread got no priority.
    OutputNotice(DeviceError),
}

/// Gives the configuration to open an output with.
pub(crate) type FindOutput = Arc<dyn Fn() -> Option<OutputConfig> + Send + Sync>;

/// What a session and its driver share about the output.
pub(crate) struct SharedOutput {
    pub(crate) events: Listeners<Event>,
    state: Mutex<OutputState>,
    reopen: AtomicBool,
    /// The thread that runs the driver, if one does.
    driver: OnceLock<Thread>,
}

impl SharedOutput {
    pub(crate) const fn new(state: OutputState) -> Self {
        Self {
            events: Listeners::new(),
            state: Mutex::new(state),
            reopen: AtomicBool::new(false),
            driver: OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, OutputState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn state(&self) -> OutputState {
        self.lock().clone()
    }

    /// Changes the state, and reports it if it is another one.
    pub(crate) fn set_state(&self, state: OutputState) {
        let event = match state.clone() {
            OutputState::Offline | OutputState::Opening | OutputState::Closed => None,
            OutputState::Playing {
                device,
                sample_rate,
                channels,
            } => Some(Event::OutputOpened {
                device,
                sample_rate,
                channels,
            }),
            OutputState::Lost { error } => Some(Event::OutputLost { error }),
            OutputState::Ended { error } => Some(Event::OutputEnded { error }),
        };
        let old = std::mem::replace(&mut *self.lock(), state.clone());
        // A device that is opened again is news, even if it is the same one.
        let is_news = old != state || matches!(state, OutputState::Playing { .. });
        if let Some(event) = event.filter(|_| is_news) {
            self.events.send(&event);
        }
    }

    pub(crate) fn reopen(&self) {
        self.reopen.store(true, Ordering::Release);
        self.wake();
    }

    pub(crate) fn take_reopen(&self) -> bool {
        self.reopen.swap(false, Ordering::AcqRel)
    }

    /// Makes the thread that runs the driver look at the session now.
    pub(crate) fn wake(&self) {
        if let Some(thread) = self.driver.get() {
            thread.unpark();
        }
    }

    pub(crate) fn set_driver(&self, thread: Thread) {
        // A driver runs once, so there is no other thread.
        let _ = self.driver.set(thread);
    }
}

impl fmt::Debug for SharedOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state().fmt(f)
    }
}
