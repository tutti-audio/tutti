//! Audio plugins, each in a process of its own.

mod event;
#[cfg(feature = "export")]
mod export;
mod node;
mod record;
mod save;
mod threads;
mod window;
mod work;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use tutti_plugin::{ChildProgram, Error, ErrorKind, Host, PluginSource};
use tutti_plugin_client::Timeouts;
use tutti_plugin_slot::tutti_plugin_types::ParamId;
use tutti_rt_lock::Mutex;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::Session;
use crate::task::{Task, TaskReporter};

pub use event::PluginEvent;
#[cfg(feature = "export")]
pub(crate) use node::played_plugin;
pub use node::plugin;
pub(crate) use node::{PluginNodeSettings, find_plugin, remake_node};
pub(crate) use record::PluginRecord;
use save::PendingSave;
pub use save::{SavePluginError, SavedPlugin};
use threads::PluginThreads;
use work::Request;

/// What a session loads plugins with, for
/// [`SessionBuilder::plugins`](crate::SessionBuilder::plugins).
///
/// A plugin runs in a process of its own, so that one that crashes does not take the app with it.
/// That process needs a program, which is what `new` asks for: usually the app itself, as
/// [`ChildProgram::init`] makes it.
///
/// # Examples
///
/// ```no_run
/// use tutti_session::{ChildProgram, Plugins, Session};
///
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // First, before the app does anything else: a plugin's process is this program again.
///     let program = ChildProgram::init()?;
///     let (session, _offline) = Session::builder()
///         .plugins(Plugins::new(&program))
///         .offline::<u32>()?;
///     # let _ = session;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Plugins {
    program: ServerProgram,
    host: Host,
    timeouts: Timeouts,
}

impl Plugins {
    /// Creates a value that loads each plugin in a process that runs `program`.
    ///
    /// # Examples
    ///
    /// With the app itself as that program:
    ///
    /// ```no_run
    /// use tutti_session::{ChildProgram, Plugins};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let program = ChildProgram::init()?;
    /// let plugins = Plugins::new(&program);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn new(program: impl Into<ServerProgram>) -> Self {
        Self {
            program: program.into(),
            host: Host::new("tutti", env!("CARGO_PKG_VERSION")),
            timeouts: Timeouts::new(),
        }
    }

    /// Sets the name and version that plugins are told the app has. By default, those of this
    /// library.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{Host, Plugins, ServerProgram};
    ///
    /// let plugins = Plugins::new(ServerProgram::at("/opt/synth/plugin-server"))
    ///     .with_host(Host::new("Synth", "2.1"));
    /// ```
    #[must_use]
    pub fn with_host(mut self, host: Host) -> Self {
        self.host = host;
        self
    }

    /// Sets how long a plugin may take before it counts as hung.
    ///
    /// By default its process has 30 s to start, the plugin 300 s to load and every other call
    /// 30 s.
    ///
    /// # Examples
    ///
    /// A plugin that reads a large sample library as it loads:
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use tutti_session::tutti_plugin_client::Timeouts;
    /// use tutti_session::{Plugins, ServerProgram};
    ///
    /// let timeouts = Timeouts::new().with_load(Duration::from_secs(900));
    /// let plugins = Plugins::new(ServerProgram::at("/opt/synth/plugin-server"))
    ///     .with_timeouts(timeouts);
    /// ```
    #[must_use]
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }
}

/// A program that plugins run in.
///
/// It is the app itself, made of a [`ChildProgram`], or a helper program that does nothing but
/// call `ChildProgram::init`.
///
/// # Examples
///
/// A helper program that is shipped beside the app:
///
/// ```
/// use tutti_session::{Plugins, ServerProgram};
///
/// let plugins = Plugins::new(ServerProgram::at("/opt/synth/plugin-server"));
/// ```
#[derive(Clone, Debug)]
pub struct ServerProgram(PathBuf);

impl ServerProgram {
    /// Creates a value for the program in the file at `path`.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::ServerProgram;
    ///
    /// let program = ServerProgram::at("/opt/synth/plugin-server");
    /// ```
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }
}

