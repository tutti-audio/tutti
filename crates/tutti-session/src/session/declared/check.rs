//! What a patch's declared nodes and wires are checked against before anything
//! changes: the wires the graph would take, the feedback and second edges, and
//! the cycles.

use std::collections::{BTreeMap, BTreeSet};

use tutti_buffers::ChannelLayout;
use tutti_graph::{
    BusOutputPort, CycleEdge, Edge, EdgeId, EventEdge, EventInputPort, EventOutputPort, GraphSpec,
    NodeMix, NodeSpec, ParamIn, PortSource,
};
use tutti_graph_node::{MAX_PORTS, NodeKey, Shape};
use tutti_units::Samples;

use super::instrument::Parts;
use super::wire::{KeptWire, Ports, Resolved, Role, SessionNodes, resolve_channel};
use super::{Kept, PatchError, Planned};
use crate::key::BusEnd;
use crate::patch::PatchFloat;
use crate::patch::{
    ChannelEnds, End, Feed, ModDecls, ModKind, Owner, Placed, RouteDecls, WireEnds, WireId,
};
use crate::{AppKey, BusInputPort, ConnectError, Graph, OutputPort};

/// Refuses what the declared nodes and wires cannot make, with nothing changed,
/// and names the edges leaving the graph that would close a cycle with them.
pub(super) fn check<K: AppKey, F: PatchFloat>(
    graph: &Graph<F>,
    planned: &Planned<K, F>,
    session: &SessionNodes<'_, K>,
    wires: &BTreeMap<WireId<K>, KeptWire>,
    kept: &Kept<K, F>,
    mods: &ModDecls<K>,
    routes: &RouteDecls<K>,
    derived: &BTreeSet<NodeKey>,
) -> Result<Cuts, PatchError<K>> {
    widths(planned)
        .and_then(|()| ports(graph, planned))
        .and_then(|()| self::wires(graph, planned, session, wires))
        .and_then(|()| {
            routes.check(
                graph,
                Some(&planned.shapes),
                |key| planned.at.get(key).copied(),
                |end| session.node(end),
            )
        })
        .and_then(|()| feedback(graph, planned, session, wires, kept))
        .and_then(|()| acyclic(graph, planned, session, wires, kept, mods, derived))
}

/// The edges leaving the graph that would close a cycle with the patch's
/// wiring: cut at the patch, not faded.
#[derive(Default)]
pub(super) struct Cuts {
    pub(super) edges: Vec<EdgeId>,
    pub(super) buses: Vec<(BusOutputPort, BusInputPort)>,
}

/// Takes `gone` out of `spec`: the nodes, and every edge into or out of them
/// (audio, event, param, gain and bus).
fn forget_nodes(spec: &mut GraphSpec, gone: &BTreeSet<NodeKey>) {
    let from_gone =
        |source: PortSource| matches!(source, PortSource::Node(p) if gone.contains(&p.node()));
    let edge_gone = |edge: &Edge| match *edge {
        Edge::Direct(source) => from_gone(source),
        Edge::Feedback(f) => gone.contains(&f.from.node()),
    };
    for node in gone {
        spec.topology.nodes.remove(node);
    }
    spec.topology.edges.retain(|at, edges| {
        edges.retain(|e| !edge_gone(e));
        !gone.contains(&at.node()) && !edges.is_empty()
    });
    for sources in &mut spec.topology.outputs {
        sources.retain(|source| !from_gone(*source));
    }
    spec.events.retain(|at, edges| {
        edges.retain(|e| !gone.contains(&e.from().node()));
        !gone.contains(&at.node()) && !edges.is_empty()
    });
    spec.params
        .retain(|at, from| !gone.contains(&at.node) && !gone.contains(&from.node()));
    spec.gains.retain(|id, _| match id {
        EdgeId::Port { at, from } => !gone.contains(&at.node()) && !edge_gone(from),
        EdgeId::Output { from, .. } => !edge_gone(&Edge::Direct(*from)),
    });
    let bus_gone = |source: &BusOutputPort| matches!(source, BusOutputPort::Node(bus) if gone.contains(&bus.node()));
    spec.bus_edges.retain(|at, feeds| {
        feeds.retain(|feed| !bus_gone(&feed.source));
        !gone.contains(&at.node()) && !feeds.is_empty()
    });
    spec.main_output_sources
        .retain(|feed| !bus_gone(&feed.source));
}

