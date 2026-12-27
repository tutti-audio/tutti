//! Recorded sound, and how it is loaded.

use std::collections::TryReserveError;
use std::error::Error;
use std::fmt;
use std::ops::ControlFlow;
use std::sync::Arc;

use tutti_buffers::{AudioBuf, Origin, SignalSpec};
use tutti_graph::{SampleRate, Samples};
use tutti_nodes_stream::{Cause, ClipSource, Conversion, ConversionError, ConversionFailure};
use tutti_rt_panic::catch;

use crate::streaming::StreamedSound;
use crate::task::TaskReporter;
use crate::worker::Job;

/// Recorded sound that clips can play.
///
/// [`Session::load`](crate::Session::load) reads a file into memory.
/// [`Session::stream`](crate::Session::stream) leaves it on the disk, and it is read while it
/// plays.
///
/// A clone is the same sound and takes no more memory. Two are equal if they are clones of one, so
/// comparing them does not look at the frames.
///
/// # Examples
///
/// Sound that a program makes itself:
///
/// ```
/// use tutti_session::Sound;
/// use tutti_session::tutti_buffers::AudioBuf;
/// use tutti_session::tutti_graph::{SampleRate, Samples};
///
/// let click = AudioBuf::from_mono(SampleRate::HZ_48000, &[1.0, 0.5, 0.25]);
/// let click = Sound::from(click);
/// assert_eq!(click.frames(), Samples::new(3));
/// assert_eq!(click, click.clone());
/// ```
#[derive(Clone)]
pub struct Sound(SoundKind);

#[derive(Clone)]
pub(crate) enum SoundKind {
    Loaded(Arc<AudioBuf<f32>>),
    Streamed(Arc<StreamedSound>),
}

impl Sound {
    /// Returns the length in frames.
    #[must_use]
    pub fn frames(&self) -> Samples {
        match &self.0 {
            SoundKind::Loaded(audio) => audio.frames(),
            SoundKind::Streamed(sound) => sound.frames(),
        }
    }

    /// Returns the channels and the sample rate.
    #[must_use]
    pub fn spec(&self) -> SignalSpec {
        match &self.0 {
            SoundKind::Loaded(audio) => audio.spec(),
            SoundKind::Streamed(sound) => sound.spec(),
        }
    }

    pub(crate) fn from_stream(sound: StreamedSound) -> Self {
        Self(SoundKind::Streamed(Arc::new(sound)))
    }

    pub(crate) const fn kind(&self) -> &SoundKind {
        &self.0
    }

    /// Returns the frames, for example to draw them, or `None` for sound that is read while it
    /// plays.
    #[must_use]
    pub fn as_audio(&self) -> Option<&AudioBuf<f32>> {
        match &self.0 {
            SoundKind::Loaded(audio) => Some(audio),
            SoundKind::Streamed(_) => None,
        }
    }
}

/// The frames are taken as they are. If they do not have the sample rate of the session,
/// [`load`](crate::Session::load) a `MemorySource` with them instead, which converts them.
impl From<AudioBuf<f32>> for Sound {
    fn from(audio: AudioBuf<f32>) -> Self {
        Self(SoundKind::Loaded(Arc::new(audio)))
    }
}

impl PartialEq for Sound {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (SoundKind::Loaded(audio), SoundKind::Loaded(other)) => Arc::ptr_eq(audio, other),
            (SoundKind::Streamed(sound), SoundKind::Streamed(other)) => Arc::ptr_eq(sound, other),
            _ => false,
        }
    }
}

impl Eq for Sound {}

impl fmt::Debug for Sound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sound")
            .field("frames", &self.frames())
            .field("spec", &self.spec())
            .field("is_streamed", &self.as_audio().is_none())
            .finish()
    }
}

