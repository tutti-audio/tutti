//! A sound card for the tests: an [`OutputDevice`] that asks for sound when the test says so.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tutti_buffers::{ChannelMap, SampleFormat};
use tutti_session::tutti_audio_device::{
    DeviceError, DeviceErrorKind, OutputCallback, OutputDevice, OutputTime, Reporter, Stream,
    StreamConfig,
};
use tutti_session::tutti_graph::{Float, SampleRate, Samples};

/// Fills a buffer with one value for each channel, frame after frame.
type Render = Box<dyn FnMut(&mut [f32]) + Send>;

#[derive(Clone)]
pub(crate) struct Fake(Arc<Shared>);

struct Shared {
    name: &'static str,
    /// The first is the default.
    rates: Vec<SampleRate>,
    channels: ChannelMap,
    state: Mutex<State>,
    render: Mutex<Option<Render>>,
    reporter: Mutex<Option<Reporter>>,
    /// Runs while the stream is being closed.
    on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct State {
    opened: Option<StreamConfig>,
    opens: usize,
    refuses_to_open: bool,
    refuses_to_play: bool,
    /// The frames it asks for while it starts to play.
    asks_early: usize,
    keeps_callbacks: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Fake {
    /// A stereo device at 48 kHz.
    pub(crate) fn new(name: &'static str) -> Self {
        Self::with(name, &[48_000.0], ChannelMap::STEREO)
    }

    pub(crate) fn with(name: &'static str, rates: &[f64], channels: ChannelMap) -> Self {
        let rates = rates.iter().map(|&rate| SampleRate::new(rate).unwrap());
        Self(Arc::new(Shared {
            name,
            rates: rates.collect(),
            channels,
            state: Mutex::default(),
            render: Mutex::default(),
            reporter: Mutex::default(),
            on_close: Mutex::default(),
        }))
    }

    /// The configuration of the stream that is open.
    pub(crate) fn opened(&self) -> Option<StreamConfig> {
        lock(&self.0.state).opened
    }

    /// How many streams were opened.
    pub(crate) fn opens(&self) -> usize {
        lock(&self.0.state).opens
    }

    /// Refuses to be opened from now on, or no longer.
    pub(crate) fn refuse_to_open(&self, refuses: bool) {
        lock(&self.0.state).refuses_to_open = refuses;
    }

    /// Refuses to play from now on, or no longer.
    pub(crate) fn refuse_to_play(&self, refuses: bool) {
        lock(&self.0.state).refuses_to_play = refuses;
    }

    /// Asks for `frames` frames already while it starts to play.
    pub(crate) fn ask_early(&self, frames: usize) {
        lock(&self.0.state).asks_early = frames;
    }

    /// Runs `code` while the next stream is being closed.
    pub(crate) fn on_close(&self, code: impl FnOnce() + Send + 'static) {
        *lock(&self.0.on_close) = Some(Box::new(code));
    }

    /// Does not let go of the callback when the stream is closed.
    pub(crate) fn keep_callbacks(&self) {
        lock(&self.0.state).keeps_callbacks = true;
    }

    /// Asks for `frames` frames and returns them, one channel after the other in each frame. They are
    /// 9 if no stream is open.
    pub(crate) fn ask(&self, frames: usize) -> Vec<f32> {
        let mut buffer = vec![9.0; frames * self.0.channels.channels().count()];
        if let Some(render) = &mut *lock(&self.0.render) {
            render(&mut buffer);
        }
        buffer
    }

    /// Reports an error of `kind`, as the system does.
    pub(crate) fn report(&self, kind: DeviceErrorKind) {
        if let Some(reporter) = &*lock(&self.0.reporter) {
            reporter.error(DeviceError::new(kind));
        }
    }

    /// Lets go of the callback without a word.
    pub(crate) fn close(&self) {
        let render = lock(&self.0.render).take();
        let reporter = lock(&self.0.reporter).take();
        drop((render, reporter));
    }
}

impl fmt::Display for Fake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.name)
    }
}

impl OutputDevice for Fake {
    fn output_config(&self, wanted: Option<SampleRate>) -> Result<StreamConfig, DeviceError> {
        let mut rates = self.0.rates.iter().copied();
        let sample_rate = rates.find(|rate| Some(*rate) == wanted);
        Ok(StreamConfig {
            channels: self.0.channels,
            sample_rate: sample_rate.unwrap_or(self.0.rates[0]),
            format: SampleFormat::F32,
            buffer_size: None,
        })
    }

    fn open_output<F: Float>(
        &self,
        config: StreamConfig,
        mut callback: OutputCallback<F>,
        reporter: Reporter,
    ) -> Result<Box<dyn Stream>, DeviceError> {
        let mut state = lock(&self.0.state);
        if state.refuses_to_open {
            return Err(DeviceError::new(DeviceErrorKind::Busy));
        }
        state.opened = Some(config);
        state.opens += 1;
        *lock(&self.0.render) = Some(Box::new(move |buffer| {
            callback.render(buffer, OutputTime::default(), |value: f32| value);
        }));
        *lock(&self.0.reporter) = Some(reporter);
        Ok(Box::new(FakeStream(self.clone())))
    }
}

struct FakeStream(Fake);

impl Stream for FakeStream {
    fn play(&self) -> Result<(), DeviceError> {
        let state = lock(&self.0.0.state);
        let (refuses, early) = (state.refuses_to_play, state.asks_early);
        drop(state);
        if refuses {
            return Err(DeviceError::new(DeviceErrorKind::Busy));
        }
        if early > 0 {
            self.0.ask(early);
        }
        Ok(())
    }

    fn pause(&self) -> Result<(), DeviceError> {
        Ok(())
    }

    fn now(&self) -> Duration {
        Duration::ZERO
    }

    fn buffer_size(&self) -> Option<Samples> {
        self.0.opened()?.buffer_size
    }
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        let on_close = lock(&self.0.0.on_close).take();
        if let Some(code) = on_close {
            code();
        }
        let mut state = lock(&self.0.0.state);
        state.opened = None;
        let keeps = state.keeps_callbacks;
        drop(state);
        if !keeps {
            self.0.close();
        }
    }
}
