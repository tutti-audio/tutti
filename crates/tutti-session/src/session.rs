use std::any::Any;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tutti_graph::{CommitError, Frame, Generation, Graph};

use crate::applied::{Applied, ApplyError, Change, ChangeResult};
use crate::builder::Builder;
use crate::key::{AnyKey, Key, NodeId};
use crate::nodes::{Nodes, PatchError};
use crate::patch::IntoPatch;
use crate::transport::{SharedTransport, TransportControls};

/// A running graph that follows the descriptions an app gives it.
///
/// It is a handle: a clone is the same session, and every method can be called on any thread but
/// the one that renders. `Id` is the app's own type of id.
pub struct Session<Id>(Arc<Shared<Id>>);

impl Session<()> {
    /// Returns the settings of a new session, all at their defaults.
    pub fn builder() -> Builder {
        Builder::new()
    }
}

impl<Id: NodeId> Session<Id> {
    pub(crate) const fn new(shared: Arc<Shared<Id>>) -> Self {
        Self(shared)
    }

    /// Changes what sounds into what `patch` describes.
    ///
    /// The patch is the whole description, not an addition to the last one. For each key:
    ///
    /// - A new one: the node is built.
    /// - One with the same settings as before: the running node is kept.
    /// - One with other settings: the node is built again, and its parameters keep the values they
    ///   have now. A parameter whose first value follows from the settings, and changes with them,
    ///   takes the new one.
    /// - One that is not in the patch any more: the node is removed.
    ///
    /// The call does not wait for the audio thread. The returned [`Applied`] tells when the change is
    /// heard, and can be ignored.
    ///
    /// # Errors
    ///
    /// [`PatchError`], if the patch does not fit together or a node cannot be prepared. Nothing
    /// changes then.
    pub fn patch(&self, patch: impl IntoPatch<Id>) -> Result<Applied, PatchError<Id>> {
        let patch = patch.into_patch();
        let (change, applied) = Applied::new();
        let mut state = self.0.lock();
        let State { graph, nodes, .. } = &mut *state;
        nodes.patch(graph, patch)?;
        let latency = graph.topology().timing().alignment();
        // The old graph still runs, and may be the later one.
        let latency = latency.max(graph.output_latency()).get();
        self.0.transport.set_latency(latency);
        // A closed session drops the change, which says so.
        let replaced = if state.closed {
            Some((change, Err(ApplyError::Closed)))
        } else {
            let older = state.waiting.replace(change);
            older.map(|older| (older, Ok(ChangeResult::Replaced)))
        };
        drop(state);
        if let Some((change, end)) = replaced {
            change.finish(end);
        }
        Ok(applied)
    }

    /// Returns the controls of the node at `key`: its parameters, to read and to set, and what it
    /// reports.
    ///
    /// They belong to the node that runs now. After a patch with other settings for the key, ask
    /// again.
    ///
    /// # Errors
    ///
    /// [`UnknownNode`], if the last patch has no node at `key`.
    pub fn controls<C: Any + Clone>(&self, key: Key<C, Id>) -> Result<C, UnknownNode<Id>> {
        let key = key.any();
        let state = self.0.lock();
        let controls = state.nodes.controls(&key).cloned();
        drop(state);
        controls.ok_or(UnknownNode(key))
    }
}

impl<Id> Session<Id> {
    /// Returns the controls of the transport: play, stop, seek, the loop, the tempo and the position.
    #[must_use]
    pub fn transport(&self) -> TransportControls {
        TransportControls::new(Arc::clone(&self.0.transport))
    }
}

impl<Id> Clone for Session<Id> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<Id> fmt::Debug for Session<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// The last patch has no node with this key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the session has no node {0:?}")]
pub struct UnknownNode<Id: fmt::Debug>(pub AnyKey<Id>);

/// What the handles of a session and the thread that drives it share.
pub(crate) struct Shared<Id> {
    state: Mutex<State<Id>>,
    transport: Arc<SharedTransport>,
}

struct State<Id> {
    graph: Graph<f32>,
    nodes: Nodes<Id>,
    /// The latest change, not sent to the renderer yet.
    waiting: Option<Change>,
    /// The change the renderer was sent, until it runs.
    sent: Option<(Generation, Change)>,
    closed: bool,
}

impl<Id> Shared<Id> {
    pub(crate) fn new(graph: Graph<f32>, nodes: Nodes<Id>) -> Self {
        // The empty graph is the first change: the renderer renders nothing before it has one.
        let (empty, _) = Applied::new();
        let transport = Arc::new(SharedTransport::new(graph.config()));
        let state = Mutex::new(State {
            graph,
            nodes,
            waiting: Some(empty),
            sent: None,
            closed: false,
        });
        Self { state, transport }
    }

    /// Nothing leaves the state half changed when it panics, so a poisoned lock is fine.
    fn lock(&self) -> MutexGuard<'_, State<Id>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the changes one step further: ends the ones that are heard, and sends the next.
    ///
    /// The frames before `rendered` are rendered, and those before `rendered_soon` are about to be.
    pub(crate) fn advance(&self, rendered: Frame, rendered_soon: Frame) {
        self.transport.advance(rendered, rendered_soon);
        let mut state = self.lock();
        let running = state.take_running();
        let failed = state.send_waiting();
        // A change that ends can run code of the app, which may call the session.
        drop(state);
        if let Some(change) = running {
            change.finish(Ok(ChangeResult::Applied));
        }
        if let Some((change, error)) = failed {
            change.finish(Err(error));
        }
    }

    /// Frees what the renderer no longer uses.
    pub(crate) fn reclaim(&self) {
        self.lock().graph.reclaim();
    }

    /// Ends every change: the renderer is about to go.
    pub(crate) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        let changes = (state.waiting.take(), state.sent.take());
        drop(state);
        drop(changes);
        self.transport.close();
    }
}

impl<Id> State<Id> {
    fn take_running(&mut self) -> Option<Change> {
        let graph = &self.graph;
        let sent = self.sent.take_if(|(sent, _)| graph.is_running(*sent));
        sent.map(|(_, change)| change)
    }

    /// Sends the latest change, unless the one before it is still on its way.
    fn send_waiting(&mut self) -> Option<(Change, ApplyError)> {
        if self.sent.is_some() {
            return None;
        }
        let change = self.waiting.take()?;
        match self.graph.commit() {
            Ok(generation) => {
                self.sent = Some((generation, change));
                None
            }
            Err(CommitError::InFlight) => {
                self.waiting = Some(change);
                None
            }
            Err(CommitError::Disconnected) => Some((change, ApplyError::Closed)),
            Err(error) => Some((change, ApplyError::Commit(error))),
        }
    }
}
