//! The nodes and wires in the graph, and how a patch changes them.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_graph::port::{AudioSink, AudioSource, EventSink, EventSource, PortLabel};
use tutti_graph::{
    ChannelMap, Declaration, EditError, Graph, NodeKey, Port, PrepareError, SampleRate, Wire,
};
use tutti_graph_controls::control_label;
use tutti_nodes_clip::ClipError;
use tutti_nodes_feedback::DelayTooLong;
use tutti_nodes_midi::tutti_midi_effects::{InputId, MidiClipError};
use tutti_nodes_tap::{AudioTap, EventTap};
use tutti_param::{NamedParam, ParamCell, SeenValue};

use crate::controls::AnyControls;
use crate::event_recording::{ActiveEventRecording, BeatBounds, EventCapture, new_tap};
use crate::input::{InputControls, find_input_controls};
use crate::key::NodeId;
use crate::node_key::{find_node_key, second_part_key};
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
use crate::patch::BuiltNode;
use crate::patch::{
    AddToGraph, AnySettings, ChangeNode, NodeContext, NodeToAdd, Patch, PatchNode, PlanError,
    PlannedNode, PortChoice, RunningNode, Source, TargetKind,
};
#[cfg(all(feature = "plugin", feature = "export", not(target_family = "wasm")))]
use crate::plugin::PluginRecord;
use crate::recording::{ActiveRecording, FollowedRecording, RecordError};
use crate::sample::SessionSample;
use crate::speakers::{FIRST_NODE_KEY, SpeakerInputs};
use crate::transport::SessionTransport;
use crate::values::{NodeValues, SetValueError, Values};

