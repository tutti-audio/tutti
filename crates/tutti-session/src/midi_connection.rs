//! What the MIDI nodes do in the same way: their connections to the devices.
//!
//! A node's connection is made when its patch is accepted and closed when the node is gone. A
//! patch with another config on the same ports keeps the node, and hands the config over.

use std::sync::Arc;

use tutti_graph::RenderMode;
use tutti_midi_connection::tutti_midi_os::{Error, Port};
use tutti_midi_connection::{
    ConnectionState as MidiState, InputConfig, InputConnection, InputEvent, OutputConfig,
    OutputConnection, OutputEvent, Ports,
};
use tutti_rt_lock::Mutex;

use crate::events::Event;
use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::transport::SessionTransport;

/// The two kinds of connection that a node has.
pub(crate) trait MidiDevice: Send + Sync + 'static {
    type Config: Clone + PartialEq + Send + 'static;
    type Event: 'static;

    fn event<Id>(id: Id, event: Self::Event) -> Event<Id>;
    fn set_config(&self, config: Self::Config);
    fn state(&self) -> MidiState;
    fn ports_not_opened(&self) -> Vec<(Port, Error)>;
}

macro_rules! midi_device {
    ($connection:ty, $config:ty, $event:ty, $variant:ident) => {
        impl MidiDevice for $connection {
            type Config = $config;
            type Event = $event;

            fn event<Id>(id: Id, event: $event) -> Event<Id> {
                Event::$variant { id, event }
            }

            fn set_config(&self, config: $config) {
                self.set_config(config);
            }

            fn state(&self) -> MidiState {
                self.state()
            }

            fn ports_not_opened(&self) -> Vec<(Port, Error)> {
                self.ports_not_opened()
            }
        }
    };
}

midi_device!(InputConnection, InputConfig, InputEvent, MidiInput);
midi_device!(OutputConnection, OutputConfig, OutputEvent, MidiOutput);

/// What a patch says of a MIDI node.
pub(crate) struct MidiSettings<Id, C: MidiDevice> {
    id: Id,
    pub(crate) config: C::Config,
    pub(crate) ports: Ports,
    /// What closes the connection with the node. The settings of a node that is kept share it.
    closer: Mutex<Option<Arc<NodeCloser<C>>>>,
}

impl<Id: NodeId, C: MidiDevice> MidiSettings<Id, C> {
    pub(crate) fn patch<T>(
        key: Key<T, Id>,
        ports: &Ports,
        config: C::Config,
        plan_node: fn(
            &Self,
            Option<RunningNode<'_>>,
            &NodeContext,
        ) -> Result<PlannedNode, PlanError>,
    ) -> Patch<Id> {
        let settings = Self {
            id: key.id().clone(),
            config,
            ports: ports.clone(),
            closer: Mutex::new(None),
        };
        Patch::with_node(key.id().clone(), settings, plan_node)
    }

    /// Keeps the running node for another config on the same ports, or else makes one.
    ///
    /// `make` gets the connection of the new node, and whether the session is offline: then it
    /// returns no [`Opening`].
    pub(crate) fn plan_node<T: AsRef<NodeConnection<C>> + 'static>(
        &self,
        running: Option<RunningNode<'_>>,
        context: &NodeContext,
        make: impl FnOnce(NodeConnection<C>, bool) -> (BuiltNode, Option<Opening<C>>),
    ) -> PlannedNode {
        let running = running.and_then(RunningNode::downcast::<Self, T>);
        if let Some((old, controls)) = running
            && old.ports == self.ports
            // A connection that ended takes no other config.
            && !matches!(controls.as_ref().state(None), Some(MidiState::Ended(_)))
        {
            self.closer.lock().clone_from(&old.closer.lock());
            let (connection, config) = (controls.as_ref().clone(), self.config.clone());
            return PlannedNode::Kept(Box::new(move || {
                connection.set_config(config);
                true
            }));
        }
        let is_offline = context.config.mode() == RenderMode::Offline;
        let connection = NodeConnection {
            config: Arc::new(Mutex::new(self.config.clone())),
            state: Arc::new(Mutex::new(if is_offline {
                ConnectionState::Removed
            } else {
                ConnectionState::Waiting
            })),
            transport: Arc::clone(&context.transport),
        };
        let (built, opening) = make(connection.clone(), is_offline);
        let Some(Opening { open, last }) = opening else {
            return PlannedNode::New(built);
        };
        *self.closer.lock() = Some(Arc::new(NodeCloser { connection, last }));
        let (id, events) = (self.id.clone(), context.transport.event_sender::<Id>());
        PlannedNode::New(built.when_accepted(move || {
            // Held until the connection is there, so that who reads an event finds it.
            let connecting = Arc::new(Mutex::new(()));
            let held = connecting.lock();
            let gate = Arc::clone(&connecting);
            let connection = open(Box::new(move |event| {
                drop(gate.lock());
                events.send(&C::event(id.clone(), event));
            }));
            // Before the connection can be dropped, as it is if the node is gone already: that
            // waits for the function, which may wait for this.
            drop(held);
            drop(connection);
        }))
    }
}

