//! The nodes and wires in the graph, and how a patch changes them.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_graph::port::{AudioSink, AudioSource};
use tutti_graph::{AudioInput, Declaration, EditError, Graph, NodeKey, Port, PrepareError, Wire};
use tutti_nodes_control::control_label;
use tutti_param::{Controls, NamedParam, ParamCell};

use crate::key::{AnyKey, NodeId};
use crate::patch::{AddNode, NodePart, Patch, Settings, Source, TargetKind};
use crate::values::SavedValues;

/// Why a patch was refused. What sounded before goes on unchanged.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError<Id: fmt::Debug> {
    /// Two nodes have the same key.
    #[error("the patch has two nodes {0:?}")]
    DuplicateKey(AnyKey<Id>),
    /// A wire or saved values name a node that is not in the patch.
    #[error("the patch names {0:?}, but has no such node")]
    MissingNode(AnyKey<Id>),
    /// A node could not be prepared.
    #[error("{key:?} could not be prepared")]
    Prepare {
        /// The node.
        key: AnyKey<Id>,
        /// Why.
        source: PrepareError,
    },
    /// A wire starts at an audio output that the node does not have.
    #[error("{key:?} has no audio output {index}")]
    MissingOutput {
        /// The node.
        key: AnyKey<Id>,
        /// The output that the wire names.
        index: usize,
    },
    /// A wire ends at an audio input that the node does not have.
    #[error("{key:?} has no audio input {index}")]
    MissingInput {
        /// The node.
        key: AnyKey<Id>,
        /// The input that the wire names.
        index: usize,
    },
    /// A wire ends at a parameter that no input moves. It can only be set.
    #[error("no input of {key:?} moves its parameter {param:?}")]
    NotModulated {
        /// The node.
        key: AnyKey<Id>,
        /// The name of the parameter.
        param: String,
    },
    /// The graph refused a wire: its ends have different channels, or it closes a circle.
    #[error("the wire from {from:?} cannot be connected")]
    Connect {
        /// The node where the wire starts.
        from: AnyKey<Id>,
        /// Why.
        source: EditError,
    },
}

/// Controls of any type.
pub(crate) trait AnyControls: Any + Send + Sync {
    fn list(&self) -> Vec<NamedParam>;
}

impl<C: Controls + Any + Send + Sync> AnyControls for C {
    fn list(&self) -> Vec<NamedParam> {
        self.params()
    }
}

/// A node with its settings, in the graph or about to be.
pub(crate) struct Placed {
    node: NodeKey,
    settings: Box<dyn Settings>,
    controls: Arc<dyn AnyControls>,
    /// The parameters, each with the value it was built with.
    params: Vec<(NamedParam, f64)>,
    /// Empty until the node is in the graph.
    declaration: Declaration,
}

/// What a patch changes. The functions of the app have run by the time it exists. What is left are
/// `Node::prepare`, whose panics the graph catches, and the drops of nodes.
pub(crate) struct Plan<Id> {
    keys: BTreeSet<AnyKey<Id>>,
    /// In the order of the patch, which is the order of their sums in the graph.
    new: Vec<(AnyKey<Id>, AddNode)>,
    placed: BTreeMap<AnyKey<Id>, Placed>,
    wires: Vec<PlannedWire<Id>>,
    values: Vec<(AnyKey<Id>, SavedValues)>,
}

struct PlannedWire<Id> {
    from: Source<Id>,
    to: PlannedTarget<Id>,
}

enum PlannedTarget<Id> {
    Speakers,
    Input(AnyKey<Id>, usize),
    Param(AnyKey<Id>, ParamCell),
}

impl<Id: NodeId> Plan<Id> {
    /// Sets the saved values of the patch on those of its nodes that are in `placed`.
    fn set_values(&self, placed: &BTreeMap<AnyKey<Id>, Placed>) {
        for (key, values) in &self.values {
            let params = placed.get(key).into_iter().flat_map(|node| &node.params);
            for (param, _) in params {
                values.set(param);
            }
        }
    }
}

/// The nodes that a patch took out of the graph, and the controls of those it put in.
pub(crate) struct Changed<Id> {
    pub(crate) removed: BTreeMap<AnyKey<Id>, Placed>,
    pub(crate) added: Vec<(AnyKey<Id>, Arc<dyn AnyControls>)>,
}

/// The nodes and wires of the last patch.
pub(crate) struct Nodes<Id> {
    placed: BTreeMap<AnyKey<Id>, Placed>,
    wires: BTreeSet<Wire>,
    speakers: Port<AudioInput>,
    next: u64,
}

impl<Id> Nodes<Id> {
    pub(crate) const fn new(speakers: Port<AudioInput>) -> Self {
        Self {
            placed: BTreeMap::new(),
            wires: BTreeSet::new(),
            speakers,
            next: speakers.node.get() + 1,
        }
    }
}

