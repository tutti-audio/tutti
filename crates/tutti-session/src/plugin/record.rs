//! What the handles of one plugin have in common.

use std::sync::{Arc, Weak};

use tutti_graph::RenderConfig;
use tutti_graph::RenderMode;
use tutti_plugin::{Error, PluginSource};
use tutti_plugin_client::{Plugin as ClientPlugin, Reports, Server};
use tutti_plugin_slot::PluginSlot;
use tutti_plugin_slot::tutti_plugin_types::{Layout, ProcessMode, Setup};
use tutti_rt_lock::Mutex;

use crate::sample::SessionSample;
use crate::task::TaskReporter;
use crate::transport::SessionTransport;

use super::threads::PluginThreads;
use super::work::{PluginWork, WorkSignal};
use super::{Plugin, Plugins};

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
    /// After `state`, so that the slot is dropped while its notifiers still run.
    pub(super) threads: Arc<PluginThreads>,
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
        Arc::new(Self {
            session,
            source,
            state: Mutex::new(PluginSlotState { slot, server: None }),
            signal: Arc::default(),
            threads,
        })
    }

    /// Starts the plugin's work, which loads the plugin and ends `reporter`'s task.
    pub(super) fn load(
        self: Arc<Self>,
        options: Plugins,
        reporter: TaskReporter<Plugin<F>, Error>,
    ) {
        let signal = Arc::clone(&self.signal);
        let queue = self.threads.queue.clone();
        let work = PluginWork::new(self, options, reporter);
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