/// Why a patch was refused. What sounded before goes on unchanged.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError<Id: fmt::Debug> {
    /// Two nodes have the same id.
    #[error("the patch has two nodes {0:?}")]
    DuplicateId(Id),
    /// Two ids of the patch get the same number in the graph, which the session takes from their
    /// [`Hash`](std::hash::Hash). Change one of them. It takes ids whose `Hash` gives the same for
    /// both, or by chance one pair in some billions of billions.
    #[error("{first:?} and {second:?} get the same number in the graph")]
    SameNodeKey {
        /// The one that comes first in the patch.
        first: Id,
        /// The other one.
        second: Id,
    },
    /// A wire names a node that is not in the patch.
    #[error("a wire names {0:?}, which is not in the patch")]
    UnknownNode(Id),
    /// A node could not be prepared.
    #[error("{id:?} could not be prepared")]
    Prepare {
        /// The node.
        id: Id,
        /// Why.
        #[source]
        error: PrepareError,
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
    /// A wire starts at an event output that the node does not have.
    #[error("{id:?} has no event output {index}")]
    MissingEventOutput {
        /// The node.
        id: Id,
        /// The output that the wire names.
        index: usize,
    },
    /// A wire ends at an event input that the node does not have.
    #[error("{id:?} has no event input {index}")]
    MissingEventInput {
        /// The node.
        id: Id,
        /// The input that the wire names.
        index: usize,
    },
    /// A wire joins an output for sound to an input for events, or the other way round.
    #[error("{}", kinds_message(from, to.as_ref()))]
    SoundAndEvents {
        /// The node where the wire starts.
        from: Id,
        /// The node where the wire ends, or `None` for the speakers.
        to: Option<Id>,
    },
    /// The delay of a [`feedback`](crate::feedback()) is longer than one can be.
    #[error("the delay of {id:?} is too long")]
    Feedback {
        /// The node.
        id: Id,
        /// Why.
        #[source]
        error: DelayTooLong,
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
    /// A [`clip`](crate::clip()) cannot play what its [`ClipConfig`](crate::ClipConfig) says.
    #[error("the clip {id:?} cannot play")]
    Clip {
        /// The node.
        id: Id,
        /// Why.
        #[source]
        error: ClipError,
    },
    /// A [`midi_clip`](crate::midi_clip()) cannot play what its
    /// [`MidiClipConfig`](crate::MidiClipConfig) says.
    #[error("the MIDI clip {id:?} cannot play")]
    MidiClip {
        /// The node.
        id: Id,
        /// Why.
        #[source]
        error: MidiClipError,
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
    /// A wire closes a circle. Sound can go in a circle only through a
    /// [`feedback`](crate::feedback()) loop, and events cannot.
    #[error("the wire from {from:?} to {to:?} closes a circle")]
    Circle {
        /// The node where the wire starts.
        from: Id,
        /// The node where the wire ends.
        to: Id,
    },
    /// A node plays a plugin that another session loaded.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    #[error("{0:?} plays a plugin that another session loaded")]
    PluginElsewhere(Id),
    /// Two nodes play one [`Plugin`](crate::Plugin). Load it twice to have two.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    #[error("{first:?} and {second:?} play one plugin")]
    DuplicatePlugin {
        /// The first node that plays it.
        first: Id,
        /// The other.
        second: Id,
    },
    /// No node can be made of the plugin, such as of a saved one that was never loaded, whose
    /// ports are not known.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    #[error("no node can be made of the plugin of {id:?}")]
    Plugin {
        /// The node.
        id: Id,
        /// Why.
        #[source]
        error: tutti_nodes_plugin::PluginNodeError,
    },
}

fn kinds_message<Id: fmt::Debug>(from: &Id, to: Option<&Id>) -> String {
    let to = to.map_or_else(|| "the speakers".to_owned(), |to| format!("{to:?}"));
    format!("the wire from {from:?} to {to} has sound at one end and events at the other")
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
        let (has, takes) = (describe_channels(output), describe_channels(input));
        return format!("{from:?} has {has}, and {to} {takes}");
    }
    let plural = if has == 1 { "" } else { "s" };
    format!("{from:?} has {has} channel{plural}, and {to} {takes}")
}

fn describe_channels(channels: &ChannelMap) -> String {
    match channels {
        ChannelMap::Speakers(speakers) => format!("the channels {:?}", speakers.as_slice()),
        ChannelMap::Ambisonic(_) => "ambisonic channels".to_owned(),
        ChannelMap::Discrete(_) => "numbered channels".to_owned(),
    }
}

/// A node with its settings, in the graph or about to be.
pub(crate) struct GraphNode {
    input_part: GraphPart,
    /// What has the outputs, for a node that is two in the graph.
    output_part: Option<GraphPart>,
    settings: Box<dyn AnySettings>,
    controls: Arc<dyn AnyControls>,
    /// The parameters, each with the value it was built with.
    params: Vec<(NamedParam, f64)>,
}

/// A node of the graph itself.
struct GraphPart {
    key: NodeKey,
    /// Empty until it is in the graph.
    declaration: Declaration,
}

impl GraphPart {
    fn new(key: NodeKey) -> Self {
        Self {
            key,
            declaration: Declaration::new(),
        }
    }

    fn add_to<F: SessionSample>(
        &mut self,
        graph: &mut Graph<F>,
        add: AddToGraph<F>,
    ) -> Result<(), PrepareError> {
        self.declaration = add(graph, self.key)?;
        Ok(())
    }

    fn remove_from<F: SessionSample>(&self, graph: &mut Graph<F>) {
        let removed = graph.remove(self.key);
        removed.expect("the node is in the graph");
    }
}

impl GraphNode {
    fn controls_type(&self) -> TypeId {
        let controls: &dyn Any = &*self.controls;
        controls.type_id()
    }

    fn graph_parts(&self) -> impl Iterator<Item = &GraphPart> {
        [Some(&self.input_part), self.output_part.as_ref()]
            .into_iter()
            .flatten()
    }

    /// Adds all of the node to `graph`, or nothing.
    fn add_to<F: SessionSample>(
        &mut self,
        graph: &mut Graph<F>,
        add: NodeToAdd<F>,
    ) -> Result<(), PrepareError> {
        graph.transaction(|graph| {
            self.input_part.add_to(graph, add.input_part)?;
            if let Some((part, add_part)) = self.output_part.as_mut().zip(add.output_part) {
                part.add_to(graph, add_part)?;
            }
            Ok(())
        })
    }
}

/// What a patch changes. The functions of the app have run by the time it exists. What is left are
/// `Node::prepare`, whose panics the graph catches, and the drops of nodes.
pub(crate) struct PatchPlan<Id, F: SessionSample> {
    ids: BTreeSet<Id>,
    /// The number in the graph of each id.
    keys: BTreeMap<NodeKey, Id>,
    /// In the order of the patch.
    nodes_to_add: Vec<(Id, NodeToAdd<F>)>,
    /// To call once the patch is accepted.
    pub(crate) when_accepted: Vec<Box<dyn FnOnce()>>,
    new_nodes: BTreeMap<Id, GraphNode>,
    /// The running nodes that get other settings.
    kept_nodes: Vec<KeptNode<Id>>,
    /// The settings that those had before, to be dropped with the plan.
    old_settings: Vec<Box<dyn AnySettings>>,
    wires: Vec<PlannedWire<Id>>,
    values: Vec<Values<Id>>,
    /// The values that run now, by the cell that holds them: see [`label_value`]. A new node can
    /// share one, and it must not move before the patch is accepted.
    running_params: BTreeSet<PortLabel>,
    /// What each running value was before any code of the app ran for this patch. Empty if the
    /// patch has no [`Values`].
    seen_values: BTreeMap<PortLabel, SeenValue>,
    /// What planning wrote into the parameters of the new nodes, one of which can be the app's
    /// own: see [`take_back_writes`](Self::take_back_writes).
    writes: Vec<NotedWrite>,
}

/// A value that was written for a patch that may still be refused.
struct NotedWrite {
    cell: ParamCell,
    before: f64,
    written: SeenValue,
}

/// Writes `value` into `cell`, and notes what was there.
fn write_noted(writes: &mut Vec<NotedWrite>, cell: &ParamCell, value: f64) {
    let before = cell.load(Ordering::Acquire);
    cell.store(value, Ordering::Release);
    writes.push(NotedWrite {
        cell: cell.clone(),
        before,
        written: cell.seen(),
    });
}

/// Stores `value` in `cell` if nobody has stored since `seen`.
fn store_unless_moved(cell: &ParamCell, seen: SeenValue, value: f64) {
    // A cell of a bank has two words, what was set and what is heard, so `store_if_unchanged`
    // refuses it. Looking first and then storing loses a value set between the two: here, and only
    // here, a knob can be written over.
    if cell.store_if_unchanged(seen, value).is_err() && cell.seen() == seen {
        cell.store(value, Ordering::Release);
    }
}

struct KeptNode<Id> {
    id: Id,
    settings: Box<dyn AnySettings>,
    change: ChangeNode,
}

#[derive(Clone)]
struct PlannedWire<Id> {
    from: Source<Id>,
    to: PlannedTarget<Id>,
}

#[derive(Clone)]
enum PlannedTarget<Id> {
    Speakers,
    Input(Id, PortChoice),
    Param(Id, ParamCell),
}

impl<Id: NodeId, F: SessionSample> PatchPlan<Id, F> {
    pub(crate) const fn new() -> Self {
        Self {
            ids: BTreeSet::new(),
            keys: BTreeMap::new(),
            nodes_to_add: Vec::new(),
            when_accepted: Vec::new(),
            new_nodes: BTreeMap::new(),
            kept_nodes: Vec::new(),
            old_settings: Vec::new(),
            wires: Vec::new(),
            values: Vec::new(),
            running_params: BTreeSet::new(),
            seen_values: BTreeMap::new(),
            writes: Vec::new(),
        }
    }

    /// Gives `key` to the node `id` of the patch, unless another node of the patch has it.
    fn take_key(&mut self, key: NodeKey, id: &Id) -> Result<(), PatchError<Id>> {
        match self.keys.insert(key, id.clone()) {
            None => Ok(()),
            Some(first) => Err(PatchError::SameNodeKey {
                first,
                second: id.clone(),
            }),
        }
    }

    /// Sets the saved values of the patch on the new nodes, to be prepared with. A parameter that
    /// runs is left out, and one that shares its value with one that runs.
    fn set_new_values(&mut self) {
        for (id, values) in values_in_store_order(&self.values) {
            let params = self.new_nodes.get(id).into_iter();
            for (param, _) in params.flat_map(|node| &node.params) {
                if !is_running(&self.running_params, param)
                    && let Some(number) = values.find_number(param)
                {
                    write_noted(&mut self.writes, param.cell(), number);
                }
            }
        }
    }

    /// Puts back what planning wrote, where nobody has written since: a refused patch moves
    /// nothing, also not a parameter of the app's that a builder gave to a node.
    pub(crate) fn take_back_writes(&self) {
        for write in self.writes.iter().rev() {
            store_unless_moved(&write.cell, write.written, write.before);
        }
    }

    /// Stores the values of the patch in the parameters of `nodes` that ran when it began, and
    /// leaves alone each that has been set since.
    fn store_values(&self, nodes: &BTreeMap<Id, GraphNode>) {
        // Two parameters can share a value, and a patch can name one twice.
        let mut last_values = BTreeMap::new();
        for (id, values) in values_in_store_order(&self.values) {
            let params = nodes.get(id).into_iter().flat_map(|node| &node.params);
            for (param, _) in params {
                let label = label_value(param.cell());
                if let Some(&seen) = self.seen_values.get(&label)
                    && let Some(number) = values.find_number(param)
                {
                    last_values.insert(label, (param.cell(), seen, number));
                }
            }
        }
        for (cell, seen, number) in last_values.into_values() {
            store_unless_moved(cell, seen, number);
        }
    }
}

/// The saved values of a patch, in the order in which to store them: the last one stored counts,
/// which for a value that nodes share is that of the node whose id comes first, and for one node
/// the last one of the patch.
fn values_in_store_order<Id: NodeId>(values: &[Values<Id>]) -> Vec<(&Id, &NodeValues)> {
    let mut entries: Vec<_> = values.iter().flat_map(Values::iter).collect();
    // A stable sort: the entries of one id stay as they were.
    entries.sort_by(|(one, _), (other, _)| other.cmp(one));
    entries
}

/// The place of a wire among those of its patch, and the nodes where it starts and ends, or `None`
/// for the speakers.
type WireEnds<Id> = (usize, Id, Option<Id>);

/// The nodes that a patch took out of the graph, and the controls of those it put in.
pub(crate) struct NodeChanges<Id> {
    pub(crate) removed: BTreeMap<Id, GraphNode>,
    pub(crate) added: Vec<(Id, Arc<dyn AnyControls>)>,
}

/// The nodes and wires of the last patch.
pub(crate) struct Nodes<Id, F: SessionSample> {
    nodes: BTreeMap<Id, GraphNode>,
    wires: BTreeSet<Wire>,
    /// The wires of the last patch as it named them, for a node that is made again between patches.
    planned_wires: Vec<PlannedWire<Id>>,
    speaker_inputs: SpeakerInputs,
    recorded_outputs: Vec<RecordedOutput<Id, F>>,
    recorded_events: Vec<RecordedEvents<Id>>,
    /// The id of each number that a node of the last patch has.
    keys: BTreeMap<NodeKey, Id>,
    /// The number of the next tap.
    next_tap_key: u64,
    /// Whether an export runs, which makes the nodes of plugins itself.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    pub(crate) is_exporting: bool,
}

/// An output of a node with a tap at it, which belongs to no patch.
struct RecordedOutput<Id, F: SessionSample> {
    source: Source<Id>,
    channels: ChannelMap,
    tap_input: Port<AudioSink>,
    recording: Arc<ActiveRecording<F>>,
}

/// A recording of the events of a node.
struct RecordedEvents<Id> {
    source: Source<Id>,
    /// The input of the tap, for a node that does not tell what it is played.
    tap_input: Option<Port<EventSink>>,
    recording: Arc<ActiveEventRecording>,
}

impl<Id, F: SessionSample> Nodes<Id, F> {
    pub(crate) const fn new(speaker_inputs: SpeakerInputs) -> Self {
        Self {
            #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
            is_exporting: false,
            nodes: BTreeMap::new(),
            wires: BTreeSet::new(),
            planned_wires: Vec::new(),
            speaker_inputs,
            recorded_outputs: Vec::new(),
            recorded_events: Vec::new(),
            keys: BTreeMap::new(),
            next_tap_key: FIRST_NODE_KEY,
        }
    }

    /// Takes the taps of the finished recordings out of `graph`. Returns whether there were any.
    pub(crate) fn remove_finished_recordings(&mut self, graph: &mut Graph<F>) -> bool {
        let is_finished = |output: &mut RecordedOutput<Id, F>| output.recording.is_finished();
        let finished: Vec<_> = self.recorded_outputs.extract_if(.., is_finished).collect();
        for output in &finished {
            let is_tap_wire =
                |wire: &Wire| matches!(wire, Wire::Audio { to, .. } if *to == output.tap_input);
            for wire in self.wires.extract_if(.., is_tap_wire) {
                let disconnected = graph.disconnect(wire);
                disconnected.expect("both ends are in the graph");
            }
            let removed = graph.remove(output.tap_input.node);
            removed.expect("the tap is in the graph");
        }
        let is_finished = |events: &mut RecordedEvents<Id>| events.recording.is_finished();
        let finished_events = self.recorded_events.extract_if(.., is_finished);
        let taps: Vec<_> = finished_events
            .filter_map(|events| events.tap_input)
            .collect();
        for &tap_input in &taps {
            let is_tap_wire =
                |wire: &Wire| matches!(wire, Wire::Event { to, .. } if *to == tap_input);
            for wire in self.wires.extract_if(.., is_tap_wire) {
                let disconnected = graph.disconnect(wire);
                disconnected.expect("both ends are in the graph");
            }
            let removed = graph.remove(tap_input.node);
            removed.expect("the tap is in the graph");
        }
        !finished.is_empty() || !taps.is_empty()
    }
}

impl<Id: NodeId, F: SessionSample> Nodes<Id, F> {
    /// Checks `patch`, and builds each node that is new, or has other settings that the running one
    /// cannot take. The result goes into the empty `plan`.
    ///
    /// What the app gave stays in the two, whether the patch is accepted, refused, or code of the
    /// app panics here. The nodes are locked, and a drop can run code that calls the session.
    pub(crate) fn plan(
        &mut self,
        patch: &mut Patch<Id, F>,
        plan: &mut PatchPlan<Id, F>,
        context: &NodeContext,
    ) -> Result<(), PatchError<Id>> {
        for node in &patch.nodes {
            if !plan.ids.insert(node.id.clone()) {
                return Err(PatchError::DuplicateId(node.id.clone()));
            }
        }
        for wire in &patch.wires {
            let to = match &wire.to.0 {
                TargetKind::Speakers => None,
                TargetKind::Input(id, ..) | TargetKind::Param(id, _) => Some(id),
            };
            let ends = [Some(&wire.from.id), to];
            if let Some(missing) = ends.into_iter().flatten().find(|id| !plan.ids.contains(id)) {
                return Err(PatchError::UnknownNode(missing.clone()));
            }
        }
        #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
        check_one_node_of_each_plugin(patch)?;
        plan.values = std::mem::take(&mut patch.values);
        // Before any code of the app runs, so that what it and the user set from here on stays.
        let params = self.nodes.values().flat_map(|node| &node.params);
        plan.running_params = params
            .clone()
            .map(|(param, _)| label_value(param.cell()))
            .collect();
        if !plan.values.is_empty() {
            plan.seen_values = params
                .map(|(param, _)| (label_value(param.cell()), param.cell().seen()))
                .collect();
        }
        for PatchNode {
            id,
            settings,
            plan: plan_node,
        } in &mut patch.nodes
        {
            let new_settings = settings.as_deref().expect("a patch is planned once");
            let old = self.nodes.get(id);
            // A running node has the number that it was added under, which the hash of an equal id
            // need not give again.
            let running_key = old.map(|old| old.input_part.key);
            if let Some(old) = old
                && old.settings.is_equal(new_settings)
            {
                plan.take_key(old.input_part.key, id)?;
                continue;
            }
            let running = old.map(|old| RunningNode {
                settings: &*old.settings,
                controls: &*old.controls,
            });
            let planned = crate::task::while_building(|| plan_node(new_settings, running, context));
            let planned = planned.map_err(|error| {
                let id = id.clone();
                match error {
                    PlanError::Clip(error) => PatchError::Clip { id, error },
                    PlanError::MidiClip(error) => PatchError::MidiClip { id, error },
                    PlanError::Feedback(error) => PatchError::Feedback { id, error },
                    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
                    PlanError::PluginElsewhere => PatchError::PluginElsewhere(id),
                    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
                    PlanError::Plugin(error) => PatchError::Plugin { id, error },
                }
            })?;
            let built = match planned {
                PlannedNode::New(built) => built,
                PlannedNode::Kept(change) => {
                    plan.take_key(running_key.expect("only a running node is kept"), id)?;
                    plan.kept_nodes.push(KeptNode {
                        id: id.clone(),
                        settings: settings.take().expect("they are there"),
                        change,
                    });
                    continue;
                }
            };
            let key = find_node_key(id);
            plan.take_key(key, id)?;
            let node = GraphNode {
                input_part: GraphPart::new(key),
                output_part: built
                    .add
                    .output_part
                    .is_some()
                    .then(|| GraphPart::new(second_part_key(key))),
                settings: settings.take().expect("they are there"),
                controls: built.controls,
                params: Vec::new(),
            };
            let node = plan.new_nodes.entry(id.clone()).or_insert(node);
            node.params = node
                .controls
                .named_params()
                .into_iter()
                .map(with_first_value)
                .collect();
            plan.nodes_to_add.push((id.clone(), built.add));
            plan.when_accepted.extend(built.when_accepted);
        }
        // A new node is prepared with its values. A running one, and a parameter shared with it, gets
        // them once the graph is sent.
        let rebuilt = plan.new_nodes.iter();
        let rebuilt = rebuilt.filter_map(|(id, new)| Some((self.nodes.get(id)?, new)));
        for (old_param, new_param) in kept_cells(rebuilt, &plan.running_params).into_values() {
            write_noted(&mut plan.writes, new_param.cell(), load_value(old_param));
        }
        plan.set_new_values();
        for wire in &patch.wires {
            self.check_controls_type(plan, &wire.from.id, wire.from.controls)?;
            let to = match &wire.to.0 {
                TargetKind::Speakers => PlannedTarget::Speakers,
                TargetKind::Input(id, port, controls) => {
                    self.check_controls_type(plan, id, *controls)?;
                    PlannedTarget::Input(id.clone(), *port)
                }
                TargetKind::Param(id, param) => {
                    let Some(cell) = param.find_cell(&*self.find_node(plan, id).controls) else {
                        return Err(PatchError::WrongControls(id.clone()));
                    };
                    PlannedTarget::Param(id.clone(), cell)
                }
            };
            plan.wires.push(PlannedWire {
                from: wire.from.clone(),
                to,
            });
        }
        Ok(())
    }

    /// Changes `graph` as `plan` says, or leaves it as it is.
    pub(crate) fn apply(
        &mut self,
        graph: &mut Graph<F>,
        plan: &mut PatchPlan<Id, F>,
        transport: &SessionTransport,
    ) -> Result<NodeChanges<Id>, PatchError<Id>> {
        // A node that is built again has the number of the old one, so the old ones go first. The
        // graph takes back all of it if any part is refused.
        let is_removed = |id: &Id| plan.new_nodes.contains_key(id) || !plan.ids.contains(id);
        let removed_ids: BTreeSet<_> = self
            .nodes
            .keys()
            .filter(|id| is_removed(id))
            .cloned()
            .collect();
        // A tap whose node goes gets another, so that the keys of the old node and of a new one are
        // told apart.
        let mut new_taps = Vec::new();
        for (place, events) in self.recorded_events.iter().enumerate() {
            if let Some(old) = events.tap_input
                && removed_ids.contains(&events.source.id)
            {
                let tap_key = NodeKey::new(self.next_tap_key);
                self.next_tap_key += 1;
                let (tap, reader) = new_tap::<F>();
                new_taps.push((place, old, tap_key, Some(tap), reader));
            }
        }
        let mut tap_inputs = BTreeMap::new();
        let wires = graph.transaction(|graph| {
            for id in &removed_ids {
                remove_node(graph, &self.nodes[id]);
            }
            for (place, old, tap_key, tap, _) in &mut new_taps {
                if let Some(tap) = tap.take() {
                    tap_inputs.insert(*place, add_event_tap(graph, *tap_key, tap));
                }
                let removed = graph.remove(old.node);
                removed.expect("the tap is in the graph");
            }
            add_nodes(graph, plan)?;
            let wires = self.resolve_wires(plan, &tap_inputs)?;
            // The wires of a removed node went with it.
            let is_there = |wire: &&Wire| graph.topology().contains_wire(**wire);
            let old_wires = self.wires.iter().filter(is_there).copied().collect();
            change_wires(graph, &old_wires, &wires)?;
            Ok::<_, PatchError<Id>>(wires)
        })?;
        self.wires = wires.into_keys().collect();
        // The old ones are dropped with the plan.
        std::mem::swap(&mut self.planned_wires, &mut plan.wires);
        let removed: BTreeMap<_, _> = self
            .nodes
            .extract_if(.., |id, _| removed_ids.contains(id))
            .collect();
        // The old ids are dropped with the plan.
        std::mem::swap(&mut self.keys, &mut plan.keys);
        let new_nodes = plan.new_nodes.iter();
        let added = new_nodes
            .map(|(id, node)| (id.clone(), node.controls.clone()))
            .collect();
        self.nodes.append(&mut plan.new_nodes);
        for output in &self.recorded_outputs {
            output.recording.set_input(self.find_input(&output.source));
        }
        for (place, _, _, _, reader) in new_taps {
            let events = &mut self.recorded_events[place];
            events.tap_input = tap_inputs.get(&place).copied();
            events
                .recording
                .replace_tap(reader, transport.new_input_id());
        }
        for events in &self.recorded_events {
            if events.tap_input.is_none() {
                events
                    .recording
                    .capture_from(self.find_capture(&events.source));
            }
        }
        Ok(NodeChanges { removed, added })
    }

    /// Makes each parameter that the rebuilt nodes keep follow the one of the old node, so that
    /// nothing set on either is lost, also by a handle from before the patch.
    ///
    /// One that cannot, being in a bank or followed or following already, gets a copy of what the
    /// old one has now. A value of the patch for it stays instead if the old one has not moved.
    ///
    /// Nodes that shared a value and are built again with the same first values share it still,
    /// also those with parameters of their own.
    ///
    /// Call it once the patch is accepted, and before the controls are replaced: what is set on a
    /// handle to a new node must not be thrown away by the sharing. For a parameter that gets a
    /// copy, what is set on the old handle between the copy and the replacement is lost.
    pub(crate) fn share_values(&self, plan: &PatchPlan<Id, F>, removed: &BTreeMap<Id, GraphNode>) {
        let patched = plan.values.iter().flat_map(Values::iter);
        let patched: BTreeSet<_> = patched
            .flat_map(|(id, values)| {
                let params = self.nodes.get(id).into_iter();
                let params = params.flat_map(|node| &node.params);
                params.filter_map(|(param, _)| {
                    values.find_number(param).map(|_| label_value(param.cell()))
                })
            })
            .collect();
        let rebuilt = removed.iter();
        let rebuilt = rebuilt.filter_map(|(id, old)| Some((old, self.nodes.get(id)?)));
        for (cell, (old_param, new_param)) in kept_cells(rebuilt, &plan.running_params) {
            if new_param.cell().share_with(old_param.cell()).is_ok() {
                continue;
            }
            let old_label = label_value(old_param.cell());
            let is_unmoved = plan.seen_values.get(&old_label) == Some(&old_param.cell().seen());
            if !(patched.contains(&cell) && is_unmoved) {
                new_param
                    .cell()
                    .store(load_value(old_param), Ordering::Release);
            }
        }
    }

    /// Returns the channels at `source`.
    pub(crate) fn find_channels(&self, source: &Source<Id>) -> Result<ChannelMap, RecordError<Id>> {
        self.find_recorded_port(source)
            .map(|(_, channels)| channels)
    }

    /// Returns the controls of the node at `source` if it is an input.
    pub(crate) fn find_input(&self, source: &Source<Id>) -> Option<InputControls> {
        find_input_controls(&*self.nodes.get(&source.id)?.controls)
    }

    fn find_recorded_port(
        &self,
        source: &Source<Id>,
    ) -> Result<(Port<AudioSource>, ChannelMap), RecordError<Id>> {
        let id = &source.id;
        let node = self.nodes.get(id);
        let node = node.ok_or_else(|| RecordError::UnknownNode(id.clone()))?;
        if node.controls_type() != source.controls {
            return Err(RecordError::WrongControls(id.clone()));
        }
        let index = match source.port {
            PortChoice::First if has_only_events(id, node) => {
                return Err(RecordError::Events(id.clone()));
            }
            PortChoice::First => 0,
            PortChoice::Audio(index) => index,
            PortChoice::Event(_) => return Err(RecordError::Events(id.clone())),
        };
        find_audio_output(id, index, node).map_err(|_| RecordError::MissingOutput {
            id: id.clone(),
            index,
        })
    }

    /// Adds `tap` to `graph` and connects it to `source`.
    pub(crate) fn add_recording(
        &mut self,
        graph: &mut Graph<F>,
        source: Source<Id>,
        tap: AudioTap<F>,
        recording: Arc<ActiveRecording<F>>,
    ) -> Result<(), RecordError<Id>> {
        let (port, channels) = self.find_recorded_port(&source)?;
        let tap_key = NodeKey::new(self.next_tap_key);
        self.next_tap_key += 1;
        let added = graph.add(tap_key, tap).map_err(|error| error.to_string());
        let declaration = added.expect("the key is new, and a new tap can be prepared");
        let [input] = declaration.audio_inputs().indices().expect("one input");
        let tap_input = Port::new(tap_key, AudioSink::from(input));
        let wire = Wire::audio(port, tap_input);
        let connected = graph.connect(wire);
        connected.expect("both ends have the same channels");
        self.wires.insert(wire);
        self.recorded_outputs.push(RecordedOutput {
            source,
            channels,
            tap_input,
            recording,
        });
        Ok(())
    }

    /// Returns what recordings of the node at `source` are told by, if it is played from outside
    /// the graph.
    fn find_capture(&self, source: &Source<Id>) -> Option<Arc<EventCapture>> {
        let node = self.nodes.get(&source.id)?;
        if node.controls_type() != source.controls {
            return None;
        }
        let controls: &dyn Any = &*node.controls;
        let capture = crate::notes::find_capture(controls);
        #[cfg(feature = "midi")]
        let capture = capture.or_else(|| crate::midi_input::find_capture(controls));
        capture
    }

    fn find_event_port(&self, source: &Source<Id>) -> Result<Port<EventSource>, RecordError<Id>> {
        let id = &source.id;
        let node = self.nodes.get(id);
        let node = node.ok_or_else(|| RecordError::UnknownNode(id.clone()))?;
        if node.controls_type() != source.controls {
            return Err(RecordError::WrongControls(id.clone()));
        }
        let index = match source.port {
            PortChoice::First => 0,
            PortChoice::Event(index) => index,
            PortChoice::Audio(_) => return Err(RecordError::Sound(id.clone())),
        };
        find_event_output(id, index, node).map_err(|_| {
            let is_sound =
                source.port == PortChoice::First && find_audio_output(id, 0, node).is_ok();
            if is_sound {
                RecordError::Sound(id.clone())
            } else {
                RecordError::MissingEventOutput {
                    id: id.clone(),
                    index,
                }
            }
        })
    }

    /// Starts a recording of the events at `source`. Returns it, and whether `graph` got a tap
    /// for it.
    pub(crate) fn add_event_recording(
        &mut self,
        graph: &mut Graph<F>,
        source: Source<Id>,
        beats: BeatBounds,
        sample_rate: SampleRate,
        input: InputId,
    ) -> Result<(Arc<ActiveEventRecording>, bool), RecordError<Id>> {
        let port = self.find_event_port(&source)?;
        let (recording, tap_input) = if let Some(capture) = self.find_capture(&source) {
            (capture.record(beats, sample_rate), None)
        } else {
            let (recording, tap) = ActiveEventRecording::tapped::<F>(beats, sample_rate, input);
            let tap_key = NodeKey::new(self.next_tap_key);
            self.next_tap_key += 1;
            let tap_input = add_event_tap(graph, tap_key, tap);
            let wire = Wire::event(port, tap_input);
            let connected = graph.connect(wire);
            connected.expect("an event output takes another wire");
            self.wires.insert(wire);
            (Arc::new(recording), Some(tap_input))
        };
        let is_tapped = tap_input.is_some();
        self.recorded_events.push(RecordedEvents {
            source,
            tap_input,
            recording: Arc::clone(&recording),
        });
        Ok((recording, is_tapped))
    }

    /// Does what is left of an accepted patch once its graph is sent: changes the nodes that are
    /// kept, and stores the values of the patch in the parameters that ran before it.
    ///
    /// Before the send, both would be heard through the old wires for as long as the graph takes
    /// to build.
    pub(crate) fn after_send(&mut self, plan: &mut PatchPlan<Id, F>) {
        for kept in plan.kept_nodes.drain(..) {
            let is_taken = (kept.change)();
            let node = self.nodes.get_mut(&kept.id);
            let node = node.expect("a node that is kept is there");
            // Settings that the node did not take are not its own, so the next patch tries again.
            let unused = if is_taken {
                std::mem::replace(&mut node.settings, kept.settings)
            } else {
                kept.settings
            };
            plan.old_settings.push(unused);
        }
        plan.store_values(&self.nodes);
    }

    /// Returns why values of the applied `plan` could not be set.
    pub(crate) fn skipped_values(&self, plan: &PatchPlan<Id, F>) -> Vec<SetValueError<Id>> {
        let mut skipped = Vec::new();
        for (id, values) in plan.values.iter().flat_map(Values::iter) {
            match self.nodes.get(id) {
                Some(node) => values.check_values(id, &node.params, &mut skipped),
                None => skipped.push(SetValueError::UnknownNode(id.clone())),
            }
        }
        skipped
    }

    /// Returns the id of the node that has a part with the number `key`, if it is in the patch.
    pub(crate) fn find_id(&self, key: NodeKey) -> Option<Id> {
        let first = self.keys.get(&key).or_else(|| {
            // The second part of a node has the number after the first one's.
            self.keys.get(&NodeKey::new(key.get() & !1))
        })?;
        Some(first.clone())
    }

    /// Returns an error if the node `id` does not have controls of the type that a key says.
    fn check_controls_type(
        &self,
        plan: &PatchPlan<Id, F>,
        id: &Id,
        controls: TypeId,
    ) -> Result<(), PatchError<Id>> {
        if self.find_node(plan, id).controls_type() == controls {
            Ok(())
        } else {
            Err(PatchError::WrongControls(id.clone()))
        }
    }

    /// Returns the node that `id` names once `plan` is applied. The plan has every id of its wires.
    fn find_node<'a>(&'a self, plan: &'a PatchPlan<Id, F>, id: &Id) -> &'a GraphNode {
        plan.new_nodes.get(id).unwrap_or_else(|| &self.nodes[id])
    }

    /// Returns each wire between the ports of the graph, with the nodes at its ends.
    fn resolve_wires(
        &self,
        plan: &PatchPlan<Id, F>,
        new_tap_inputs: &BTreeMap<usize, Port<EventSink>>,
    ) -> Result<BTreeMap<Wire, WireEnds<Id>>, PatchError<Id>> {
        let mut wires = BTreeMap::new();
        for PlannedWire { from, to } in &plan.wires {
            let node = self.find_node(plan, &from.id);
            let (wire, id) = match to {
                PlannedTarget::Speakers => {
                    let (port, channels) = find_sound_output(from, None, node)?;
                    let input = self.speaker_inputs.find_input(&channels);
                    (Wire::audio(port, input), None)
                }
                PlannedTarget::Param(id, cell) => {
                    let (port, _) = find_sound_output(from, Some(id), node)?;
                    let input = find_param_input(id, cell, self.find_node(plan, id))?;
                    (Wire::audio(port, input), Some(id))
                }
                PlannedTarget::Input(id, input) => {
                    let target = self.find_node(plan, id);
                    (find_wire(from, node, id, *input, target)?, Some(id))
                }
            };
            let place = wires.len();
            wires.insert(wire, (place, from.id.clone(), id.cloned()));
        }
        for output in &self.recorded_outputs {
            let source = &output.source;
            if !plan.ids.contains(&source.id) {
                continue;
            }
            // A node that is another one by now, and has no such output, is recorded as silence.
            if let Ok((port, channels)) =
                find_sound_output(source, None, self.find_node(plan, &source.id))
                && channels == output.channels
            {
                let ends = (wires.len(), source.id.clone(), None);
                wires.insert(Wire::audio(port, output.tap_input), ends);
            }
        }
        for (place, events) in self.recorded_events.iter().enumerate() {
            let source = &events.source;
            let tap_input = new_tap_inputs.get(&place).copied().or(events.tap_input);
            let Some(tap_input) = tap_input else {
                continue;
            };
            if !plan.ids.contains(&source.id) {
                continue;
            }
            let index = match source.port {
                PortChoice::First => 0,
                PortChoice::Event(index) => index,
                PortChoice::Audio(_) => continue,
            };
            let node = self.find_node(plan, &source.id);
            if let Ok(port) = find_event_output(&source.id, index, node) {
                let ends = (wires.len(), source.id.clone(), None);
                wires.insert(Wire::event(port, tap_input), ends);
            }
        }
        Ok(wires)
    }
}

/// Adds `tap` to `graph`, and returns its input.
/// Whether these are the controls of a plugin, whose knobs are saved with the plugin and are not
/// among the session's values.
pub(crate) fn is_plugin_node(controls: &dyn AnyControls) -> bool {
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    {
        let controls: &dyn Any = controls;
        controls.is::<tutti_nodes_plugin::PluginNodeControls>()
    }
    #[cfg(not(all(feature = "plugin", not(target_family = "wasm"))))]
    {
        let _ = controls;
        false
    }
}

#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
fn check_one_node_of_each_plugin<Id: NodeId, F: SessionSample>(
    patch: &Patch<Id, F>,
) -> Result<(), PatchError<Id>> {
    let mut plugins: Vec<(*const (), &Id)> = Vec::new();
    for node in &patch.nodes {
        let settings = node.settings.as_deref();
        let Some(plugin) = settings.and_then(crate::plugin::find_plugin::<F>) else {
            continue;
        };
        if let Some(&(_, first)) = plugins.iter().find(|(other, _)| *other == plugin) {
            return Err(PatchError::DuplicatePlugin {
                first: first.clone(),
                second: node.id.clone(),
            });
        }
        plugins.push((plugin, &node.id));
    }
    Ok(())
}

#[cfg(all(feature = "plugin", feature = "export", not(target_family = "wasm")))]
impl<Id, F: SessionSample> Nodes<Id, F> {
    /// Returns the plugins that the nodes play, each with the key of its node.
    pub(crate) fn played_plugins(&self) -> impl Iterator<Item = (&Id, &Arc<PluginRecord<F>>)> {
        self.nodes.iter().filter_map(|(id, node)| {
            let record = crate::plugin::played_plugin(&*node.settings)?;
            Some((id, record))
        })
    }
}

/// What a node that was made again replaced, and the plan it was done with.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub(crate) type ReplacedNode<Id, F> = (NodeChanges<Id>, PatchPlan<Id, F>);

#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
impl<Id: NodeId, F: SessionSample> Nodes<Id, F> {
    /// Returns the node whose settings `is_sought`, with its settings and controls.
    pub(crate) fn find_node_by_settings<S: Any>(
        &self,
        is_sought: impl Fn(&S) -> bool,
    ) -> Option<(&Id, &S, &dyn AnyControls)> {
        self.nodes.iter().find_map(|(id, node)| {
            let settings: &dyn Any = &*node.settings;
            let settings = settings
                .downcast_ref::<S>()
                .filter(|&found| is_sought(found))?;
            Some((id, settings, &*node.controls))
        })
    }

    /// Puts `built` in the place of the node `id`, which is there, as a patch that changes that
    /// node alone would: the other nodes, the wires and the recordings are those of the last one.
    ///
    /// Returns what was replaced, and the plan, both to be dropped with nothing locked. On an
    /// error nothing is changed.
    pub(crate) fn replace_node(
        &mut self,
        graph: &mut Graph<F>,
        id: &Id,
        settings: Box<dyn AnySettings>,
        built: BuiltNode<F>,
        transport: &SessionTransport,
    ) -> Result<ReplacedNode<Id, F>, PatchError<Id>> {
        let mut plan = PatchPlan::new();
        plan.ids = self.nodes.keys().cloned().collect();
        plan.keys = self.keys.clone();
        plan.wires.clone_from(&self.planned_wires);
        // The number it was added under, which the keys already name.
        let key = self.nodes[id].input_part.key;
        let params = built.controls.named_params();
        let node = GraphNode {
            input_part: GraphPart::new(key),
            output_part: None,
            settings,
            controls: built.controls,
            params: params.into_iter().map(with_first_value).collect(),
        };
        plan.new_nodes.insert(id.clone(), node);
        plan.nodes_to_add.push((id.clone(), built.add));
        let changes = self.apply(graph, &mut plan, transport)?;
        Ok((changes, plan))
    }
}

fn add_event_tap<F: SessionSample>(
    graph: &mut Graph<F>,
    tap_key: NodeKey,
    tap: EventTap<F>,
) -> Port<EventSink> {
    let added = graph.add(tap_key, tap).map_err(|error| error.to_string());
    let declaration = added.expect("the key is new, and a new tap can be prepared");
    let inputs = declaration.event_inputs().iter().next();
    let (input, _) = inputs.expect("one input");
    Port::new(tap_key, EventSink::from(input))
}

/// Adds the new nodes of `plan` to `graph`.
fn add_nodes<Id: NodeId, F: SessionSample>(
    graph: &mut Graph<F>,
    plan: &mut PatchPlan<Id, F>,
) -> Result<(), PatchError<Id>> {
    for (id, add) in plan.nodes_to_add.drain(..) {
        let node = plan.new_nodes.get_mut(&id).expect("a new node is planned");
        if let Err(error) = node.add_to(graph, add) {
            return Err(PatchError::Prepare { id, error });
        }
    }
    Ok(())
}

fn load_value(param: &NamedParam) -> f64 {
    param.cell().load(Ordering::Relaxed)
}

fn with_first_value(param: NamedParam) -> (NamedParam, f64) {
    let number = load_value(&param);
    (param, number)
}

/// Returns what tells the values apart: two parameters that share one have the same.
fn label_value(cell: &ParamCell) -> PortLabel {
    control_label(&cell.root())
}

fn is_running(running_params: &BTreeSet<PortLabel>, param: &NamedParam) -> bool {
    running_params.contains(&label_value(param.cell()))
}

/// Returns the parameters of `new_node` that keep their value from `old_node`, each after the one
/// that has it: those whose first value the settings did not change. None of them is one of
/// `running_params`, and there are none if `new_node` is another kind of node.
fn kept_params<'a>(
    old_node: &'a GraphNode,
    new_node: &'a GraphNode,
    running_params: &'a BTreeSet<PortLabel>,
) -> impl Iterator<Item = (&'a NamedParam, &'a NamedParam)> {
    // A plugin's knobs are the plugin's own: none goes from one to another, and a node made again
    // has the same ones.
    let is_same_kind = old_node.controls_type() == new_node.controls_type()
        && !is_plugin_node(&*new_node.controls);
    let new_params = new_node
        .params
        .iter()
        .filter(move |(param, _)| is_same_kind && !is_running(running_params, param));
    new_params.filter_map(|(param, first_value)| {
        let is_same = |(old_param, old_first_value): &&(NamedParam, f64)| {
            old_param.name() == param.name()
                && old_param.unit() == param.unit()
                && old_first_value.to_bits() == first_value.to_bits()
        };
        let (old_param, _) = old_node.params.iter().find(is_same)?;
        Some((old_param, param))
    })
}

