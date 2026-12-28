//! The connection of a node to a MIDI device.

use std::sync::Arc;

use tutti_midi_connection::ConnectionState as MidiState;
use tutti_rt_lock::Mutex;

use crate::events::{Event, EventSender};
use crate::key::NodeId;
use crate::patch::NodeContext;
use crate::transport::SessionTransport;

/// Returns what tells the app of the session with ids of this type.
pub(crate) fn event_sender<Id: NodeId>(context: &NodeContext) -> Arc<EventSender<Event<Id>>> {
    let events = Arc::clone(&context.events).downcast();
    events.expect("a node is planned by the session that its ids are of")
}

/// The connection of a node, which its settings and its controls share. It lasts as long as the
/// node.
pub(crate) struct NodeConnection<C>(Arc<Mutex<ConnectionState<C>>>);

enum ConnectionState<C> {
    /// The patch is not accepted yet, or the session is offline.
    Waiting,
    Connected(Arc<C>),
    /// The node is gone.
    Removed,
}

impl<C> NodeConnection<C> {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(ConnectionState::Waiting)))
    }

    /// For a node that never gets a connection, in an offline session.
    pub(crate) fn none() -> Self {
        Self(Arc::new(Mutex::new(ConnectionState::Removed)))
    }

    /// Returns where the connection is, which `read` asks it: `None` if there is none, as once the
    /// session is closed. Why one ended stays to be read.
    pub(crate) fn state(
        &self,
        transport: &SessionTransport,
        read: impl FnOnce(&C) -> MidiState,
    ) -> Option<MidiState> {
        let connection = match &*self.0.lock() {
            ConnectionState::Waiting => None,
            ConnectionState::Connected(connection) => Some(Arc::clone(connection)),
            ConnectionState::Removed => return None,
        };
        // Without a lock, as a question to a connection can wait.
        let state = connection.map_or(MidiState::Opening, |connection| read(&connection));
        let is_over = transport.is_closed() && !matches!(state, MidiState::Ended(_));
        (!is_over).then_some(state)
    }

    /// Keeps `connection`, unless the node was removed by another thread in the meantime. Returns
    /// whether it did.
    pub(crate) fn set(&self, connection: &Arc<C>) -> bool {
        let mut state = self.0.lock();
        let is_removed = matches!(*state, ConnectionState::Removed);
        if !is_removed {
            *state = ConnectionState::Connected(Arc::clone(connection));
        }
        !is_removed
    }

    /// Takes the connection out, because the node is gone. Drop it without a lock: that can wait
    /// for a function that runs.
    #[must_use]
    pub(crate) fn remove(&self) -> Option<Arc<C>> {
        match std::mem::replace(&mut *self.0.lock(), ConnectionState::Removed) {
            ConnectionState::Connected(connection) => Some(connection),
            ConnectionState::Waiting | ConnectionState::Removed => None,
        }
    }

    /// Returns the connection, if there is one. No lock is held then, because a question to it can
    /// wait for a function that runs.
    pub(crate) fn get(&self) -> Option<Arc<C>> {
        match &*self.0.lock() {
            ConnectionState::Connected(connection) => Some(Arc::clone(connection)),
            ConnectionState::Waiting | ConnectionState::Removed => None,
        }
    }
}

impl<C> Clone for NodeConnection<C> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}
