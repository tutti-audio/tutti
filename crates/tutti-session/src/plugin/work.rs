//! The work of one plugin, which the thread `tutti-plugins` does.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use tutti_graph::tutti_graph_node::{BackgroundWork, Due, WorkContext, WorkError};
use tutti_plugin::{Error, ErrorKind};
use tutti_plugin_client::{Loaded, Server, load};
use tutti_plugin_slot::tutti_plugin_types::{Layout, Notice, TryWaitError};
use tutti_plugin_slot::{Call, Epoch, SlotEvent};
use tutti_rt_notify::Notifier;
use tutti_timeline::tutti_units::Seconds;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::SessionState;
use crate::task::TaskReporter;

use super::record::PluginRecord;
use super::window::PendingWindow;
use super::{PendingSave, Plugin, PluginEvent, Plugins};

/// How often a load looks whether its task was dropped, which nothing tells it.
const DROPPED_TASK_CHECK: Duration = Duration::from_millis(100);
/// The wait of a work that only a wake moves on.
const NO_WAKE_WAIT: Duration = Duration::from_secs(3600);

/// What wakes a plugin's work: it says that there is something to look at, and has the queue ask.
#[derive(Default)]
pub(super) struct WorkSignal {
    is_raised: AtomicBool,
    notifier: OnceLock<Notifier>,
}

impl WorkSignal {
    /// Takes the notifier of the work that was added, and wakes it for its first step.
    pub(super) fn start(&self, notifier: Notifier) {
        let notifier = self.notifier.get_or_init(|| notifier);
        self.is_raised.store(true, Ordering::Release);
        notifier.notify();
    }

    pub(super) fn raise(&self) {
        self.is_raised.store(true, Ordering::Release);
        if let Some(notifier) = self.notifier.get() {
            notifier.notify();
        }
    }

    fn take(&self) -> bool {
        self.is_raised.swap(false, Ordering::AcqRel)
    }
}

impl Wake for WorkSignal {
    fn wake(self: Arc<Self>) {
        self.raise();
    }
}

/// What the handles of a plugin ask of its work.
pub(super) enum Request<F: SessionSample> {
    Save(Box<PendingSave<F>>),
    /// End the task once the plugin plays as it is going to.
    Ready(Plugin<F>, TaskReporter<(), Error>),
    /// Load the plugin again, in a new process.
    Reload(Plugin<F>, TaskReporter<(), Error>),
    /// End a task of the plugin's window once the plugin has answered.
    Window(PendingWindow),
}

pub(super) struct PluginWork<Id, F: SessionSample> {
    record: Weak<PluginRecord<F>>,
    /// The session whose node of the plugin is made again when the plugin changes, and that is
    /// told what happens to the plugin.
    session: Weak<SessionState<Id, F>>,
    options: Plugins,
    /// The plugin's node epoch when the session's node was last looked at.
    looked_at: Option<Epoch>,
    signal: Arc<WorkSignal>,
    loading: Option<PluginLoad<F>>,
    requests: Receiver<Request<F>>,
    /// The saves that the slot has not answered.
    saves: Vec<PendingSave<F>>,
    readies: Vec<(Plugin<F>, TaskReporter<(), Error>)>,
    windows: Vec<PendingWindow>,
    /// What is to be told, with the key that the plugin is patched under.
    untold: Vec<PluginEvent>,
}

/// A load under way: the first one, or a reload.
struct PluginLoad<F: SessionSample> {
    /// The load keeps the plugin, as a load's task has no handle of it yet.
    record: Arc<PluginRecord<F>>,
    end: LoadEnd<F>,
    stage: LoadStage,
    /// Whether the instance that this load takes the place of had its window open.
    closes_window: bool,
}

/// Who waits for a load.
enum LoadEnd<F: SessionSample> {
    /// The task of a load, which gets the handle.
    Handle(TaskReporter<Plugin<F>, Error>),
    /// Nobody: a saved plugin has its handle already.
    Saved,
    /// The task of a reload.
    Reload(TaskReporter<(), Error>),
}

