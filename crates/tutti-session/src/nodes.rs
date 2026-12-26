//! The nodes and wires in the graph, and how a patch changes them.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_graph::port::{AudioSink, AudioSource, PortLabel};
use tutti_graph::{ChannelMap, Declaration, EditError, Graph, NodeKey, Port, PrepareError, Wire};
use tutti_nodes_control::control_label;
use tutti_param::{NamedParam, ParamCell};

use crate::controls::AnyControls;
use crate::key::NodeId;
use crate::patch::{AddNode, NodePart, Patch, Settings, Source, TargetKind};
use crate::speakers::{FIRST_FREE, SpeakerInputs};
use crate::values::{SetValueError, Values};

/// Why a patch was refused. What sounded before goes on unchanged.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError<Id: fmt::Debug> {
    /// Two nodes have the same id.
    #[error("the patch has two nodes {0:?}")]
    DuplicateId(Id),
    /// A wire names a node that is not in the patch.
    #[error("a wire names {0:?}, which is not in the patch")]
    MissingNode(Id),
    /// A node could not be prepared.
    #[error("{id:?} could not be prepared")]
    Prepare {
        /// The node.
        id: Id,
        /// Why.
        source: PrepareError,
    },
    /// A wire starts at an audio output that the node does not have.
    #[error("{id:?} has no audio output {index}")]
    MissingOutput {
        /// The node.
        id: Id,
        /// The output that the wire names.
        index: usize,
    },
    /// A wire ends at an audio input that the node does not have.
    #[error("{id:?} has no audio input {index}")]
    MissingInput {
        /// The node.
        id: Id,
        /// The input that the wire names.
        index: usize,
    },
    /// A wire names a node with a key that has another type of controls than the node.
    #[error("a wire names {0:?} with a key for other controls")]
    WrongControls(Id),
    /// A wire ends at a parameter that no input moves. It can only be set.
    #[error("no input of {id:?} moves its parameter {param:?}")]
    NotModulated {
        /// The node.
        id: Id,
        /// The name of the parameter.
        param: String,
    },
    /// The ends of a wire have different channels. A node such as a pan, or the fold of
    /// `tutti-nodes-spatial`, converts them.
    ///
    /// Only mono into the [`Speakers`](crate::Speakers) is converted without one.
    #[error("{}", channels_message(from, output, to.as_ref(), input))]
    Channels {
        /// The node where the wire starts.
        from: Id,
        /// The channels it has there.
        output: Box<ChannelMap>,
        /// The node where the wire ends, or `None` for the speakers.
        to: Option<Id>,
        /// The channels that the wire has to have there.
        input: Box<ChannelMap>,
    },
    /// A wire closes a circle. Sound can go in a circle only through a node with a delay for it.
    #[error("the wire from {from:?} to {to:?} closes a circle")]
    Circle {
        /// The node where the wire starts.
        from: Id,
        /// The node where the wire ends.
        to: Id,
    },
}

fn channels_message<Id: fmt::Debug>(
    from: &Id,
    output: &ChannelMap,
    to: Option<&Id>,
    input: &ChannelMap,
) -> String {
    let to = to.map_or_else(
        || "the speakers have".to_owned(),
        |to| format!("{to:?} takes"),
    );
    let (has, takes) = (output.channels().count(), input.channels().count());
    if has == takes {
        // Such as stereo into numbered channels.
        let (has, takes) = (kind(output), kind(input));
        return format!("{from:?} has {has}, and {to} {takes}");
    }
    let plural = if has == 1 { "" } else { "s" };
    format!("{from:?} has {has} channel{plural}, and {to} {takes}")
}

