//! Work whose result the app waits for.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use tutti_rt_metrics::{Gauge, GaugeWriter, gauge};

use crate::completion::Completion;

/// Work that the session does beside the sound, such as [loading](crate::Session::load) a file. It
/// ends with a `T`, or with an `E` that says why not.
///
/// The work has begun when the app gets the task. The task is a future: await it, or call
/// [`wait`](Self::wait). Dropping it stops the work.
///
/// # Examples
///
/// A user interface that draws frames shows how far a file is:
///
/// ```
/// use tutti_session::{ClipSound, LoadError, Task};
///
/// struct Loading {
///     task: Option<Task<ClipSound, LoadError>>,
/// }
///
/// impl Loading {
///     /// Draws a frame, and returns the sound when it is there.
///     fn show(&mut self, draw_bar: impl FnOnce(f32)) -> Option<Result<ClipSound, LoadError>> {
///         let task = self.task.take_if(|task| task.is_finished());
///         if let Some(task) = &self.task {
///             draw_bar(task.progress());
///         }
///         // It does not block, because the task is finished.
///         task.map(Task::wait)
///     }
/// }
/// ```
#[must_use = "the work stops when the task is dropped"]
pub struct Task<T, E> {
    completion: Arc<Completion<Result<T, E>>>,
    progress: Gauge<f32>,
}

impl<T, E> Task<T, E> {
    /// Creates a task, and what the work reports to. If that is dropped before the work is done,
    /// the task ends with what `closed_error` returns.
    pub(crate) fn new(closed_error: fn() -> E) -> (TaskReporter<T, E>, Self) {
        let completion = Arc::new(Completion::new());
        let (progress_writer, progress) = gauge(0.0);
        let reporter = TaskReporter {
            completion: Arc::downgrade(&completion),
            progress: progress_writer,
            closed_error,
        };
        let task = Self {
            completion,
            progress,
        };
        (reporter, task)
    }

    /// Returns whether the work has ended, so that [`wait`](Self::wait) returns at once.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.completion.is_complete()
    }

    /// Returns how much of the work is done, from 0 to 1.
    #[must_use]
    pub fn progress(&self) -> f32 {
        self.progress.get()
    }

    /// Blocks until the work has ended, and returns its result.
    ///
    /// In async code, use `task.await` instead.
    ///
    /// # Errors
    ///
    /// Why the work failed.
    ///
    /// # Panics
    ///
    /// If the work has not ended, and this is called in a web page, which cannot wait. Use the
    /// future there. Or if this is called in the function that
    /// [finds the devices](crate::SessionBuilder::output_devices). Or if the result has been taken
    /// already, by a poll of the future.
    pub fn wait(self) -> Result<T, E> {
        self.completion.wait()
    }
}

impl<T, E> Future for Task<T, E> {
    type Output = Result<T, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.completion.poll(cx)
    }
}

impl<T, E> fmt::Debug for Task<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("is_finished", &self.is_finished())
            .field("progress", &self.progress())
            .finish()
    }
}

/// What the work of a [`Task`] reports to.
pub(crate) struct TaskReporter<T, E> {
    completion: Weak<Completion<Result<T, E>>>,
    progress: GaugeWriter<f32>,
    closed_error: fn() -> E,
}

impl<T, E> TaskReporter<T, E> {
    /// Returns whether the app has dropped the task, and wants no result.
    pub(crate) fn is_task_dropped(&self) -> bool {
        self.completion.strong_count() == 0
    }

    pub(crate) fn set_progress(&mut self, progress: f32) {
        self.progress.set(progress);
    }

    /// Ends the task. The first result stands.
    pub(crate) fn finish(&self, result: Result<T, E>) {
        if let Some(completion) = self.completion.upgrade() {
            completion.complete(result);
        }
    }
}

impl<T, E> Drop for TaskReporter<T, E> {
    fn drop(&mut self) {
        self.finish(Err((self.closed_error)()));
    }
}
