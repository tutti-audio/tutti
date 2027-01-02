//! What the handles of one plugin have in common.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock, Weak};

use tutti_graph::RenderConfig;
use tutti_graph::RenderMode;
use tutti_plugin::{Error, PluginSource};
use tutti_plugin_client::{Plugin as ClientPlugin, Reports, Server};
use tutti_plugin_slot::PluginSlot;
use tutti_plugin_slot::tutti_plugin_types::{Layout, ProcessMode, Setup};
use tutti_rt_lock::Mutex;
use tutti_rt_notify::Notifiers;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::SessionState;
use crate::task::TaskReporter;
use crate::transport::SessionTransport;

use super::threads::PluginThreads;
use super::work::{PluginWork, WorkSignal};
use super::{PendingSave, Plugin, Plugins, SavedPlugin};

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
    /// Takes a save that has no answer yet to the plugin's work.
    saves: OnceLock<Sender<PendingSave<F>>>,
    /// After `state`, so that the slot is dropped while its notifiers still run. `None` where the
    /// session runs no threads for plugins: the slot stays empty then.
    pub(super) threads: Option<Arc<PluginThreads>>,
}

pub(super) struct PluginSlotState<F: SessionSample> {
    pub(super) slot: PluginSlot<(ClientPlugin, Reports), F>,
    /// The server of the instance that is in the slot, or on its way into it.
    pub(super) server: Option<Server>,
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
            state: Mutex::new(PluginSlotState { slot, server: None }),
            signal: Arc::default(),
            saves: OnceLock::new(),
            threads,
        })
    }

    /// Has the plugin's work end the task of `save` once the slot answers. With no work, the save
    /// is dropped, which ends its task with what the slot had.
    pub(super) fn await_answer(&self, save: PendingSave<F>) {
        if let Some(saves) = self.saves.get() {
            // A work that is gone drops the save, which ends its task.
            drop(saves.send(save));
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
        let (sender, saves) = mpsc::channel();
        // The one work of the record.
        drop(self.saves.set(sender));
        let work = PluginWork::new(self, options, session, reporter, saves);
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