enum LoadStage {
    /// Nothing is started yet.
    ToStart,
    /// The server starts and loads the plugin.
    Loading(tutti_plugin_client::Reply<Loaded>),
    /// The slot activates it. The server is the record's once it has.
    Installing(Call<()>, Option<Server>),
}

impl<Id: NodeId, F: SessionSample> PluginWork<Id, F> {
    pub(super) fn new(
        record: Arc<PluginRecord<F>>,
        options: Plugins,
        session: Weak<SessionState<Id, F>>,
        reporter: Option<TaskReporter<Plugin<F>, Error>>,
        requests: Receiver<Request<F>>,
    ) -> Self {
        Self {
            record: Arc::downgrade(&record),
            session,
            options,
            looked_at: None,
            signal: Arc::clone(&record.signal),
            loading: Some(PluginLoad {
                record,
                end: reporter.map_or(LoadEnd::Saved, LoadEnd::Handle),
                stage: LoadStage::ToStart,
                closes_window: false,
            }),
            requests,
            saves: Vec::new(),
            readies: Vec::new(),
            windows: Vec::new(),
            untold: Vec::new(),
        }
    }

    fn take_requests(&mut self) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                Request::Save(save) => self.saves.push(*save),
                Request::Ready(plugin, reporter) => self.readies.push((plugin, reporter)),
                Request::Reload(plugin, reporter) => self.reload(plugin, reporter),
                Request::Window(window) => self.windows.push(window),
            }
        }
    }

    fn reload(&mut self, plugin: Plugin<F>, reporter: TaskReporter<(), Error>) {
        if self.loading.is_some() {
            // Nothing is locked here: ending a task can run code of the app.
            let busy = Error::new(ErrorKind::Busy, "reload: the plugin is loading");
            reporter.finish(Err(busy));
            return;
        }
        plugin.record.state.lock().is_loading = true;
        self.loading = Some(PluginLoad {
            record: plugin.record,
            end: LoadEnd::Reload(reporter),
            stage: LoadStage::ToStart,
            closes_window: false,
        });
    }

    /// Ends the tasks of the saves that the slot has answered.
    fn end_saves(&mut self) {
        self.saves.retain_mut(|save| match save.take_answer() {
            // Nothing is locked here: ending a task can run code of the app.
            Some(end) => {
                end();
                false
            }
            None => true,
        });
    }

    /// Takes the load as far as it goes now, and ends its task when it is over.
    fn go_on_loading(&mut self, cx: &mut Context<'_>) {
        let Some(mut loading) = self.loading.take() else {
            return;
        };
        if loading.is_given_up() {
            loading.record.state.lock().is_loading = false;
            return;
        }
        let Poll::Ready(loaded) = loading.go_on(&self.options, cx) else {
            self.loading = Some(loading);
            return;
        };
        let PluginLoad {
            record,
            end,
            closes_window,
            ..
        } = loading;
        {
            let mut state = record.state.lock();
            state.is_loading = false;
            state.failure = loaded.as_ref().err().cloned();
        }
        match &loaded {
            Ok(()) => {
                if closes_window {
                    let closed = Notice::EditorClosed;
                    self.untold.push(PluginEvent::Notice(closed));
                }
                self.untold.push(PluginEvent::Loaded);
            }
            Err(error) => {
                // A task says it itself.
                if matches!(end, LoadEnd::Saved) {
                    self.untold.push(PluginEvent::Failed(error.clone()));
                }
            }
        }
        // Nothing is locked here: ending a task can run code of the app.
        match end {
            // The handle goes to the task.
            LoadEnd::Handle(reporter) => reporter.finish(loaded.map(|()| Plugin { record })),
            LoadEnd::Reload(reporter) => reporter.finish(loaded),
            LoadEnd::Saved => {}
        }
    }

    /// Takes the slot forward, and has the session make its node again if the plugin is another
    /// by now than the node was made for.
    fn take_forward(&mut self, record: &Arc<PluginRecord<F>>, cx: &mut Context<'_>) {
        let (said, epoch) = {
            let mut state = record.state.lock();
            let mut said = Vec::new();
            while let Poll::Ready(event) = state.slot.poll_next_event(cx) {
                said.push(event);
            }
            (said, state.slot.node_epoch())
        };
        for event in said {
            self.note(record, event);
        }
        if self.looked_at != Some(epoch)
            && let Some(session) = self.session.upgrade()
        {
            // A node that cannot be made stays as it was, silent, for the next patch.
            match session.remake_plugin_node(record, false) {
                // Left for later: an export makes the nodes of its plugins itself.
                Ok(false) => {}
                Ok(true) => self.looked_at = Some(epoch),
                Err(error) => {
                    self.looked_at = Some(epoch);
                    let message = "the plugin's node could not be made again";
                    record.state.lock().failure = Some(Error::new(ErrorKind::Refused, message));
                    self.untold.push(PluginEvent::NotRemade(Arc::new(error)));
                }
            }
        }
    }

    /// Keeps what the app is to be told of what the slot says.
    fn note(&mut self, record: &PluginRecord<F>, event: SlotEvent) {
        let told = match event {
            SlotEvent::Ended(error) => {
                record.state.lock().failure = Some(error.clone());
                PluginEvent::Ended(error)
            }
            SlotEvent::Failed(error) => {
                record.state.lock().failure = Some(error.clone());
                PluginEvent::Failed(error)
            }
            SlotEvent::Refused(setting, error) => PluginEvent::Refused(setting, error),
            SlotEvent::Notice(notice) => PluginEvent::Notice(notice),
            SlotEvent::ValuesRead => PluginEvent::ValuesRead,
            SlotEvent::Lost(losses) => PluginEvent::Lost(losses),
            // The rest is the session's to act on, which the node epoch says.
            _ => return,
        };
        self.untold.push(told);
    }

    /// Sends what there is to tell, if a patch has the plugin under a key. Until one has, only
    /// what asks something of the app is kept.
    fn tell(&mut self, record: &Arc<PluginRecord<F>>) {
        if self.untold.is_empty() {
            return;
        }
        let Some(session) = self.session.upgrade() else {
            self.untold.clear();
            return;
        };
        match session.plugin_key(record) {
            Some(id) => {
                // Nothing is locked while an event is sent, which can run code of the app.
                for event in self.untold.drain(..) {
                    session.send_plugin_event(id.clone(), event);
                }
            }
            None => self.untold.retain(PluginEvent::asks_something),
        }
    }

    /// Ends the tasks of `ready` once no load and no move runs, and the node is made.
    fn end_readies(&mut self, record: &Arc<PluginRecord<F>>) {
        if self.readies.is_empty() || self.loading.is_some() {
            return;
        }
        let (is_moving, is_empty, epoch, failure) = {
            let state = record.state.lock();
            let slot = &state.slot;
            let failure = state.failure.clone();
            (
                slot.is_moving(),
                slot.is_empty(),
                slot.node_epoch(),
                failure,
            )
        };
        let is_made = self.session.strong_count() == 0 || self.looked_at == Some(epoch);
        if is_moving || !is_made {
            return;
        }
        let result = match failure {
            Some(error) => Err(error),
            None if is_empty => Err(Error::new(ErrorKind::Gone, "ready: no plugin is loaded")),
            None => Ok(()),
        };
        for (_, reporter) in self.readies.drain(..) {
            reporter.finish(result.clone());
        }
    }
}

