//! The work of one plugin, which the thread `tutti-plugins` does.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use tutti_graph::tutti_graph_node::{BackgroundWork, Due, WorkContext, WorkError};
use tutti_plugin::Error;
use tutti_plugin_client::{Loaded, load};
use tutti_plugin_slot::tutti_plugin_types::{Layout, TryWaitError};
use tutti_plugin_slot::{Call, Epoch};
use tutti_rt_notify::Notifier;
use tutti_timeline::tutti_units::Seconds;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::SessionState;
use crate::task::TaskReporter;

use super::record::PluginRecord;
use super::{PendingSave, Plugin, Plugins};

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

pub(super) struct PluginWork<Id, F: SessionSample> {
    record: Weak<PluginRecord<F>>,
    /// The session whose node of the plugin is made again when the plugin changes.
    session: Weak<SessionState<Id, F>>,
    /// The plugin's node epoch when the session's node was last looked at.
    looked_at: Option<Epoch>,
    signal: Arc<WorkSignal>,
    loading: Option<PluginLoad<F>>,
    new_saves: Receiver<PendingSave<F>>,
    /// The saves that the slot has not answered.
    saves: Vec<PendingSave<F>>,
}

/// A first load under way.
struct PluginLoad<F: SessionSample> {
    /// The load keeps the plugin, as a load's task has no handle of it yet.
    record: Arc<PluginRecord<F>>,
    /// The task that gets the handle. A saved plugin has its handle already, and none.
    reporter: Option<TaskReporter<Plugin<F>, Error>>,
    stage: LoadStage,
}

enum LoadStage {
    /// Nothing is started yet.
    ToStart(Box<Plugins>),
    /// The server starts and loads the plugin.
    Loading(tutti_plugin_client::Reply<Loaded>),
    /// The slot activates it.
    Installing(Call<()>),
}

impl<Id: NodeId, F: SessionSample> PluginWork<Id, F> {
    pub(super) fn new(
        record: Arc<PluginRecord<F>>,
        options: Plugins,
        session: Weak<SessionState<Id, F>>,
        reporter: Option<TaskReporter<Plugin<F>, Error>>,
        new_saves: Receiver<PendingSave<F>>,
    ) -> Self {
        Self {
            record: Arc::downgrade(&record),
            session,
            looked_at: None,
            signal: Arc::clone(&record.signal),
            loading: Some(PluginLoad {
                record,
                reporter,
                stage: LoadStage::ToStart(Box::new(options)),
            }),
            new_saves,
            saves: Vec::new(),
        }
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
        if loading.is_unwanted() {
            return;
        }
        match loading.go_on(cx) {
            Poll::Pending => self.loading = Some(loading),
            Poll::Ready(loaded) => {
                let PluginLoad {
                    record, reporter, ..
                } = loading;
                // The handle goes to the task. Nothing is locked here: ending a task can run code
                // of the app.
                if let Some(reporter) = reporter {
                    reporter.finish(loaded.map(|()| Plugin { record }));
                }
            }
        }
    }
}

impl<F: SessionSample> PluginLoad<F> {
    /// Returns whether nobody can have what is loaded: the task was dropped, or the handle of a
    /// saved plugin was, with every node that played it.
    fn is_unwanted(&self) -> bool {
        match &self.reporter {
            Some(reporter) => reporter.is_task_dropped(),
            None => Arc::strong_count(&self.record) == 1,
        }
    }

    fn go_on(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        loop {
            match &mut self.stage {
                LoadStage::ToStart(options) => {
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
                    let call = self.install(loaded?)?;
                    self.stage = LoadStage::Installing(call);
                }
                LoadStage::Installing(call) => {
                    let mut state = self.record.state.lock();
                    while state.slot.poll_next_event(cx).is_ready() {}
                    return match state.slot.try_wait(call) {
                        Ok(()) => Poll::Ready(Ok(())),
                        Err(TryWaitError::Failed(error)) => Poll::Ready(Err(error)),
                        Err(_) => Poll::Pending,
                    };
                }
            }
        }
    }

    /// Puts what was loaded in the slot.
    fn install(&self, loaded: Loaded) -> Result<Call<()>, Error> {
        let Loaded {
            server,
            plugin,
            reports,
            ports,
        } = loaded;
        let mut state = self.record.state.lock();
        state.server = Some(server);
        // A saved plugin keeps the layout it was saved with.
        if state.slot.activation().is_none() {
            let mut setup = state.slot.setup().clone();
            setup.layout = Layout::default_for(&ports);
            // Answered at once by a slot with no plugin, so there is nothing to wait for.
            drop(state.slot.configure(setup)?);
        }
        let installed = state.slot.install((plugin, reports));
        installed.map_err(|error| Error::new(error.kind(), error.to_string()))
    }
}

impl<Id: NodeId, F: SessionSample> PluginWork<Id, F> {
    /// Takes the slot forward, and has the session make its node again if the plugin is another
    /// by now than the node was made for.
    fn take_forward(&mut self, record: &Arc<PluginRecord<F>>, cx: &mut Context<'_>) {
        let epoch = {
            let mut state = record.state.lock();
            while state.slot.poll_next_event(cx).is_ready() {}
            state.slot.node_epoch()
        };
        if self.looked_at != Some(epoch)
            && let Some(session) = self.session.upgrade()
        {
            self.looked_at = Some(epoch);
            // A node that cannot be made stays as it was, silent, for the next patch.
            let _ = session.remake_plugin_node(record);
        }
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
        self.saves.extend(self.new_saves.try_iter());
        if self.loading.is_some() {
            self.go_on_loading(&mut cx);
        }
        if self.loading.is_none()
            && let Some(record) = self.record.upgrade()
        {
            self.take_forward(&record, &mut cx);
            self.end_saves();
        }
        Ok(())
    }
}
