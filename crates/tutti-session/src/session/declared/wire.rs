//! A declared wire resolved onto the graph's own wire kinds: the keys of a
//! patch's ends become nodes, and the ports they name become the ports
//! [`Graph::connect`] takes.

use std::collections::{BTreeMap, BTreeSet};
use tutti_graph::{
    BusOutputPort, CycleEdge, EdgeId, EventInputPort, EventOutputPort, GraphSpec, NodeBus, NodeKey,
    PortSink,
};
use tutti_units::{Gain, Samples};

use crate::graph::{Pending, Unwiring};
use crate::key::{BusEnd, Inlet, MainSink, Outlet};
use crate::patch::PatchFloat;
use crate::patch::{ChannelEnds, Owner, SessionEnd, WireDecl, WireEnds, WireId};
use crate::session::parts::MidiPart;
use crate::{
    BusInputPort, ChannelEdge, ChannelWire, ConnectError, Connection, EventEdge, Graph, InputPort,
    MainBusWire, MainOutput, OutputPort, Wire,
};

/// What a patch last made of one wire: the options it was declared with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KeptWire {
    pub(crate) unfaded: bool,
    pub(crate) initial: Option<Gain>,
}

impl KeptWire {
    pub(crate) fn of<K>(wire: &WireDecl<K>) -> Self {
        Self {
            unfaded: wire.unfaded,
            initial: wire.initial,
        }
    }
}

/// The pair of ports an edge joins, whatever the edge's kind: what a pair of
/// ports holds at most one edge of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Ports {
    Audio(ChannelEdge),
    Event(EventEdge),
}

impl Ports {
    /// The pairs of ports `wire`'s edges join: none for a bus wire.
    pub(crate) fn of<F: PatchFloat>(
        wire: Resolved,
        graph: &Graph<F>,
        pending: Pending<'_>,
    ) -> Vec<Self> {
        match wire {
            Resolved::Event(from, to, _) => vec![Self::Event(EventEdge::new(from, to))],
            Resolved::Channel(..) | Resolved::Main(..) => wire
                .edges(graph, pending)
                .into_iter()
                .map(Self::Audio)
                .collect(),
            Resolved::Bus(..) => Vec::new(),
        }
    }

    /// The delay of the edge the graph holds on these ports: `None` for no
    /// edge, `Some(None)` for a direct one.
    pub(crate) fn held_delay<F: PatchFloat>(self, graph: &Graph<F>) -> Option<Option<Samples>> {
        match self {
            Self::Audio(edge) => graph.held_delay(edge),
            Self::Event(edge) => graph.held_event_delay(edge.source(), edge.sink()),
        }
    }
}

/// Which node a key names at one end of a wire: the node itself, or, for an
/// instrument's audio leaving it, the strip after its main pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Node,
    Strip,
}

/// The nodes the session owns, as a patch resolves a [`SessionEnd`] to one:
/// a view of the session's parts, which a patch reads and never holds across a
/// commit.
#[derive(Debug)]
pub(crate) struct SessionNodes<'a, K> {
    /// The metronome's node.
    click: NodeKey,
    /// The MIDI's nodes.
    midi: &'a MidiPart<K>,
    /// The nodes the ends of one patch named when it began: a handle dropped on
    /// another thread mid-patch does not change what the patch resolves, and the
    /// node stays in the graph until the sweep takes it out.
    pinned: &'a BTreeMap<SessionEnd, NodeKey>,
}

/// The pinned ends of a view of the session's nodes that pins none.
pub(crate) static UNPINNED: BTreeMap<SessionEnd, NodeKey> = BTreeMap::new();

impl<'a, K> SessionNodes<'a, K> {
    /// The session's nodes; `pinned` answers for the ends it holds.
    pub(crate) fn new(
        click: NodeKey,
        midi: &'a MidiPart<K>,
        pinned: &'a BTreeMap<SessionEnd, NodeKey>,
    ) -> Self {
        Self {
            click,
            midi,
            pinned,
        }
    }

    /// The node `end` names, `None` for the main output, which is not a node,
    /// and for a port, sink or peer that is closed, retired or not established.
    pub(crate) fn node(&self, end: &SessionEnd) -> Option<NodeKey> {
        if *end == SessionEnd::MainOutput {
            return None;
        }
        self.pinned.get(end).copied().or_else(|| {
            if *end == SessionEnd::Click {
                Some(self.click)
            } else {
                self.midi.end_node(end)
            }
        })
    }

