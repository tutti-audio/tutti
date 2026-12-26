//! A sound card for the tests: a [`cpal::Device`] that asks for sound when the test says so.

#![allow(unsafe_code, reason = "a test calls the audio callback itself")]

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{
    BufferSize, Data, DeviceDescription, DeviceDescriptionBuilder, DeviceId, Error, ErrorKind,
    InputCallbackInfo, OutputCallbackInfo, OutputStreamTimestamp, SampleFormat, StreamConfig,
    StreamInstant, SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
};

type DataCallback = Box<dyn FnMut(&mut Data, &OutputCallbackInfo) + Send>;
type ErrorCallback = Box<dyn FnMut(Error) + Send>;

#[derive(Clone)]
pub(crate) struct Fake(Arc<Shared>);

struct Shared {
    name: &'static str,
    /// The first is the default.
    formats: Vec<(u32, SampleFormat)>,
    channels: u16,
    state: Mutex<State>,
    data: Mutex<Option<DataCallback>>,
    error: Mutex<Option<ErrorCallback>>,
    /// Runs while the stream is being closed.
    on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct State {
    opened: Option<(StreamConfig, SampleFormat)>,
    opens: usize,
    refuses_fixed: bool,
    refuses_to_play: bool,
    /// It has all rates from this one up to those of its formats.
    lowest_rate: Option<u32>,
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
        Self::with(name, vec![48_000], 2)
    }

    pub(crate) fn with(name: &'static str, rates: Vec<u32>, channels: u16) -> Self {
        let formats = rates.into_iter().map(|rate| (rate, SampleFormat::F32));
        Self::with_formats(name, formats.collect(), channels)
    }

    pub(crate) fn with_formats(
        name: &'static str,
        formats: Vec<(u32, SampleFormat)>,
        channels: u16,
    ) -> Self {
        Self(Arc::new(Shared {
            name,
            formats,
            channels,
            state: Mutex::default(),
            data: Mutex::default(),
            error: Mutex::default(),
            on_close: Mutex::default(),
        }))
    }

    pub(crate) fn device(&self) -> cpal::Device {
        cpal::platform::CustomDevice::from_device(self.clone()).into()
    }

    /// The configuration of the stream that is open.
    pub(crate) fn opened(&self) -> Option<StreamConfig> {
        lock(&self.0.state).opened.map(|(config, _)| config)
    }

    pub(crate) fn opened_format(&self) -> Option<SampleFormat> {
        lock(&self.0.state).opened.map(|(_, format)| format)
    }

    /// How many streams were opened.
    pub(crate) fn opens(&self) -> usize {
        lock(&self.0.state).opens
    }

    /// Refuses every buffer size but its own.
    pub(crate) fn refuse_fixed_buffer(&self) {
        lock(&self.0.state).refuses_fixed = true;
    }

    /// Has all rates from `rate` up to those of its formats.
    pub(crate) fn play_from(&self, rate: u32) {
        lock(&self.0.state).lowest_rate = Some(rate);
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

    /// Does not let go of the callbacks when the stream is closed.
    pub(crate) fn keep_callbacks(&self) {
        lock(&self.0.state).keeps_callbacks = true;
    }

    /// Asks for `frames` frames and returns them, one channel after the other in each frame. They are
    /// 9 if no stream is open.
    pub(crate) fn ask(&self, frames: usize) -> Vec<f32> {
        let mut buffer = vec![9.0_f32; frames * usize::from(self.0.channels)];
        let at = StreamInstant::new(1, 0);
        let info = OutputCallbackInfo::new(OutputStreamTimestamp {
            callback: at,
            playback: at,
        });
        // SAFETY: the pointer and the length are those of `buffer`, its values have the format, and
        // `data` is gone before `buffer` is used again.
        let mut data = unsafe {
            Data::from_parts(buffer.as_mut_ptr().cast(), buffer.len(), SampleFormat::F32)
        };
        if let Some(call) = &mut *lock(&self.0.data) {
            call(&mut data, &info);
        }
        buffer
    }

    /// Reports `kind`, as the system does.
    pub(crate) fn report(&self, kind: ErrorKind) {
        if let Some(call) = &mut *lock(&self.0.error) {
            call(Error::new(kind));
        }
    }
}

impl Fake {
    /// Lets go of the callbacks without a word.
    pub(crate) fn close(&self) {
        let data = lock(&self.0.data).take();
        let error = lock(&self.0.error).take();
        drop((data, error));
    }
}

impl DeviceTrait for Fake {
    type SupportedInputConfigs = std::iter::Empty<SupportedStreamConfigRange>;
    type SupportedOutputConfigs = std::vec::IntoIter<SupportedStreamConfigRange>;
    type Stream = Stream;