impl<F: SessionSample> PluginLoad<F> {
    /// Returns whether nobody can have what is loaded: the task was dropped, or the handle of a
    /// saved plugin was, with every node that played it.
    fn is_given_up(&self) -> bool {
        match &self.end {
            LoadEnd::Handle(reporter) => reporter.is_task_dropped(),
            LoadEnd::Reload(reporter) => reporter.is_task_dropped(),
            LoadEnd::Saved => Arc::strong_count(&self.record) == 1,
        }
    }

    fn go_on(&mut self, options: &Plugins, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        loop {
            match &mut self.stage {
                LoadStage::ToStart => {
                    let reply = load(
                        &options.program.0,
                        self.record.source.clone(),
                        &options.host,
                        options.timeouts,
                    );
                    self.stage = LoadStage::Loading(reply);
                }
                LoadStage::Loading(reply) => {
                    let Poll::Ready(loaded) = Pin::new(reply).poll(cx) else {
                        return Poll::Pending;
                    };
                    let loaded = loaded?;
                    self.closes_window = self.has_open_window();
                    let (call, server) = self.install(loaded)?;
                    self.stage = LoadStage::Installing(call, Some(server));
                }
                LoadStage::Installing(call, server) => {
                    let mut state = self.record.state.lock();
                    // The slot's events are left for `take_forward`, so the answer is asked for.
                    let (result, old) = match state.slot.try_wait(call) {
                        Ok(()) => (Ok(()), std::mem::replace(&mut state.server, server.take())),
                        Err(TryWaitError::Failed(error)) => (Err(error), server.take()),
                        Err(_) => return Poll::Pending,
                    };
                    drop(state);
                    // Closing a server waits for its process, so nothing is locked here.
                    drop(old);
                    return Poll::Ready(result);
                }
            }
        }
    }

