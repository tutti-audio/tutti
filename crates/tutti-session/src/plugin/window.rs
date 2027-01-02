//! A plugin's window, inside a window of the app or on its own.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tutti_plugin::{Error, ErrorKind};
use tutti_plugin_client::raw_window_handle::HasWindowHandle;
use tutti_plugin_client::{Editor, Reply};
use tutti_plugin_slot::tutti_plugin_types::EditorSize;

use crate::sample::SessionSample;
use crate::task::{Task, TaskReporter};

use super::Plugin;
use super::work::Request;

/// What the plugin's work calls until it returns `true`: a task of a window that has not ended.
pub(super) type PendingWindow = Box<dyn FnMut(&mut Context<'_>) -> bool + Send>;

impl<F: SessionSample> Plugin<F> {
    /// Returns whether [`open_in`](Self::open_in) can put the plugin's window inside `window` now.
    ///
    /// It is `true` for a window of Windows or of X11 and a plugin that is loaded and has a
    /// window. It is `false` on macOS and Wayland, and while the plugin loads or restarts, or
    /// after it ended. Use it to decide what to show, such as a button for
    /// [`open_window`](Self::open_window) in place of a panel. `open_in` can still fail.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tutti_session::tutti_plugin_client::raw_window_handle::HasWindowHandle;
    ///
    /// # fn example(synth: tutti_session::Plugin, window: &impl HasWindowHandle) {
    /// if synth.can_open_in(window) {
    ///     let opening = synth.open_in(window, 1.0);
    /// #   drop(opening);
    /// } else {
    ///     let opening = synth.open_window("My synth");
    /// #   drop(opening);
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn can_open_in(&self, window: &impl HasWindowHandle) -> bool {
        Editor::can_open_in(window) && self.ask_editor(|_| ()).is_ok()
    }

    /// Opens the plugin's window inside `window`, a window of the app. The task returns the size
    /// that the plugin's window has: make `window` that large.
    ///
    /// `scale` is the scale of the display, where `2.0` means 200%. The handle of `window` is read
    /// inside this call, and `window` is not kept: keep it until the task of
    /// [`close_window`](Self::close_window) has ended. A window that goes first closes the
    /// plugin's, which [`PluginNotice::EditorClosed`](crate::PluginNotice::EditorClosed) tells.
    /// What else the plugin does to its window comes in
    /// [`Event::Plugin`](crate::Event::Plugin) too.
    ///
    /// # Waiting
    ///
    /// On Windows the plugin's window sends messages to the thread that runs `window`, and waits
    /// for them. That thread must not block until the task ends: await the task there, or ask it
    /// with [`try_wait`](Task::try_wait). [`wait`](Task::wait) panics on the thread that made this
    /// call. An async runtime's `block_on` on that thread hangs just so, which nothing can see.
    ///
    /// # Errors
    ///
    /// The task fails, and the window stays closed:
    ///
    /// - [`Busy`](crate::PluginErrorKind::Busy): the plugin loads or restarts.
    /// - [`Gone`](crate::PluginErrorKind::Gone): there is no plugin, as it ended or never loaded.
    /// - [`Unsupported`](crate::PluginErrorKind::Unsupported): the plugin has no window, or this
    ///   system cannot put one inside another's, as on macOS and Wayland.
    /// - [`InvalidInput`](crate::PluginErrorKind::InvalidInput): the window is open already, or
    ///   `window` or `scale` is none.
    /// - [`Refused`](crate::PluginErrorKind::Refused): the plugin could not open it.
    ///
    /// # Examples
    ///
    /// On the thread that runs the window, once a turn of its loop:
    ///
    /// ```no_run
    /// use tutti_session::tutti_plugin_client::raw_window_handle::HasWindowHandle;
    /// use tutti_session::{EditorSize, TryWaitError};
    ///
    /// # fn example(
    /// #     synth: tutti_session::Plugin,
    /// #     window: &impl HasWindowHandle,
    /// #     set_size: impl Fn(EditorSize),
    /// # ) -> Result<(), Box<dyn std::error::Error>> {
    /// let mut opening = synth.open_in(window, 1.0);
    /// loop {
    ///     // Handle the window's messages here.
    ///     match opening.try_wait() {
    ///         Ok(size) => break set_size(size),
    ///         Err(TryWaitError::Pending) => {}
    ///         Err(error) => return Err(error.into()),
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn open_in(&self, window: &impl HasWindowHandle, scale: f64) -> Task<EditorSize, Error> {
        let reply = self.ask_editor(|editor| editor.open_in(window, scale));
        self.end_with(reply).not_to_be_waited_for_here()
    }

    /// Opens the plugin's window on its own, with this title.
    ///
    /// On Windows and X11 it is an ordinary window. On a Mac it stays above the app's windows
    /// while the app is in front, and is hidden behind other apps' while it is not. To have the
    /// plugin's window inside a window of the app, on Windows and X11, use
    /// [`open_in`](Self::open_in).
    ///
    /// # Errors
    ///
    /// The task fails with [`Busy`](crate::PluginErrorKind::Busy) and
    /// [`Gone`](crate::PluginErrorKind::Gone) as that of [`open_in`](Self::open_in) does, with
    /// [`Unsupported`](crate::PluginErrorKind::Unsupported) for a plugin with no window and where
    /// there is no display, with [`InvalidInput`](crate::PluginErrorKind::InvalidInput) if the
    /// window is open already, and with [`Refused`](crate::PluginErrorKind::Refused) if the
    /// plugin could not open it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// synth.open_window("My synth").wait()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn open_window(&self, title: &str) -> Task<(), Error> {
        let reply = self.ask_editor(|editor| editor.open_window(title));
        self.end_with(reply)
    }

    /// Closes the plugin's window, wherever it is. It does nothing if none is open.
    ///
    /// A window of the app that the plugin's was inside may go once the task has ended. As for
    /// [`open_in`](Self::open_in), the thread that runs that window must not block until then:
    /// [`wait`](Task::wait) panics on the thread that made this call.
    ///
    /// # Errors
    ///
    /// The task fails with [`Busy`](crate::PluginErrorKind::Busy) while the plugin loads or
    /// restarts.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// synth.close_window().await?;
    /// // The window of the app can go now.
    /// # Ok(())
    /// # }
    /// ```
    pub fn close_window(&self) -> Task<(), Error> {
        let reply = self.ask_editor(|editor| editor.close());
        // With no plugin, or one with no window, there is none open.
        let is_none_open = reply
            .as_ref()
            .is_err_and(|error| matches!(error.kind(), ErrorKind::Gone | ErrorKind::Unsupported));
        let task = if is_none_open {
            let (reporter, task) = Task::new(ended_window);
            reporter.finish(Ok(()));
            task
        } else {
            self.end_with(reply)
        };
        task.not_to_be_waited_for_here()
    }

    /// Gives the plugin's window the nearest size to `size` that the plugin takes, and returns it:
    /// make the window of the app that large. A plugin that does not let its window be resized
    /// keeps its size, which is returned.
    ///
    /// It is for a window inside one of the app, after the user resized that one. Sizes are in
    /// physical pixels. As for [`open_in`](Self::open_in), the thread that runs the window must
    /// not block until the task ends: [`wait`](Task::wait) panics on the thread that made this
    /// call.
    ///
    /// # Errors
    ///
    /// The task fails as that of [`open_in`](Self::open_in) does, and with
    /// [`InvalidInput`](crate::PluginErrorKind::InvalidInput) if no window is open, or it is on
    /// its own, which the user resizes itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tutti_session::EditorSize;
    ///
    /// # async fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// let size = synth.resize_window(EditorSize::new(800, 600)).await?;
    /// # let _ = size;
    /// # Ok(())
    /// # }
    /// ```
    pub fn resize_window(&self, size: EditorSize) -> Task<EditorSize, Error> {
        let (reporter, task) = Task::new(ended_window);
        match self.ask_editor(|editor| editor.can_resize()) {
            Ok(reply) => {
                let mut resize = Resize {
                    plugin: self.clone(),
                    size,
                    stage: ResizeStage::Asking(reply),
                };
                self.end_when(reporter, move |cx| resize.go_on(cx));
            }
            Err(error) => reporter.finish(Err(error)),
        }
        task.not_to_be_waited_for_here()
    }

    /// Calls `ask` with the editor of the plugin in the slot, which only asks: it does not wait.
    fn ask_editor<R>(&self, ask: impl FnOnce(&mut Editor<'_>) -> R) -> Result<R, Error> {
        let mut state = self.record.state.lock();
        if state.is_loading {
            return Err(Error::new(ErrorKind::Busy, "the plugin is loading"));
        }
        if state.slot.is_moving() {
            return Err(Error::new(ErrorKind::Busy, "the plugin is restarting"));
        }
        let Some(controller) = state.slot.instance_mut() else {
            return Err(Error::new(ErrorKind::Gone, "no plugin is loaded"));
        };
        let Some(mut editor) = controller.editor() else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the plugin has no window",
            ));
        };
        Ok(ask(&mut editor))
    }

    /// Returns a task that ends with what `reply` returns, on the plugin's thread.
    fn end_with<T: Send + 'static>(&self, reply: Result<Reply<T>, Error>) -> Task<T, Error> {
        let (reporter, task) = Task::new(ended_window);
        match reply {
            Ok(mut reply) => self.end_when(reporter, move |cx| Pin::new(&mut reply).poll(cx)),
            Err(error) => reporter.finish(Err(error)),
        }
        task
    }

    /// Has the plugin's work end the task of `reporter` with what `poll` returns once it is
    /// ready. It calls `poll` with nothing locked.
    fn end_when<T: Send + 'static>(
        &self,
        reporter: TaskReporter<T, Error>,
        mut poll: impl FnMut(&mut Context<'_>) -> Poll<Result<T, Error>> + Send + 'static,
    ) {
        let mut reporter = Some(reporter);
        // The plugin stays until the task has its answer.
        let plugin = self.clone();
        self.record.ask(Request::Window(Box::new(move |cx| {
            let Poll::Ready(result) = poll(cx) else {
                return false;
            };
            if let Some(reporter) = reporter.take() {
                reporter.finish(result);
            }
            let _ = &plugin;
            true
        })));
    }
}

