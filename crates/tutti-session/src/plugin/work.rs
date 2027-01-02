//! The work of one plugin, which the thread `tutti-plugins` does.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use tutti_graph::tutti_graph_node::{BackgroundWork, Due, WorkContext, WorkError};
use tutti_plugin::{Error, ErrorKind};
use tutti_plugin_client::load;
use tutti_plugin_slot::tutti_plugin_types::{Notice, TryWaitError};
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
    /// The plugin's node epoch that the session's node was last made for, or could not be.
    checked_epoch: Option<Epoch>,
    signal: Arc<WorkSignal>,
    loading: Option<PluginLoad<F>>,
    requests: Receiver<Request<F>>,
    /// The saves that the slot has not answered.
    saves: Vec<PendingSave<F>>,
    /// The tasks of `ready` that have not ended, each with the plugin that it keeps.
    ready_tasks: Vec<(Plugin<F>, TaskReporter<(), Error>)>,
    windows: Vec<PendingWindow>,
    /// The events that are still to be sent, with the key that the plugin is patched under.
    events_to_send: Vec<PluginEvent>,
}

/// A load under way: the first one, or a reload.
struct PluginLoad<F: SessionSample> {
    /// The load keeps the plugin, as a load's task has no handle of it yet.
    record: Arc<PluginRecord<F>>,
    end: LoadEnd<F>,
    /// The slot's load, once the slot is asked.
    call: Option<Call<()>>,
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
            checked_epoch: None,
            signal: Arc::clone(&record.signal),
            loading: Some(PluginLoad {
                record,
                end: reporter.map_or(LoadEnd::Saved, LoadEnd::Handle),
                call: None,
            }),
            requests,
            saves: Vec::new(),
            ready_tasks: Vec::new(),
            windows: Vec::new(),
            events_to_send: Vec::new(),
        }
    }

    fn take_requests(&mut self) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                Request::Save(save) => self.saves.push(*save),
                Request::Ready(plugin, reporter) => self.ready_tasks.push((plugin, reporter)),
                Request::Reload(plugin, reporter) => self.reload(plugin, reporter),
                Request::Window(window) => self.windows.push(window),
            }
        }
    }

    fn reload(&mut self, plugin: Plugin<F>, reporter: TaskReporter<(), Error>) {
        // One that nobody has the task of is stopped here, not refused the next.
        if let Some(loading) = self.loading.take() {
            if self.is_given_up(&loading) {
                loading.give_up();
            } else {
                self.loading = Some(loading);
            }
        }
        if self.loading.is_some() {
            // Nothing is locked here: ending a task can run code of the app.
            let busy = Error::new(ErrorKind::Busy, "reload: the plugin is loading");
            reporter.finish(Err(busy));
            return;
        }
        self.loading = Some(PluginLoad {
            record: plugin.record,
            end: LoadEnd::Reload(reporter),
            call: None,
        });
    }

    /// Returns whether the session is closed, or gone.
    fn is_closed(&self) -> bool {
        self.session
            .upgrade()
            .is_none_or(|session| session.is_closed())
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

    /// Has the slot take a load that it is not asked for yet.
    fn start_load(&mut self) {
        let Some(mut loading) = self.loading.take() else {
            return;
        };
        if loading.call.is_some() {
            self.loading = Some(loading);
            return;
        }
        if self.is_given_up(&loading) {
            loading.give_up();
            return;
        }
        // Started with nothing locked: it makes a process.
        let reply = load(
            &self.options.program.0,
            loading.record.source.clone(),
            &self.options.host,
            self.options.timeouts,
        );
        let asked = {
            let mut state = loading.record.state.lock();
            state.has_load_to_start = false;
            state.slot.load(reply)
        };
        match asked {
            Ok(call) => {
                loading.call = Some(call);
                self.loading = Some(loading);
            }
            Err(error) => self.end_load(loading, Err(error)),
        }
    }

    /// Returns whether nobody can have what is loaded: the task was dropped, the session of a
    /// reload was closed, or the handle of a saved plugin was dropped, with every node that
    /// played it.
    fn is_given_up(&self, loading: &PluginLoad<F>) -> bool {
        match &loading.end {
            LoadEnd::Handle(reporter) => reporter.is_task_dropped(),
            LoadEnd::Reload(reporter) => reporter.is_task_dropped() || self.is_closed(),
            LoadEnd::Saved => Arc::strong_count(&loading.record) == 1,
        }
    }

    /// Returns the load if the slot has answered it, with the answer. One that is given up
    /// while it is not answered is dropped, which stops it.
    fn take_answered_load(&mut self) -> Option<(PluginLoad<F>, Result<(), Error>)> {
        let mut loading = self.loading.take()?;
        let call = loading.call.as_mut()?;
        // The slot's events are left for `take_forward`, so the answer is asked for.
        let answer = loading.record.state.lock().slot.try_wait(call);
        match answer {
            Ok(()) => Some((loading, Ok(()))),
            Err(TryWaitError::Failed(error)) => Some((loading, Err(error))),
            Err(_) => {
                if self.is_given_up(&loading) {
                    loading.give_up();
                } else {
                    self.loading = Some(loading);
                }
                None
            }
        }
    }

    /// Tells how a load ended, and ends its task.
    fn end_load(&mut self, loading: PluginLoad<F>, loaded: Result<(), Error>) {
        let PluginLoad { record, end, .. } = loading;
        match &loaded {
            Ok(()) => self.events_to_send.push(PluginEvent::Loaded),
            // A task says it itself.
            Err(error) if matches!(end, LoadEnd::Saved) => {
                self.events_to_send.push(PluginEvent::Failed(error.clone()));
            }
            Err(_) => {}
        }
        self.tell(&record);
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
    fn take_forward(&mut self, record: &Arc<PluginRecord<F>>, context: &mut Context<'_>) {
        let (said, epoch) = {
            let mut state = record.state.lock();
            let mut said = Vec::new();
            while let Poll::Ready(event) = state.slot.poll_next_event(context) {
                said.push(event);
            }
            (said, state.slot.node_epoch())
        };
        for event in said {
            self.note(record, event);
        }
        if self.checked_epoch != Some(epoch)
            && let Some(session) = self.session.upgrade()
        {
            // A node that cannot be made stays as it was, silent, for the next patch.
            match session.remake_plugin_node(record, false) {
                // Left for later: an export makes the nodes of its plugins itself.
                Ok(false) => {}
                Ok(true) => self.checked_epoch = Some(epoch),
                Err(error) => {
                    self.checked_epoch = Some(epoch);
                    record.state.lock().epoch_not_remade = Some(epoch);
                    self.events_to_send
                        .push(PluginEvent::NotRemade(Arc::new(error)));
                }
            }
        }
    }

    /// Keeps what the app is to be told of what the slot says.
    fn note(&mut self, record: &PluginRecord<F>, event: SlotEvent) {
        let told = match event {
            SlotEvent::Ended(error) => PluginEvent::Ended(error),
            SlotEvent::Failed(error) => PluginEvent::Failed(error),
            SlotEvent::Refused(setting, error) => PluginEvent::Refused(setting, error),
            SlotEvent::Notice(notice) => {
                if matches!(notice, Notice::EditorClosed) {
                    record.state.lock().window = None;
                }
                PluginEvent::Notice(notice)
            }
            SlotEvent::ValuesRead => PluginEvent::ValuesRead,
            SlotEvent::Lost(losses) => PluginEvent::Lost(losses),
            // The rest is the session's to act on, which the node epoch says.
            _ => return,
        };
        self.events_to_send.push(told);
    }

    /// Sends what there is to tell, if a patch has the plugin under a key. Until one has, only
    /// what asks something of the app is kept.
    fn tell(&mut self, record: &Arc<PluginRecord<F>>) {
        if self.events_to_send.is_empty() {
            return;
        }
        let Some(session) = self.session.upgrade() else {
            self.events_to_send.clear();
            return;
        };
        match session.plugin_key(record) {
            Some(id) => {
                // Nothing is locked while an event is sent, which can run code of the app.
                for event in self.events_to_send.drain(..) {
                    session.send_plugin_event(id.clone(), event);
                }
            }
            None => self
                .events_to_send
                .retain(PluginEvent::is_kept_until_patched),
        }
    }

    /// Ends the tasks of `ready` once no load and no move runs, and the node is made.
    fn end_ready_tasks(&mut self, record: &Arc<PluginRecord<F>>) {
        if self.ready_tasks.is_empty() || self.loading.is_some() {
            return;
        }
        // A node that could not be made again is no fault once no patch plays it. The key is
        // looked for with the plugin's state unlocked, as the nodes are locked before it.
        let is_failed = record.state.lock().epoch_not_remade.is_some();
        if is_failed
            && (self.session.upgrade()).is_none_or(|session| session.plugin_key(record).is_none())
        {
            record.state.lock().epoch_not_remade = None;
        }
        let (playing, epoch) = {
            let mut state = record.state.lock();
            if state.slot.is_moving() {
                return;
            }
            (state.poll_playing(), state.slot.node_epoch())
        };
        let is_made = self.session.strong_count() == 0 || self.checked_epoch == Some(epoch);
        let Poll::Ready(result) = playing else {
            return;
        };
        if !is_made {
            return;
        }
        for (_, reporter) in self.ready_tasks.drain(..) {
            reporter.finish(result.clone());
        }
    }
}

impl<F: SessionSample> PluginLoad<F> {
    /// Drops the load, which stops the slot's.
    fn give_up(self) {
        self.record.state.lock().has_load_to_start = false;
        if let LoadEnd::Reload(reporter) = self.end {
            // Nothing is locked here. The task is gone, or the session is.
            let closed = Error::new(ErrorKind::Gone, "reload: the session is closed");
            reporter.finish(Err(closed));
        }
        // Dropped with nothing locked.
        drop(self.call);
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
        let mut context = Context::from_waker(&waker);
        self.take_requests();
        self.start_load();
        // With nothing locked: each ends its task, which can run code of the app.
        self.windows.retain_mut(|window| !window(&mut context));
        // Looked at during a reload too: the plugin that is there plays on, and may end.
        if let Some(record) = self.record.upgrade() {
            self.take_forward(&record, &mut context);
        }
        // With no handle of the record held here, which would keep a saved plugin that nobody
        // has from being given up.
        if let Some((loading, loaded)) = self.take_answered_load() {
            // What the slot said with its answer is told before that it is loaded.
            self.take_forward(&loading.record, &mut context);
            self.end_load(loading, loaded);
        }
        if let Some(record) = self.record.upgrade() {
            self.end_saves();
            self.tell(&record);
            self.end_ready_tasks(&record);
        }
        Ok(())
    }
}
