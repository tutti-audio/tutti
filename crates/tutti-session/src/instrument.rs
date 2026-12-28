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
            Ok(Ok(ControlFlow::Continue(()))) => return ControlFlow::Continue(()),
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

    fn into_instrument(self) -> Result<Self::Instrument, LoadError> {
        // Every step is done, so this only takes the instrument out.
        self.run().map_err(read_error)
    }
}