impl From<&ChildProgram> for ServerProgram {
    fn from(program: &ChildProgram) -> Self {
        Self(program.as_ref().to_owned())
    }
}

impl From<ChildProgram> for ServerProgram {
    fn from(program: ChildProgram) -> Self {
        Self::from(&program)
    }
}

/// An audio plugin that a session loaded.
///
/// It is a handle: a clone is the same plugin. The plugin and its process stay until the last
/// clone is dropped and no patch plays it. It belongs to the session that made it.
///
/// Dropping the session does not drop the plugin.
///
/// [`Session::load_plugin`] has an example.
pub struct Plugin<F: SessionSample = f32> {
    record: Arc<PluginRecord<F>>,
}

impl<F: SessionSample> Plugin<F> {
    /// Returns where the plugin was loaded from.
    #[must_use]
    pub fn source(&self) -> &PluginSource {
        &self.record.source
    }

    /// Returns what the plugin calls the parameter `id`, or `None` if it has no such parameter.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(synth: tutti_session::Plugin) -> Option<()> {
    /// let cutoff = synth.parameter_named("Filter Cutoff")?;
    /// assert_eq!(synth.parameter_name(cutoff)?, "Filter Cutoff");
    /// # Some(())
    /// # }
    /// ```
    #[must_use]
    pub fn parameter_name(&self, id: ParamId) -> Option<String> {
        self.record
            .state
            .lock()
            .slot
            .param_name(id)
            .map(str::to_owned)
    }

    /// Returns the parameter that the plugin calls `name`, or `None` if it has none.
    ///
    /// Two parameters may have one name. This is then the first of them.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(synth: tutti_session::Plugin) {
    /// assert!(synth.parameter_named("Filter Cutoff").is_some());
    /// assert!(synth.parameter_named("No Such Knob").is_none());
    /// # }
    /// ```
    #[must_use]
    pub fn parameter_named(&self, name: &str) -> Option<ParamId> {
        self.record.state.lock().slot.param_named(name)
    }
}

impl<F: SessionSample> Plugin<F> {
    /// Waits for the plugin to play as it is going to: loaded, restored, and its node made for
    /// what it has by then.
    ///
    /// A [patch](crate::Session::patch) can come before or after. Offline, call this before
    /// [`render`](crate::Offline::render): the node is made on a thread of the session's
    /// own, at a time of its own.
    ///
    /// # Errors
    ///
    /// The task fails when the plugin did not load, has ended, or its node could not be made
    /// again, with why. [`reload`](Self::reload) loads it again. It is
    /// [`Unsupported`](crate::PluginErrorKind::Unsupported) in a session built without
    /// [`SessionBuilder::plugins`](crate::SessionBuilder::plugins).
    ///
    /// Do not wait for it in the function that builds a [`node`](crate::node()), which a patch
    /// runs while the node that this waits for cannot be made, nor in a waker that runs on the
    /// thread of the plugins: [`wait`](Task::wait) panics in both.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(session: tutti_session::Session, saved: tutti_session::SavedPlugin)
    /// # -> Result<(), Box<dyn std::error::Error>> {
    /// let synth = session.load_saved_plugin(&saved);
    /// synth.ready().wait()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn ready(&self) -> Task<(), Error> {
        self.request("ready", Request::Ready)
    }

    /// Loads the plugin again, in a new process, with what is known of it: its knobs and the last
    /// state that it gave.
    ///
    /// It is for a plugin whose process ended, or that was not found. Nothing does it by itself,
    /// as a plugin that crashes while it loads would do so for ever. What the plugin changed by
    /// itself since it was last saved is gone, and its window closes.
    ///
    /// The task ends when the plugin can play. Dropping the task stops the load, unless the new
    /// plugin plays by then, and closing the session stops it too. With a window of the app's
    /// that has the plugin's inside, which a reload closes, [`wait`](Task::wait) panics on the
    /// thread that opened the plugin's: await the task there.
    ///
    /// # Errors
    ///
    /// As [`Session::load_plugin`], [`Busy`](crate::PluginErrorKind::Busy) while the plugin
    /// loads, and [`Gone`](crate::PluginErrorKind::Gone) if the session is closed. A plugin
    /// that plays goes on if its reload fails.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(synth: tutti_session::Plugin) -> Result<(), Box<dyn std::error::Error>> {
    /// synth.reload().wait()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn reload(&self) -> Task<(), Error> {
        // A window of the app's with the plugin's inside is closed by a reload, which needs its
        // thread for that.
        let window = self.open_window_thread();
        let task = self.request("reload", Request::Reload);
        match window {
            Some(window) => task.not_to_be_waited_for_on(window),
            None => task,
        }
    }

    /// Bypasses the plugin, or plays it again. A bypassed effect passes its input on, and a
    /// bypassed instrument is silent. It is saved with the plugin.
    ///
    /// A plugin that refuses says so with [`PluginEvent::Refused`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(reverb: tutti_session::Plugin) {
    /// reverb.set_bypass(true);
    /// # }
    /// ```
    pub fn set_bypass(&self, is_bypassed: bool) {
        self.record.state.lock().slot.set_bypass(is_bypassed);
        self.record.signal.raise();
    }

    /// Returns the task that the plugin's work ends for the request `to_request` makes.
    fn request(
        &self,
        call: &str,
        to_request: fn(Plugin<F>, TaskReporter<(), Error>) -> Request<F>,
    ) -> Task<(), Error> {
        let (reporter, task) = Task::new(ended_thread);
        let task = task.guard_plugin_wait();
        // Only a session that loads plugins has threads for them.
        if self.record.threads.is_none() {
            let message = format!("{call}: the session loads no plugins");
            reporter.finish(Err(Error::new(ErrorKind::Unsupported, message)));
            return task;
        }
        self.record.ask(to_request(self.clone(), reporter));
        task
    }
}

