//! Which sound card a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::Thread;

use tutti_cpal::cpal::traits::{DeviceTrait, HostTrait};
use tutti_cpal::cpal::{
    self, BufferSize, SampleFormat, StreamConfig, SupportedBufferSize, SupportedStreamConfig,
    SupportedStreamConfigRange,
};
use tutti_cpal::{OpenErrorKind, Output, Routing};
use tutti_graph::{NodeKey, Renderer, SampleRate, Samples};

use crate::events::Listeners;

/// The sound card that a session plays on, and how, for [`Builder::output`](crate::Builder::output).
#[derive(Clone, Debug)]
pub struct OutputConfig {
    device: cpal::Device,
    buffer: Option<Samples>,
}

impl OutputConfig {
    /// Creates the configuration for `device`, with a buffer of the session's largest block.
    #[must_use]
    pub const fn new(device: cpal::Device) -> Self {
        Self {
            device,
            buffer: None,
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
    pub const fn buffer(mut self, frames: Samples) -> Self {
        self.buffer = Some(frames);
        self
    }

    /// Opens the device for `renderer`, without playing yet. An error leaves the renderer there.
    pub(crate) fn open(
        &self,
        renderer: &mut Option<Renderer<f32>>,
        speakers: &SpeakerChannels,
    ) -> Result<Output<f32>, OutputError> {
        let graph = renderer.as_ref().expect("a renderer to play").config();
        let rate = graph.sample_rate();
        let frames = self.buffer.unwrap_or(graph.max_block().samples());
        let frames = u32::try_from(frames.get()).unwrap_or(u32::MAX).max(1);
        let supported = self.stream_config(rate)?;
        let frames = match *supported.buffer_size() {
            SupportedBufferSize::Range { min, max } => frames.max(min).min(max),
            SupportedBufferSize::Unknown => frames,
        };
        let mut config = supported.config();
        config.buffer_size = BufferSize::Fixed(frames);
        match self.open_stream(&supported, config, renderer, speakers) {
            Err(OutputError::Stream(_)) => {
                config.buffer_size = BufferSize::Default;
                self.open_stream(&supported, config, renderer, speakers)
            }
            opened => opened,
        }
    }

    fn open_stream(
        &self,
        supported: &SupportedStreamConfig,
        config: StreamConfig,
        renderer: &mut Option<Renderer<f32>>,
        speakers: &SpeakerChannels,
    ) -> Result<Output<f32>, OutputError> {
        let taken = renderer.take().expect("a renderer to play");
        let rate = taken.config().sample_rate();
        let routing = speakers.routing(config.channels);
        let format = supported.sample_format();
        Output::open(&self.device, config, format, routing, taken).map_err(|refused| {
            let error = OutputError::from_open(refused.kind(), rate);
            *renderer = Some(refused.into_inner());
            error
        })
    }

    /// Returns the configuration of the device that is closest to its own default at `rate`.
    fn stream_config(&self, rate: SampleRate) -> Result<SupportedStreamConfig, OutputError> {
        let is_rate = |other: u32| f64::from(other) == rate.get();
        let default = self.device.default_output_config()?;
        if is_rate(default.sample_rate()) && is_playable(default.sample_format()) {
            return Ok(default);
        }
        let refused = OutputError::SampleRate {
            device: default.sample_rate(),
            session: rate,
        };
        // Any other rate that is not a whole number is none of a device.
        let whole = rate.get() as u32;
        if !is_rate(whole) {
            return Err(refused);
        }
        let configs = self.device.supported_output_configs()?;
        let is_default = |range: &SupportedStreamConfigRange| {
            let channels = range.channels() == default.channels();
            (channels, range.sample_format() == default.sample_format())
        };
        let closest = configs
            .filter(|range| range.contains_rate(whole) && is_playable(range.sample_format()))
            .max_by(|a, b| {
                let order = is_default(a).cmp(&is_default(b));
                order.then_with(|| a.cmp_default_heuristics(b))
            });
        closest
            .and_then(|range| range.try_with_sample_rate(whole))
            .ok_or(if is_rate(default.sample_rate()) {
                OutputError::SampleFormat(default.sample_format())
            } else {
                refused
            })
    }

    pub(crate) fn device_name(&self) -> String {
        self.device.to_string()
    }
}

/// Returns whether `tutti-cpal` has a conversion to `format`. It should say so itself, once it does.
const fn is_playable(format: SampleFormat) -> bool {
    use SampleFormat::{F32, F64, I8, I16, I24, I32, U8, U16, U32};
    matches!(format, F32 | F64 | I8 | I16 | I24 | I32 | U8 | U16 | U32)
}

/// The output of the graph that plays on the device.
pub(crate) struct SpeakerChannels {
    pub(crate) key: NodeKey,
    pub(crate) count: u16,
}

impl SpeakerChannels {
    /// Returns which channel plays where on a device with `width` channels: mono on both front ones,
    /// and everything else straight.
    fn routing(&self, width: u16) -> Routing {
        let routing = Routing::new();
        if self.count == 1 {
            return (0..width.min(2)).fold(routing, |routing, to| routing.connect(self.key, 0, to));
        }
        let channels = 0..width.min(self.count);
        channels.fold(routing, |routing, channel| {
            routing.connect(self.key, channel, channel)
        })
    }
}

/// Why a session does not play on a sound card.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputError {
    /// There is no output device, or the app gave none.
    #[error("there is no output device")]
    NoDevice,
    /// The function given to [`Builder::output`](crate::Builder::output) panicked.
    #[error("the function that chooses the output device panicked")]
    FindPanicked,
    /// The device cannot play at the sample rate of the session.
    #[error("the device plays at {device} Hz, and the session at {} Hz", .session.get())]
    SampleRate {
        /// The rate that the device has by default, in hertz.
        device: u32,
        /// The rate of the session.
        session: SampleRate,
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
                device: *device,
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
    /// The session renders [offline](crate::Builder::offline), and plays on no device.
    Offline,
    /// A device is being opened: the first one, or another one that the app asked for.
    Opening,
    /// The session plays.
    #[non_exhaustive]
    Playing {
        /// The name of the device.
        device: String,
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
            OutputState::Playing { device } => Some(Event::OutputOpened { device }),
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