/// The values that rebuilt nodes keep, from each old node and its new one in the order of their
/// ids: for each cell of the new nodes, the old and the new parameter of the first one that has it.
fn kept_cells<'a>(
    nodes: impl Iterator<Item = (&'a GraphNode, &'a GraphNode)>,
    running_params: &'a BTreeSet<PortLabel>,
) -> BTreeMap<PortLabel, (&'a NamedParam, &'a NamedParam)> {
    let mut cells = BTreeMap::new();
    for (old_node, new_node) in nodes {
        for (old_param, new_param) in kept_params(old_node, new_node, running_params) {
            let cell = cells.entry(label_value(new_param.cell()));
            cell.or_insert((old_param, new_param));
        }
    }
    cells
}

fn remove_node<F: SessionSample>(graph: &mut Graph<F>, node: &GraphNode) {
    for part in node.graph_parts() {
        part.remove_from(graph);
    }
}

/// Returns the wire from `node` to the input `to_port` of `target`. If neither end says what it
/// carries, that is sound, unless the node has only events to give.
fn find_wire<Id: NodeId>(
    from: &Source<Id>,
    node: &GraphNode,
    to: &Id,
    to_port: PortChoice,
    target: &GraphNode,
) -> Result<Wire, PatchError<Id>> {
    let audio = |output, input| {
        let (output, _) = find_audio_output(&from.id, output, node)?;
        Ok(Wire::audio(output, find_audio_input(to, input, target)?))
    };
    let event = |output, input| {
        let output = find_event_output(&from.id, output, node)?;
        Ok(Wire::event(output, find_event_input(to, input, target)?))
    };
    match (from.port, to_port) {
        (PortChoice::First, PortChoice::First) if has_only_events(&from.id, node) => event(0, 0),
        (PortChoice::First, PortChoice::First) => audio(0, 0),
        (PortChoice::First, PortChoice::Audio(input)) => audio(0, input),
        (PortChoice::Audio(output), PortChoice::First) => audio(output, 0),
        (PortChoice::Audio(output), PortChoice::Audio(input)) => audio(output, input),
        (PortChoice::First, PortChoice::Event(input)) => event(0, input),
        (PortChoice::Event(output), PortChoice::First) => event(output, 0),
        (PortChoice::Event(output), PortChoice::Event(input)) => event(output, input),
        (PortChoice::Audio(_), PortChoice::Event(_))
        | (PortChoice::Event(_), PortChoice::Audio(_)) => Err(PatchError::SoundAndEvents {
            from: from.id.clone(),
            to: Some(to.clone()),
        }),
    }
}