impl<Id, C: MidiDevice> PartialEq for MidiSettings<Id, C> {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

/// What a new node does once its patch is accepted, and as it goes.
pub(crate) struct Opening<C: MidiDevice> {
    /// Connects, gives the connection to the [`NodeConnection`] and returns it. It gets what the
    /// function of the connection calls to tell the app of an event.
    pub(crate) open: Box<dyn FnOnce(TellEvent<C::Event>) -> Arc<C>>,
    /// Runs when the node is gone, and returns what else to drop then.
    pub(crate) last: Option<LastStep<C>>,
}

pub(crate) type TellEvent<E> = Box<dyn Fn(E) + Send>;

pub(crate) type LastStep<C> = Box<dyn FnOnce() -> Option<Arc<C>> + Send + Sync>;

struct NodeCloser<C: MidiDevice> {
    connection: NodeConnection<C>,
    last: Option<LastStep<C>>,
}

impl<C: MidiDevice> Drop for NodeCloser<C> {
    fn drop(&mut self) {
        let connection = self.connection.remove();
        let other = self.last.take().and_then(|last| last());
        // Without a lock: the drop of the last one ends the notes that are down, and waits for a
        // function that runs.
        drop((connection, other));
    }
}

/// The connection of a node, which its settings and its controls share.
pub(crate) struct NodeConnection<C: MidiDevice> {
    /// What the last patch said.
    config: Arc<Mutex<C::Config>>,
    state: Arc<Mutex<ConnectionState<C>>>,
    transport: Arc<SessionTransport>,
}

enum ConnectionState<C> {
    /// The patch is not accepted yet.
    Waiting,
    Connected(Arc<C>),
    /// The node is gone, or the session is offline and never connects it.
    Removed,
}

impl<C: MidiDevice> NodeConnection<C> {
    /// Returns where the connection is: `None` if there is none, as once the session is closed.
    /// Why one ended stays to be read. `failure` has ended it on the session's side.
    pub(crate) fn state(&self, failure: Option<Error>) -> Option<MidiState> {
        let connection = match &*self.state.lock() {
            ConnectionState::Waiting => None,
            ConnectionState::Connected(connection) => Some(Arc::clone(connection)),
            ConnectionState::Removed => return None,
        };
        // Without a lock, as a question to a connection can wait.
        let state = connection.map_or(MidiState::Opening, |connection| {
            failure.map_or_else(|| connection.state(), MidiState::Ended)
        });
        let is_over = self.transport.is_closed() && !matches!(state, MidiState::Ended(_));
        (!is_over).then_some(state)
    }

    pub(crate) fn config(&self) -> C::Config {
        self.config.lock().clone()
    }

    fn set_config(&self, config: C::Config) {
        self.config.lock().clone_from(&config);
        if let Some(connection) = self.get() {
            connection.set_config(config);
        }
    }

    /// Keeps `connection`, unless the node was removed by another thread in the meantime. Returns
    /// whether it did.
    pub(crate) fn set(&self, connection: &Arc<C>) -> bool {
        let mut state = self.state.lock();
        let is_removed = matches!(*state, ConnectionState::Removed);
        if !is_removed {
            *state = ConnectionState::Connected(Arc::clone(connection));
        }
        !is_removed
    }

    fn remove(&self) -> Option<Arc<C>> {
        match std::mem::replace(&mut *self.state.lock(), ConnectionState::Removed) {
            ConnectionState::Connected(connection) => Some(connection),
            ConnectionState::Waiting | ConnectionState::Removed => None,
        }
    }

    /// Returns the connection, if there is one. No lock is held then, because a question to it can
    /// wait for a function that runs.
    pub(crate) fn get(&self) -> Option<Arc<C>> {
        match &*self.state.lock() {
            ConnectionState::Connected(connection) => Some(Arc::clone(connection)),
            ConnectionState::Waiting | ConnectionState::Removed => None,
        }
    }

    pub(crate) fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        let ports = self.get().map(|connection| connection.ports_not_opened());
        ports.unwrap_or_default()
    }
}

impl<C: MidiDevice> Clone for NodeConnection<C> {
    fn clone(&self) -> Self {
        Self {
            config: Arc::clone(&self.config),
            state: Arc::clone(&self.state),
            transport: Arc::clone(&self.transport),
        }
    }
}