impl<F: SessionSample> Clone for Plugin<F> {
    fn clone(&self) -> Self {
        Self {
            record: Arc::clone(&self.record),
        }
    }
}

impl<F: SessionSample> fmt::Debug for Plugin<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plugin")
            .field("source", self.source())
            .finish_non_exhaustive()
    }
}

/// What one session has for its plugins.
pub(crate) struct SessionPlugins {
    options: Option<Plugins>,
    /// The threads, while a plugin is alive. Only the plugins keep them.
    threads: Mutex<Weak<PluginThreads>>,
}

impl SessionPlugins {
    pub(crate) fn new(options: Option<Plugins>) -> Self {
        Self {
            options,
            threads: Mutex::new(Weak::new()),
        }
    }

    /// Returns the threads of the session's plugins, which the first plugin starts.
    fn start_threads(&self) -> std::io::Result<Arc<PluginThreads>> {
        let mut running = self.threads.lock();
        if let Some(threads) = running.upgrade() {
            return Ok(threads);
        }
        let threads = Arc::new(PluginThreads::start()?);
        *running = Arc::downgrade(&threads);
        Ok(threads)
    }
}

impl<Id: NodeId, F: SessionSample> Session<Id, F> {
    /// Loads a plugin in a process of its own.
    ///
    /// `source` is usually the path of a `.clap` or `.vst3` file. Some files hold several
    /// plugins: [`PluginSource::with_id`] says which one. An Audio Unit is loaded by its id, and a
    /// plugin found by a scan (`tutti_plugin::scan`) can be passed as it is.
    ///
    /// The task ends when the plugin can play. Dropping the task stops the load.
    ///
    /// # Errors
    ///
    /// The task ends with an error:
    ///
    /// * of the kind [`Unsupported`](crate::PluginErrorKind::Unsupported) if the session was built
    ///   without [`SessionBuilder::plugins`](crate::SessionBuilder::plugins);
    /// * if the plugin's process does not start, the file holds no such plugin, or the plugin
    ///   fails or hangs while it loads.
    ///
    /// # Examples
    ///
    /// A plugin that a scan of the computer found. The scan says of each file what came of it, so
    /// one that is not found says why:
    ///
    /// ```no_run
    /// use tutti_session::tutti_plugin::scan::{Database, Scanner};
    /// use tutti_session::{ChildProgram, Plugins, Session};
    ///
    /// fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let program = ChildProgram::init()?;
    ///     let (session, _offline) = Session::builder()
    ///         .plugins(Plugins::new(&program))
    ///         .offline::<u32>()?;
    ///
    ///     let mut database = Database::new();
    ///     let scanner = Scanner::new(program, "/home/me/.cache/my-app/scan")?
    ///         .with_standard_folders();
    ///     for step in scanner.scan(&mut database) {
    ///         println!("{step:?}");
    ///     }
    ///     let found = database.plugins().find(|found| found.plugin.name == "Synth");
    ///     let synth = session.load_plugin(found.ok_or("no such plugin")?).wait()?;
    /// #   drop(synth);
    ///     Ok(())
    /// }
    /// ```
    ///
    /// The file of a plugin:
    ///
    /// ```no_run
    /// use tutti_session::{ChildProgram, Plugins, Session};
    ///
    /// fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let program = ChildProgram::init()?;
    ///     let (session, _offline) = Session::builder()
    ///         .plugins(Plugins::new(&program))
    ///         .offline::<u32>()?;
    ///     let synth = session.load_plugin("/path/to/Synth.clap").wait()?;
    ///     println!("{:?}", synth.parameter_named("Filter Cutoff"));
    ///     Ok(())
    /// }
    /// ```
    pub fn load_plugin(&self, source: impl Into<PluginSource>) -> Task<Plugin<F>, Error> {
        let (reporter, task) = Task::new(ended_thread);
        let task = task.guard_plugin_wait();
        let plugins = self.state().plugins();
        let Some(options) = &plugins.options else {
            reporter.finish(Err(Error::new(
                ErrorKind::Unsupported,
                "load_plugin: the session was built without `SessionBuilder::plugins`",
            )));
            return task;
        };
        let threads = match plugins.start_threads() {
            Ok(threads) => threads,
            Err(error) => {
                let message = format!("load_plugin: the plugins' threads did not start: {error}");
                reporter.finish(Err(Error::new(ErrorKind::Io, message).with_source(error)));
                return task;
            }
        };
        let config = self.state().render_config();
        let session = Arc::downgrade(&self.state().shared_transport());
        let record = PluginRecord::new(source.into(), &config, session, threads);
        let session = Arc::downgrade(self.state());
        record.load(options.clone(), session, Some(reporter));
        task
    }