/// Returns whether `node` gives events and no sound.
fn has_only_events<Id: NodeId>(id: &Id, node: &GraphNode) -> bool {
    find_audio_output(id, 0, node).is_err() && find_event_output(id, 0, node).is_ok()
}

/// Returns the audio output that a wire starts at, which ends at the node `to` or, with `None`, at
/// the speakers.
fn find_sound_output<Id: NodeId>(
    from: &Source<Id>,
    to: Option<&Id>,
    node: &GraphNode,
) -> Result<(Port<AudioSource>, ChannelMap), PatchError<Id>> {
    match from.port {
        PortChoice::First => find_audio_output(&from.id, 0, node),
        PortChoice::Audio(index) => find_audio_output(&from.id, index, node),
        PortChoice::Event(_) => Err(PatchError::SoundAndEvents {
            from: from.id.clone(),
            to: to.cloned(),
        }),
    }
}

/// Returns the event output at `index`. Ports that are both an input and an output count first, as
/// `Key::event_output` documents.
fn find_event_output<Id: NodeId>(
    id: &Id,
    index: usize,
    node: &GraphNode,
) -> Result<Port<EventSource>, PatchError<Id>> {
    let GraphPart { key, declaration } = node.output_part.as_ref().unwrap_or(&node.input_part);
    let in_places = declaration.event_in_places().iter();
    let outputs = declaration.event_outputs().iter();
    let port = in_places
        .map(|(port, _)| EventSource::from(port))
        .chain(outputs.map(|(port, _)| port.into()))
        .nth(index)
        .ok_or_else(|| PatchError::MissingEventOutput {
            id: id.clone(),
            index,
        })?;
    Ok(Port::new(*key, port))
}

