//! Loading instruments on the worker of the session.

use std::ops::ControlFlow;

use tutti_rt_panic::catch;

use crate::sound::LoadError;
use crate::task::TaskReporter;
use crate::worker::Job;

/// A loader of a lower crate that reads an instrument a step at a time.
pub(crate) trait InstrumentLoader: Send + 'static {
    type Instrument: Send + 'static;

    /// Does a part of the load, and breaks once nothing is left.
    fn load_step(&mut self) -> Result<ControlFlow<()>, LoadError>;

    /// Returns how much of the load is done, from 0 to 1.
    fn load_progress(&self) -> f32;

    /// Returns the instrument of a load whose last step broke.
    fn into_instrument(self) -> Result<Self::Instrument, LoadError>;
}

/// Returns the job of the worker that runs `loader` and tells `reporter` what came of it.
pub(crate) fn instrument_job<L: InstrumentLoader>(
    loader: L,
    mut reporter: TaskReporter<L::Instrument, LoadError>,
) -> Job {
    let mut loader = Some(loader);
    Box::new(move || {
        let Some(running) = loader.as_mut() else {
            return ControlFlow::Break(());
        };
        if reporter.is_task_dropped() {
            return ControlFlow::Break(());
        }
        // The source of the loader can be the app's code.
        let loaded = match catch(|| running.load_step()) {
            Ok(Ok(ControlFlow::Continue(()))) => {
                reporter.set_progress(running.load_progress());
                return ControlFlow::Continue(());
            }
            Ok(Ok(ControlFlow::Break(()))) => {
                let finished = loader.take().map(|finished| {
                    catch(|| finished.into_instrument()).unwrap_or_else(|panic| {
                        Err(LoadError::Panicked(panic.message().to_owned()))
                    })
                });
                match finished {
                    Some(loaded) => loaded,
                    None => return ControlFlow::Break(()),
                }
            }
            Ok(Err(error)) => Err(error),
            Err(panic) => Err(LoadError::Panicked(panic.message().to_owned())),
        };
        if loaded.is_ok() {
            reporter.set_progress(1.0);
        }
        reporter.finish(loaded);
        ControlFlow::Break(())
    })
}

/// Returns the error of a file that could not be read.
fn read_error(error: impl std::error::Error + Send + Sync + 'static) -> LoadError {
    LoadError::Read(Box::new(error))
}

#[cfg(feature = "soundfont")]
impl InstrumentLoader for tutti_nodes_soundfont::tutti_soundfont::BankLoader {
    type Instrument = std::sync::Arc<tutti_nodes_soundfont::tutti_soundfont::Bank>;

    fn load_step(&mut self) -> Result<ControlFlow<()>, LoadError> {
        self.step().map_err(read_error)
    }

    fn load_progress(&self) -> f32 {
        self.progress()
    }

    fn into_instrument(self) -> Result<Self::Instrument, LoadError> {
        // Every step is done, so this only takes the bank out.
        self.run().map(std::sync::Arc::new).map_err(read_error)
    }
}

#[cfg(feature = "sfz")]
impl<F, S> InstrumentLoader for tutti_nodes_sfz::LoadSfz<F, S>
where
    F: crate::sample::SessionSample,
    S: tutti_nodes_sfz::tutti_sfz::SampleSource + 'static,
    Self: Send,
{
    type Instrument = std::sync::Arc<tutti_nodes_sfz::LoadedSfz<F>>;

    fn load_step(&mut self) -> Result<ControlFlow<()>, LoadError> {
        self.step().map_err(read_error)
    }

    fn load_progress(&self) -> f32 {
        self.progress()
    }

    fn into_instrument(self) -> Result<Self::Instrument, LoadError> {
        // Every step is done, so this only takes the instrument out.
        self.run().map_err(read_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Task;

    /// Runs the job of `loader` a step at a time, and checks what its task says meanwhile.
    fn assert_progress_goes_up<L: InstrumentLoader>(loader: L) {
        let (reporter, task) = Task::new(|| LoadError::Closed);
        let mut job = instrument_job(loader, reporter);
        assert_eq!(task.progress(), 0.0);
        let mut seen = Vec::new();
        while job().is_continue() {
            seen.push(task.progress());
        }
        assert!(seen.iter().any(|&progress| progress > 0.0), "{seen:?}");
        assert!(seen.is_sorted(), "{seen:?}");
        assert!(seen.iter().all(|&progress| progress < 1.0), "{seen:?}");
        assert_eq!(task.progress(), 1.0);
        assert!(task.wait().is_ok());
    }

    #[cfg(feature = "soundfont")]
    #[test]
    fn a_task_tells_how_far_a_soundfont_is() {
        use tutti_nodes_soundfont::tutti_soundfont::BankLoader;
        use tutti_nodes_soundfont::tutti_soundfont_file as file;
        use tutti_ump::midi1::channel_voice::NoteNumber;

        let mut bank = file::Bank::new(file::InfoText::new("Silence").unwrap());
        let points = file::Pcm::new(vec![0_i16; 200]).unwrap();
        let sample = bank.push_sample(file::Sample {
            name: file::Name::new("silence").unwrap(),
            content: file::Content::Pcm(points),
            sample_rate: 44_100.try_into().unwrap(),
            original_key: NoteNumber::new(69),
            correction: 0,
        });
        let zone = file::InstrumentZone {
            keys: None,
            velocities: None,
            generators: Default::default(),
            sample_generators: Default::default(),
            modulators: Vec::new(),
            sample: sample.unwrap(),
        };
        let instrument = bank.push_instrument(file::Instrument {
            name: file::Name::new("silence").unwrap(),
            global: None,
            zones: vec![zone],
        });
        let mut preset = file::Preset::new(file::Name::new("Silence").unwrap(), 0, 0);
        preset.zones.push(file::PresetZone {
            keys: None,
            velocities: None,
            generators: Default::default(),
            modulators: Vec::new(),
            instrument: instrument.unwrap(),
        });
        bank.push_preset(preset).unwrap();
        let bytes = bank.to_vec().unwrap().0;
        assert_progress_goes_up(BankLoader::new(bytes));
    }

    #[cfg(feature = "sfz")]
    #[test]
    fn a_task_tells_how_far_an_sfz_instrument_is() {
        use std::io;

        use tutti_nodes_sfz::LoadSfz;
        use tutti_nodes_sfz::tutti_sfz::SampleSource;
        use tutti_nodes_sfz::tutti_sfz_file::{self, Limits, NoIncludes, Text};

        struct NoRecordings;

        impl SampleSource for NoRecordings {
            type Reader<'a> = io::Empty;
            type Error = io::Error;

            fn open(&self, _: &Text) -> io::Result<io::Empty> {
                Err(io::ErrorKind::NotFound.into())
            }
        }

        let text = b"<region> sample=*sine";
        let sfz = tutti_sfz_file::parse(text, &mut NoIncludes, &Limits::default()).unwrap();
        assert_progress_goes_up(LoadSfz::<f32, _>::new(sfz, NoRecordings));
    }
}
