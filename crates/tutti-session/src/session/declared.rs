//! What [`Session::patch`] does with the declarations of [`crate::patch`]:
//! the session keeps the last patch's declarations by app key, and a patch is
//! diffed against them, never against the graph. A node the session made for
//! itself is not in them: a patch neither keeps nor removes it.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use thiserror::Error;
use tutti_graph::{EventInletNode, EventInletWriter, InletNode, InletRing, Shapes, TapWriter};
#[cfg(feature = "midi")]
use tutti_graph_node::InstrumentNode;
use tutti_graph_node::{HostValues, Initials, IntoNode, NodeConfig, NodeKey, Shape};
use tutti_units::{Gain, SampleRate, Samples};

use crate::graph::Split;
#[cfg(feature = "capture")]
use crate::input::Handle;
#[cfg(feature = "plugin")]
use crate::patch::HoldsPlugin;
use crate::patch::{
    Body, Built, Declaration, Declarations, Declared, End, EventInletDecl, EventInletSpec, Fading,
    InletDecl, InletSpec, IntoPatch, KeyError, PatchFloat, PatchTarget, Place, Sealed, SessionEnd,
    WireDecl, WireEnds, WireId,
};
#[cfg(any(feature = "capture", feature = "plugin"))]
use crate::single_use::check_single_use;
use crate::value::{Redeclared, declared_param, declared_published, declared_setting};
use crate::{AnyAssign, AppKey, Clock, ConnectError, Graph, Key, ReplaceRefused, Session};

mod check;
#[cfg(feature = "midi")]
mod instrument;
#[cfg(not(feature = "midi"))]
#[path = "declared/instrument_none.rs"]
mod instrument;
mod modulation;
#[cfg(feature = "plugin")]
mod plugin;
mod section;
mod swaps;
mod wire;
use check::check;
#[cfg(feature = "midi")]
pub use instrument::LeaseError;
use instrument::{NewParts, Parts};
pub use modulation::ModTargetError;
use modulation::{KeptMods, check_mods};
#[cfg(feature = "plugin")]
pub use plugin::PluginPatchError;
use section::{Decided, KeptSection, Kind, decide};
use wire::{KeptWire, Resolved};
pub(crate) use wire::{Role, SessionNodes, UNPINNED};

/// The session's graph is where declarations go: a config is built at the
/// graph's float.
impl<F: PatchFloat> PatchTarget for Graph<F> {
    type Refused = ReplaceRefused;
    #[cfg(feature = "plugin")]
    type Plugin = F::Plugin;
}

impl<F: PatchFloat, C> Place<C> for Graph<F>
where
    C: NodeConfig<F>,
    C::Node: IntoNode<F, Controls: Send + 'static>,
{
    fn node_type() -> TypeId {
        TypeId::of::<C::Node>()
    }

    fn initials(config: &C) -> Initials {
        config.initials()
    }

    fn same_structure(a: &C, b: &C) -> bool {
        a.same_structure(b)
    }

    fn build(config: &C, host: &HostValues, _: SampleRate) -> Built {
        built(Split::<C::Node, F>::of(config.build(host)), None)
    }

    fn add(&mut self, id: NodeKey, built: Built) {
        self.add_split(id, split_of::<C::Node, F>(built));
    }

    fn swap(
        &mut self,
        key: NodeKey,
        built: Built,
        fade: Option<tutti_graph::Fade>,
        redeclared: &Redeclared,
    ) -> Result<(), ReplaceRefused> {
        self.replace_split(key, split_of::<C::Node, F>(built), fade, redeclared)
            .map(drop)
    }
}

/// What an inlet declaration makes at the graph's rate: the node and the writer
/// of its ring, which the session lends.
pub(crate) trait Lends<F: PatchFloat>: Copy + PartialEq + Send + 'static {
    /// The node over the ring.
    type Node: IntoNode<F, Controls: Send + 'static> + Send + 'static;

    /// A new ring at `rate`: its node and the producer's writer.
    fn make(self, rate: SampleRate) -> (Self::Node, Box<dyn Any + Send>);
}

impl<F: PatchFloat> Lends<F> for InletSpec {
    type Node = InletNode<F>;

    fn make(self, rate: SampleRate) -> (InletNode<F>, Box<dyn Any + Send>) {
        let (ring, writer) = InletRing::pair(self.layout, self.capacity, rate);
        (InletNode::new(ring), Box::new(writer))
    }
}

impl<F: PatchFloat> Lends<F> for EventInletSpec {
    type Node = EventInletNode;

    fn make(self, _: SampleRate) -> (EventInletNode, Box<dyn Any + Send>) {
        let (node, writer) = EventInletNode::pair(self.capacity);
        (node, Box::new(writer))
    }
}

/// An inlet's spec held as declared. Its node is built over a ring made at the
/// graph's rate, and two specs are the same structure when they are equal.
struct Lent<S>(S);

impl<F: PatchFloat, S: Lends<F>> Declared<Graph<F>> for Lent<S> {
    fn config_type(&self) -> TypeId {
        TypeId::of::<S>()
    }

    fn node_type(&self) -> TypeId {
        TypeId::of::<S::Node>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn same_structure(&self, other: &dyn Declared<Graph<F>>) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.0 == other.0)
    }

    fn initials(&self) -> Initials {
        Initials::default()
    }

    fn build(&self, _: &HostValues, rate: SampleRate) -> Built {
        let (node, writer) = self.0.make(rate);
        built(Split::<S::Node, F>::of(node), Some(writer))
    }

    fn add(&self, target: &mut Graph<F>, id: NodeKey, built: Built) {
        target.add_split(id, split_of::<S::Node, F>(built));
    }

    fn replace(
        &self,
        target: &mut Graph<F>,
        built: Built,
        node: NodeKey,
        fading: Fading,
        redeclared: &Redeclared,
    ) -> Result<(), ReplaceRefused> {
        target
            .replace_split(
                node,
                split_of::<S::Node, F>(built),
                fading.fade(),
                redeclared,
            )
            .map(drop)
    }
}

/// The declaration of an inlet node under `key`.
fn lent<K, F: PatchFloat, S: Lends<F>>(key: K, spec: S) -> (K, Declaration<Graph<F>>) {
    let declaration = Declaration {
        body: Body::Node(Box::new(Lent(spec))),
        fading: Fading::default(),
        played: None,
    };
    (key, declaration)
}

/// A declared audio inlet is part of a patch over the session's graph.
impl<K, F: PatchFloat> IntoPatch<K, Graph<F>> for InletDecl<K> {
    fn add_to(self, patch: &mut Declarations<K, Graph<F>>, _: Sealed) {
        let (key, spec) = self.into_parts();
        patch.nodes.push(lent(key, spec));
    }
}

/// A declared event inlet is part of a patch over the session's graph.
impl<K, F: PatchFloat> IntoPatch<K, Graph<F>> for EventInletDecl<K> {
    fn add_to(self, patch: &mut Declarations<K, Graph<F>>, _: Sealed) {
        let (key, spec) = self.into_parts();
        patch.nodes.push(lent(key, spec));
    }
}