/// Returns the event input at `index`.
fn find_event_input<Id: NodeId>(
    id: &Id,
    index: usize,
    node: &GraphNode,
) -> Result<Port<EventSink>, PatchError<Id>> {
    let GraphPart { key, declaration } = &node.input_part;
    let in_places = declaration.event_in_places().iter();
    let inputs = declaration.event_inputs().iter();
    let port = in_places
        .map(|(port, _)| EventSink::from(port))
        .chain(inputs.map(|(port, ())| port.into()))
        .nth(index)
        .ok_or_else(|| PatchError::MissingEventInput {
            id: id.clone(),
            index,
        })?;
    Ok(Port::new(*key, port))
}

/// Returns the audio output at `index`. Ports that are both an input and an output count first, as
/// `Key::output` documents.
fn find_audio_output<Id: NodeId>(
    id: &Id,
    index: usize,
    node: &GraphNode,
) -> Result<(Port<AudioSource>, ChannelMap), PatchError<Id>> {
    let GraphPart { key, declaration } = node.output_part.as_ref().unwrap_or(&node.input_part);
    let in_places = declaration.audio_in_places().iter();
    let in_places = in_places.map(|(port, channels)| (AudioSource::from(port), *channels));
    let outputs = declaration.audio_outputs().iter();
    let (port, channels) = in_places
        .chain(outputs.map(|(port, channels)| (port.into(), *channels)))
        .nth(index)
        .ok_or_else(|| PatchError::MissingOutput {
            id: id.clone(),
            index,
        })?;
    Ok((Port::new(*key, port), channels))
}