    fn description(&self) -> Result<DeviceDescription, Error> {
        Ok(DeviceDescriptionBuilder::new(self.0.name).build())
    }

    fn id(&self) -> Result<DeviceId, Error> {
        Err(Error::new(ErrorKind::UnsupportedOperation))
    }

    fn supported_input_configs(&self) -> Result<Self::SupportedInputConfigs, Error> {
        Ok(std::iter::empty())
    }

    fn supported_output_configs(&self) -> Result<Self::SupportedOutputConfigs, Error> {
        let lowest = lock(&self.0.state).lowest_rate;
        let range = |channels, (rate, format): &(u32, SampleFormat)| {
            let min = lowest.unwrap_or(*rate);
            let buffer = SupportedBufferSize::Range { min: 64, max: 1024 };
            SupportedStreamConfigRange::new(channels, min, *rate, buffer, *format)
        };
        // Also with more channels than it has by default.
        let formats = self.0.formats.iter();
        let all = formats.flat_map(|one| [self.0.channels, 8].map(|channels| range(channels, one)));
        Ok(all.collect::<Vec<_>>().into_iter())
    }

    fn default_input_config(&self) -> Result<SupportedStreamConfig, Error> {
        Err(Error::new(ErrorKind::UnsupportedOperation))
    }

    fn default_output_config(&self) -> Result<SupportedStreamConfig, Error> {
        let mut all = self.supported_output_configs()?;
        let first = all.next().expect("a device has a rate");
        Ok(first.with_max_sample_rate())
    }

    fn build_input_stream_raw<D, E>(
        &self,
        _: StreamConfig,
        _: SampleFormat,
        _: D,
        _: E,
        _: Option<Duration>,
    ) -> Result<Stream, Error>
    where
        D: FnMut(&Data, &InputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        Err(Error::new(ErrorKind::UnsupportedOperation))
    }

    fn build_output_stream_raw<D, E>(
        &self,
        config: StreamConfig,
        format: SampleFormat,
        data: D,
        error: E,
        _: Option<Duration>,
    ) -> Result<Stream, Error>
    where
        D: FnMut(&mut Data, &OutputCallbackInfo) + Send + 'static,
        E: FnMut(Error) + Send + 'static,
    {
        let mut state = lock(&self.0.state);
        if state.refuses_fixed && config.buffer_size != BufferSize::Default {
            return Err(Error::new(ErrorKind::UnsupportedConfig));
        }
        state.opened = Some((config, format));
        state.opens += 1;
        *lock(&self.0.data) = Some(Box::new(data));
        *lock(&self.0.error) = Some(Box::new(error));
        Ok(Stream(self.clone()))
    }
}

pub(crate) struct Stream(Fake);

impl StreamTrait for Stream {
    fn play(&self) -> Result<(), Error> {
        let state = lock(&self.0.0.state);
        let (refuses, early) = (state.refuses_to_play, state.asks_early);
        drop(state);
        if refuses {
            return Err(Error::new(ErrorKind::DeviceBusy));
        }
        if early > 0 {
            self.0.ask(early);
        }
        Ok(())
    }

    fn pause(&self) -> Result<(), Error> {
        Ok(())
    }

    fn now(&self) -> StreamInstant {
        StreamInstant::new(1, 0)
    }

    fn buffer_size(&self) -> Result<u32, Error> {
        match self.0.opened().map(|config| config.buffer_size) {
            Some(BufferSize::Fixed(frames)) => Ok(frames),
            _ => Err(Error::new(ErrorKind::UnsupportedOperation)),
        }
    }
}

impl Drop for Stream {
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

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name)
    }
}

// A `DeviceTrait` asks for these.
impl std::fmt::Display for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name)
    }
}

impl PartialEq for Fake {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Fake {}

impl std::hash::Hash for Fake {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}