/// `split`, erased as a plain node's `Built`, with the writer it lends.
fn built<N, F>(split: Split<N, F>, lend: Option<Box<dyn Any + Send>>) -> Built
where
    N: IntoNode<F, Controls: Send + 'static> + Send + 'static,
    F: PatchFloat,
{
    let shape: Shape = split.shape();
    Built {
        node: Box::new(split),
        shape,
        main: None,
        lend,
    }
}

/// The node `config` builds, with the main pair it names.
#[cfg(feature = "midi")]
fn build_instrument<F: PatchFloat, C>(config: &C, host: &HostValues) -> Built
where
    C: NodeConfig<F>,
    C::Node: InstrumentNode<F> + IntoNode<F, Controls: Send + 'static>,
{
    let node = config.build(host);
    let main = node.main_outputs();
    let split = Split::<C::Node, F>::of(node);
    let shape: Shape = split.shape();
    Built {
        node: Box::new(split),
        shape,
        main: Some(main),
        lend: None,
    }
}

/// A declared instrument is part of a patch over the session's graph.
#[cfg(feature = "midi")]
impl<K, F: PatchFloat, C> IntoPatch<K, Graph<F>> for crate::InstrumentDecl<K, C>
where
    C: NodeConfig<F>,
    C::Node: InstrumentNode<F> + IntoNode<F, Controls: Send + 'static>,
{
    fn add_to(self, patch: &mut Declarations<K, Graph<F>>, _: crate::patch::Sealed) {
        patch.nodes.push(self.declaration(build_instrument::<F, C>));
    }
}

/// The node `N` built, out of its erased form.
fn split_of<N, F: PatchFloat>(built: Built) -> Split<N, F>
where
    N: IntoNode<F, Controls: Send + 'static> + Send + 'static,
{
    *built
        .node
        .downcast::<Split<N, F>>()
        .expect("a node is placed by the config that built it")
}

/// Why [`Session::patch`](crate::Session::patch) took nothing. Nothing is
/// changed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum PatchError<K> {
    /// The key is declared twice in one patch.
    #[error("{0:?} is declared twice in one patch")]
    DuplicateKey(K),
    /// The key names two sections in one patch.
    #[error("{0:?} names two sections in one patch")]
    DuplicateSection(K),
    /// The key's config gives an initial value that is NaN or infinite.
    #[error("{0:?} declares an initial value that is not finite")]
    NotFinite(K),
    /// The wire declares an initial gain that is NaN or infinite.
    #[error("the wire {0:?} declares an initial gain that is not finite")]
    NotFiniteGain(WireEnds<K>),
    /// The key's config is not the same structure as itself (a NaN field in a
    /// `ForkByClone` node's `PartialEq`): every patch would rebuild it.
    #[error("{0:?} declares a config that is not equal to itself")]
    UnequalToItself(K),
    /// The key's node has more ports on one side than a node can have
    /// ([`MAX_PORTS`](tutti_graph_node::MAX_PORTS)): audio channels or event ports,
    /// in or out. The graph could not compile it.
    #[error(
        "{key:?} has {count} ports on one side; the limit is {}",
        tutti_graph_node::MAX_PORTS
    )]
    TooManyPorts {
        /// The key.
        key: K,
        /// The widest side's count.
        count: usize,
    },
    /// The key declares a [`Capture`](crate::Capture) or a [`LoadedPlugin`](crate::LoadedPlugin)
    /// that is spent: a node took it, or its node was removed. A capture is
    /// opened again ([`Session::open_input`](crate::Session::open_input)), a
    /// plugin loaded again. Nothing is taken.
    #[cfg(any(feature = "capture", feature = "plugin"))]
    #[error("{0:?} declares a capture or a plugin that is spent; open or load it again")]
    Spent(K),
    /// One [`Capture`](crate::Capture) or [`LoadedPlugin`](crate::LoadedPlugin) is declared under
    /// two keys in one patch: a node takes it once. Nothing is taken.
    #[cfg(any(feature = "capture", feature = "plugin"))]
    #[error("one capture or plugin is declared under both {first:?} and {second:?}")]
    DeclaredTwice {
        /// The key declared first.
        first: K,
        /// The key declared again with the same handle.
        second: K,
    },
    /// The key declares a [`Capture`](crate::Capture) opened at another rate than the graph's:
    /// a restart changed the rate before any patch declared it. It is opened
    /// again ([`Session::open_input`](crate::Session::open_input)).
    #[cfg(feature = "capture")]
    #[error("{0:?} declares a capture filled at another rate than the graph's")]
    CaptureRate(K),
    /// The key declares a [`Capture`](crate::Capture) whose ring is too shallow for
    /// its node at the graph's block: a restart raised the block after the capture
    /// was opened. It is opened again with a deeper ring.
    #[cfg(feature = "capture")]
    #[error("{key:?} declares a capture whose ring holds {have} frames but its node needs {need}")]
    CaptureRing {
        /// The key declaring the capture.
        key: K,
        /// The frames the node needs, at the graph's rate.
        need: Samples,
        /// The frames the ring holds.
        have: Samples,
    },
    /// A wire or a MIDI route names a key that no part of the patch declares.
    #[error("{0:?} is mentioned by a wire or a route but not declared in the patch")]
    Undeclared(K),
    /// A source of MIDI routes has two fallbacks, the second named: its
    /// [`MidiRoutes`](crate::MidiRoutes) hand an unrouted port to two nodes.
    #[cfg(feature = "midi")]
    #[error("a route source has two fallbacks, the second {0:?}")]
    TwoFallbacks(K),
    /// A wire or a route names an end of the session that names no node: a port or a sink
    /// that is closed or has retired, or a peer that is not established. A wire
    /// declared before the end went stays declared until the next patch, which
    /// refuses it.
    #[error("{0:?} names no node of the session: it is closed, retired or not established")]
    NoSuchEnd(SessionEnd),
    /// A scaled route names a key the patch declares a signal source, as the
    /// scale's source or as the route's own: a scale takes a time source on
    /// both sides.
    #[error("{0:?} scales or is scaled, but the patch declares it a signal source")]
    NotATimeSource(K),
    /// A wire closes a cycle the graph would not compile, with the edges the
    /// graph holds and the wires declared: audio, event and bus. A feedback
    /// edge is not one.
    #[error("the wire {ends:?} closes a cycle of direct edges")]
    Cycle {
        /// The wire.
        ends: WireEnds<K>,
    },
    /// A feedback wire whose delay is shorter than the graph's largest block,
    /// which the graph would not compile.
    #[error("the wire {ends:?} is delayed {delay} frames, less than the block of {max_block}")]
    FeedbackTooShort {
        /// The wire.
        ends: WireEnds<K>,
        /// Its delay.
        delay: Samples,
        /// The graph's largest block.
        max_block: Samples,
    },
    /// A wire puts a second edge on ports that hold one: a direct edge and a
    /// feedback edge, or two delays, from the patch's wires or the edges the
    /// graph already holds. A pair of ports holds one edge.
    #[error("the wire {ends:?} puts a second edge on ports that hold one")]
    TwoEdges {
        /// The wire.
        ends: WireEnds<K>,
    },
    /// A wire the graph would refuse: a port or a node the declared shape does
    /// not have, a width or a fold that does not fit.
    #[error("the wire {ends:?} is refused: {cause}")]
    Wire {
        /// The wire.
        ends: WireEnds<K>,
        /// What the connection would refuse with.
        cause: ConnectError,
    },
    /// A [`PluginDecl`](crate::PluginDecl) the session cannot make a node of.
    #[cfg(feature = "plugin")]
    #[error(transparent)]
    Plugin(PluginPatchError<K>),
    /// A route is declared twice from one source into one end: a route is
    /// named by the two.
    #[error("{from:?} has two routes into {end:?}")]
    DuplicateRoute {
        /// The route's source.
        from: K,
        /// The route's end.
        end: End<K>,
    },
    /// An end has two ranges.
    #[error("{0:?} has two ranges")]
    DuplicateRange(End<K>),
    /// An end has two automations.
    #[error("{0:?} has two automations")]
    DuplicateAutomation(End<K>),
    /// A gain end names a wire the patch does not declare.
    #[error("{0:?} is not a wire this patch declares")]
    NoSuchWire(End<K>),
    /// A param end is not a param of the node declared under its key: the node
    /// is not of the type the end was named through.
    #[error("{0:?} is not a param of the node declared under its key")]
    NoSuchParam(End<K>),
    /// A route into a param, or its automation, has no range to take its depth
    /// of: a param's range is declared with a [`RangeDecl`](crate::RangeDecl).
    #[error("{0:?} has no declared range")]
    NoRange(End<K>),
    /// A route from a signal source whose input is downstream of the route's
    /// own end closes a cycle the graph would not compile.
    #[error("the route from {from:?} into {end:?} closes a cycle")]
    ModulationCycle {
        /// The route's source.
        from: K,
        /// The route's end.
        end: End<K>,
    },
}

