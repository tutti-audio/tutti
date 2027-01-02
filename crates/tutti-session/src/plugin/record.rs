//! What the handles of one plugin have in common.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock, Weak};
use std::task::Poll;
use std::thread::ThreadId;

use tutti_graph::RenderConfig;
use tutti_graph::RenderMode;
use tutti_plugin::{Error, ErrorKind, PluginSource};
use tutti_plugin_client::{Plugin as ClientPlugin, Reports};
use tutti_plugin_slot::tutti_plugin_types::{Layout, ProcessMode, Setup};
use tutti_plugin_slot::{Epoch, PluginSlot, Status};
use tutti_rt_lock::Mutex;
use tutti_rt_notify::Notifiers;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::SessionState;
use crate::task::TaskReporter;
use crate::transport::SessionTransport;

use super::threads::PluginThreads;
use super::work::{PluginWork, Request, WorkSignal};
use super::{Plugin, Plugins, SavedPlugin};

/// One plugin: its slot, and the server that the plugin in the slot runs in.
///
/// The plugin's work keeps no strong handle of it, so that dropping the last [`Plugin`] and the
/// last patched node closes the slot and the server.
pub(crate) struct PluginRecord<F: SessionSample> {
    /// The transport of the session that loaded the plugin, which tells that session from others.
    pub(super) session: Weak<SessionTransport>,
    pub(super) source: PluginSource,
    /// Locked for moments, alone or with the session's nodes locked before it, and never on the
    /// audio thread.
    pub(super) state: Mutex<PluginSlotState<F>>,
    /// Wakes the plugin's work.
    pub(super) signal: Arc<WorkSignal>,
    /// Takes what the handles ask to the plugin's work.
    requests: OnceLock<Sender<Request<F>>>,
    /// After `state`, so that the slot is dropped while its notifiers still run. `None` where the
    /// session runs no threads for plugins: the slot stays empty then.
    pub(super) threads: Option<Arc<PluginThreads>>,
}

pub(super) struct PluginSlotState<F: SessionSample> {
    pub(super) slot: PluginSlot<(ClientPlugin, Reports), F>,
    /// Whether the plugin's work is still to ask the slot for the first load.
    pub(super) has_load_to_start: bool,
    /// The plugin's node epoch for which the session's node could not be made again, while the
    /// node that did not fit it is patched.
    pub(super) epoch_not_remade: Option<Epoch>,
    /// The thread that last asked to have the plugin's window opened inside one of the app's.
    pub(super) window: Option<ThreadId>,
    /// Whether an export has started the restart that was kept for later. A session is gone after
    /// its one export.
    #[cfg(feature = "export")]
    pub(super) has_restarted_for_export: bool,
}

impl<F: SessionSample> PluginSlotState<F> {
    /// Returns whether the plugin plays, with a node that fits it: `Pending` while it loads, and
    /// why it does not if it does not.
    pub(super) fn poll_playing(&mut self) -> Poll<Result<(), Error>> {
        if self.has_load_to_start {
            return Poll::Pending;
        }
        let gone = || Error::new(ErrorKind::Gone, "no plugin is loaded");
        Poll::Ready(match self.slot.status() {
            Status::Loading => return Poll::Pending,
            Status::Playing if self.epoch_not_remade == Some(self.slot.node_epoch()) => {
                let message = "the plugin's node could not be made again";
                Err(Error::new(ErrorKind::Refused, message))
            }
            Status::Playing => Ok(()),
            Status::Failed(error) | Status::Ended(error) => Err(error),
            _ => Err(gone()),
        })
    }
}

impl<F: SessionSample> PluginRecord<F> {
    pub(super) fn new(
        source: PluginSource,
        config: &RenderConfig,
        session: Weak<SessionTransport>,
        threads: Arc<PluginThreads>,
    ) -> Arc<Self> {
        // The layout is the plugin's to say, once it is loaded.
        let setup = make_setup(config, Layout::default());
        let slot = PluginSlot::new(setup, &threads.notifiers);
        Self::with_slot(source, session, slot, Some(threads))
    }