    /// The node `end` names as [`node`](Self::node) does, and a peer's also
    /// while it is away: the node a kept wire's edge ends at.
    fn held_node(&self, end: &SessionEnd) -> Option<NodeKey> {
        self.node(end).or_else(|| self.midi.held_end_node(end))
    }

    /// The node `owner` names: an app key through `node`, a session end through
    /// the session; the end when it names no node.
    fn resolve(
        &self,
        owner: &Owner<K>,
        role: Role,
        node: impl Fn(&K, Role) -> NodeKey,
    ) -> Result<NodeKey, SessionEnd> {
        match owner {
            Owner::App(key) => Ok(node(key, role)),
            Owner::Session(end) => self.node(end).ok_or_else(|| end.clone()),
        }
    }
}

/// The ports the channel wire `ends` joins, its keys named by `node`: the
/// output leaves from `source`, the strip of an instrument or its node, and
/// arrives at a node's input or a channel of the main output.
pub(super) fn resolve_channel<K>(
    ends: &ChannelEnds<K>,
    source: Role,
    node: impl Fn(&K, Role) -> NodeKey,
) -> (OutputPort, InputPort) {
    let start = ends
        .source
        .app()
        .expect("a channel wire leaves a node the app declared");
    let sink = match &ends.sink {
        Owner::App(key) => InputPort::new(node(key, Role::Node), ends.input),
        Owner::Session(SessionEnd::MainOutput) => MainOutput::channel(ends.input),
        Owner::Session(_) => unreachable!("a channel wire arrives at a node or the main output"),
    };
    (OutputPort::new(node(start, source), ends.output), sink)
}

/// A wire as the graph names it, with its feedback delay (`None` for a direct
/// wire). A bus wire has no delayed edge.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Resolved {
    Channel(OutputPort, InputPort, Option<Samples>),
    Main(NodeKey, MainSink, Option<Samples>),
    Bus(BusOutputPort, BusInputPort),
    Event(EventOutputPort, EventInputPort, Option<Samples>),
}

impl Resolved {
    /// The graph's wire for `id`, its keys named by `node` and its session
    /// ends by `session`: audio leaves an instrument from its strip, and
    /// everything else is the node.
    ///
    /// # Errors
    ///
    /// The session end the wire names that names no node: a port or sink
    /// closed, a peer not established. A channel wire names none but the main
    /// output, which is no node.
    pub(super) fn of<K>(
        id: &WireId<K>,
        session: &SessionNodes<'_, K>,
        node: impl Fn(&K, Role) -> NodeKey,
    ) -> Result<Self, SessionEnd> {
        let delay = id.delay;
        let out = |owner: &Owner<K>| session.resolve(owner, Role::Strip, &node);
        let at = |owner: &Owner<K>| session.resolve(owner, Role::Node, &node);
        let main_output =
            |owner: &Owner<K>| matches!(owner, Owner::Session(SessionEnd::MainOutput));
        Ok(match &id.ends {
            WireEnds::Main(from, to) => Self::Main(
                out(from)?,
                if main_output(to) {
                    MainSink::MainOutput
                } else {
                    MainSink::Node(at(to)?)
                },
                delay,
            ),
            WireEnds::Channel(ends) | WireEnds::InstrumentNode(ends) => {
                if let Some(end) = id
                    .ends
                    .session_ends()
                    .find(|end| **end != SessionEnd::MainOutput)
                {
                    return Err(end.clone());
                }
                let source = match id.ends {
                    WireEnds::InstrumentNode(_) => Role::Node,
                    _ => Role::Strip,
                };
                let (from, to) = resolve_channel(ends, source, &node);
                Self::Channel(from, to, delay)
            }
            WireEnds::Event(from, port, to, input) => Self::Event(
                EventOutputPort::new(at(from)?, *port),
                EventInputPort::new(at(to)?, *input),
                delay,
            ),
            WireEnds::Bus(from, port, to, bus) => Self::Bus(
                BusOutputPort::Node(NodeBus::new(out(from)?, *port)),
                if main_output(to) {
                    BusInputPort(BusEnd::MainOutput)
                } else {
                    BusInputPort::new(at(to)?, *bus)
                },
            ),
        })
    }

