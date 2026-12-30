//! What the MIDI nodes do in the same way: their connections to the devices.
//!
//! A node's connection is made when its patch is accepted and closed when the node is gone. A
//! patch with another config on the same ports keeps the node, and hands the config over.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Weak};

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
use crate::sample::SessionSample;
use crate::transport::SessionTransport;

/// The two kinds of connection that a node has.
pub(crate) trait MidiDevice: Send + Sync + 'static {
    type Config: Clone + PartialEq + Send + 'static;
    type Event: 'static;

    fn event<Id>(id: Id, event: Self::Event) -> Event<Id>;
    fn ended(error: Error) -> Self::Event;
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

            fn ended(error: Error) -> $event {
                <$event>::Ended(error)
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

/// Plans the node of a device from its settings, and the node that runs now.
type PlanMidiNode<Id, C, F> = fn(
    &MidiSettings<Id, C>,
    Option<RunningNode<'_>>,
    &NodeContext,
) -> Result<PlannedNode<F>, PlanError>;

impl<Id: NodeId, C: MidiDevice> MidiSettings<Id, C> {
    pub(crate) fn patch<T, F: SessionSample>(
        key: Key<T, Id>,
        ports: &Ports,
        config: C::Config,
        plan_node: PlanMidiNode<Id, C, F>,
    ) -> Patch<Id, F> {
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
    pub(crate) fn plan_node<T: AsRef<NodeConnection<C>> + 'static, F: SessionSample>(
        &self,
        running: Option<RunningNode<'_>>,
        context: &NodeContext,
        make: impl FnOnce(NodeConnection<C>, bool) -> (BuiltNode<F>, Option<Opening<C>>),
    ) -> PlannedNode<F> {
        let running = running.and_then(RunningNode::downcast::<Self, T>);
        if let Some((old, controls)) = running
            && old.ports == self.ports
            // A connection that ended takes no other config.
            && !matches!(controls.as_ref().state(), Some(MidiState::Ended(_)))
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
        let opened_for = connection.clone();
        let closer = Arc::new(NodeCloser { connection, last });
        let weak = Arc::downgrade(&closer);
        context.transport.add_node_connection(weak);
        *self.closer.lock() = Some(closer);
        let (id, events) = (self.id.clone(), context.transport.event_sender::<Id>());
        PlannedNode::New(built.when_accepted(move || {
            // Held until the connection is there, so that who reads an event finds it.
            let connecting = Arc::new(Mutex::new(()));
            let held = connecting.lock();
            let gate = Arc::clone(&connecting);
            let tell_events = Arc::clone(&events);
            let tell_id = id.clone();
            let tell: TellEvent<C::Event> = Box::new(move |event| {
                drop(gate.lock());
                tell_events.send(&C::event(tell_id.clone(), event));
            });
            let opened = catch_unwind(AssertUnwindSafe(|| open(tell)));
            // Before a connection can be dropped, as it is if the node is gone already: that
            // waits for the function, which may wait for this.
            drop(held);
            match opened {
                Ok((connection, None)) => drop(connection),
                // The node's side cannot use it: it is closed before the app is told, so that
                // nothing comes after.
                Ok((connection, Some(error))) => {
                    drop((opened_for.fail(error.clone()), connection));
                    events.send(&C::event(id, C::ended(error)));
                }
                // `connect_*` panics in the function of a connection, where nothing is sent.
                Err(payload) => {
                    drop(opened_for.fail(Error::Panicked));
                    resume_unwind(payload);
                }
            }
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
    /// Connects, gives the connection to the [`NodeConnection`] and returns it, with why the
    /// node cannot use it, if it cannot. It gets what the function of the connection calls to
    /// tell the app of an event.
    pub(crate) open: Box<OpenConnection<C>>,
    /// Runs when the node is gone, and returns what else to drop then.
    pub(crate) last: Option<LastStep<C>>,
}

pub(crate) type OpenConnection<C> =
    dyn FnOnce(TellEvent<<C as MidiDevice>::Event>) -> (Arc<C>, Option<Error>);

pub(crate) type TellEvent<E> = Box<dyn Fn(E) + Send>;

/// Returns what to tell the app of `event`: nothing of what a device sends, which is for the node
/// or the follower that listens alone.
pub(crate) fn clone_unless_data(event: &InputEvent) -> Option<InputEvent> {
    let is_data = matches!(
        event,
        InputEvent::Received { .. } | InputEvent::PacketsLost { .. }
    );
    (!is_data).then(|| event.clone())
}

pub(crate) type LastStep<C> = Box<dyn FnOnce() -> Option<Arc<C>> + Send + Sync>;

/// The connection of a node, which holds its ports open for as long as the node is there.
pub(crate) trait CloseConnection: Send + Sync {
    /// Lets the connection go. The node has none from then on.
    fn close_connection(&self);
}

impl<C: MidiDevice> CloseConnection for NodeCloser<C> {
    fn close_connection(&self) {
        // The drop is without the lock of the connection.
        drop(self.connection.remove());
    }
}

/// The connections of the nodes, each for as long as something holds it.
#[derive(Default)]
pub(crate) struct NodeConnections(Mutex<Vec<Weak<dyn CloseConnection>>>);

impl NodeConnections {
    pub(crate) fn add(&self, connection: Weak<dyn CloseConnection>) {
        let mut connections = self.0.lock();
        connections.retain(|connection| connection.strong_count() > 0);
        connections.push(connection);
    }

    pub(crate) fn close_all(&self) {
        let connections = self.0.lock().clone();
        // Without the lock: the drop of a connection ends its notes and waits for its function.
        for connection in connections.iter().filter_map(Weak::upgrade) {
            connection.close_connection();
        }
    }
}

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
    /// The node has no connection that works, as when `connect_*` panicked.
    Failed(Error),
    /// The node is gone, or the session is offline and never connects it.
    Removed,
}

impl<C> ConnectionState<C> {
    fn into_connection(self) -> Option<Arc<C>> {
        match self {
            Self::Connected(connection) => Some(connection),
            _ => None,
        }
    }
}

impl<C: MidiDevice> NodeConnection<C> {
    /// Returns where the connection is: `None` if there is none, as once the session is closed.
    /// Why one ended stays to be read.
    pub(crate) fn state(&self) -> Option<MidiState> {
        let state = match &*self.state.lock() {
            ConnectionState::Waiting => MidiState::Opening,
            // A read does not wait for a function of the connection.
            ConnectionState::Connected(connection) => connection.state(),
            ConnectionState::Failed(error) => MidiState::Ended(error.clone()),
            ConnectionState::Removed => return None,
        };
        let is_over = self.transport.is_closed() && !matches!(state, MidiState::Ended(_));
        (!is_over).then_some(state)
    }

    pub(crate) fn config(&self) -> C::Config {
        self.config.lock().clone()
    }

    fn set_config(&self, config: C::Config) {
        // Held, so that a connection that is being stored gets this config too.
        let state = self.state.lock();
        self.config.lock().clone_from(&config);
        if let ConnectionState::Connected(connection) = &*state {
            connection.set_config(config);
        }
    }

    /// Keeps `connection`, unless the node was removed by another thread in the meantime, and hands
    /// it the config of the last patch: one can have come while it connected. Returns whether it
    /// did.
    pub(crate) fn set(&self, connection: &Arc<C>) -> bool {
        let mut state = self.state.lock();
        let is_removed = matches!(*state, ConnectionState::Removed);
        if !is_removed {
            // The same config does nothing.
            connection.set_config(self.config());
            *state = ConnectionState::Connected(Arc::clone(connection));
        }
        !is_removed
    }

    /// Ends the connection for good, unless the node is gone. Returns what there was, to drop.
    fn fail(&self, error: Error) -> Option<Arc<C>> {
        let mut state = self.state.lock();
        if matches!(*state, ConnectionState::Removed) {
            return None;
        }
        std::mem::replace(&mut *state, ConnectionState::Failed(error)).into_connection()
    }

    fn remove(&self) -> Option<Arc<C>> {
        std::mem::replace(&mut *self.state.lock(), ConnectionState::Removed).into_connection()
    }

    /// Returns the connection, if there is one.
    pub(crate) fn get(&self) -> Option<Arc<C>> {
        match &*self.state.lock() {
            ConnectionState::Connected(connection) => Some(Arc::clone(connection)),
            _ => None,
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