    /// Loads a plugin as a project saved it, and gives its handle at once.
    ///
    /// The handle has the ports, the knobs and the state that were saved, so it can be patched,
    /// turned and saved again before the plugin is loaded, and also when it cannot be: then its
    /// node is silent, or passes its input on, and nothing of the project is lost. A note that is
    /// sent before the plugin is loaded is dropped, and only counted.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tutti_session::{Key, PluginControls, SavedPlugin, Session, Speakers, plugin, wire};
    ///
    /// const SYNTH: Key<PluginControls> = Key::new(1);
    ///
    /// # fn example(session: Session, saved: SavedPlugin) -> Result<(), Box<dyn std::error::Error>> {
    /// let synth = session.load_saved_plugin(&saved);
    /// session.patch((plugin(SYNTH, &synth), wire(SYNTH, Speakers)))?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn load_saved_plugin(&self, saved: &SavedPlugin) -> Plugin<F> {
        let config = self.state().render_config();
        let session = Arc::downgrade(&self.state().shared_transport());
        let plugins = self.state().plugins();
        // With no builder plugins, or no threads for them, the handle is all there is.
        let threads = (plugins.options.as_ref())
            .and_then(|options| Some((options, plugins.start_threads().ok()?)));
        let running = threads.as_ref().map(|(_, threads)| threads);
        let record = PluginRecord::from_saved(saved, &config, session, running);
        if let Some((options, _)) = threads {
            let session = Arc::downgrade(self.state());
            record.clone().load(options.clone(), session, None);
        }
        Plugin { record }
    }
}

/// What a task of a plugin ends with when the thread that was to end it is gone.
fn ended_thread() -> Error {
    Error::new(ErrorKind::Gone, "the thread of the plugins ended")
}
