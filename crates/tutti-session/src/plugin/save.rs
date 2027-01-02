//! What a project keeps of a plugin.

use std::error::Error as StdError;
use std::fmt;

use tutti_plugin::{Error, ErrorKind, PluginSource};
use tutti_plugin_slot::tutti_plugin_types::TryWaitError;
use tutti_plugin_slot::{Call, SaveError, SavedSlot};

use crate::sample::SessionSample;
use crate::task::{Task, TaskReporter};

use super::Plugin;
use super::work::Request;

/// What a project keeps of one plugin: where it is loaded from, its state and its knobs.
///
/// [`Plugin::save`] makes it and [`Session::load_saved_plugin`] takes it. With the feature
/// `serde` it can be written to a file.
///
/// [`Session::values`] holds no knob of a plugin, so saving a project is `values` and the `save`
/// of each plugin.
///
/// [`Session::load_saved_plugin`]: crate::Session::load_saved_plugin
/// [`Session::values`]: crate::Session::values
///
/// # Examples
///
/// ```no_run
/// # #[cfg(feature = "serde")]
/// # fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
/// std::fs::write("synth.json", serde_json::to_string(&synth.save().wait()?)?)?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct SavedPlugin {
    /// Where the plugin was loaded from.
    pub source: PluginSource,
    /// The plugin's state, its knobs, its ports and what else is kept of it.
    pub slot: SavedSlot,
}

/// A plugin that did not give its state: it ended, hung or refused while it was asked.
///
/// It still has what is known of the plugin, which [`into_saved`](Self::into_saved) gives: the
/// knobs as they are, over the last state that the plugin did give. That is older than what the
/// plugin had changed by itself, so the app says whether to write it over a saved project.
///
/// # Examples
///
/// Keeping what there is:
///
/// ```no_run
/// # fn example(synth: tutti_session::Plugin) {
/// let saved = synth.save().wait().unwrap_or_else(|error| {
///     eprintln!("{error}");
///     error.into_saved()
/// });
/// # let _ = saved;
/// # }
/// ```
#[derive(Debug)]
pub struct SavePluginError {
    error: Error,
    saved: Box<SavedPlugin>,
}

impl SavePluginError {
    fn new(error: Error, saved: SavedPlugin) -> Self {
        Self {
            error,
            saved: Box::new(saved),
        }
    }

    /// Returns why the plugin gave no state.
    #[must_use]
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// Returns what is known of the plugin.
    #[must_use]
    pub fn saved(&self) -> &SavedPlugin {
        &self.saved
    }

    /// Returns what is known of the plugin, and gives up the error.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{SavePluginError, SavedPlugin};
    ///
    /// /// Keeps what is known, where an older file is worth less.
    /// fn keep(error: SavePluginError) -> SavedPlugin {
    ///     eprintln!("saved without the plugin's own state: {}", error.error());
    ///     error.into_saved()
    /// }
    /// ```
    #[must_use]
    pub fn into_saved(self) -> SavedPlugin {
        *self.saved
    }
}

impl fmt::Display for SavePluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the plugin gave no state to save")
    }
}

impl StdError for SavePluginError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.error)
    }
}