    /// Whether the graph would take the wire, with nothing changed.
    pub(crate) fn check<F: PatchFloat>(
        self,
        graph: &Graph<F>,
        pending: Pending<'_>,
    ) -> Result<(), ConnectError> {
        match self {
            Self::Channel(o, i, _) => graph.check_wire(pending, o, i),
            Self::Main(from, to, _) => graph.main_wires(pending, from, to).map(drop),
            Self::Bus(o, i) => graph.check_bus_nodes(pending, o, i),
            Self::Event(o, i, _) => graph.check_event_wire(pending, o, i),
        }
    }

    /// The audio edges the wire is: one channel, one per channel of a main
    /// bus, none for a bus or an event wire.
    pub(crate) fn edges<F: PatchFloat>(
        self,
        graph: &Graph<F>,
        pending: Pending<'_>,
    ) -> Vec<ChannelEdge> {
        match self {
            Self::Channel(o, i, _) => vec![ChannelEdge::new(o, i)],
            Self::Main(from, to, _) => graph
                .main_wires(pending, from, to)
                .map(|wires| {
                    wires
                        .into_iter()
                        .map(|(o, i)| ChannelEdge::new(o, i))
                        .collect()
                })
                .unwrap_or_default(),
            Self::Bus(..) | Self::Event(..) => Vec::new(),
        }
    }

    /// The feedback delay of the wire, `None` for a direct one.
    fn delay(self) -> Option<Samples> {
        match self {
            Self::Channel(.., delay) | Self::Main(.., delay) | Self::Event(.., delay) => delay,
            Self::Bus(..) => None,
        }
    }

    /// Writes the wire into `spec` (or takes it out), and names the edges it
    /// is there: what `GraphSpec::cycle` reports a cycle by.
    pub(crate) fn in_spec<F: PatchFloat>(
        self,
        spec: &mut GraphSpec,
        graph: &Graph<F>,
        pending: Pending<'_>,
        connect: bool,
    ) -> Vec<CycleEdge> {
        let mut named = Vec::new();
        match self {
            Self::Channel(..) | Self::Main(..) => {
                for edge in self.edges(graph, pending) {
                    let Some(EdgeId {
                        sink: PortSink::Port(at),
                        from,
                    }) = Graph::<F>::edge_id(edge, self.delay())
                    else {
                        continue;
                    };
                    if connect {
                        spec.connect(at, from);
                    } else {
                        spec.disconnect(at, from);
                    }
                    named.push(CycleEdge::Audio(at));
                }
            }
            Self::Event(from, at, delay) => {
                if connect {
                    spec.connect_events(
                        at,
                        match delay {
                            None => tutti_graph::EventEdge::Direct(from),
                            Some(delay) => tutti_graph::EventEdge::Feedback { from, delay },
                        },
                    );
                } else {
                    spec.disconnect_events(at, from);
                }
                named.push(CycleEdge::Event { at, from });
            }
            Self::Bus(from, to) => match to.0 {
                BusEnd::Node(at) => {
                    if connect {
                        spec.connect_bus(from, at);
                    } else {
                        spec.disconnect_bus(from, at);
                    }
                    named.push(CycleEdge::Bus { at, from });
                }
                BusEnd::MainOutput => {
                    if connect {
                        spec.connect_bus_to_main_output(from);
                    } else {
                        spec.disconnect_bus_from_main_output(from);
                    }
                }
            },
        }
        named
    }

    /// Whether the graph holds the wire: every edge of it, of its delay, or
    /// for a bus wire the edge itself.
    pub(crate) fn held<F: PatchFloat>(self, graph: &Graph<F>) -> bool {
        match self {
            Self::Channel(..) | Self::Main(..) | Self::Event(..) => {
                let ports = Ports::of(self, graph, None);
                !ports.is_empty()
                    && ports
                        .into_iter()
                        .all(|ports| ports.held_delay(graph) == Some(self.delay()))
            }
            Self::Bus(from, to) => graph.holds_bus_edge(from, to),
        }
    }

    /// Connects the wire, with no fade when `unfaded`, and a gain lane at
    /// `initial` on each of its edges.
    pub(crate) fn connect<F: PatchFloat>(
        self,
        graph: &mut Graph<F>,
        unfaded: bool,
        initial: Option<Gain>,
    ) -> Result<(), ConnectError> {
        let edges = match self {
            Self::Channel(o, i, d) => {
                let edges = graph.add_channel_wire(o, i, d)?;
                finished(
                    Connection::<ChannelWire, F>::new(graph, edges, o, i),
                    unfaded,
                )
            }
            Self::Main(o, to, d) => {
                let edges = graph.add_main_wire(o, to, d)?;
                finished(
                    Connection::<MainBusWire, F>::new(graph, edges, o, to),
                    unfaded,
                )
            }
            Self::Bus(o, i) => finished(graph.connect(o, i)?, unfaded),
            Self::Event(o, i, d) => {
                graph.add_event_edge(o, i, d)?;
                Vec::new()
            }
        };
        if let Some(gain) = initial {
            for edge in edges {
                graph
                    .declare_edge_gain(edge, gain)
                    .expect("a declared initial gain is finite");
            }
        }
        Ok(())
    }