impl<Id: NodeId> Nodes<Id> {
    /// Checks `patch`, and builds each node that is new or has other settings.
    pub(crate) fn plan(&mut self, patch: Patch<Id>) -> Result<Plan<Id>, PatchError<Id>> {
        let mut keys = BTreeSet::new();
        for part in &patch.nodes {
            if !keys.insert(part.key.clone()) {
                return Err(PatchError::DuplicateKey(part.key.clone()));
            }
        }
        for part in &patch.wires {
            let to = match &part.to.0 {
                TargetKind::Speakers => None,
                TargetKind::Input(key, _) | TargetKind::Param(key, _) => Some(key),
            };
            let ends = [Some(&part.from.key), to];
            if let Some(missing) = ends.into_iter().flatten().find(|key| !keys.contains(key)) {
                return Err(PatchError::MissingNode(missing.clone()));
            }
        }
        if let Some((missing, _)) = patch.values.iter().find(|(key, _)| !keys.contains(key)) {
            return Err(PatchError::MissingNode(missing.clone()));
        }
        let mut plan = Plan {
            keys,
            new: Vec::new(),
            placed: BTreeMap::new(),
            wires: Vec::new(),
            values: patch.values,
        };
        for NodePart {
            key,
            settings,
            build,
        } in patch.nodes
        {
            let old = self.placed.get(&key);
            if old.is_some_and(|old| old.settings.is_equal(&*settings)) {
                continue;
            }
            let built = build();
            let params: Vec<_> = built.controls.list().into_iter().map(first).collect();
            if let Some(old) = old {
                keep_values(&old.params, &params);
            }
            let placed = Placed {
                node: NodeKey::new(self.next),
                settings,
                controls: built.controls,
                params,
                declaration: Declaration::new(),
            };
            self.next += 1;
            plan.placed.insert(key.clone(), placed);
            plan.new.push((key, built.add));
        }
        // A new node is prepared with its values. A running one gets them with the patch.
        plan.set_values(&plan.placed);
        for part in patch.wires {
            let to = match part.to.0 {
                TargetKind::Speakers => PlannedTarget::Speakers,
                TargetKind::Input(key, index) => PlannedTarget::Input(key, index),
                TargetKind::Param(key, param) => {
                    let cell = param.cell(&*self.find(&plan, &key).controls);
                    PlannedTarget::Param(key, cell)
                }
            };
            plan.wires.push(PlannedWire {
                from: part.from,
                to,
            });
        }
        Ok(plan)
    }

    /// Changes `graph` as `plan` says, or leaves it as it is.
    pub(crate) fn apply(
        &mut self,
        graph: &mut Graph<f32>,
        plan: &mut Plan<Id>,
    ) -> Result<Changed<Id>, PatchError<Id>> {
        // New nodes are added beside the old ones, so that a refusal only has to take them away.
        let mut added = Vec::new();
        let result = add_nodes(graph, plan, &mut added).and_then(|()| {
            let wires = self.find_ports(plan)?;
            rewire(graph, &self.wires, &wires)?;
            Ok(wires.into_keys().collect())
        });
        match result {
            Ok(wires) => self.wires = wires,
            Err(error) => {
                for key in &added {
                    remove(graph, &plan.placed[key]);
                }
                return Err(error);
            }
        }
        let gone = |key: &AnyKey<Id>| plan.placed.contains_key(key) || !plan.keys.contains(key);
        let removed: BTreeMap<_, _> = self.placed.extract_if(.., |key, _| gone(key)).collect();
        for placed in removed.values() {
            remove(graph, placed);
        }
        let controls = |placed: &Placed| Arc::clone(&placed.controls);
        let new = plan.placed.iter();
        let added = new
            .map(|(key, placed)| (key.clone(), controls(placed)))
            .collect();
        self.placed.append(&mut plan.placed);
        Ok(Changed { removed, added })
    }

    /// Sets the values that `plan` has, and copies the others of the nodes that were built again
    /// once more.
    pub(crate) fn set_values(&self, plan: &Plan<Id>, changed: &Changed<Id>) {
        for (key, old) in &changed.removed {
            if let Some(new) = self.placed.get(key) {
                keep_values(&old.params, &new.params);
            }
        }
        plan.set_values(&self.placed);
    }

    /// Returns the node that `key` names once `plan` is applied. The plan has every key of its wires.
    fn find<'a>(&'a self, plan: &'a Plan<Id>, key: &AnyKey<Id>) -> &'a Placed {
        plan.placed.get(key).unwrap_or_else(|| &self.placed[key])
    }

    /// Returns each wire between the ports of the graph, with the node it starts at.
    fn find_ports(&self, plan: &Plan<Id>) -> Result<BTreeMap<Wire, AnyKey<Id>>, PatchError<Id>> {
        let mut wires = BTreeMap::new();
        for PlannedWire { from, to } in &plan.wires {
            let to = match to {
                PlannedTarget::Speakers => self.speakers.to_end(),
                PlannedTarget::Input(key, index) => input(key, *index, self.find(plan, key))?,
                PlannedTarget::Param(key, cell) => param_input(key, cell, self.find(plan, key))?,
            };
            let port = output(from, self.find(plan, &from.key))?;
            wires.insert(Wire::audio(port, to), from.key.clone());
        }
        Ok(wires)
    }
}