/// Why a [`Sound`] could not be loaded.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// The source could not be read to its end.
    #[error("the sound could not be read")]
    Read(#[source] Box<dyn Error + Send + Sync>),
    /// The source ended before the length that it said.
    #[error("the sound ended too early")]
    EndedEarly,
    /// The sound cannot be converted to the sample rate of the session.
    #[error("the sound could not be converted")]
    Convert(#[source] ConversionError),
    /// There is not enough memory for the sound, at the length that the source says. Some systems
    /// end the program instead.
    #[error("there is not enough memory for the sound")]
    OutOfMemory(#[source] TryReserveError),
    /// The code of the source panicked, with this message. In a web page, a panic ends the program
    /// instead.
    #[error("the source panicked: {0}")]
    Panicked(String),
    /// The session ended first, or the system gave it no thread.
    #[error("the session has ended, or could not start a thread")]
    Closed,
}

/// Returns the work of loading `source`, which reports to `reporter`.
pub(crate) fn load_job<S>(
    source: S,
    sample_rate: SampleRate,
    mut reporter: TaskReporter<Sound, LoadError>,
) -> Job
where
    S: ClipSource<f32, Error: Send + Sync> + Send + 'static,
{
    let mut loading = Loading::New(source, sample_rate);
    Box::new(move || {
        if reporter.is_task_dropped() {
            return ControlFlow::Break(());
        }
        // The code of the source is the app's.
        let step = catch(|| loading.step());
        let step =
            step.unwrap_or_else(|panic| Err(LoadError::Panicked(panic.message().to_owned())));
        match step {
            Ok(Step::Read(progress)) => {
                reporter.set_progress(progress);
                ControlFlow::Continue(())
            }
            Ok(Step::Done(sound)) => {
                reporter.set_progress(1.0);
                reporter.finish(Ok(sound));
                ControlFlow::Break(())
            }
            Err(error) => {
                reporter.finish(Err(error));
                ControlFlow::Break(())
            }
        }
    })
}

/// A sound that is being loaded.
enum Loading<S> {
    New(S, SampleRate),
    Converting(Box<Conversion<f32, S, AudioBuf<f32>>>),
    Ended,
}

enum Step {
    /// How much is read, from 0 to 1.
    Read(f32),
    Done(Sound),
}

impl<S: ClipSource<f32, Error: Send + Sync>> Loading<S> {
    /// Reads a part of the source.
    fn step(&mut self) -> Result<Step, LoadError> {
        let mut conversion = match std::mem::replace(self, Self::Ended) {
            Self::New(source, sample_rate) => {
                let audio = AudioBuf::with_spec(
                    SignalSpec::new(source.spec().channels, sample_rate),
                    Origin::Stated,
                );
                Box::new(convert(source, audio)?)
            }
            Self::Converting(conversion) => conversion,
            Self::Ended => unreachable!("a job is not called after its end"),
        };
        if conversion.step().map_err(read_error)?.is_break() {
            let (_, audio) = conversion.into_parts();
            return Ok(Step::Done(Sound::from(audio)));
        }
        let (written, length) = (conversion.written().get(), conversion.length().get());
        *self = Self::Converting(conversion);
        Ok(Step::Read(written as f32 / length.max(1) as f32))
    }
}

/// Returns the conversion of `source` into the empty `audio`, with room for all of it.
fn convert<S: ClipSource<f32>>(
    source: S,
    audio: AudioBuf<f32>,
) -> Result<Conversion<f32, S, AudioBuf<f32>>, LoadError> {
    let conversion = Conversion::new(source, audio).map_err(LoadError::Convert)?;
    // The room is made at once, because a buffer that grows as it is filled ends up to twice as
    // large. Only the conversion knows the length.
    let length = conversion.length();
    let (source, mut audio) = conversion.into_parts();
    audio.try_reserve(length).map_err(LoadError::OutOfMemory)?;
    Conversion::new(source, audio).map_err(LoadError::Convert)
}

fn read_error<S, K>(failure: ConversionFailure<S, K>) -> LoadError
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    match failure.cause {
        Cause::Source(error) => LoadError::Read(Box::new(error)),
        Cause::Sink(error) => LoadError::Read(Box::new(error)),
        Cause::SourceEndedEarly => LoadError::EndedEarly,
        _ => unreachable!("a failed conversion is not continued"),
    }
}