fn kind(channels: &ChannelMap) -> String {
    match channels {
        ChannelMap::Speakers(speakers) => format!("the channels {:?}", speakers.as_slice()),
        ChannelMap::Ambisonic(_) => "ambisonic channels".to_owned(),
        ChannelMap::Discrete(_) => "numbered channels".to_owned(),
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

impl Placed {
    fn controls_type(&self) -> TypeId {
        let controls: &dyn Any = &*self.controls;
        controls.type_id()
    }
}

/// What a patch changes. The functions of the app have run by the time it exists. What is left are
/// `Node::prepare`, whose panics the graph catches, and the drops of nodes.
pub(crate) struct Plan<Id> {
    ids: BTreeSet<Id>,
    /// In the order of the patch, which is the order of their sums in the graph.
    new: Vec<(Id, AddNode)>,
    placed: BTreeMap<Id, Placed>,
    wires: Vec<PlannedWire<Id>>,
    values: Vec<Values<Id>>,
    /// The parameters of the nodes that run now. A new node can share one with them, and it must
    /// not move before the patch is accepted.
    running: BTreeSet<PortLabel>,
}

struct PlannedWire<Id> {
    from: Source<Id>,
    to: PlannedTarget<Id>,
}

enum PlannedTarget<Id> {
    Speakers,
    Input(Id, usize),
    Param(Id, ParamCell),
}

impl<Id: NodeId> Plan<Id> {
    pub(crate) const fn new() -> Self {
        Self {
            ids: BTreeSet::new(),
            new: Vec::new(),
            placed: BTreeMap::new(),
            wires: Vec::new(),
            values: Vec::new(),
            running: BTreeSet::new(),
        }
    }

    /// Sets the saved values of the patch on those of its nodes that are in `placed`.
    /// Leaves out the parameters that `allowed` refuses.
    fn set_values(&self, placed: &BTreeMap<Id, Placed>, allowed: impl Fn(&NamedParam) -> bool) {
        for (id, values) in self.values.iter().flat_map(Values::iter) {
            let params = placed.get(id).into_iter().flat_map(|node| &node.params);
            for (param, _) in params.filter(|(param, _)| allowed(param)) {
                values.set(param);
            }
        }
    }
}

/// The nodes where a wire starts and ends, or `None` for the speakers.
type Ends<Id> = (Id, Option<Id>);

/// The nodes that a patch took out of the graph, and the controls of those it put in.
pub(crate) struct Changed<Id> {
    pub(crate) removed: BTreeMap<Id, Placed>,
    pub(crate) added: Vec<(Id, Arc<dyn AnyControls>)>,
}

/// The nodes and wires of the last patch.
pub(crate) struct Nodes<Id> {
    placed: BTreeMap<Id, Placed>,
    wires: BTreeSet<Wire>,
    speakers: SpeakerInputs,
    next: u64,
}

impl<Id> Nodes<Id> {
    pub(crate) const fn new(speakers: SpeakerInputs) -> Self {
        Self {
            placed: BTreeMap::new(),
            wires: BTreeSet::new(),
            speakers,
            next: FIRST_FREE,
        }
    }
}

impl<Id: NodeId> Nodes<Id> {
    /// Checks `patch`, and builds each node that is new or has other settings. The result goes into
    /// the empty `plan`.
    ///
    /// What the app gave stays in the two, whether the patch is accepted, refused, or code of the
    /// app panics here. The nodes are locked, and a drop can run code that calls the session.
    pub(crate) fn plan(
        &mut self,
        patch: &mut Patch<Id>,
        plan: &mut Plan<Id>,
    ) -> Result<(), PatchError<Id>> {
        for part in &patch.nodes {
            if !plan.ids.insert(part.id.clone()) {
                return Err(PatchError::DuplicateId(part.id.clone()));
            }
        }
        for part in &patch.wires {
            let to = match &part.to.0 {
                TargetKind::Speakers => None,
                TargetKind::Input(id, ..) | TargetKind::Param(id, _) => Some(id),
            };
            let ends = [Some(&part.from.id), to];
            if let Some(missing) = ends.into_iter().flatten().find(|id| !plan.ids.contains(id)) {
                return Err(PatchError::MissingNode(missing.clone()));
            }
        }
        plan.values = std::mem::take(&mut patch.values);
        plan.running = self.labels().collect();
        for NodePart {
            id,
            settings,
            build,
        } in &mut patch.nodes
        {
            let new = settings.as_deref().expect("a patch is planned once");
            let old = self.placed.get(id);
            if old.is_some_and(|old| old.settings.is_equal(new)) {
                continue;
            }
            let built = build(new);
            let placed = Placed {
                node: NodeKey::new(self.next),
                settings: settings.take().expect("they are there"),
                controls: built.controls,
                params: Vec::new(),
                declaration: Declaration::new(),
            };
            self.next += 1;
            let placed = plan.placed.entry(id.clone()).or_insert(placed);
            placed.params = placed.controls.list().into_iter().map(first).collect();
            if let Some(old) = old {
                keep_values(old, placed, &plan.running);
            }
            plan.new.push((id.clone(), built.add));
        }
        // A new node is prepared with its values. A running one, and a parameter shared with it, gets
        // them with the patch.
        plan.set_values(&plan.placed, |param| !is_in(&plan.running, param));
        for part in &patch.wires {
            self.check_controls(plan, &part.from.id, part.from.controls)?;
            let to = match &part.to.0 {
                TargetKind::Speakers => PlannedTarget::Speakers,
                TargetKind::Input(id, index, controls) => {
                    self.check_controls(plan, id, *controls)?;
                    PlannedTarget::Input(id.clone(), *index)
                }
                TargetKind::Param(id, param) => {
                    let Some(cell) = param.cell(&*self.find(plan, id).controls) else {
                        return Err(PatchError::WrongControls(id.clone()));
                    };
                    PlannedTarget::Param(id.clone(), cell)
                }
            };
            plan.wires.push(PlannedWire {
                from: part.from.clone(),
                to,
            });
        }
        Ok(())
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
                for id in &added {
                    remove(graph, &plan.placed[id]);
                }
                return Err(error);
            }
        }
        let gone = |id: &Id| plan.placed.contains_key(id) || !plan.ids.contains(id);
        let removed: BTreeMap<_, _> = self.placed.extract_if(.., |id, _| gone(id)).collect();
        for placed in removed.values() {
            remove(graph, placed);
        }
        let controls = |placed: &Placed| Arc::clone(&placed.controls);
        let new = plan.placed.iter();
        let added = new
            .map(|(id, placed)| (id.clone(), controls(placed)))
            .collect();
        self.placed.append(&mut plan.placed);
        Ok(Changed { removed, added })
    }

    /// Sets the values that `plan` has, and copies the others of the nodes that were built again
    /// once more.
    pub(crate) fn set_values(&self, plan: &Plan<Id>, removed: &BTreeMap<Id, Placed>) {
        for (id, old) in removed {
            if let Some(new) = self.placed.get(id) {
                keep_values(old, new, &plan.running);
            }
        }
        plan.set_values(&self.placed, |_| true);
    }

    /// Returns why values of the applied `plan` could not be set.
    pub(crate) fn skipped_values(&self, plan: &Plan<Id>) -> Vec<SetValueError<Id>> {
        let mut skipped = Vec::new();
        for (id, values) in plan.values.iter().flat_map(Values::iter) {
            match self.placed.get(id) {
                Some(node) => values.check(id, &node.params, &mut skipped),
                None => skipped.push(SetValueError::UnknownNode(id.clone())),
            }
        }
        skipped
    }

    /// Returns what tells the parameters of the nodes apart.
    fn labels(&self) -> impl Iterator<Item = PortLabel> {
        let params = self.placed.values().flat_map(|placed| &placed.params);
        params.map(|(param, _)| control_label(param.cell()))
    }

    /// Returns an error if the node `id` does not have controls of the type that a key says.
    fn check_controls(
        &self,
        plan: &Plan<Id>,
        id: &Id,
        controls: TypeId,
    ) -> Result<(), PatchError<Id>> {
        if self.find(plan, id).controls_type() == controls {
            Ok(())
        } else {
            Err(PatchError::WrongControls(id.clone()))
        }
    }

    /// Returns the node that `id` names once `plan` is applied. The plan has every id of its wires.
    fn find<'a>(&'a self, plan: &'a Plan<Id>, id: &Id) -> &'a Placed {
        plan.placed.get(id).unwrap_or_else(|| &self.placed[id])
    }

    /// Returns each wire between the ports of the graph, with the nodes at its ends.
    fn find_ports(&self, plan: &Plan<Id>) -> Result<BTreeMap<Wire, Ends<Id>>, PatchError<Id>> {
        let mut wires = BTreeMap::new();
        for PlannedWire { from, to } in &plan.wires {
            let (port, channels) = output(from, self.find(plan, &from.id))?;
            let (to, id) = match to {
                PlannedTarget::Speakers => (self.speakers.find(&channels), None),
                PlannedTarget::Input(id, index) => {
                    (input(id, *index, self.find(plan, id))?, Some(id))
                }
                PlannedTarget::Param(id, cell) => {
                    (param_input(id, cell, self.find(plan, id))?, Some(id))
                }
            };
            let ends = (from.id.clone(), id.cloned());
            wires.insert(Wire::audio(port, to), ends);
        }
        Ok(wires)
    }
}