/// Adds the new nodes of `plan` to `graph`, and the key of each that is in it to `added`.
fn add_nodes<Id: NodeId>(
    graph: &mut Graph<f32>,
    plan: &mut Plan<Id>,
    added: &mut Vec<AnyKey<Id>>,
) -> Result<(), PatchError<Id>> {
    for (key, add) in plan.new.drain(..) {
        let placed = plan.placed.get_mut(&key).expect("a new node is planned");
        match add(graph, placed.node) {
            Ok(declaration) => placed.declaration = declaration,
            Err(source) => return Err(PatchError::Prepare { key, source }),
        }
        added.push(key);
    }
    Ok(())
}

fn value(param: &NamedParam) -> f64 {
    param.cell().load(Ordering::Relaxed)
}

fn first(param: NamedParam) -> (NamedParam, f64) {
    let first = value(&param);
    (param, first)
}

/// Gives each parameter in `new` the value it has in `old`, unless the settings changed the value it
/// is built with.
fn keep_values(old: &[(NamedParam, f64)], new: &[(NamedParam, f64)]) {
    for (param, first) in new {
        let same = |(old, old_first): &&(NamedParam, f64)| {
            old.name() == param.name()
                && old.unit() == param.unit()
                && old_first.to_bits() == first.to_bits()
        };
        if let Some((old, _)) = old.iter().find(same) {
            param.cell().store(value(old), Ordering::Relaxed);
        }
    }
}

fn remove(graph: &mut Graph<f32>, placed: &Placed) {
    let removed = graph.remove(placed.node);
    removed.expect("a placed node is in the graph");
}

/// Returns the audio output that a wire starts at. Ports that are both an input and an output count
/// first, as `Key::output` documents.
fn output<Id: NodeId>(
    from: &Source<Id>,
    placed: &Placed,
) -> Result<Port<AudioSource>, PatchError<Id>> {
    let declaration = &placed.declaration;
    let both = declaration.audio_in_places().iter();
    let both = both.map(|(port, _)| AudioSource::from(port));
    let outputs = declaration.audio_outputs().iter();
    let port = both
        .chain(outputs.map(|(port, _)| port.into()))
        .nth(from.index)
        .ok_or_else(|| PatchError::MissingOutput {
            key: from.key.clone(),
            index: from.index,
        })?;
    Ok(Port::new(placed.node, port))
}

/// Returns the audio input at `index`. An input with a label moves a parameter and is not counted.
fn input<Id: NodeId>(
    key: &AnyKey<Id>,
    index: usize,
    placed: &Placed,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    let declaration = &placed.declaration;
    let both = declaration.audio_in_places().iter();
    let both = both.map(|(port, _)| AudioSink::from(port));
    let inputs = declaration.audio_inputs().iter().map(|(port, _)| port);
    let port = both
        .chain(
            inputs
                .filter(|port| declaration.audio_input_label(*port).is_none())
                .map(AudioSink::from),
        )
        .nth(index)
        .ok_or_else(|| PatchError::MissingInput {
            key: key.clone(),
            index,
        })?;
    Ok(Port::new(placed.node, port))
}

/// Returns the input that moves the parameter in `cell`.
fn param_input<Id: NodeId>(
    key: &AnyKey<Id>,
    cell: &ParamCell,
    placed: &Placed,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    if let Some(port) = placed.declaration.find_audio_input(control_label(cell)) {
        return Ok(Port::new(placed.node, port.into()));
    }
    let named = |(param, _): &&(NamedParam, f64)| param.cell().ptr_eq(cell);
    let param = placed.params.iter().find(named);
    Err(PatchError::NotModulated {
        key: key.clone(),
        param: param.map_or_else(String::new, |(param, _)| param.name().to_owned()),
    })
}

/// Replaces the wires `old` of `graph` with `new`, or leaves them as they are.
fn rewire<Id: NodeId>(
    graph: &mut Graph<f32>,
    old: &BTreeSet<Wire>,
    new: &BTreeMap<Wire, AnyKey<Id>>,
) -> Result<(), PatchError<Id>> {
    let disconnect = |graph: &mut Graph<f32>, wire| {
        graph.disconnect(wire).expect("both ends are in the graph");
    };
    let gone = || old.iter().filter(|wire| !new.contains_key(wire));
    let added = || new.iter().filter(|(wire, _)| !old.contains(wire));
    // The old ones go first: a new one may close a circle with them.
    for wire in gone() {
        disconnect(graph, *wire);
    }
    for (count, (wire, from)) in added().enumerate() {
        if let Err(source) = graph.connect(*wire) {
            for (wire, _) in added().take(count) {
                disconnect(graph, *wire);
            }
            for wire in gone() {
                graph.connect(*wire).expect("it was connected before");
            }
            return Err(PatchError::Connect {
                from: from.clone(),
                source,
            });
        }
    }
    Ok(())
}