/// What [`Session::patch`](crate::Session::patch) did to nodes it had already
/// declared. A key added for the first time is in none of the lists.
///
/// A node whose swap was refused keeps running as it was: its key is in
/// [`unconverged`](Self::unconverged), and the next patch that declares it
/// tries again.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Patched<K> {
    /// Nodes swapped for one of another structure, under the same key.
    pub rebuilt: Vec<K>,
    /// Nodes whose swap the graph refused, with why: a crossfade across
    /// another shape, a poisoned graph.
    pub unconverged: Vec<(K, ReplaceRefused)>,
    /// Nodes of the last patch that this one does not declare, taken out.
    pub removed: Vec<K>,
    /// Keys declared before whose node is not the one declared now: it was
    /// removed by hand, or the key's config is of another type. A new node is
    /// added in its place.
    pub readded: Vec<K>,
    /// Wires the patch declares that the graph does not hold yet: their ports
    /// are on the declared node but not on the one running (its swap was
    /// refused or is parked), with the graph's cause. The next patch that
    /// declares them tries again.
    pub dormant: Vec<(WireEnds<K>, ConnectError)>,
}

/// One declaration with what the plan decided: its fate, and the key its node
/// has (a new key for a new node).
struct PlannedNode<K, F: PatchFloat, P = Fate> {
    key: K,
    declaration: Declaration<Graph<F>>,
    plan: P,
    id: NodeKey,
    /// The queue and strip an instrument's new node gets.
    parts: Option<NewParts>,
}

/// A patch's declarations planned: the shapes of the nodes it builds, and the
/// node each key names once it is applied.
struct Planned<K, F: PatchFloat> {
    nodes: Vec<PlannedNode<K, F>>,
    shapes: Shapes,
    at: BTreeMap<K, NodeKey>,
    /// The strip of each instrument key once the patch is applied.
    strips: BTreeMap<K, NodeKey>,
}

impl<K: Ord, F: PatchFloat> Planned<K, F> {
    /// The node `key` names at a wire's end.
    fn of(&self, key: &K, role: Role) -> NodeKey {
        match (role, self.strips.get(key)) {
            (Role::Strip, Some(&strip)) => strip,
            _ => self.at[key],
        }
    }
}

/// What a patch declared of one key, and the node it made.
pub(crate) struct Stored<F: PatchFloat> {
    pub(crate) node: NodeKey,
    pub(crate) declaration: Declaration<Graph<F>>,
    /// The declaration each swap of the node that waits out a re-prepare
    /// replaced, in request order: the one that runs once the swap is refused
    /// when it lands.
    pub(crate) waiting: VecDeque<Declaration<Graph<F>>>,
}

impl<F: PatchFloat> Stored<F> {
    fn new(node: NodeKey, declaration: Declaration<Graph<F>>) -> Self {
        Self {
            node,
            declaration,
            waiting: VecDeque::new(),
        }
    }
}

/// The declarations of the last patch, by app key. Control side only.
pub(crate) struct Kept<K, F: PatchFloat> {
    nodes: BTreeMap<K, Stored<F>>,
    /// The wires the last patch made, by their ends and delay.
    wires: BTreeMap<WireId<K>, KeptWire>,
    /// The sections the last patch evaluated or carried, by their keys.
    sections: BTreeMap<K, KeptSection<K>>,
    /// The queue and strip of each key declared as an instrument; its node is
    /// in `nodes`.
    instruments: BTreeMap<K, Parts>,
    /// The writer each inlet key lends, until it is taken.
    lends: BTreeMap<K, Lend>,
    /// The modulation the last patch declared.
    mods: KeptMods<K>,
    /// The key of each node of `nodes` and of each part of `instruments`: the
    /// reverse of `nodes`, written and removed with it.
    pub(crate) names: crate::session::names::Names<K>,
}

/// Why [`Session::inlet_writer`] or [`Session::event_inlet_writer`] lent no
/// writer.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InletLeaseError<K> {
    /// The key names no inlet node in the graph.
    #[error(transparent)]
    Key(#[from] KeyError<K>),
    /// The graph refused the node over the new ring; the inlet keeps the ring
    /// it had, and the writer before keeps writing into it.
    #[error("{key:?}'s new ring was refused: {refused}")]
    Refused {
        /// The inlet's key.
        key: K,
        /// Why the graph refused it.
        refused: ReplaceRefused,
    },
}

/// The writer of the ring an inlet node reads: the type it is, and the writer
/// until a lease takes it.
struct Lend {
    kind: TypeId,
    writer: Option<Box<dyn Any + Send>>,
}

impl Lend {
    fn of(writer: Box<dyn Any + Send>) -> Self {
        Self {
            kind: (*writer).type_id(),
            writer: Some(writer),
        }
    }
}

impl<K, F: PatchFloat> Kept<K, F> {
    /// Finishes the recording takes that are finished.
    pub(crate) fn close_takes(&mut self) {
        self.mods.close_takes();
    }
}

impl<K: Ord, F: PatchFloat> Kept<K, F> {
    /// The node `key` names at a wire's end: the one place a key becomes a
    /// node, read each time a wire is made, so a key declared again as another
    /// node type names the new one.
    pub(crate) fn at(&self, key: &K, role: Role) -> NodeKey {
        self.get(key, role)
            .expect("a wire's key is declared in the patch")
    }