/// Returns the audio input at `index`. An input with a label moves a parameter and is not counted.
fn find_audio_input<Id: NodeId>(
    id: &Id,
    index: usize,
    node: &GraphNode,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    let GraphPart { key, declaration } = &node.input_part;
    let in_places = declaration.audio_in_places().iter();
    let in_places = in_places.map(|(port, _)| AudioSink::from(port));
    let inputs = declaration.audio_inputs().iter().map(|(port, _)| port);
    let port = in_places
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
    Ok(Port::new(*key, port))
}

/// Returns the input that moves the parameter in `cell`.
fn find_param_input<Id: NodeId>(
    id: &Id,
    cell: &ParamCell,
    node: &GraphNode,
) -> Result<Port<AudioSink>, PatchError<Id>> {
    let GraphPart { key, declaration } = &node.input_part;
    if let Some(port) = declaration.find_audio_input(control_label(cell)) {
        return Ok(Port::new(*key, port.into()));
    }
    let has_cell = |(param, _): &&(NamedParam, f64)| param.cell().ptr_eq(cell);
    let param = node.params.iter().find(has_cell);
    Err(PatchError::NotModulated {
        id: id.clone(),
        param: param.map_or_else(String::new, |(param, _)| param.name().to_owned()),
    })
}

/// Replaces `old_wires` of `graph` with `new_wires`. After a refusal the graph has some of each,
/// so it is called in a transaction.
fn change_wires<Id: NodeId, F: SessionSample>(
    graph: &mut Graph<F>,
    old_wires: &BTreeSet<Wire>,
    new_wires: &BTreeMap<Wire, WireEnds<Id>>,
) -> Result<(), PatchError<Id>> {
    // The old ones go first: a new one may close a circle with them.
    for wire in old_wires
        .iter()
        .filter(|wire| !new_wires.contains_key(wire))
    {
        let disconnected = graph.disconnect(*wire);
        disconnected.expect("both ends are in the graph");
    }
    let added = new_wires
        .iter()
        .filter(|(wire, _)| !old_wires.contains(wire));
    // In the order of the patch, so that a refusal names the wire written last.
    let mut added: Vec<_> = added.collect();
    added.sort_by_key(|(_, (place, ..))| *place);
    for (wire, (_, from, to)) in added {
        if let Err(refused) = graph.connect(*wire) {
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

#[cfg(test)]
mod tests {
    use tutti_graph::Samples;
    use tutti_nodes_feedback::feedback;

    use super::*;
    use crate::patch::{BuiltNode, NoControls};
    use crate::{FeedbackConfig, Key, Session, Speakers, wire};

    const KEYS: [NodeKey; 2] = [NodeKey::new(1), NodeKey::new(2)];

    fn plan_two_parts(built: BuiltNode) -> (GraphNode, NodeToAdd) {
        let node = GraphNode {
            input_part: GraphPart::new(KEYS[0]),
            output_part: Some(GraphPart::new(KEYS[1])),
            settings: Box::new(()),
            controls: built.controls,
            params: Vec::new(),
        };
        (node, built.add)
    }

    fn are_in(graph: &Graph<f32>) -> [bool; 2] {
        KEYS.map(|key| graph.node_metrics(key).is_some())
    }

    /// A part that stays behind is silent, so an app would not notice it.
    #[test]
    fn a_node_of_two_parts_comes_and_goes_whole() {
        let mut graph = Graph::<f32>::builder().workers(0).build().unwrap().graph;
        let (send, back) = feedback(ChannelMap::MONO, Samples::new(512)).unwrap();
        let (mut node, add) = plan_two_parts(BuiltNode::with_two_parts(send, back, NoControls));
        node.add_to(&mut graph, add).unwrap();
        assert_eq!(are_in(&graph), [true, true]);
        remove_node(&mut graph, &node);
        assert_eq!(are_in(&graph), [false, false]);
    }

    #[test]
    fn a_node_whose_second_part_is_refused_leaves_nothing() {
        let mut graph = Graph::<f32>::builder().workers(0).build().unwrap().graph;
        let (send, _) = feedback(ChannelMap::MONO, Samples::new(512)).unwrap();
        let (_, too_short) = feedback(ChannelMap::MONO, Samples::new(1)).unwrap();
        let built = BuiltNode::with_two_parts(send, too_short, NoControls);
        let (mut node, add) = plan_two_parts(built);
        assert!(node.add_to(&mut graph, add).is_err());
        assert_eq!(are_in(&graph), [false, false]);
    }

    #[test]
    fn a_refused_patch_takes_all_parts_away() {
        let (session, _offline) = Session::builder().offline::<u32>().unwrap();
        let count = session.graph_node_count();
        let key = Key::new(1);
        let new_loop = || crate::feedback(key, FeedbackConfig::new(ChannelMap::MONO));
        let patch = (new_loop(), wire(key.output(1), Speakers));
        assert!(session.patch(patch).is_err());
        assert_eq!(session.graph_node_count(), count);
        session.patch(new_loop()).unwrap();
        assert_eq!(session.graph_node_count(), count + 2);
    }
}
