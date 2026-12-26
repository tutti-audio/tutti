//! Which sound card a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::Thread;

use tutti_buffers::ChannelCount;
use tutti_cpal::cpal::traits::{DeviceTrait, HostTrait};
use tutti_cpal::cpal::{
    self, BufferSize, SampleFormat, StreamConfig, SupportedBufferSize, SupportedStreamConfig,
    SupportedStreamConfigRange,
};
use tutti_cpal::{OpenErrorKind, Output, Routing, is_supported};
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
#[derive(Clone, Debug)]
pub struct OutputConfig {
    device: cpal::Device,
    buffer_size: Option<Samples>,
    /// Whether the device has to play at the session's sample rate.
    is_exact: bool,
}

impl OutputConfig {
    /// Creates the configuration for `device`, with a buffer of the session's largest block.
    #[must_use]
    pub const fn new(device: cpal::Device) -> Self {
        Self {
            device,
            buffer_size: None,
            is_exact: false,
        }
    }

    /// Returns the configuration for the default output of the system, or `None` if there is none.
    ///
    /// Some systems move the sound along when the user chooses another default. On the others it stays
    /// on this device until the device is lost or the app calls
    /// [`Session::reopen_output`](crate::Session::reopen_output).
    #[must_use]
    pub fn default_device() -> Option<Self> {
        cpal::default_host().default_output_device().map(Self::new)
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

    /// Opens the device for `renderer`, without playing yet, and returns how it plays too. An error leaves the renderer there.
    pub(crate) fn open(
        &self,
        renderer: &mut Option<Renderer<f32>>,
        speakers: &[SpeakerOutput],
    ) -> Result<(Output<f32>, SupportedStreamConfig), OutputError> {
        let graph = renderer.as_ref().expect("a renderer to play").config();
        let rate = graph.sample_rate();
        let frames = self.buffer_size.unwrap_or(graph.max_block().samples());
        let supported = self.stream_config(rate)?;
        let sample_rate = sample_rate(supported.sample_rate());
        // At most as long as those of the session. A float too large for `u32` becomes its maximum.
        let frames = (frames.get() as f64 * sample_rate.get() / rate.get()) as u32;
        let frames = frames.max(1);
        let frames = match *supported.buffer_size() {
            SupportedBufferSize::Range { min, max } => frames.max(min).min(max),
            SupportedBufferSize::Unknown => frames,
        };
        let mut config = supported.config();
        config.buffer_size = BufferSize::Fixed(frames);
        let opened = match self.open_stream(&supported, config, renderer, speakers) {
            Err(OutputError::Stream(_)) => {
                config.buffer_size = BufferSize::Default;
                self.open_stream(&supported, config, renderer, speakers)
            }
            opened => opened,
        };
        opened.map(|output| (output, supported))
    }

    fn open_stream(
        &self,
        supported: &SupportedStreamConfig,
        config: StreamConfig,
        renderer: &mut Option<Renderer<f32>>,
        speakers: &[SpeakerOutput],
    ) -> Result<Output<f32>, OutputError> {
        let Some(routing) = routing(speakers, config.channels) else {
            return Err(OutputError::Channels {
                device: ChannelCount::from_count(config.channels),
                speakers: speakers[0].channels,
            });
        };
        let taken = renderer.take().expect("a renderer to play");
        let rate = taken.config().sample_rate();
        let format = supported.sample_format();
        let opened = Output::open_resampled(&self.device, config, format, routing, taken);
        opened.map_err(|refused| {
            let error = OutputError::from_open(refused.kind(), rate);
            *renderer = Some(refused.into_inner());
            error
        })
    }

    /// Returns the configuration of the device that is closest to its own default, at the rate `session`
    /// if it can be.
    fn stream_config(&self, session: SampleRate) -> Result<SupportedStreamConfig, OutputError> {
        let is_session = |rate: u32| f64::from(rate) == session.get();
        let default = self.device.default_output_config()?;
        if is_session(default.sample_rate()) && is_supported(default.sample_format()) {
            return Ok(default);
        }
        let is_default = |range: &SupportedStreamConfigRange| {
            let channels = range.channels() == default.channels();
            (channels, range.sample_format() == default.sample_format())
        };
        let mut configs: Vec<_> = self.device.supported_output_configs()?.collect();
        configs.retain(|range| is_supported(range.sample_format()));
        // The best is the last one.
        configs.sort_by(|a, b| {
            let order = is_default(a).cmp(&is_default(b));
            order.then_with(|| a.cmp_default_heuristics(b))
        });
        // Any other rate that is not a whole number is none of a device.
        let whole = session.get() as u32;
        let mut best_first = configs.iter().rev().filter(|_| is_session(whole));
        if let Some(config) = best_first.find_map(|range| range.try_with_sample_rate(whole)) {
            return Ok(config);
        }
        if self.is_exact && !is_session(default.sample_rate()) {
            return Err(OutputError::SampleRate {
                device: sample_rate(default.sample_rate()),
                session,
            });
        }
        if is_supported(default.sample_format()) {
            return Ok(default);
        }
        match configs.last().filter(|_| !self.is_exact) {
            Some(best) => {
                let config = best.try_with_standard_sample_rate();
                Ok(config.unwrap_or_else(|| best.with_max_sample_rate()))
            }
            None => Err(OutputError::SampleFormat(default.sample_format())),
        }
    }

    /// Returns the state of a session that plays on this device as `config` says.
    pub(crate) fn playing(&self, config: &SupportedStreamConfig) -> OutputState {
        OutputState::Playing {
            device: self.device.to_string(),
            sample_rate: sample_rate(config.sample_rate()),
            channels: ChannelCount::from_count(config.channels()),
        }
    }
}

/// Returns the rate of a device, which is not zero.
fn sample_rate(hertz: u32) -> SampleRate {
    SampleRate::new(f64::from(hertz.max(1))).expect("a rate above zero")
}

/// Returns what plays on a device with `width` channels: the output with the most channels that fit,
/// straight, or mono on both front ones. Returns `None` if there is none.
fn routing(outputs: &[SpeakerOutput], width: u16) -> Option<Routing> {
    let fits = outputs.iter();
    let fits = fits.filter(|output| output.channels.count() <= usize::from(width));
    let output = fits.max_by_key(|output| output.channels)?;
    let routing = Routing::new();
    if output.channels == ChannelCount::MONO {
        let front = 0..width.min(2);
        return Some(front.fold(routing, |routing, to| routing.connect(output.key, 0, to)));
    }
    let channels = (0..width).take(output.channels.count());
    Some(channels.fold(routing, |routing, channel| {
        routing.connect(output.key, channel, channel)
    }))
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
    /// The device has a sample format that is not supported.
    #[error("the sample format {0} of the device is not supported")]
    SampleFormat(SampleFormat),
    /// The system could not open the device, or reported that it is gone.
    #[error("the output device failed")]
    Stream(#[from] cpal::Error),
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
    fn from_open(kind: &OpenErrorKind, session: SampleRate) -> Self {
        match kind {
            OpenErrorKind::Stream(error) => Self::Stream(error.clone()),
            OpenErrorKind::Format(format) => Self::SampleFormat(*format),
            OpenErrorKind::Rate { device, .. } => Self::SampleRate {
                device: sample_rate(*device),
                session,
            },
            other => Self::Stream(cpal::Error::with_message(
                cpal::ErrorKind::UnsupportedConfig,
                other.to_string(),
            )),
        }
    }
}

impl From<tutti_cpal::StopError> for OutputError {
    fn from(error: tutti_cpal::StopError) -> Self {
        match error {
            tutti_cpal::StopError::Panicked => Self::Panicked,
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
    OutputNotice(cpal::Error),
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