    /// Creates the record of a plugin as it was saved, with no plugin in the slot yet.
    pub(super) fn from_saved(
        saved: &SavedPlugin,
        config: &RenderConfig,
        session: Weak<SessionTransport>,
        threads: Option<&Arc<PluginThreads>>,
    ) -> Arc<Self> {
        let activation = saved.slot.activation.as_ref();
        let layout =
            activation.map_or_else(Layout::default, |activation| activation.layout().clone());
        let setup = make_setup(config, layout);
        // A slot that nothing will go into is never woken.
        let unticked = || Notifiers::new().0;
        let slot = match threads {
            Some(threads) => PluginSlot::from_saved(saved.slot.clone(), setup, &threads.notifiers),
            None => PluginSlot::from_saved(saved.slot.clone(), setup, &unticked()),
        };
        Self::with_slot(saved.source.clone(), session, slot, threads.cloned())
    }

    fn with_slot(
        source: PluginSource,
        session: Weak<SessionTransport>,
        slot: PluginSlot<(ClientPlugin, Reports), F>,
        threads: Option<Arc<PluginThreads>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session,
            source,
            state: Mutex::new(PluginSlotState {
                slot,
                has_load_to_start: false,
                epoch_not_remade: None,
                window: None,
                #[cfg(feature = "export")]
                has_restarted_for_export: false,
            }),
            signal: Arc::default(),
            requests: OnceLock::new(),
            threads,
        })
    }

    #[cfg(feature = "export")]
    /// Returns whether no load and no move of the plugin runs, and if so why it does not play,
    /// if it does not.
    ///
    /// Once nothing runs, the first call starts the restart that the slot keeps for later, which
    /// would else fall anywhere in the file.
    pub(super) fn poll_for_export(&self) -> Poll<Result<(), Error>> {
        let mut state = self.state.lock();
        if state.has_load_to_start || state.slot.is_moving() {
            return Poll::Pending;
        }
        if !state.has_restarted_for_export && matches!(state.poll_playing(), Poll::Ready(Ok(()))) {
            state.has_restarted_for_export = true;
            // It wakes the plugin's work if it says anything, also where it returns `false`.
            if state.slot.start_kept_restart() {
                return Poll::Pending;
            }
        }
        state.poll_playing()
    }

    /// Wakes the plugin's work.
    #[cfg(feature = "export")]
    pub(crate) fn raise(&self) {
        self.signal.raise();
    }

    /// Hands `request` to the plugin's work. With no work, it is dropped, which ends its task.
    pub(super) fn ask(&self, request: Request<F>) {
        if let Some(requests) = self.requests.get() {
            // A work that is gone drops the request.
            drop(requests.send(request));
            self.signal.raise();
        }
    }

    /// Starts the plugin's work, which loads the plugin and ends the task of `reporter`, if there
    /// is one.
    pub(super) fn load<Id: NodeId>(
        self: Arc<Self>,
        options: Plugins,
        session: Weak<SessionState<Id, F>>,
        reporter: Option<TaskReporter<Plugin<F>, Error>>,
    ) {
        let Some(queue) = self.threads.as_ref().map(|threads| threads.queue.clone()) else {
            return;
        };
        let signal = Arc::clone(&self.signal);
        self.state.lock().has_load_to_start = true;
        let (sender, requests) = mpsc::channel();
        // The one work of the record.
        drop(self.requests.set(sender));
        let work = PluginWork::new(self, options, session, reporter, requests);
        let handle = queue.add(Box::new(work));
        signal.start(handle.notifier().clone());
    }
}

impl<F: SessionSample> Drop for PluginRecord<F> {
    fn drop(&mut self) {
        // So that the work sees that nobody has the plugin, and ends.
        self.signal.raise();
    }
}

/// Returns what a plugin of a session that renders as `config` says is activated with.
fn make_setup(config: &RenderConfig, layout: Layout) -> Setup {
    let mut setup = Setup::new(config.sample_rate(), config.max_block(), layout);
    setup.mode = match config.mode() {
        RenderMode::Offline => ProcessMode::Offline,
        _ => ProcessMode::Realtime,
    };
    setup
}