/// What a task of a window says that nobody ended.
fn ended_window() -> Error {
    Error::new(ErrorKind::Gone, "the thread of the plugins ended")
}

/// A resize, which takes an answer from the plugin before each of its steps.
struct Resize<F: SessionSample> {
    plugin: Plugin<F>,
    size: EditorSize,
    stage: ResizeStage,
}

enum ResizeStage {
    /// Whether the window can be resized.
    Asking(Reply<bool>),
    /// Which size the plugin takes.
    Adjusting(Reply<EditorSize>),
    /// The window is given that size.
    Setting(Reply<()>, EditorSize),
    /// The window is not resized: which size it has.
    Measuring(Reply<EditorSize>),
}

impl<F: SessionSample> Resize<F> {
    fn go_on(&mut self, cx: &mut Context<'_>) -> Poll<Result<EditorSize, Error>> {
        loop {
            let next = match &mut self.stage {
                ResizeStage::Asking(reply) => {
                    let Poll::Ready(can_resize) = Pin::new(reply).poll(cx) else {
                        return Poll::Pending;
                    };
                    let size = self.size;
                    if can_resize? {
                        let reply = self.plugin.ask_editor(|editor| editor.adjust_size(size))?;
                        ResizeStage::Adjusting(reply)
                    } else {
                        ResizeStage::Measuring(self.plugin.ask_editor(|editor| editor.size())?)
                    }
                }
                ResizeStage::Adjusting(reply) => {
                    let Poll::Ready(size) = Pin::new(reply).poll(cx) else {
                        return Poll::Pending;
                    };
                    let size = size?;
                    let reply = self.plugin.ask_editor(|editor| editor.set_size(size))?;
                    ResizeStage::Setting(reply, size)
                }
                ResizeStage::Setting(reply, size) => {
                    let size = *size;
                    return Pin::new(reply).poll(cx).map(|set| set.map(|()| size));
                }
                ResizeStage::Measuring(reply) => return Pin::new(reply).poll(cx),
            };
            self.stage = next;
        }
    }
}