/// Adds the new nodes of `plan` to `graph`, and the id of each that is in it to `added`.
fn add_nodes<Id: NodeId>(
    graph: &mut Graph<f32>,
    plan: &mut Plan<Id>,
    added: &mut Vec<Id>,
) -> Result<(), PatchError<Id>> {
    for (id, add) in plan.new.drain(..) {
        let placed = plan.placed.get_mut(&id).expect("a new node is planned");
        match add(graph, placed.node) {
            Ok(declaration) => placed.declaration = declaration,
            Err(source) => return Err(PatchError::Prepare { id, source }),
        }
        added.push(id);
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

fn is_in(labels: &BTreeSet<PortLabel>, param: &NamedParam) -> bool {
    labels.contains(&control_label(param.cell()))
}

/// Gives each parameter of `new` the value it has in `old`, unless the settings changed the value
/// it is built with, it is one of `running`, or `new` is another kind of node.
fn keep_values(old: &Placed, new: &Placed, running: &BTreeSet<PortLabel>) {
    if old.controls_type() != new.controls_type() {
        return;
    }
    for (param, first) in new
        .params
        .iter()
        .filter(|(param, _)| !is_in(running, param))
    {
        let same = |(old, old_first): &&(NamedParam, f64)| {
            old.name() == param.name()
                && old.unit() == param.unit()
                && old_first.to_bits() == first.to_bits()
        };
        if let Some((old, _)) = old.params.iter().find(same) {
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
) -> Result<(Port<AudioSource>, ChannelMap), PatchError<Id>> {
    let declaration = &placed.declaration;
    let both = declaration.audio_in_places().iter();
    let both = both.map(|(port, channels)| (AudioSource::from(port), *channels));
    let outputs = declaration.audio_outputs().iter();
    let (port, channels) = both
        .chain(outputs.map(|(port, channels)| (port.into(), *channels)))
        .nth(from.index)
        .ok_or_else(|| PatchError::MissingOutput {
            id: from.id.clone(),
            index: from.index,
        })?;
    Ok((Port::new(placed.node, port), channels))
}

/// Returns the audio input at `index`. An input with a label moves a parameter and is not counted.
fn input<Id: NodeId>(
    id: &Id,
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
            id: id.clone(),
            index,
        })?;
    Ok(Port::new(placed.node, port))
}

/// Returns the input that moves the parameter in `cell`.
fn param_input<Id: NodeId>(
    id: &Id,
    cell: &ParamCell,
    placed: &Placed,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    if let Some(port) = placed.declaration.find_audio_input(control_label(cell)) {
        return Ok(Port::new(placed.node, port.into()));
    }
    let named = |(param, _): &&(NamedParam, f64)| param.cell().ptr_eq(cell);
    let param = placed.params.iter().find(named);
    Err(PatchError::NotModulated {
        id: id.clone(),
        param: param.map_or_else(String::new, |(param, _)| param.name().to_owned()),
    })
}

/// Replaces the wires `old` of `graph` with `new`, or leaves them as they are.
fn rewire<Id: NodeId>(
    graph: &mut Graph<f32>,
    old: &BTreeSet<Wire>,
    new: &BTreeMap<Wire, Ends<Id>>,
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
    for (count, (wire, (from, to))) in added().enumerate() {
        if let Err(refused) = graph.connect(*wire) {
            for (wire, _) in added().take(count) {
                disconnect(graph, *wire);
            }
            for wire in gone() {
                graph.connect(*wire).expect("it was connected before");
            }
            let from = from.clone();
            return Err(match (refused, to.clone()) {
                (
                    EditError::ChannelMismatch {
                        from: output,
                        to: input,
                    },
                    to,
                ) => PatchError::Channels {
                    from,
                    output,
                    to,
                    input,
                },
                (EditError::Cycle(_), Some(to)) => PatchError::Circle { from, to },
                (error, _) => unreachable!("both ends are in the graph: {error}"),
            });
        }
    }
    Ok(())
}