    /// The node `key` names now, if the last patch declared it: the lookup a
    /// session feed (a clip, a live input) resolves at each compile, so it
    /// follows a key declared again as another node.
    pub(crate) fn get(&self, key: &K, role: Role) -> Option<NodeKey> {
        let stored = self.nodes.get(key)?;
        Some(match (role, self.instruments.get(key)) {
            (Role::Strip, Some(parts)) => parts.strip(),
            _ => stored.node,
        })
    }
}

impl<K, F: PatchFloat> Default for Kept<K, F> {
    fn default() -> Self {
        Self {
            instruments: BTreeMap::new(),
            lends: BTreeMap::new(),
            nodes: BTreeMap::new(),
            wires: BTreeMap::new(),
            sections: BTreeMap::new(),
            mods: KeptMods::default(),
            names: crate::session::names::Names::default(),
        }
    }
}

/// What a declaration does to the node under its key, with what the plan made
/// for it.
enum Fate<B = Made> {
    /// The key is new.
    Add(B),
    /// The node is gone or the config is of another type: a new node.
    Readd(B),
    /// The structure is the same: the differing values are written.
    Values,
    /// Another structure: the node is swapped.
    Swap(B),
}

/// What the plan made for a node that is added, readded or swapped, by what
/// its body is a node of.
enum Made {
    /// The node a value builds (built once, in the plan).
    Node(Built),
    /// The shape of the node over a loaded plugin, whose install is taken at
    /// the commit.
    #[cfg(feature = "plugin")]
    Plugin(Shape),
}

impl<B> Fate<B> {
    /// What `kind` does, with `made` giving the node it adds or swaps in.
    fn of(kind: Kind, made: impl FnOnce() -> B) -> Self {
        match kind {
            Kind::Add => Self::Add(made()),
            Kind::Readd => Self::Readd(made()),
            Kind::Values => Self::Values,
            Kind::Swap => Self::Swap(made()),
        }
    }

    /// Whether the key gets a new node.
    fn is_new(&self) -> bool {
        matches!(self, Self::Add(_) | Self::Readd(_))
    }

    /// Whether the key keeps its node, with its queue and strip.
    fn keeps_node(&self) -> bool {
        matches!(self, Self::Values | Self::Swap(_))
    }

    /// Whether the key's old node goes and a new one comes.
    fn is_readd(&self) -> bool {
        matches!(self, Self::Readd(_))
    }

    /// What the plan made for a node that is added, readded or swapped.
    fn made(&self) -> Option<&B> {
        match self {
            Self::Add(made) | Self::Readd(made) | Self::Swap(made) => Some(made),
            Self::Values => None,
        }
    }

    /// The same fate over what `f` makes of what was made.
    fn map<T>(self, f: impl FnOnce(B) -> T) -> Fate<T> {
        match self {
            Self::Add(made) => Fate::Add(f(made)),
            Self::Readd(made) => Fate::Readd(f(made)),
            Self::Values => Fate::Values,
            Self::Swap(made) => Fate::Swap(f(made)),
        }
    }
}

impl Fate<Made> {
    /// The shape of the node a patch adds or swaps in, as its wires are
    /// checked against it.
    fn shape(&self) -> Option<Shape> {
        self.made().map(|made| match made {
            Made::Node(built) => built.shape,
            #[cfg(feature = "plugin")]
            Made::Plugin(shape) => *shape,
        })
    }

    /// The node built from a value, when the plan built one.
    fn built(&self) -> Option<&Built> {
        match self.made()? {
            Made::Node(built) => Some(built),
            #[cfg(feature = "plugin")]
            Made::Plugin(_) => None,
        }
    }

    /// The fate of a node built from a value.
    fn into_node(self) -> Fate<Built> {
        self.map(|made| match made {
            Made::Node(built) => built,
            #[cfg(feature = "plugin")]
            Made::Plugin(_) => unreachable!("a value-built declaration is planned with its node"),
        })
    }

    /// The fate of a node over a plugin.
    #[cfg(feature = "plugin")]
    fn into_plugin(self) -> Fate<Shape> {
        self.map(|made| match made {
            Made::Plugin(shape) => shape,
            Made::Node(_) => unreachable!("a plugin declaration is planned with its shape"),
        })
    }
}

/// Accepts the end of a wire's take-out: whatever a disconnect refuses, the
/// wire it names is already gone, which is what the take-out wants.
///
/// A port or node a swap dropped is no longer there. A main bus wire whose
/// bus a swap removed, resized or refolded is reported as not wired by the
/// graph itself (`NoMainBus`, `Width`, `MainOutputNarrow`, `MainOutputFold`,
/// `MainOutputWeighted`), and the variants that say so are named in case that
/// changes. A wire that exists passed the checks of its connect (`Itself`,
/// `NotAnInput`), and a disconnect builds no bus edge (`Bus`).
fn settled(result: Result<(), ConnectError>) {
    match result {
        Ok(())
        | Err(
            ConnectError::NoSuchNode(_)
            | ConnectError::NoSuchOutPort(_)
            | ConnectError::NoSuchInPort(_)
            | ConnectError::NoSuchEventOut(_)
            | ConnectError::NoSuchEventIn(_)
            | ConnectError::NoMainBus(_)
            | ConnectError::Width { .. }
            | ConnectError::MainOutputNarrow { .. }
            | ConnectError::MainOutputFold { .. }
            | ConnectError::MainOutputWeighted { .. }
            | ConnectError::Itself(_)
            | ConnectError::NotAnInput(_)
            | ConnectError::Bus(_),
        ) => {}
    }
}

impl<K: fmt::Debug, F: PatchFloat> fmt::Debug for Kept<K, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.nodes.iter().map(|(key, s)| (key, s.node)))
            .finish()
    }
}

