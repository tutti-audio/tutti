//! The plugin inbox: where the loops tutti runs for a hosted plugin (a crash
//! recovery's reload, a parameter mirror's read, a state snapshot) report to the
//! session.
//!
//! Each loop is a task on the session's executor: a blocking round trip
//! ([`PluginPart::spawn`](crate::session::parts::PluginPart::spawn)) or, for a parameter
//! read, a future ([`PluginPart::spawn_future`](crate::session::parts::PluginPart::spawn_future)). Its task holds a
//! [`Post`], a `Sender` clone, and no executor: it sends one [`Arrival`] when the round
//! trip returns, and `Phase::Plugins` drains the [`Inbox`] before it decides what is due,
//! so what a task sent lands in the update that finds it. Every arrival carries the token
//! the node's record issued with the ask; a landing whose token is not the record's any
//! more (the plugin was crossfaded or removed since) lands nowhere.
//!
//! A task whose session is gone sends into a closed channel and ends silently. A reload
//! always ends in an arrival: [`ReloadPost`] sends [`Arrival::ReloadEnded`] when its task
//! is dropped unrun or panics.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use tutti_graph_node::NodeKey;
use tutti_plugin_types::StateError;
use tutti_units::{Normalized, ParamId};

use super::{Ask, Gate, ParamValues, PluginLoaded};
use crate::{PeerState, RecoveryFailure, Saved};

/// What a loop's task ended with.
pub(crate) enum Arrival {
    /// A reload ended with its plugin.
    Reload {
        node: NodeKey,
        token: Arc<()>,
        snapshot_age: Option<Duration>,
        loaded: Box<PluginLoaded>,
    },
    /// A reload ended without one: its task was dropped or panicked.
    ReloadEnded {
        node: NodeKey,
        token: Arc<()>,
        cause: RecoveryFailure,
    },
    /// A parameter read ended with its values.
    Params {
        node: NodeKey,
        token: Arc<()>,
        values: ParamValues,
    },
    /// A state restore or a preset load the plugin took: the session reads the
    /// plugin's parameters again, and a restore's `replay` is applied.
    Landed {
        node: NodeKey,
        /// The plugin instance the call was made on.
        gate: Gate,
        /// What a state restore leaves for the session to do; `None` for a
        /// preset load.
        replay: Option<Replay>,
        /// The load's ask: its place in the order of the plugin's asks.
        ask: Ask,
    },
    /// An app's project save the plugin answered.
    Saved {
        node: NodeKey,
        /// The plugin instance the save was asked of.
        gate: Gate,
        saved: Box<Saved>,
        ask: Ask,
    },
    /// A state snapshot ended with its state.
    Snapshot {
        node: NodeKey,
        token: Arc<()>,
        ask: Ask,
        state: Result<tutti_plugin_types::PluginState, StateError>,
    },
}

/// What a state restore the plugin took leaves for the session: the restore
/// made every write before it stale, so the session ends the epoch of the
/// writes it owes and then sends `pending`, and loads `mirror` (the restored
/// state of a plugin in a server) into its editor-only instance.
#[derive(Debug)]
pub(crate) struct Replay {
    /// The writes the restored state did not hold, which the session sends
    /// after the load.
    pub(crate) pending: Vec<(ParamId, Normalized)>,
    pub(crate) mirror: Option<Box<PeerState>>,
}

/// The session's end of the plugin loops: the receiver `Phase::Plugins` drains.
pub(crate) struct Inbox {
    rx: Receiver<Arrival>,
    tx: Sender<Arrival>,
}

impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox").finish_non_exhaustive()
    }
}

impl Inbox {
    pub(crate) fn new() -> Self {
        let (tx, rx) = channel();
        Self { rx, tx }
    }

    /// The sending end a task holds.
    pub(crate) fn post(&self) -> Post {
        Post(self.tx.clone())
    }

    /// Everything that arrived, in arrival order.
    pub(crate) fn drain(&self) -> Vec<Arrival> {
        self.rx.try_iter().collect()
    }
}

/// A task's way back to the session: sends never block, and once the session is gone
/// they drop what they carry.
#[derive(Clone, Debug)]
pub(crate) struct Post(Sender<Arrival>);

impl Post {
    /// A parameter read's end.
    pub(crate) fn params(&self, node: NodeKey, token: Arc<()>, values: ParamValues) {
        let _ = self.0.send(Arrival::Params {
            node,
            token,
            values,
        });
    }

    /// A state snapshot's end.
    pub(crate) fn snapshot(
        &self,
        node: NodeKey,
        token: Arc<()>,
        ask: Ask,
        state: Result<tutti_plugin_types::PluginState, StateError>,
    ) {
        let _ = self.0.send(Arrival::Snapshot {
            node,
            token,
            ask,
            state,
        });
    }

    /// An app's project save the plugin answered.
    pub(crate) fn saved(&self, node: NodeKey, gate: Gate, saved: Saved, ask: Ask) {
        let _ = self.0.send(Arrival::Saved {
            node,
            gate,
            saved: Box::new(saved),
            ask,
        });
    }

    /// A state restore or a preset load the plugin took.
    pub(crate) fn landed(&self, node: NodeKey, gate: Gate, replay: Option<Replay>, ask: Ask) {
        let _ = self.0.send(Arrival::Landed {
            node,
            gate,
            replay,
            ask,
        });
    }

    /// A reload's way back: sends its end exactly once.
    pub(crate) fn reload(
        &self,
        node: NodeKey,
        token: Arc<()>,
        snapshot_age: Option<Duration>,
        started: Arc<AtomicBool>,
    ) -> ReloadPost {
        ReloadPost {
            tx: self.0.clone(),
            node,
            token,
            snapshot_age,
            started,
            sent: false,
        }
    }
}

/// A reload task's one end: [`run`](Self::run) sends the load's result, or the panic that
/// ended it, and a task dropped before it ran sends [`RecoveryFailure::ReloadDropped`].
#[must_use = "a reload that is never run ends as dropped"]
pub(crate) struct ReloadPost {
    tx: Sender<Arrival>,
    node: NodeKey,
    token: Arc<()>,
    snapshot_age: Option<Duration>,
    /// Raised when the task begins to run: a reload queued behind a full pool has not.
    started: Arc<AtomicBool>,
    sent: bool,
}

impl ReloadPost {
    /// Runs `load` and sends what it returned, or [`RecoveryFailure::ReloadPanicked`]
    /// when it panicked.
    pub(crate) fn run(mut self, load: impl FnOnce() -> PluginLoaded) {
        self.started.store(true, Ordering::Release);
        let arrival = match catch_unwind(AssertUnwindSafe(load)) {
            Ok(loaded) => Arrival::Reload {
                node: self.node,
                token: Arc::clone(&self.token),
                snapshot_age: self.snapshot_age,
                loaded: Box::new(loaded),
            },
            Err(payload) => self.ended(RecoveryFailure::ReloadPanicked {
                message: tutti_platform::panic_message(payload.as_ref()),
            }),
        };
        self.sent = true;
        let _ = self.tx.send(arrival);
    }

    fn ended(&self, cause: RecoveryFailure) -> Arrival {
        Arrival::ReloadEnded {
            node: self.node,
            token: Arc::clone(&self.token),
            cause,
        }
    }
}

impl Drop for ReloadPost {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(self.ended(RecoveryFailure::ReloadDropped));
        }
    }
}