    /// Returns whether the window of the instance that is in the slot is open.
    fn has_open_window(&self) -> bool {
        let mut state = self.record.state.lock();
        let controller = state.slot.instance_mut();
        let editor = controller.and_then(|controller| controller.editor());
        editor.is_some_and(|mut editor| editor.is_open())
    }

    /// Puts what was loaded in the slot.
    fn install(&self, loaded: Loaded) -> Result<(Call<()>, Server), Error> {
        let Loaded {
            server,
            plugin,
            reports,
            ports,
        } = loaded;
        let mut state = self.record.state.lock();
        // A saved plugin keeps the layout it was saved with, and a reloaded one the one it had.
        if state.slot.activation().is_none() {
            let mut setup = state.slot.setup().clone();
            setup.layout = Layout::default_for(&ports);
            // Answered at once by a slot with no plugin, so there is nothing to wait for.
            drop(state.slot.configure(setup)?);
        }
        let installed = state.slot.install((plugin, reports));
        let call = installed.map_err(|error| Error::new(error.kind(), error.to_string()))?;
        Ok((call, server))
    }
}

impl<Id: NodeId, F: SessionSample> BackgroundWork for PluginWork<Id, F> {
    fn due(&mut self, _: &mut WorkContext<'_>) -> Due {
        if self.loading.is_none() && self.record.strong_count() == 0 {
            return Due::Done;
        }
        if self.signal.take() {
            return Due::Now {
                time_left: Seconds::ZERO,
            };
        }
        let wait = if self.loading.is_some() {
            DROPPED_TASK_CHECK
        } else {
            NO_WAKE_WAIT
        };
        Due::After {
            wait,
            time_left: None,
        }
    }

    fn step(&mut self, _: &mut WorkContext<'_>) -> Result<(), WorkError> {
        let waker = Waker::from(Arc::clone(&self.signal));
        let mut cx = Context::from_waker(&waker);
        self.take_requests();
        if self.loading.is_some() {
            self.go_on_loading(&mut cx);
        }
        // With nothing locked: each ends its task, which can run code of the app.
        self.windows.retain_mut(|window| !window(&mut cx));
        if let Some(record) = self.record.upgrade() {
            // Looked at during a reload too: the plugin that is there plays on, and may end.
            self.take_forward(&record, &mut cx);
            self.end_saves();
            self.tell(&record);
            self.end_readies(&record);
        }
        Ok(())
    }
}
