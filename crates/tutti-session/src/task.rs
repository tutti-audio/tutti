//! Work whose result the app waits for.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_rt_metrics::{Gauge, GaugeWriter, gauge};

use crate::completion::Completion;

use crate::waiting::{TryWaitError, WaitTimeoutError};

#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
thread_local! {
    static IS_PLUGIN_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IS_BUILDING_NODE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static HAS_WINDOWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Says that this is the thread that does the work of the plugins.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub(crate) fn mark_plugin_thread() {
    IS_PLUGIN_THREAD.set(true);
}

/// Says that this thread runs windows of the app's, which it stays.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub(crate) fn mark_window_thread() {
    HAS_WINDOWS.set(true);
}

/// Runs `build`, the build of a node of a patch, which no plugin's task is to be waited for in.
pub(crate) fn while_building<R>(build: impl FnOnce() -> R) -> R {
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    {
        /// Puts back what was there, also past a panic.
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                IS_BUILDING_NODE.set(self.0);
            }
        }
        let _reset = Reset(IS_BUILDING_NODE.replace(true));
        build()
    }
    #[cfg(not(all(feature = "plugin", not(target_family = "wasm"))))]
    build()
}

/// Where a wait for a task would hang.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
#[derive(Clone, Copy, Default)]
struct WaitHazard {
    is_of_plugin: bool,
    /// A task of a plugin's window or of its reload, which may need a thread that runs windows.
    is_of_window: bool,
}