/// Refuses a node with more ports on one side than the graph compiles.
fn widths<K: AppKey, F: PatchFloat>(planned: &Planned<K, F>) -> Result<(), PatchError<K>> {
    for p in &planned.nodes {
        let Some(shape) = planned.shapes.get(&p.id) else {
            continue;
        };
        let widest = [
            shape.audio_in().count() as usize,
            shape.audio_out().count() as usize,
            usize::from(shape.event_in),
            usize::from(shape.event_out),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if widest > MAX_PORTS {
            return Err(PatchError::TooManyPorts {
                key: p.key.clone(),
                count: widest,
            });
        }
    }
    Ok(())
}

/// Refuses a played key whose node has no event input for its queue: the one
/// judge of a played key's event input over a shape, which `ports` calls for
/// every played node, a plugin or a config-built one.
///
/// # Errors
///
/// [`PatchError::Wire`] with [`ConnectError::NoSuchEventIn`] for a shape with no
/// event input.
fn event_input_of<K: AppKey>(key: &K, node: NodeKey, shape: &Shape) -> Result<(), PatchError<K>> {
    if shape.event_input(0).is_some() {
        return Ok(());
    }
    Err(PatchError::Wire {
        ends: WireEnds::Event(Owner::App(key.clone()), 0, Owner::App(key.clone()), 0),
        cause: ConnectError::NoSuchEventIn(EventInputPort::new(node, 0)),
    })
}

/// Refuses a played key whose node lacks the ports the session wires: an event
/// input for its queue and, for a node built from a config, the two outputs of
/// its main pair (a plugin's pair is judged by its own check). A kept node is
/// judged by the shape the graph holds.
fn ports<K: AppKey, F: PatchFloat>(
    graph: &Graph<F>,
    planned: &Planned<K, F>,
) -> Result<(), PatchError<K>> {
    for p in &planned.nodes {
        if p.declaration.played.is_none() {
            continue;
        }
        let shape = p
            .plan
            .shape()
            .or_else(|| graph.shape(p.id))
            .expect("a played key's node has a shape: planned, or the one a kept node holds");
        event_input_of(&p.key, p.id, &shape)?;
        let Some(main) = p.plan.built().and_then(|built| built.main) else {
            continue;
        };
        let outputs = usize::from(shape.audio_out().count());
        if let Some(port) = main
            .map(usize::from)
            .into_iter()
            .find(|&port| port >= outputs)
        {
            return Err(PatchError::Wire {
                ends: WireEnds::Channel(ChannelEnds {
                    source: Owner::App(p.key.clone()),
                    output: port,
                    sink: Owner::App(p.key.clone()),
                    input: 0,
                }),
                cause: ConnectError::NoSuchOutPort(OutputPort::new(p.id, port)),
            });
        }
    }
    Ok(())
}

/// The graph's wire for a wire the patch declares, its keys named by the plan.
///
/// # Errors
///
/// [`PatchError::NoSuchEnd`] for a session end that names no node.
fn planned_wire<K: AppKey, F: PatchFloat>(
    id: &WireId<K>,
    planned: &Planned<K, F>,
    session: &SessionNodes<'_, K>,
) -> Result<Resolved, PatchError<K>> {
    Resolved::of(id, session, |key, role| planned.of(key, role)).map_err(PatchError::NoSuchEnd)
}

/// Refuses a wire the declared nodes cannot make, with nothing changed.
fn wires<K: AppKey, F: PatchFloat>(
    graph: &Graph<F>,
    planned: &Planned<K, F>,
    session: &SessionNodes<'_, K>,
    wires: &BTreeMap<WireId<K>, KeptWire>,
) -> Result<(), PatchError<K>> {
    let pending = Some(&planned.shapes);
    let mut buses = Vec::new();
    let mut bus_ends = Vec::new();
    for id in wires.keys() {
        // An instrument takes events: its audio is its node's own.
        let into_instrument = id.sink().app().filter(|to| {
            planned.strips.contains_key(*to) && !matches!(id.ends, WireEnds::Event(..))
        });
        if let Some(to) = into_instrument {
            return Err(PatchError::Wire {
                ends: id.ends.clone(),
                cause: ConnectError::NotAnInput(planned.at[to]),
            });
        }
        let resolved = planned_wire(id, planned, session)?;
        resolved
            .check(graph, pending)
            .map_err(|cause| PatchError::Wire {
                ends: id.ends.clone(),
                cause,
            })?;
        if let Resolved::Bus(from, to) = resolved {
            buses.push((from, to));
            bus_ends.push(&id.ends);
        }
    }
    if let Some((at, cause)) = graph.first_unlowered(pending, &buses) {
        return Err(PatchError::Wire {
            ends: bus_ends[at].clone(),
            cause: ConnectError::Bus(cause),
        });
    }
    Ok(())
}

/// Refuses a feedback wire the graph would not compile, and a wire that
/// puts a second edge on ports that hold one, with nothing changed.
fn feedback<K: AppKey, F: PatchFloat>(
    graph: &Graph<F>,
    planned: &Planned<K, F>,
    session: &SessionNodes<'_, K>,
    wires: &BTreeMap<WireId<K>, KeptWire>,
    kept: &Kept<K, F>,
) -> Result<(), PatchError<K>> {
    let pending = Some(&planned.shapes);
    let max_block = graph.max_block_samples();
    // What the patch takes out leaves its ports free for another kind.
    let mut leaving = BTreeSet::new();
    for id in kept.wires.keys().filter(|id| !wires.contains_key(*id)) {
        if let Some(resolved) = kept.resolve(id, session) {
            leaving.extend(
                Ports::of(resolved, graph, None)
                    .into_iter()
                    .map(|ports| (ports, id.delay)),
            );
        }
    }
    let mut declared: BTreeMap<Ports, Option<Samples>> = BTreeMap::new();
    for id in wires.keys() {
        if let Some(delay) = id.delay
            && delay < max_block
        {
            return Err(PatchError::FeedbackTooShort {
                ends: id.ends.clone(),
                delay,
                max_block,
            });
        }
        let resolved = planned_wire(id, planned, session)?;
        for ports in Ports::of(resolved, graph, pending) {
            let twice = declared
                .insert(ports, id.delay)
                .is_some_and(|other| other != id.delay);
            let held = ports
                .held_delay(graph)
                .is_some_and(|held| held != id.delay && !leaving.contains(&(ports, held)));
            if twice || held {
                return Err(PatchError::TwoEdges {
                    ends: id.ends.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Refuses a wire that closes a cycle the graph would not compile, and
/// names the edges leaving the graph that must be cut for it not to: the
/// graph's own search ([`GraphSpec::cycle`](tutti_graph::GraphSpec::cycle))
/// over its whole wiring, the edges it only fades out included (the compile
/// counts them), plus the declared wires. A feedback edge is cut by the
/// search. An edge that leaves (dropped by this patch, or still fading)
/// and closes a cycle is cut; a cycle left through live wires is the
/// patch's.
fn acyclic<K: AppKey, F: PatchFloat>(
    graph: &Graph<F>,
    planned: &Planned<K, F>,
    session: &SessionNodes<'_, K>,
    wires: &BTreeMap<WireId<K>, KeptWire>,
    kept: &Kept<K, F>,
    mods: &ModDecls<K>,
    derived: &BTreeSet<NodeKey>,
) -> Result<Cuts, PatchError<K>> {
    let pending = Some(&planned.shapes);
    let mut spec = graph.whole_spec();
    // The nodes this patch takes out are not in the graph it makes, nor
    // are the edges into or out of them, hand-made ones included.
    let leaving = kept
        .nodes
        .keys()
        .filter(|key| !planned.at.contains_key(*key))
        .chain(
            planned
                .nodes
                .iter()
                .filter(|p| p.plan.is_readd())
                .map(|p| &p.key),
        );
    // The modulation's own nodes are the patch's to declare again: the ones
    // the last apply built are not in the graph this patch makes.
    let mut gone: BTreeSet<NodeKey> = leaving
        .filter_map(|key| kept.nodes.get(key).map(|stored| (key, stored.node)))
        .flat_map(|(key, node)| {
            let parts = kept.instruments.get(key).into_iter().flat_map(Parts::nodes);
            std::iter::once(node).chain(parts)
        })
        .collect();
    gone.extend(derived);
    forget_nodes(&mut spec, &gone);
    for (&node, shape) in &planned.shapes {
        let declared = NodeSpec::new("declared", shape.audio_in(), shape.audio_out());
        spec.topology.nodes.insert(node, declared);
    }
    // A new instrument's strip reads its node's main pair.
    for p in &planned.nodes {
        let main = p
            .plan
            .built()
            .filter(|_| p.plan.is_new())
            .and_then(|built| built.main);
        if let (Some(main), Some(parts)) = (main, &p.parts) {
            for wire in parts.audio(p.id, main) {
                wire.in_spec(&mut spec, graph, pending, true);
            }
        }
    }
    let modulation = modulation_edges(planned, wires, mods, &mut spec);
    let (mut leaving, mut leaving_buses) = graph.fading_edges();
    for id in kept.wires.keys().filter(|id| !wires.contains_key(*id)) {
        let Some(resolved) = kept.resolve(id, session) else {
            continue;
        };
        match resolved {
            // An event edge is never faded: it goes at once.
            Resolved::Event(..) => {
                resolved.in_spec(&mut spec, graph, None, false);
            }
            Resolved::Bus(from, to) => {
                leaving_buses.insert((from, to));
            }
            Resolved::Channel(..) | Resolved::Main(..) => {
                for ports in Ports::of(resolved, graph, None) {
                    if let Ports::Audio(edge) = ports
                        && let Some(edge) = Graph::<F>::edge_id(edge, id.delay)
                    {
                        leaving.insert(edge);
                    }
                }
            }
        }
    }
    let named: Vec<_> = wires
        .keys()
        .map(|id| {
            let resolved = planned_wire(id, planned, session)?;
            // A declared wire is not leaving, whatever the graph fades.
            for ports in Ports::of(resolved, graph, pending) {
                if let Ports::Audio(edge) = ports
                    && let Some(edge) = Graph::<F>::edge_id(edge, id.delay)
                {
                    leaving.remove(&edge);
                }
            }
            if let Resolved::Bus(from, to) = resolved {
                leaving_buses.remove(&(from, to));
            }
            Ok((id, resolved.in_spec(&mut spec, graph, pending, true)))
        })
        .collect::<Result<_, PatchError<K>>>()?;
    let mut cuts = Cuts::default();
    let cycle = loop {
        let Some(cycle) = spec.cycle() else {
            break None;
        };
        let audio = cycle.iter().find_map(|edge| match edge {
            CycleEdge::Audio(at) => leaving
                .iter()
                .find(|id| matches!(id, EdgeId::Port { at: held, .. } if held == at))
                .copied(),
            _ => None,
        });
        if let Some(id) = audio {
            leaving.remove(&id);
            if let EdgeId::Port { at, from } = id {
                spec.disconnect(at, from);
            }
            cuts.edges.push(id);
            continue;
        }
        let bus = cycle.iter().find_map(|edge| match edge {
            CycleEdge::Bus { at, from } => leaving_buses
                .iter()
                .find(|(f, t)| f == from && t.0 == BusEnd::Node(*at))
                .copied(),
            _ => None,
        });
        if let Some((from, to)) = bus {
            leaving_buses.remove(&(from, to));
            if let BusEnd::Node(at) = to.0 {
                spec.disconnect_bus(from, at);
            }
            cuts.buses.push((from, to));
            continue;
        }
        break Some(cycle);
    };
    let Some(cycle) = cycle else {
        return Ok(cuts);
    };
    if let Some((_, source, end)) = modulation
        .into_iter()
        .find(|(edge, ..)| cycle.contains(edge))
    {
        return Err(PatchError::ModulationCycle { from: source, end });
    }
    // Only a cycle through a declared wire is the patch's; any other the
    // commit reports.
    match named
        .into_iter()
        .find(|(_, edges)| edges.iter().any(|edge| cycle.contains(edge)))
    {
        Some((id, _)) => Err(PatchError::Cycle {
            ends: id.ends.clone(),
        }),
        None => Ok(cuts),
    }
}

/// Writes the edges a signal source's routes make into `spec`, as the modulation
/// phase wires them: the source's node reads its feed, and each route's lane reads
/// the source and drives its end. Each is named by the edge a cycle through it
/// reports, with the route it is.
fn modulation_edges<K: AppKey, F: PatchFloat>(
    planned: &Planned<K, F>,
    wires: &BTreeMap<WireId<K>, KeptWire>,
    mods: &ModDecls<K>,
    spec: &mut GraphSpec,
) -> Vec<(CycleEdge, K, End<K>)> {
    let node = || NodeSpec::new("derived", ChannelLayout::EMPTY, ChannelLayout::EMPTY);
    let mut sources = BTreeMap::new();
    for m in &mods.modulators {
        let ModKind::Signal(_, feed) = &m.kind else {
            continue;
        };
        let key = NodeKey::fresh();
        spec.topology.nodes.insert(key, node());
        match feed {
            Feed::Audio(from) => {
                let from = planned.of(from, Role::Strip);
                let width = spec
                    .topology
                    .nodes
                    .get(&from)
                    .map_or(0, |node| node.outputs.count());
                for port in 0..width {
                    spec.connect(
                        tutti_graph::InputPort::new(key, port),
                        Edge::Direct(PortSource::Node(tutti_graph::OutputPort::new(from, port))),
                    );
                }
            }
            Feed::Events(from, port) => {
                let from = EventOutputPort::new(planned.of(from, Role::Node), *port);
                spec.connect_events(EventInputPort::new(key, 0), EventEdge::Direct(from));
            }
        }
        sources.insert(&m.key, key);
    }
    let mut named = Vec::new();
    for route in &mods.routes {
        let Some(&source) = sources.get(&route.source) else {
            continue;
        };
        let lane = NodeKey::fresh();
        spec.topology.nodes.insert(lane, node());
        let target = planned.of(route.at.key(), Role::Node);
        let out = EventOutputPort::new(lane, 0);
        match &route.at {
            Placed::Param { addr, .. } => {
                spec.connect_param(
                    ParamIn {
                        node: target,
                        param: *addr,
                    },
                    out,
                );
            }
            Placed::Mix(_) => {
                spec.connect_param(
                    ParamIn {
                        node: target,
                        param: NodeMix::ADDR,
                    },
                    out,
                );
            }
            Placed::Gain(ends) => {
                // The wire's edge, with the wire's own delay: a patch keeps
                // one edge, direct or feedback, on a pair of ports
                // (`Graph::held_edge_id_in`), so the ends name the wire.
                let (from, to) =
                    resolve_channel(ends, Role::Strip, |key, role| planned.of(key, role));
                let edge = wires.keys().find(|id| id.is_channel(ends)).and_then(|id| {
                    Graph::<F>::edge_id(crate::ChannelEdge::new(from, to), id.delay)
                });
                if let Some(edge) = edge {
                    spec.connect_edge_gain(edge, out);
                }
            }
            // A plugin's parameter is driven through its event input.
            #[cfg(feature = "plugin")]
            Placed::Plugin { .. } => {
                spec.connect_events(EventInputPort::new(target, 0), EventEdge::Direct(out))
            }
        }
        let input = EventInputPort::new(lane, 0);
        let from = EventOutputPort::new(source, 0);
        spec.connect_events(input, EventEdge::Direct(from));
        named.push((
            CycleEdge::Event { at: input, from },
            route.source.clone(),
            route.at.end(),
        ));
    }
    named
}