impl<F: SessionSample> Plugin<F> {
    /// Saves the plugin: its state and its knobs.
    ///
    /// It gets everything a project needs, also of a plugin that is loading, is not patched or
    /// was never found: then it is what the slot was given. The task keeps the plugin until the
    /// save is answered, and the save goes on if the task is dropped.
    ///
    /// A plugin can take long over its state. The limit of a long call ends that, which is 300
    /// seconds unless [`Plugins::with_timeouts`](crate::Plugins::with_timeouts) says otherwise with
    /// `Timeouts::with_load`: the plugin's process is killed, the task fails and the plugin has
    /// ended. An app that would rather not wait so long gives up with [`Task::wait_timeout`]. That
    /// stops nothing: the save is still under way, the task can be waited for again, and a later
    /// save waits behind this one.
    ///
    /// # Errors
    ///
    /// The task fails with a [`SavePluginError`] when the plugin ends, hangs or refuses while it
    /// is asked. The error still has what is known, so the app chooses whether to keep it.
    ///
    /// A plugin that had ended before this call is not asked: the task ends well, with what is
    /// known of it, which is older than what the plugin had changed by itself. An app learns of
    /// the end from [`PluginEvent::Ended`](crate::PluginEvent::Ended) or [`ready`](Self::ready).
    ///
    /// [`wait`](Task::wait) panics on the thread of the plugins, which is where the task of a
    /// plugin wakes.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// let saved = synth.save().wait()?;
    /// assert_eq!(saved.source, *synth.source());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Telling the user of a plugin that is slow, and waiting on:
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use tutti_session::WaitTimeoutError;
    ///
    /// # fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// let mut saving = synth.save();
    /// let saved = match saving.wait_timeout(Duration::from_secs(5)) {
    ///     Ok(saved) => saved,
    ///     Err(WaitTimeoutError::Timeout) => {
    ///         eprintln!("the plugin is still saving");
    ///         saving.wait()?
    ///     }
    ///     Err(error) => return Err(error.into()),
    /// };
    /// # let _ = saved;
    /// # Ok(())
    /// # }
    /// ```
    pub fn save(&self) -> Task<SavedPlugin, SavePluginError> {
        let (reporter, task) = Task::new(ended_save);
        let task = task.guard_plugin_wait();
        let (call, at_call) = {
            let mut state = self.record.state.lock();
            let slot = state.slot.to_saved();
            let at_call = SavedPlugin {
                source: self.record.source.clone(),
                slot,
            };
            (state.slot.save(), at_call)
        };
        let mut pending = PendingSave::new(self.clone(), call, reporter, at_call);
        // A slot with no plugin has answered already. Nothing is locked here.
        match pending.take_answer() {
            Some(end) => end(),
            None => self.record.ask(Request::Save(Box::new(pending))),
        }
        task
    }
}

/// What a task of a save says that nobody ended. [`PendingSave`] ends every one with what it has.
fn ended_save() -> SavePluginError {
    let nothing = SavedPlugin {
        source: PluginSource::new(""),
        slot: SavedSlot::default(),
    };
    let gone = Error::new(ErrorKind::Gone, "the thread of the plugins ended");
    SavePluginError::new(gone, nothing)
}

/// A save that the slot was asked for and has not answered.
///
/// It keeps the plugin until then. Dropped with no answer, as when the plugin's thread is gone,
/// it ends its task with what the slot had when the save was asked for.
pub(super) struct PendingSave<F: SessionSample> {
    pub(super) plugin: Plugin<F>,
    call: Call<SavedSlot, SaveError>,
    /// `None` once the task is ended.
    unended: Option<UnendedSave>,
}

struct UnendedSave {
    reporter: TaskReporter<SavedPlugin, SavePluginError>,
    at_call: SavedPlugin,
}

impl<F: SessionSample> PendingSave<F> {
    pub(super) fn new(
        plugin: Plugin<F>,
        call: Call<SavedSlot, SaveError>,
        reporter: TaskReporter<SavedPlugin, SavePluginError>,
        at_call: SavedPlugin,
    ) -> Self {
        Self {
            plugin,
            call,
            unended: Some(UnendedSave { reporter, at_call }),
        }
    }

    /// Returns what ends the task, if the slot has answered. It is to be called with nothing
    /// locked, and then this is to be dropped.
    pub(super) fn take_answer(&mut self) -> Option<impl FnOnce() + use<F>> {
        let answer = self
            .plugin
            .record
            .state
            .lock()
            .slot
            .try_wait(&mut self.call);
        let answer = match answer {
            Ok(slot) => Ok(slot),
            Err(TryWaitError::Failed(error)) => Err(error),
            Err(_) => return None,
        };
        let UnendedSave {
            reporter,
            mut at_call,
        } = self.unended.take()?;
        Some(move || {
            let result = match answer {
                Ok(slot) => {
                    at_call.slot = slot;
                    Ok(at_call)
                }
                Err(error) => {
                    let why = error.error().clone();
                    at_call.slot = error.into_saved();
                    Err(SavePluginError::new(why, at_call))
                }
            };
            reporter.finish(result);
        })
    }
}

impl<F: SessionSample> Drop for PendingSave<F> {
    fn drop(&mut self) {
        if let Some(UnendedSave { reporter, at_call }) = self.unended.take() {
            let gone = Error::new(ErrorKind::Gone, "the thread of the plugins ended");
            reporter.finish(Err(SavePluginError::new(gone, at_call)));
        }
    }
}