/// Work that the session does beside the sound, such as [loading](crate::Session::load) a file. It
/// ends with a `T`, or with an `E` that says why not.
///
/// The work has begun when the app gets the task. The task is a future: await it, or call
/// [`wait`](Self::wait), [`wait_timeout`](Self::wait_timeout) or, without blocking,
/// [`try_wait`](Self::try_wait). The result is given once. Dropping the task stops the work.
///
/// # Examples
///
/// A user interface that draws frames shows how far a file is:
///
/// ```
/// use tutti_session::{ClipSound, LoadError, Task, TryWaitError};
///
/// struct Loading {
///     task: Task<ClipSound, LoadError>,
/// }
///
/// impl Loading {
///     /// Draws a frame, and returns the sound in the one in which it has come.
///     fn show(&mut self, draw_bar: impl FnOnce(f32)) -> Option<Result<ClipSound, LoadError>> {
///         match self.task.try_wait() {
///             Ok(sound) => Some(Ok(sound)),
///             Err(TryWaitError::Failed(error)) => Some(Err(error)),
///             Err(TryWaitError::Pending) => {
///                 draw_bar(self.task.progress());
///                 None
///             }
///             // An earlier frame returned it.
///             Err(TryWaitError::Taken) => None,
///         }
///     }
/// }
/// ```
#[must_use = "the work stops when the task is dropped"]
pub struct Task<T, E> {
    completion: Arc<Completion<Result<T, E>>>,
    progress: Gauge<f32>,
    /// Where [`wait`](Self::wait) is not to block, as the work could not go on.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    hazard: WaitHazard,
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
            #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
            hazard: WaitHazard::default(),
        };
        (reporter, task)
    }

    /// Has [`wait`](Self::wait) panic where the work of a plugin could not go on while it
    /// blocks: on the plugins' thread and in a node's build function.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    pub(crate) fn guard_plugin_wait(mut self) -> Self {
        self.hazard.is_of_plugin = true;
        self
    }

    /// Has [`wait`](Self::wait) panic on a thread that runs windows of the app's.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    pub(crate) fn guard_window_wait(mut self) -> Self {
        self.hazard.is_of_window = true;
        self
    }

    /// Returns whether the work has ended. It takes nothing, and stays `true` once the result is
    /// given. [`try_wait`](Self::try_wait) gives the result.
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
    /// [finds the devices](crate::SessionBuilder::output_devices). Or if this is a task of a
    /// plugin's window or of its reload, on a thread that has called `Plugin::open_in`, which says
    /// why: such a task panics there also once it has ended. Or if the work of a plugin has not
    /// ended and this is called where that work could not go on: on the thread of the plugins, as
    /// in a waker that runs there, or in the function that builds a [`node`](crate::node()). Or if
    /// the result was given before, by a `try_wait`, a wait with a limit or a poll of the future;
    /// polling it then panics too.
    pub fn wait(self) -> Result<T, E> {
        #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
        {
            assert!(
                !(self.hazard.is_of_window && HAS_WINDOWS.get()),
                "waiting here, on a thread that has called `open_in` and so runs windows, can \
                 hang: await the task, or look at it from the event loop with `try_wait`"
            );
            if self.hazard.is_of_plugin && !self.completion.is_complete() {
                assert!(
                    !IS_PLUGIN_THREAD.get(),
                    "waiting for a plugin's task on the plugins' thread, which does it, never \
                     returns: await the task, or wait on another thread"
                );
                assert!(
                    !IS_BUILDING_NODE.get(),
                    "waiting for a plugin's task in a node's build function can hang: the plugins' \
                     thread waits for the patch"
                );
            }
        }
        self.completion.wait()
    }

    /// Returns the result of the work, if it has ended. It never blocks.
    ///
    /// # Errors
    ///
    /// - [`Pending`](TryWaitError::Pending): the work has not ended.
    /// - [`Failed`](TryWaitError::Failed): why the work failed.
    /// - [`Taken`](TryWaitError::Taken): the result was given before.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_buffers::AudioBuf;
    /// use tutti_session::tutti_graph::SampleRate;
    /// use tutti_session::tutti_stream::MemorySource;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[0.0_f32; 480]);
    /// let mut task = session.load(MemorySource::new(audio));
    /// let sound = loop {
    ///     match task.try_wait() {
    ///         Ok(sound) => break sound,
    ///         // A real program draws a frame here.
    ///         Err(tutti_session::TryWaitError::Pending) => std::thread::yield_now(),
    ///         Err(error) => return Err(error.into()),
    ///     }
    /// };
    /// assert_eq!(sound.frames().get(), 480);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn try_wait(&mut self) -> Result<T, TryWaitError<E>> {
        self.completion.try_wait()
    }

    /// Blocks until the work has ended, for no longer than `timeout`, and returns its result.
    ///
    /// # Errors
    ///
    /// - [`Timeout`](WaitTimeoutError::Timeout): the work has not ended in time. It goes on: wait
    ///   again, or await the task.
    /// - [`Failed`](WaitTimeoutError::Failed): why the work failed.
    /// - [`Taken`](WaitTimeoutError::Taken): the result was given before.
    ///
    /// # Panics
    ///
    /// If it has to block in a web page or in the function that
    /// [finds the devices](crate::SessionBuilder::output_devices). With a `timeout` of zero it
    /// never blocks.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use tutti_session::Session;
    /// use tutti_session::tutti_buffers::AudioBuf;
    /// use tutti_session::tutti_graph::SampleRate;
    /// use tutti_session::tutti_stream::MemorySource;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[0.0_f32; 480]);
    /// let mut task = session.load(MemorySource::new(audio));
    /// let sound = task.wait_timeout(Duration::from_secs(20))?;
    /// assert_eq!(sound.frames().get(), 480);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn wait_timeout(&mut self, timeout: Duration) -> Result<T, WaitTimeoutError<E>> {
        // A time that no clock can show is as good as no limit.
        self.completion
            .wait_until(Instant::now().checked_add(timeout))
    }

    /// Blocks until the work has ended, until `deadline` at most, and returns its result.
    ///
    /// A `deadline` that has passed gives a result that is there, and never blocks.
    ///
    /// # Errors
    ///
    /// As [`wait_timeout`](Self::wait_timeout).
    ///
    /// # Panics
    ///
    /// As [`wait_timeout`](Self::wait_timeout).
    ///
    /// # Examples
    ///
    /// One deadline for two loads:
    ///
    /// ```
    /// use std::time::Duration;
    /// use tutti_session::web_time::Instant;
    /// use tutti_session::Session;
    /// use tutti_session::tutti_buffers::AudioBuf;
    /// use tutti_session::tutti_graph::SampleRate;
    /// use tutti_session::tutti_stream::MemorySource;
    ///
    /// let (session, _offline) = Session::builder().offline::<u32>()?;
    /// let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[0.0_f32; 480]);
    /// let mut first = session.load(MemorySource::new(audio.clone()));
    /// let mut second = session.load(MemorySource::new(audio));
    /// let deadline = Instant::now() + Duration::from_secs(20);
    /// first.wait_deadline(deadline)?;
    /// second.wait_deadline(deadline)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn wait_deadline(&mut self, deadline: Instant) -> Result<T, WaitTimeoutError<E>> {
        self.completion.wait_until(Some(deadline))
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
