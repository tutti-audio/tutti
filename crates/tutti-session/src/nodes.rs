//! The nodes and wires in the graph, and how a patch changes them.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::Ordering;

use tutti_graph::port::{AudioSink, AudioSource};
use tutti_graph::{AudioInput, Declaration, EditError, Graph, NodeKey, Port, PrepareError, Wire};
use tutti_nodes_control::control_label;
use tutti_param::{Controls, NamedParam};

use crate::key::{AnyKey, NodeId};
use crate::patch::{NodePart, ParamOf, Patch, Settings, Source, TargetKind};

/// Why a patch was refused. What sounded before goes on unchanged.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError<Id: fmt::Debug> {
    /// Two nodes have the same key.
    #[error("the patch has two nodes {0:?}")]
    DuplicateKey(AnyKey<Id>),
    /// A wire names a node that is not in the patch.
    #[error("a wire names {0:?}, which is not in the patch")]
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

/// A node in the graph.
struct Placed {
    node: NodeKey,
    declaration: Declaration,
    settings: Box<dyn Settings>,
    controls: Box<dyn AnyControls>,
    /// The value each parameter was built with, in the order of the list.
    first_values: Vec<f64>,
}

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
    pub(crate) fn controls<C: Any>(&self, key: &AnyKey<Id>) -> Option<&C> {
        let controls: &dyn Any = &*self.placed.get(key)?.controls;
        controls.downcast_ref()
    }

    /// Changes `graph` into what `patch` describes, or leaves it as it is.
    pub(crate) fn patch(
        &mut self,
        graph: &mut Graph<f32>,
        patch: Patch<Id>,
    ) -> Result<(), PatchError<Id>> {
        let mut keys = BTreeSet::new();
        for part in &patch.nodes {
            if !keys.insert(part.key.clone()) {
                return Err(PatchError::DuplicateKey(part.key.clone()));
            }
        }
        // New nodes are added beside the old ones, so that a refusal only has to take them away.
        let mut new = BTreeMap::new();
        let changed = self
            .add_changed(graph, patch.nodes, &mut new)
            .and_then(|()| {
                let find = |key: &AnyKey<Id>| {
                    let kept = || self.placed.get(key).filter(|_| keys.contains(key));
                    let found = new.get(key).or_else(kept);
                    found.ok_or_else(|| PatchError::MissingNode(key.clone()))
                };
                let mut wires = BTreeMap::new();
                for part in patch.wires {
                    let from = output(&part.from, find(&part.from.key)?)?;
                    let to = match part.to.0 {
                        TargetKind::Speakers => {
                            Port::new(self.speakers.node, self.speakers.index.into())
                        }
                        TargetKind::Input(key, index) => input(&key, index, find(&key)?)?,
                        TargetKind::Param(key, param) => param_input(&key, &param, find(&key)?)?,
                    };
                    wires.insert(Wire::audio(from, to), part.from.key);
                }
                rewire(graph, &self.wires, &wires)?;
                Ok(wires.into_keys().collect())
            });
        match changed {
            Ok(wires) => self.wires = wires,
            Err(error) => {
                remove(graph, new.into_values());
                return Err(error);
            }
        }
        let gone = self
            .placed
            .extract_if(.., |key, _| new.contains_key(key) || !keys.contains(key));
        remove(graph, gone.map(|(_, placed)| placed));
        self.placed.append(&mut new);
        Ok(())
    }

    /// Builds each node that is new or has other settings, and adds it to `graph` and to `new`.
    fn add_changed(
        &mut self,
        graph: &mut Graph<f32>,
        parts: Vec<NodePart<Id>>,
        new: &mut BTreeMap<AnyKey<Id>, Placed>,
    ) -> Result<(), PatchError<Id>> {
        for NodePart {
            key,
            settings,
            build,
        } in parts
        {
            let old = self.placed.get(&key);
            if old.is_some_and(|old| old.settings.is_equal(&*settings)) {
                continue;
            }
            let built = build();
            let params = built.controls.list();
            let first_values = params.iter().map(value).collect();
            if let Some(old) = old {
                keep_values(old, &params);
            }
            let node = NodeKey::new(self.next);
            self.next += 1;
            let declaration = match (built.add)(graph, node) {
                Ok(declaration) => declaration,
                Err(source) => return Err(PatchError::Prepare { key, source }),
            };
            let placed = Placed {
                node,
                declaration,
                settings,
                controls: built.controls,
                first_values,
            };
            new.insert(key, placed);
        }
        Ok(())
    }
}

fn value(param: &NamedParam) -> f64 {
    param.cell().load(Ordering::Relaxed)
}

/// Gives each parameter in `new` the value it has in `old`, unless the settings changed the value it
/// is built with.
fn keep_values(old: &Placed, new: &[NamedParam]) {
    let list = old.controls.list();
    for param in new {
        let same = |(old, first): &(&NamedParam, &f64)| {
            old.name() == param.name()
                && old.unit() == param.unit()
                && first.to_bits() == value(param).to_bits()
        };
        if let Some((old, _)) = list.iter().zip(&old.first_values).find(same) {
            param.cell().store(value(old), Ordering::Relaxed);
        }
    }
}

fn remove(graph: &mut Graph<f32>, nodes: impl Iterator<Item = Placed>) {
    for placed in nodes {
        graph
            .remove(placed.node)
            .expect("a placed node is in the graph");
    }
}

/// Returns the audio output that a wire starts at. Ports that are both an input and an output count
/// first.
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

/// Returns the input that moves `param`.
fn param_input<Id: NodeId>(
    key: &AnyKey<Id>,
    param: &ParamOf,
    placed: &Placed,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    let cell = param.cell(&*placed.controls);
    if let Some(port) = placed.declaration.find_audio_input(control_label(&cell)) {
        return Ok(Port::new(placed.node, port.into()));
    }
    let list = placed.controls.list();
    let named = list.iter().find(|param| param.cell().ptr_eq(&cell));
    Err(PatchError::NotModulated {
        key: key.clone(),
        param: named.map_or_else(String::new, |param| param.name().to_owned()),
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