/// The assignments of what `new` gives that `old` did not give or gave
/// another value, to the node at `node`, of the node type `owner`.
fn declared_writes<F: PatchFloat>(
    graph: &Graph<F>,
    node: NodeKey,
    owner: TypeId,
    old: &Initials,
    new: &Initials,
    writes: &mut Vec<AnyAssign>,
) {
    writes.extend(
        new.params()
            .iter()
            .filter(|given| !old.params().contains(given))
            .map(|&(addr, raw)| declared_param(node, addr, owner, raw)),
    );
    for &(kind, word) in new.settings() {
        if old.settings().contains(&(kind, word)) {
            continue;
        }
        let of = graph
            .setting_enum(node, kind)
            .expect("a kinded initial names a setting the node holds");
        writes.push(declared_setting(node, kind, word, of));
    }
    // A kind the session does not address has no target to write: its node
    // is left out of the session's values, as at insertion.
    writes.extend(
        new.published_values()
            .iter()
            .filter(|given| !old.published_values().contains(given))
            .filter_map(|initial| declared_published(node, initial)),
    );
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// Makes the graph's declared nodes the ones `patch` declares, under the
    /// app's keys, and the wires between them the ones it declares. A key
    /// declared before and again now keeps its node unless the declaration
    /// says it must change ([`NodeDecl`](crate::NodeDecl) has the rules); a key
    /// no longer declared loses its node, over the fade its last declaration
    /// chose. [`Patched`] reports what happened to the keys that were declared
    /// before.
    ///
    /// A wire the last patch declared and this one does not is disconnected
    /// (faded unless it was declared `unfaded`); a new one is connected; a
    /// kept one changes only in its initial gain. A wire is checked against
    /// the shapes of the nodes as declared, before anything changes.
    ///
    /// A [`Section`](crate::Section) whose deps equal the last patch's, whose
    /// keys converged and whose nodes and wires the graph still holds, is
    /// carried: its body is not run, nothing of it is compared or written, and
    /// the node and wires it made stay. A section whose wires mention a key
    /// outside it that the patch no longer declares, or declares with another
    /// structure or config type, runs.
    ///
    /// An [`InstrumentDecl`](crate::InstrumentDecl), or a
    /// `PluginDecl` (feature `plugin`) declared with `instrument`, also makes
    /// the instrument's event queue and bus strip, which have no app key: they
    /// go with the node, and [`take_keys`](Self::take_keys) lends the keys that
    /// fill the queue.
    ///
    /// A node the session made for itself is not declared: a patch never
    /// removes or changes it. Declaring a wire the graph already holds keeps
    /// that edge once, and a later patch that drops the wire disconnects it. A
    /// node removed with [`Session::remove`] is made again by the next patch
    /// that declares its key, and its wires with it.
    ///
    /// # Errors
    ///
    /// [`PatchError::DuplicateKey`] when a key is declared twice in `patch`,
    /// [`PatchError::DuplicateSection`] when a key names two sections,
    /// [`PatchError::NotFinite`] when a config gives an initial that is NaN or
    /// infinite ([`PatchError::NotFiniteGain`] for a wire's), [`PatchError::UnequalToItself`] for a config whose
    /// [`same_structure`](NodeConfig::same_structure) with itself is false (it
    /// would rebuild on every patch), [`PatchError::Undeclared`] for a wire that names a
    /// key `patch` does not declare (a MIDI route's target or source too),
    /// [`PatchError::NoSuchEnd`] for a wire or a route that names an end of the
    /// session that names no node, [`PatchError::TwoFallbacks`] for a route source
    /// with two fallbacks, and [`PatchError::Wire`] for a wire the declared nodes
    /// cannot make (a route's target without an event input included); nothing changes. The modulation it declares
    /// ([`ModulatorDecl`](crate::ModulatorDecl), [`Modulation`](crate::Modulation),
    /// [`RangeDecl`](crate::RangeDecl), [`AutomateDecl`](crate::AutomateDecl)) is
    /// refused the same way: a key no part declares, a second route, range or
    /// automation on one end, a param the node is not the type of, a route with
    /// no range, and a route that closes a cycle.
    ///
    /// # Panics
    ///
    /// If the calling thread holds the value lock (a `modify` closure calling
    /// `patch`): the changed initials are written under it.
    pub fn patch(
        &mut self,
        patch: impl IntoPatch<K, Graph<C::Float>>,
    ) -> Result<Patched<K>, PatchError<K>> {
        let Decided {
            nodes,
            wires: declared,
            carried,
            carried_nodes,
            carried_wires,
            evaluated,
            mods,
            routes,
            ..
        } = decide(
            &self.graph,
            &self.declared,
            &self.session_nodes(),
            Declarations::of(patch),
        )?;
        let mut seen = BTreeSet::new();
        let again = nodes
            .iter()
            .map(|(key, ..)| key)
            .chain(&carried_nodes)
            .find(|key| !seen.insert((*key).clone()));
        if let Some(key) = again {
            return Err(PatchError::DuplicateKey(key.clone()));
        }
        // A modulator is keyed in the one index the nodes are, and a session has
        // one modulation declarer.
        if let Some(m) = mods.modulators.iter().find(|m| seen.contains(&m.key)) {
            return Err(PatchError::DuplicateKey(m.key.clone()));
        }
        // A plugin's initials are `Normalized`: finite by their type.
        let finite = |declaration: &Declaration<Graph<C::Float>>| {
            declaration.body.node().is_none_or(|config| {
                config
                    .initials()
                    .params()
                    .iter()
                    .all(|(_, raw)| raw.is_finite())
            })
        };
        if let Some((key, ..)) = nodes.iter().find(|(_, d, _)| !finite(d)) {
            return Err(PatchError::NotFinite(key.clone()));
        }
        let reflexive = |declaration: &Declaration<Graph<C::Float>>| {
            declaration
                .body
                .node()
                .is_none_or(|config| config.same_structure(config))
        };
        if let Some((key, ..)) = nodes.iter().find(|(_, d, _)| !reflexive(d)) {
            return Err(PatchError::UnequalToItself(key.clone()));
        }
        // A key that keeps its node declares its handle again, which takes nothing.
        #[cfg(any(feature = "capture", feature = "plugin"))]
        let taken = || nodes.iter().filter(|(.., kind)| *kind != Kind::Values);
        #[cfg(feature = "capture")]
        {
            let captures = || {
                taken().filter_map(|(key, declaration, _)| {
                    let config = declaration.body.node()?;
                    let capture = config.as_any().downcast_ref::<Handle<C::Float>>()?;
                    Some((key, capture))
                })
            };
            check_single_use(captures())?;
            let graph = self.graph.prepared().sample_rate();
            if let Some((key, _)) = captures().find(|(_, capture)| capture.rate() != graph) {
                return Err(PatchError::CaptureRate(key.clone()));
            }
            let max_block = self.graph.prepared().max_block();
            let refused =
                captures().find_map(|(key, capture)| match capture.check_depth(max_block) {
                    Ok(()) => None,
                    Err(crate::InletError::RingTooShort { need, have }) => {
                        let key = key.clone();
                        Some(PatchError::CaptureRing { key, need, have })
                    }
                    Err(crate::InletError::RateMismatch { .. }) => {
                        Some(PatchError::CaptureRate(key.clone()))
                    }
                });
            if let Some(error) = refused {
                return Err(error);
            }
        }
        #[cfg(feature = "plugin")]
        check_single_use(
            taken().filter_map(|(key, declaration, _)| {
                Some((key, &declaration.body.plugin()?.loaded))
            }),
        )?;
        #[cfg(feature = "plugin")]
        self.check_plugins(&nodes, &mods)?;
        let mut wires = Self::declared_wires(&declared, &seen)?;
        // A carried wire is kept as it was made: a carried section converged,
        // so none of its wires was left dormant out of the kept ones.
        for id in carried_wires {
            let kept = self.declared.wires[&id];
            wires.entry(id).or_insert(kept);
        }
        let host = self.host_values();
        let mut kept = std::mem::take(&mut self.declared);
        let planned = self.plan(&kept, nodes, &carried_nodes, &host);
        let derived = self.mods.state.derived_nodes();
        // The nodes the session ends of this patch's wires and the kept ones
        // name now: what the patch resolves them to from here on, whatever
        // handle drops meanwhile.
        let now = self.session_nodes();
        // A kept wire's end that no wire of this patch names resolves to its
        // node while its peer is away, so the wire is taken out with the edge
        // it left; a wire this patch makes to an away peer is refused.
        let mut pinned: BTreeMap<SessionEnd, NodeKey> = wires
            .keys()
            .flat_map(|id| id.ends.session_ends())
            .chain(routes.session_ends())
            .filter_map(|end| Some((end.clone(), now.node(end)?)))
            .collect();
        let named: BTreeSet<SessionEnd> = wires
            .keys()
            .flat_map(|id| id.ends.session_ends())
            .chain(routes.session_ends())
            .cloned()
            .collect();
        pinned.extend(kept.held_pins(&now, &named));
        let session = SessionNodes::new(self.transport.click, &self.midi, &pinned);
        let checked = check_mods(&planned, &kept, &wires, &mods).and_then(|resolved| {
            check(
                &self.graph,
                &planned,
                &session,
                &wires,
                &kept,
                &mods,
                &routes,
                &derived,
            )
            .map(|cuts| (resolved, cuts))
        });
        let (resolved, cuts) = match checked {
            Ok(checked) => checked,
            Err(refused) => {
                self.declared = kept;
                return Err(refused);
            }
        };
        let mut patched = Patched {
            rebuilt: Vec::new(),
            unconverged: Vec::new(),
            removed: Vec::new(),
            readded: Vec::new(),
            dormant: Vec::new(),
        };
        self.unwire(&kept, &wires, &pinned, &planned.strips);
        // What would close a cycle beside the new wiring goes at once, not
        // over a fade.
        self.graph.cut_edges(&cuts.edges);
        for &(from, to) in &cuts.buses {
            self.graph.remove_bus_edge(from, to, true);
        }
        let gone: Vec<K> = kept
            .nodes
            .keys()
            .filter(|key| !seen.contains(key))
            .cloned()
            .collect();
        drop(seen);
        for key in gone {
            let Some(stored) = kept.nodes.remove(&key) else {
                continue;
            };
            if let Some(parts) = kept.instruments.remove(&key) {
                self.take_out_parts(&parts, stored.declaration.fading);
            }
            kept.lends.remove(&key);
            if self.take_out(&stored) {
                patched.removed.push(key);
            }
        }
        let mut writes = Vec::new();
        let mut fresh = BTreeSet::new();
        for planned in planned.nodes {
            if planned.plan.is_new() {
                fresh.insert(planned.key.clone());
            }
            self.declare(&mut kept, planned, &mut patched, &mut writes);
        }
        let old = std::mem::take(&mut kept.wires);
        kept.wires = self.wire(
            &kept,
            old,
            wires,
            &pinned,
            &fresh,
            &mut patched,
            &mut writes,
        );
        kept.keep_sections(&carried, evaluated, &patched);
        if let Some(modulation) = kept.keep_mods(mods, &resolved, &self.mods.table, &|| {
            self.mods.minted.mint().get()
        }) {
            self.mods.patched = modulation;
        }
        kept.names.sync(
            kept.nodes
                .iter()
                .map(|(key, stored)| (stored.node, key))
                .chain(
                    kept.instruments
                        .iter()
                        .flat_map(|(key, parts)| parts.nodes().map(move |node| (node, key))),
                ),
        );
        self.declared = kept;
        // The session's feeds and route rules are keyed too: each key resolves to
        // the node it names now.
        self.midi.follow_declared(
            |key| self.declared.get(key, Role::Node),
            |end| pinned.get(end).copied(),
            routes,
            &mut self.graph,
        );
        // One call, one gesture: every changed initial lands in one batch.
        self.values
            .set(writes)
            .expect("an initial of a config's own node is addressed, finite and not refused");
        Ok(patched)
    }

    /// The wires `patch` declares by their ends, each once.
    fn declared_wires(
        declarations: &[WireDecl<K>],
        declared: &BTreeSet<K>,
    ) -> Result<BTreeMap<WireId<K>, KeptWire>, PatchError<K>> {
        let mut wires = BTreeMap::new();
        for wire in declarations {
            if let Some(key) = wire.ends.keys().find(|k| !declared.contains(k)) {
                return Err(PatchError::Undeclared(key.clone()));
            }
            if wire.initial.is_some_and(|gain| !gain.get().is_finite()) {
                return Err(PatchError::NotFiniteGain(wire.ends.clone()));
            }
            wires.insert(wire.id(), KeptWire::of(wire));
        }
        Ok(wires)
    }

    /// What each declaration does, with its node built once when it makes a
    /// new one; a carried key names the node it had.
    fn plan(
        &self,
        kept: &Kept<K, C::Float>,
        nodes: Vec<(K, Declaration<Graph<C::Float>>, Kind)>,
        carried: &[K],
        host: &HostValues,
    ) -> Planned<K, C::Float> {
        let rate = self.graph.prepared().sample_rate();
        let mut planned = Planned {
            nodes: Vec::with_capacity(nodes.len()),
            shapes: Shapes::new(),
            at: BTreeMap::new(),
            strips: BTreeMap::new(),
        };
        for key in carried {
            planned.at.insert(key.clone(), kept.nodes[key].node);
            if let Some(parts) = kept.instruments.get(key) {
                planned.strips.insert(key.clone(), parts.strip());
            }
        }
        for (key, declaration, kind) in nodes {
            let plan = Self::plan_of(kind, &declaration, host, rate);
            let id = if plan.is_new() {
                NodeKey::fresh()
            } else {
                kept.nodes[&key].node
            };
            if let Some(shape) = plan.shape() {
                planned.shapes.insert(id, shape);
            }
            // A played key gets a queue and strip with a new node, or beside a
            // node it keeps that has none; a kept node keeps the ones it has
            // while it is played, and a key that is no longer played loses them.
            let kept_parts = plan
                .keeps_node()
                .then(|| kept.instruments.get(&key))
                .flatten();
            let new_parts = declaration
                .played
                .filter(|_| plan.is_new() || (plan.keeps_node() && kept_parts.is_none()))
                .map(|gain| NewParts::new::<C::Float>(gain, rate));
            let strip = new_parts.as_ref().map(NewParts::strip).or_else(|| {
                kept_parts
                    .filter(|_| declaration.played.is_some())
                    .map(Parts::strip)
            });
            if let Some(parts) = &new_parts {
                planned.shapes.insert(parts.strip(), parts.shape());
            }
            if let Some(strip) = strip {
                planned.strips.insert(key.clone(), strip);
            }
            planned.at.insert(key.clone(), id);
            planned.nodes.push(PlannedNode {
                key,
                declaration,
                plan,
                id,
                parts: new_parts,
            });
        }
        planned
    }

    /// What `declaration` does to its key's node: a value's node is built
    /// here, and a plugin's is not (its install is taken at the commit).
    fn plan_of(
        kind: Kind,
        declaration: &Declaration<Graph<C::Float>>,
        host: &HostValues,
        rate: SampleRate,
    ) -> Fate {
        match &declaration.body {
            Body::Node(new) => Fate::of(kind, || Made::Node(new.build(host, rate))),
            #[cfg(feature = "plugin")]
            Body::Plugin(held) => Fate::of(kind, || Made::Plugin(held.held().shape())),
        }
    }

    /// Disconnects the wires the last patch made and this one does not.
    fn unwire(
        &mut self,
        kept: &Kept<K, C::Float>,
        wires: &BTreeMap<WireId<K>, KeptWire>,
        pinned: &BTreeMap<SessionEnd, NodeKey>,
        strips: &BTreeMap<K, NodeKey>,
    ) {
        for (id, old) in &kept.wires {
            if wires.contains_key(id) {
                // A key played for the first time: the wires that leave it leave
                // from its strip now, so the edge from its node goes.
                let played_now = id.ends.strip_source().is_some_and(|key| {
                    strips.contains_key(key) && !kept.instruments.contains_key(key)
                });
                if played_now
                    && let Some(resolved) = kept.resolve(
                        id,
                        &SessionNodes::new(self.transport.click, &self.midi, pinned),
                    )
                {
                    settled(resolved.disconnect(&mut self.graph, old.unfaded));
                }
                continue;
            }
            // A node that is not kept took its wires with it, and a wire the
            // graph no longer has (its node was removed by hand) has nothing
            // to take out.
            if let Some(resolved) = kept.resolve(
                id,
                &SessionNodes::new(self.transport.click, &self.midi, pinned),
            ) {
                settled(resolved.disconnect(&mut self.graph, old.unfaded));
            }
        }
    }

    /// Makes the wires of this patch, and the lanes and initials they declare,
    /// and returns what the patch now holds of them.
    fn wire(
        &mut self,
        kept: &Kept<K, C::Float>,
        old: BTreeMap<WireId<K>, KeptWire>,
        wires: BTreeMap<WireId<K>, KeptWire>,
        pinned: &BTreeMap<SessionEnd, NodeKey>,
        fresh: &BTreeSet<K>,
        patched: &mut Patched<K>,
        writes: &mut Vec<AnyAssign>,
    ) -> BTreeMap<WireId<K>, KeptWire> {
        let mut made = BTreeMap::new();
        for (id, options) in wires {
            // The plan checked every end of the wire against `pinned`, which
            // the resolution here reads too.
            let Some(resolved) = kept.resolve(
                &id,
                &SessionNodes::new(self.transport.click, &self.midi, pinned),
            ) else {
                continue;
            };
            if let Err(cause) = resolved.check(&self.graph, None) {
                patched.dormant.push((id.ends, cause));
                continue;
            }
            let touches_fresh = id.keys().any(|key| fresh.contains(key));
            match old.get(&id) {
                Some(before) if !touches_fresh && resolved.held(&self.graph) => {
                    self.regain(resolved, before.initial, options.initial, writes);
                }
                _ => {
                    let connected =
                        resolved.connect(&mut self.graph, options.unfaded, options.initial);
                    if let Err(cause) = connected {
                        patched.dormant.push((id.ends, cause));
                        continue;
                    }
                }
            }
            made.insert(id, options);
        }
        made
    }

    /// Moves the gain lanes of a kept wire from the initial it was declared
    /// with to the one it is declared with now.
    fn regain(
        &mut self,
        wire: Resolved,
        before: Option<Gain>,
        now: Option<Gain>,
        writes: &mut Vec<AnyAssign>,
    ) {
        if before == now {
            return;
        }
        for edge in wire.edges(&self.graph, None) {
            match (before, now) {
                (None, Some(gain)) => {
                    self.graph
                        .declare_edge_gain(edge, gain)
                        .expect("a declared initial gain is finite");
                }
                (Some(_), None) => {
                    edge.clear_gain(&mut self.graph);
                }
                (Some(_), Some(gain)) => {
                    if let Ok(target) = self.graph.gain_target(edge.source(), edge.sink()) {
                        writes.push(target.to(gain).erase());
                    }
                }
                (None, None) => {}
            }
        }
    }

    /// Makes `key`'s node match its declaration.
    fn declare(
        &mut self,
        kept: &mut Kept<K, C::Float>,
        planned: PlannedNode<K, C::Float>,
        patched: &mut Patched<K>,
        writes: &mut Vec<AnyAssign>,
    ) {
        let PlannedNode {
            key,
            declaration,
            plan,
            id,
            parts,
        } = planned;
        match &declaration.body {
            Body::Node(_) => {
                let planned = PlannedNode {
                    key,
                    declaration,
                    plan: plan.into_node(),
                    id,
                    parts,
                };
                self.declare_node(kept, planned, patched, writes);
            }
            #[cfg(feature = "plugin")]
            Body::Plugin(_) => {
                let planned = PlannedNode {
                    key,
                    declaration,
                    plan: plan.into_plugin(),
                    id,
                    parts,
                };
                self.declare_plugin(kept, planned, patched, writes);
            }
        }
    }

    /// Makes `key`'s node, built from a value, match its declaration.
    fn declare_node(
        &mut self,
        kept: &mut Kept<K, C::Float>,
        planned: PlannedNode<K, C::Float, Fate<Built>>,
        patched: &mut Patched<K>,
        writes: &mut Vec<AnyAssign>,
    ) {
        let PlannedNode {
            key,
            declaration,
            plan: fate,
            id,
            parts,
        } = planned;
        let new = declaration
            .body
            .node()
            .expect("a node is declared by a value-built declaration");
        match fate {
            Fate::Add(mut built) => {
                let main = built.main;
                if let Some(writer) = built.lend.take() {
                    kept.lends.insert(key.clone(), Lend::of(writer));
                }
                new.add(&mut self.graph, id, built);
                self.hold(new, id);
                if let (Some(parts), Some(main)) = (parts, main) {
                    self.add_parts(kept, key.clone(), id, main, parts);
                }
                kept.nodes.insert(key, Stored::new(id, declaration));
            }
            Fate::Readd(mut built) => {
                // Taking out a node that is gone finds nothing.
                if let Some(old) = kept.nodes.get(&key) {
                    if let Some(parts) = kept.instruments.remove(&key) {
                        self.take_out_parts(&parts, old.declaration.fading);
                    }
                    self.take_out(old);
                }
                kept.lends.remove(&key);
                if let Some(writer) = built.lend.take() {
                    kept.lends.insert(key.clone(), Lend::of(writer));
                }
                let main = built.main;
                new.add(&mut self.graph, id, built);
                self.hold(new, id);
                if let (Some(parts), Some(main)) = (parts, main) {
                    self.add_parts(kept, key.clone(), id, main, parts);
                }
                patched.readded.push(key.clone());
                kept.nodes.insert(key, Stored::new(id, declaration));
            }
            Fate::Swap(mut built) => {
                let old = kept.nodes.get_mut(&key).expect("a swap has its old node");
                let main = built.main;
                let writer = built.lend.take();
                // A replace seeds each param from the outgoing node only where
                // both declared one initial (`ValueTable::address`), and each
                // slot but those this patch redeclares.
                let redeclared = Redeclared::between(
                    old.node,
                    &old.declaration
                        .body
                        .node()
                        .expect("a swapped value-built node is declared by a value")
                        .initials(),
                    &new.initials(),
                );
                match new.replace(
                    &mut self.graph,
                    built,
                    old.node,
                    declaration.fading,
                    &redeclared,
                ) {
                    Ok(()) => {
                        let (node, was) = (old.node, old.declaration.played);
                        self.hold(new, node);
                        self.keep_parts(kept, &key, node, main, parts, was, &declaration, writes);
                        if let Some(writer) = writer {
                            kept.lends.insert(key.clone(), Lend::of(writer));
                        }
                        let waits = self.graph.is_parked(node);
                        kept.swapped(&key, declaration, waits);
                        patched.rebuilt.push(key);
                    }
                    Err(refused) => patched.unconverged.push((key, refused)),
                }
            }
            Fate::Values => {
                let old = kept.nodes.get_mut(&key).expect("a kept key has its node");
                let old_node = old
                    .declaration
                    .body
                    .node()
                    .expect("a kept value-built node is declared by a value");
                declared_writes(
                    &self.graph,
                    old.node,
                    new.node_type(),
                    &old_node.initials(),
                    &new.initials(),
                    writes,
                );
                let (node, was) = (old.node, old.declaration.played);
                self.keep_parts(kept, &key, node, None, parts, was, &declaration, writes);
                kept.nodes
                    .get_mut(&key)
                    .expect("a kept key has its node")
                    .declaration = declaration;
            }
        }
    }

    /// Hands a capture's stream to the session's inputs once its node is placed
    /// as `node`.
    fn hold(&mut self, declared: &dyn Declared<Graph<C::Float>>, node: NodeKey) {
        #[cfg(feature = "capture")]
        if let Some(capture) = declared.as_any().downcast_ref::<Handle<C::Float>>() {
            self.inputs.hold(node, capture);
        }
        #[cfg(not(feature = "capture"))]
        let _ = (declared, node);
    }

    /// Takes the node of `stored` out of the session over the fade its
    /// declaration chose, and whether it was there.
    fn take_out(&mut self, stored: &Stored<C::Float>) -> bool {
        let Ok(removal) = self.remove(stored.node) else {
            return false;
        };
        if stored.declaration.fading == Fading::Cut {
            let _ = removal.unfaded();
        }
        true
    }

    /// The typed key of the node declared under `key` with a config of type
    /// `Cfg`, to set its values and read them.
    ///
    /// # Errors
    ///
    /// [`KeyError`]: `Undeclared`, `OtherKind` (declared with a config of
    /// another type, or as a plugin, whose key is
    /// [`plugin_key`](Self::plugin_key)'s) or `Gone` (its node was removed by
    /// hand).
    pub fn key<Cfg: NodeConfig<C::Float>>(&self, key: &K) -> Result<Key<Cfg::Node>, KeyError<K>> {
        self.declared_node::<Cfg>(key).map(Key::new)
    }

    /// The nodes the session owns, which a patch's wires name by a
    /// [`SessionEnd`].
    pub(crate) fn session_nodes(&self) -> SessionNodes<'_, K> {
        SessionNodes::new(self.transport.click, &self.midi, &UNPINNED)
    }

    /// The node declared under `key`, of whatever kind, and still in the graph.
    pub(crate) fn declared_any(&self, key: &K) -> Result<NodeKey, KeyError<K>> {
        let Some(stored) = self.declared.nodes.get(key) else {
            return Err(KeyError::Undeclared(key.clone()));
        };
        if !self.graph.contains(stored.node) {
            return Err(KeyError::Gone(key.clone()));
        }
        Ok(stored.node)
    }

    /// The node declared under `key` by a config of type `D`.
    pub(crate) fn declared_node<D: 'static>(&self, key: &K) -> Result<NodeKey, KeyError<K>> {
        let Some(stored) = self.declared.nodes.get(key) else {
            return Err(KeyError::Undeclared(key.clone()));
        };
        let of_type = stored
            .declaration
            .body
            .node()
            .is_some_and(|config| config.config_type() == TypeId::of::<D>());
        if !of_type {
            return Err(KeyError::OtherKind(key.clone()));
        }
        self.declared_any(key)
    }

    /// Lends the writer of the audio inlet declared as [`InletDecl`]
    /// under `key`: the producer's end of its ring, which a thread of the
    /// app's own fills with
    /// [`push_interleaved`](TapWriter::push_interleaved). The first call takes
    /// the writer the patch made; every later one opens a new ring into the same
    /// node, wired as it was, and the writer before it answers
    /// [`ReaderGone`](tutti_graph::ReaderGone) once the old ring has left the graph.
    ///
    /// # Errors
    ///
    /// [`InletLeaseError::Key`] for a key that no patch declares as an audio inlet
    /// or whose node is not in the graph, and [`InletLeaseError::Refused`] when the
    /// graph refused the new ring (it is poisoned or re-preparing); the writer
    /// before it keeps its ring.
    pub fn inlet_writer(&mut self, key: &K) -> Result<TapWriter<C::Float>, InletLeaseError<K>> {
        self.lease(key)
    }

    /// Lends the writer of the event inlet declared as
    /// [`EventInletDecl`] under `key`, as
    /// [`inlet_writer`](Self::inlet_writer) lends an audio inlet's: a later call
    /// opens a new ring, and a push through the writer before it answers
    /// [`PushError::Disconnected`](tutti_rt::PushError::Disconnected) once the
    /// old node has left the graph.
    ///
    /// # Errors
    ///
    /// As [`inlet_writer`](Self::inlet_writer).
    pub fn event_inlet_writer(&mut self, key: &K) -> Result<EventInletWriter, InletLeaseError<K>> {
        self.lease(key)
    }

    /// The writer of type `W` of the inlet declared under `key`: the one the
    /// patch made, or one of a new ring in the node's place.
    fn lease<W: Send + 'static>(&mut self, key: &K) -> Result<W, InletLeaseError<K>> {
        let Some(stored) = self.declared.nodes.get(key) else {
            return Err(KeyError::Undeclared(key.clone()).into());
        };
        let Some(lend) = self
            .declared
            .lends
            .get_mut(key)
            .filter(|lend| lend.kind == TypeId::of::<W>())
        else {
            return Err(KeyError::OtherKind(key.clone()).into());
        };
        if !self.graph.contains(stored.node) {
            return Err(KeyError::Gone(key.clone()).into());
        }
        if let Some(writer) = lend.writer.take() {
            return Ok(*writer
                .downcast::<W>()
                .expect("a lend holds the writer type it names"));
        }
        let config = stored
            .declaration
            .body
            .node()
            .expect("an inlet is declared by a value");
        let rate = self.graph.prepared().sample_rate();
        let mut built = config.build(&self.host_values(), rate);
        let writer = built
            .lend
            .take()
            .expect("an inlet's build lends its writer");
        config
            .replace(
                &mut self.graph,
                built,
                stored.node,
                Fading::Declick,
                &Redeclared::default(),
            )
            .map_err(|refused| InletLeaseError::Refused {
                key: key.clone(),
                refused,
            })?;
        Ok(*writer
            .downcast::<W>()
            .expect("a lend holds the writer type it names"))
    }

    /// The values the session holds once for many nodes: what a node reads
    /// through a reader registered as it is built.
    fn host_values(&self) -> HostValues {
        #[cfg(feature = "midi")]
        let host = self.midi.state.host_values().clone();
        #[cfg(not(feature = "midi"))]
        let host = HostValues::new();
        host
    }
}
