//! How recorded sound is loaded, and what can go wrong with one that is streamed.

use std::collections::TryReserveError;
use std::error::Error;
use std::ops::ControlFlow;

use tutti_buffers::{AudioBuf, Origin, SignalSpec};
use tutti_graph::SampleRate;
use tutti_nodes_clip::ClipSound;
use tutti_nodes_clip::tutti_graph_node::WorkError;
use tutti_rt_panic::catch;
use tutti_stream::{AudioSource, Cause, Conversion, ConversionError, ConversionFailure};

use crate::sample::SessionSample;
use crate::task::TaskReporter;
use crate::worker::Job;

/// Why a sound cannot be read while it plays, from [`Session::stream`](crate::Session::stream).
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StreamError {
    /// The source could not be opened.
    #[error("the sound could not be opened")]
    Open(#[source] WorkError),
    /// The sound has another sample rate than the session.
    /// [`Session::load`](crate::Session::load) converts it.
    #[error("the sound has {sound} frames a second, and the session {session}")]
    Rate {
        /// The rate of the sound.
        sound: SampleRate,
        /// The rate of the session.
        session: SampleRate,
    },
    /// The code that opens the source, or the source itself, panicked, with this message. In a web
    /// page, a panic ends the program instead.
    #[error("the source panicked: {0}")]
    Panicked(String),
    /// The session ended first, or the system gave it no thread.
    #[error("the session has ended, or could not start a thread")]
    Closed,
}

/// Why [`Session::load`](crate::Session::load) could not load a sound, or `load_soundfont` or
/// `load_sfz` an instrument.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// The source could not be read to its end, or is not a file of the kind that is loaded.
    #[error("the sound or instrument could not be read")]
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

/// Returns the work of opening a sound that is read while it plays, which reports to `reporter`.
pub(crate) fn stream_job<F: SessionSample, S, E>(
    open: impl Fn() -> Result<S, E> + Send + Sync + 'static,
    sample_rate: SampleRate,
    reporter: TaskReporter<ClipSound<F>, StreamError>,
    is_closed: impl Fn() -> bool + Send + 'static,
) -> Job
where
    S: AudioSource<F, Error: Send + Sync> + Send + 'static,
    E: Into<Box<dyn Error + Send + Sync>> + 'static,
{
    let mut open = Some(open);
    Box::new(move || {
        if let Some(open) = open.take()
            && !reporter.is_task_dropped()
        {
            // The code of the source is the app's.
            let opened = catch(|| open_streamed_sound(open, sample_rate));
            // If the session ended meanwhile, the task ends as closed when the job is dropped.
            if !is_closed() {
                reporter.finish(opened.unwrap_or_else(|panic| {
                    Err(StreamError::Panicked(panic.message().to_owned()))
                }));
            }
        }
        ControlFlow::Break(())
    })
}

/// Opens a source once, to look at its length and its format.
fn open_streamed_sound<F: SessionSample, S, E>(
    open: impl Fn() -> Result<S, E> + Send + Sync + 'static,
    sample_rate: SampleRate,
) -> Result<ClipSound<F>, StreamError>
where
    S: AudioSource<F, Error: Send + Sync> + Send + 'static,
    E: Into<Box<dyn Error + Send + Sync>> + 'static,
{
    let sound =
        ClipSound::streamed(open).map_err(|error| StreamError::Open(WorkError::new(error)))?;
    if sound.sample_rate() != sample_rate {
        return Err(StreamError::Rate {
            sound: sound.sample_rate(),
            session: sample_rate,
        });
    }
    Ok(sound)
}

/// Returns the work of loading `source`, which reports to `reporter`.
pub(crate) fn load_job<F: SessionSample, S>(
    source: S,
    sample_rate: SampleRate,
    mut reporter: TaskReporter<ClipSound<F>, LoadError>,
) -> Job
where
    S: AudioSource<F, Error: Send + Sync> + Send + 'static,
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
enum Loading<S, F: SessionSample> {
    New(S, SampleRate),
    Converting(Box<Conversion<F, S, AudioBuf<F>>>),
    Ended,
}

enum Step<F: SessionSample> {
    /// How much is read, from 0 to 1.
    Read(f32),
    Done(ClipSound<F>),
}

impl<F: SessionSample, S: AudioSource<F, Error: Send + Sync>> Loading<S, F> {
    /// Reads a part of the source.
    fn step(&mut self) -> Result<Step<F>, LoadError> {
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
            return Ok(Step::Done(ClipSound::from(
                tutti_nodes_clip::ClipAudio::Float(std::sync::Arc::new(audio)),
            )));
        }
        let (written, length) = (conversion.written().get(), conversion.length().get());
        *self = Self::Converting(conversion);
        Ok(Step::Read(written as f32 / length.max(1) as f32))
    }
}

/// Returns the conversion of `source` into the empty `audio`, with room for all of it.
fn convert<F: SessionSample, S: AudioSource<F>>(
    source: S,
    audio: AudioBuf<F>,
) -> Result<Conversion<F, S, AudioBuf<F>>, LoadError> {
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