    /// Takes the wire out, with no fade when `unfaded`.
    pub(crate) fn disconnect<F: PatchFloat>(
        self,
        graph: &mut Graph<F>,
        unfaded: bool,
    ) -> Result<(), ConnectError> {
        match self {
            Self::Channel(o, i, _) => cut(graph, o, i, unfaded),
            Self::Main(o, MainSink::Node(i), _) => cut(graph, o, i, unfaded),
            Self::Main(o, MainSink::MainOutput, _) => cut(graph, o, MainOutput, unfaded),
            Self::Bus(o, i) => cut(graph, o, i, unfaded),
            Self::Event(o, i, _) => cut(graph, o, i, unfaded),
        }
    }
}

/// The edges of `connection`, hardened when `unfaded`.
fn finished<F: PatchFloat, W: Wire>(
    connection: Connection<'_, W, F>,
    unfaded: bool,
) -> Vec<ChannelEdge> {
    let connection = if unfaded {
        connection.unfaded()
    } else {
        connection
    };
    connection.edges()
}

fn cut<F: PatchFloat, O: Outlet, T: Inlet<O::Wire>>(
    graph: &mut Graph<F>,
    from: O,
    to: T,
    unfaded: bool,
) -> Result<(), ConnectError> {
    let cut = graph.disconnect(from, to)?;
    if unfaded {
        let _ = cut.unfaded();
    }
    Ok(())
}

impl Resolved {
    /// Whether `dropped`'s re-insert took an edge from the wire: for a main
    /// bus wire, one of its main-bus pairings.
    fn lost(self, dropped: &Unwiring) -> bool {
        match self {
            Self::Channel(o, i, _) => dropped.edges.contains(&ChannelEdge::new(o, i)),
            Self::Main(from, to, _) => {
                let to = match to {
                    MainSink::Node(node) => Some(node),
                    MainSink::MainOutput => None,
                };
                dropped
                    .main
                    .iter()
                    .any(|e| e.source().node() == from && e.sink().node() == to)
            }
            Self::Bus(o, i) => dropped.bus_edges.contains(&(o, i)),
            Self::Event(o, i, _) => dropped.event_edges.contains(&EventEdge::new(o, i)),
        }
    }
}

impl<K: Ord + Clone, F: PatchFloat> super::Kept<K, F> {
    /// The node each session end of a kept wire holds, but for the ends in
    /// `named`: a peer that is away keeps its node and the edges its kept
    /// wires left, so a kept wire resolves to them while a new one is refused.
    pub(crate) fn held_pins(
        &self,
        now: &SessionNodes<'_, K>,
        named: &BTreeSet<SessionEnd>,
    ) -> BTreeMap<SessionEnd, NodeKey> {
        self.wires
            .keys()
            .flat_map(|id| id.ends.session_ends())
            .filter(|end| !named.contains(*end))
            .filter_map(|end| Some((end.clone(), now.held_node(end)?)))
            .collect()
    }

    /// The graph's wire for `id` when each of its ends exists: every key it
    /// names is declared, and every session end it names names a node. `None`
    /// for a wire an end of which is gone, which took the wire with it.
    pub(super) fn resolve(
        &self,
        id: &WireId<K>,
        session: &SessionNodes<'_, K>,
    ) -> Option<Resolved> {
        id.keys()
            .all(|key| self.nodes.contains_key(key))
            .then(|| Resolved::of(id, session, |key, role| self.at(key, role)).ok())
            .flatten()
    }

    /// The declared wires `dropped`'s re-insert took an edge from, in key order.
    pub(crate) fn unwired(
        &self,
        dropped: &Unwiring,
        session: &SessionNodes<'_, K>,
    ) -> Vec<WireEnds<K>> {
        self.wires
            .keys()
            .filter(|id| {
                self.resolve(id, session)
                    .is_some_and(|wire| wire.lost(dropped))
            })
            .map(|id| id.ends.clone())
            .collect()
    }
}
