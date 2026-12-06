//! What a node says about a fork of its graph (`Editor::fork`): how
//! its unit is made afresh ([`ForkSource`], [`ForkBuild`], [`Forked`]), the
//! probe of a unit that can fail while it renders ([`ForkHealth`]), and the
//! two ways to insert a node ([`ForkByClone`], [`Unforkable`]).
//!
//! The rules are documented on `Editor::fork`.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::NodeKey;
use crate::RenderMode;
use crate::node::{IntoNode, Node, NodeParts};
use crate::{HostValues, Initials, NodeConfig};
use tutti_buffers::Float;

/// Produces a fresh unit for a fork of the graph its node was inserted into:
/// a per-node capability the `Editor` keeps from insert on (see
/// `Editor::fork`).
///
/// Control thread only, and never touches the live unit's audio — which is on
/// the audio thread by the time this is called. (A source may *ask* the live
/// unit something over a control channel it already has: a hosted plugin's
/// source asks the live instance for its saved state.)
pub trait ForkSource<F: Float = f32>: Send {
    /// A fresh unit rendering in `mode` (the fork's prepare's), sharing no
    /// state with the live one: severed from every live input and reset. The
    /// editor prepares it.
    ///
    /// An `Err` fails the whole fork as `ForkError::Source`, naming the key.
    /// A source whose copy is a clone cannot fail; one that has to build its
    /// unit from outside the process — a hosted plugin, loaded afresh and
    /// handed the live instance's state — can, and must say so rather than
    /// fall back to anything that shares the live unit.
    ///
    /// # Errors
    ///
    /// [`ForkCause`] when the copy cannot be built.
    fn fork(&self, mode: RenderMode) -> Result<Forked<F>, ForkCause>;

    /// The control-thread half of a fork (`Editor::fork_gather`): read
    /// what the fork must take from the live node **now**, and say where the
    /// rest of the build may run ([`ForkBuild`]).
    ///
    /// Called on the control thread at the moment of the fork. Whatever the
    /// unit depends on that the host can still change afterwards (a shared
    /// cell's value, a param's value, a plugin's state) is read
    /// here, so a later edit does not reach the fork however long the build
    /// waits.
    ///
    /// The default builds the whole unit here with [`fork`](Self::fork) and
    /// returns it [`pinned`](ForkBuild::pinned): built and prepared on this
    /// thread, as before the split. A source overrides it to move work off
    /// the control thread: [`ForkBuild::ready`] for a unit cheap to build
    /// here and free to prepare anywhere (a clone), [`ForkBuild::deferred`]
    /// for a slow build that may run on any thread (a `plugin-server`
    /// launch).
    ///
    /// An `Err` fails the fork as `ForkError::Source`, naming the key.
    ///
    /// # Errors
    ///
    /// [`ForkCause`] when the build cannot start; the default returns what
    /// [`fork`](Self::fork) does.
    fn gather(&self, mode: RenderMode) -> Result<ForkBuild<F>, ForkCause> {
        self.fork(mode).map(ForkBuild::pinned)
    }
}

/// What a [`ForkSource::gather`] hands the editor: the forked unit, or how to
/// build it, and **on which thread** the rest of the work may run. The
/// source's declaration; see `Editor::fork_gather`.
pub struct ForkBuild<F: Float = f32>(ForkDeclared<F>);

/// What a [`ForkBuild`] declared, taken apart by [`ForkBuild::fold`].
enum ForkDeclared<F: Float> {
    /// Built and prepared on the gathering thread ([`ForkBuild::pinned`]).
    Pinned(Forked<F>),
    /// Built, not prepared ([`ForkBuild::ready`]).
    Ready(Forked<F>),
    /// Not built ([`ForkBuild::deferred`]).
    Deferred(Box<dyn FnOnce() -> Result<Forked<F>, ForkCause> + Send>),
}

impl<F: Float> ForkBuild<F> {
    /// A unit built on the gathering thread whose `prepare` must run there
    /// too: `Editor::fork_gather` prepares it before it returns, and
    /// `PendingFork::build` places it as it is. For a unit confined to one
    /// thread (an in-process VST2 plugin, whose construction, rate change and
    /// close are the main thread's). Drop the fork that holds it on that
    /// thread as well. If it is dropped on another thread while that thread
    /// unwinds a panic (a deferred build, a render that panics on a worker),
    /// it is leaked rather than torn down there.
    pub fn pinned(forked: Forked<F>) -> Self {
        Self(ForkDeclared::Pinned(forked))
    }

    /// A unit built on the gathering thread (a template's clone, a
    /// `ParamNode` at the values its cells hold) that the build prepares on
    /// whichever thread runs it.
    pub fn ready(forked: Forked<F>) -> Self {
        Self(ForkDeclared::Ready(forked))
    }

    /// A unit `PendingFork::build` makes by calling `build`, on whichever
    /// thread runs it: the source has captured in `build` everything it must
    /// read of the live node, and `build` reads nothing live. For a slow
    /// build (a hosted plugin's `plugin-server` launch and state load). An
    /// `Err` fails the build as `ForkError::Source`, naming the key.
    pub fn deferred(build: impl FnOnce() -> Result<Forked<F>, ForkCause> + Send + 'static) -> Self {
        Self(ForkDeclared::Deferred(Box::new(build)))
    }

    /// What the source declared, staged by the arm that matches it: `pinned`
    /// for [`pinned`](Self::pinned), `ready` for [`ready`](Self::ready) and
    /// `deferred` for [`deferred`](Self::deferred), which gets the build.
    pub fn fold<T>(
        self,
        pinned: impl FnOnce(Forked<F>) -> T,
        ready: impl FnOnce(Forked<F>) -> T,
        deferred: impl FnOnce(Box<dyn FnOnce() -> Result<Forked<F>, ForkCause> + Send>) -> T,
    ) -> T {
        match self.0 {
            ForkDeclared::Pinned(forked) => pinned(forked),
            ForkDeclared::Ready(forked) => ready(forked),
            ForkDeclared::Deferred(build) => deferred(build),
        }
    }
}

impl<F: Float> fmt::Debug for ForkBuild<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            ForkDeclared::Pinned(_) => "ForkBuild::Pinned",
            ForkDeclared::Ready(_) => "ForkBuild::Ready",
            ForkDeclared::Deferred(_) => "ForkBuild::Deferred",
        })
    }
}

/// What a [`ForkSource`] produces: the unit, and — for a unit that can fail
/// *while it renders* — a probe the forked editor keeps
/// (`Editor::fork_health`).
pub struct Forked<F: Float = f32> {
    /// The fresh unit. The editor prepares it.
    pub node: Box<dyn Node<F>>,
    /// Whether the unit has failed since it was forked. `None` for a unit
    /// that cannot fail at run time (anything in this process).
    pub health: Option<Arc<dyn ForkHealth>>,
}

impl<F: Float> fmt::Debug for Forked<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Forked").finish_non_exhaustive()
    }
}

impl<F: Float> Forked<F> {
    /// A unit with no health probe.
    #[must_use]
    pub fn new(node: Box<dyn Node<F>>) -> Self {
        Self { node, health: None }
    }

    /// Attaches `health`.
    #[must_use]
    pub fn health(mut self, health: Arc<dyn ForkHealth>) -> Self {
        self.health = Some(health);
        self
    }
}

/// Whether a forked unit has failed while rendering — its external process
/// died, or stopped answering — so that the fork's output from then on is
/// silence rather than what the graph describes. Read on the control thread
/// (after, or between, rendered spans), never from the audio path.
///
/// A unit whose process fails cannot say so through `Node::process` (it has
/// no error channel), and silence is a valid output: without a probe, a
/// render through a dead plugin finishes "successfully" and writes a silent
/// file.
pub trait ForkHealth: Send + Sync {
    /// `None` while healthy; the first failure otherwise. Latched: once
    /// faulted, a unit stays faulted.
    fn fault(&self) -> Option<(ForkFaultKind, ForkCause)>;
}

/// How a forked unit failed while rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ForkFaultKind {
    /// Its process died.
    Crashed,
    /// It stopped answering within its budget; it renders silence from then
    /// on rather than wait again.
    TimedOut,
    /// It could not produce what it describes (a disk voice that could not
    /// read its file); it renders silence from then on. The cause says why.
    Failed,
}

/// A forked unit failed while rendering (`Editor::fork_health`): the
/// render's output past that point is not what the graph describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkFault {
    /// The node.
    pub key: NodeKey,
    /// How it failed.
    pub kind: ForkFaultKind,
    /// The unit's own account.
    pub cause: ForkCause,
}

impl fmt::Display for ForkFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let how = match self.kind {
            ForkFaultKind::Crashed => "crashed",
            ForkFaultKind::TimedOut => "timed out",
            ForkFaultKind::Failed => "failed",
        };
        write!(f, "forked node {:?} {how}: {}", self.key, self.cause)
    }
}

impl Error for ForkFault {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.get())
    }
}

/// Why a [`ForkSource`] could not produce its unit: the source's own error,
/// kept whole so a caller can downcast it
/// ([`downcast_ref`](Self::downcast_ref)).
///
/// Shared (`Arc`) so that `ForkError` stays `Clone`. Two causes are equal
/// only when they are the **same** error value (`Arc::ptr_eq`): an error type
/// need not be comparable, and comparing messages would call two different
/// failures that happen to print alike the same one.
#[derive(Clone)]
pub struct ForkCause(Arc<dyn Error + Send + Sync + 'static>);

impl ForkCause {
    /// Wraps a source's error.
    pub fn new(error: impl Error + Send + Sync + 'static) -> Self {
        Self(Arc::new(error))
    }

    /// Wraps an error already shared, as a hosted plugin's fault latch hands
    /// one over.
    pub fn from_arc(error: Arc<dyn Error + Send + Sync + 'static>) -> Self {
        Self(error)
    }

    /// The error, as the source reported it.
    pub fn get(&self) -> &(dyn Error + Send + Sync + 'static) {
        &*self.0
    }

    /// The error as `T`, if that is what the source reported.
    pub fn downcast_ref<T: Error + 'static>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }
}

impl PartialEq for ForkCause {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ForkCause {}

impl fmt::Debug for ForkCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for ForkCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.0, f)
    }
}

/// A [`Node`] inserted **forkably, by clone**: its [`IntoNode`] hands
/// the editor a [`ForkSource`] that clones the node as it was inserted, then
/// [`reset`](Node::reset)s it.
///
/// For a node whose `Clone` shares nothing with the original — no `Arc` cell,
/// no channel end, no handle onto live state — so a clone *is* a fork. The
/// wrapper is the caller's promise of that: a `Clone` bound alone says
/// nothing about sharing, so no node is forkable by clone unless inserted
/// this way (a bare [`Node`] is not an [`IntoNode`] at all; see
/// [`Unforkable`] for the other answer). A generator that reads only its
/// block's [`Env`](crate::Env) (a click, an LFO) needs nothing more
/// offline: the fork's renderer hands it the render's transport.
///
/// ```
/// use tutti_buffers::MaxBlock;
/// use tutti_graph_node::{ForkByClone, Prepare};
/// use tutti_graph::{Editor, ForkTarget};
/// # use tutti_graph_node::{Cx, Io, Node, Shape, Status};
/// # use tutti_units::{SampleRate, Samples};
/// # use tutti_buffers::ChannelLayout;
/// # use tutti_graph_node::NodeKey;
/// # #[derive(Clone)]
/// # struct Silence;
/// # impl Node for Silence {
/// #     fn shape(&self) -> Shape { Shape::source_unassigned(ChannelLayout::MONO) }
/// #     fn prepare(&mut self, _: &Prepare) {}
/// #     fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status { Status::Modified }
/// #     fn reset(&mut self) {}
/// # }
/// let prepare = Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(256)));
/// let (mut editor, _exec) = Editor::new(prepare);
/// editor.insert(NodeKey(1), "silence", ForkByClone(Silence));
/// editor
///     .declare_main_output(
///         tutti_buffers::ChannelSet::default_for(ChannelLayout::MONO),
///         editor.spec().main_output_id.next(),
///     )
///     .expect("a new id declares anything");
/// editor
///     .wire_outputs([Some(tutti_graph::PortSource::Node(tutti_graph::OutputPort::new(NodeKey(1), 0)))])
///     .expect("the node exists");
/// assert!(editor.fork(ForkTarget::Node(NodeKey(1)), prepare).is_ok());
/// ```
#[derive(Clone, Debug)]
pub struct ForkByClone<N>(pub N);

/// [`ForkByClone`]'s source: the node as inserted, never processed.
struct CloneFork<N>(N);

impl<F: Float, N: Node<F> + Clone + Send + 'static> ForkSource<F> for CloneFork<N> {
    fn fork(&self, _mode: RenderMode) -> Result<Forked<F>, ForkCause> {
        let mut node = self.0.clone();
        node.reset();
        Ok(Forked::new(Box::new(node)))
    }

    /// The clone is taken here and prepared in the build, on any thread: a
    /// node inserted `ForkByClone` promises its clone shares nothing the
    /// build could race. What the clone holds is the node *as inserted*; a
    /// `Param` cell in it is the live one's (a `Clone` of a `Param` shares
    /// it), so a value set on that cell later reaches the fork, as it did
    /// before the fork was split. A node whose controls must be frozen at
    /// the fork is a `ParamNode` ([`ParamFork`](crate::ParamFork) reads the
    /// cells here and detaches its own) or brings its own source.
    fn gather(&self, mode: RenderMode) -> Result<ForkBuild<F>, ForkCause> {
        self.fork(mode).map(ForkBuild::ready)
    }
}

impl<F: Float, N: Node<F> + Clone + Send + 'static> IntoNode<F> for ForkByClone<N> {
    type Controls = ();

    fn into_node(self) -> (Box<dyn Node<F>>, ()) {
        (Box::new(self.0), ())
    }

    fn kind() -> &'static str {
        std::any::type_name::<N>()
    }

    fn into_parts(self) -> NodeParts<(), F> {
        let fork = CloneFork(self.0.clone());
        NodeParts::new(Box::new(self.0), (), Some(Box::new(fork)), None)
    }
}

/// A plain node is its own config: `build` clones it, [`same_structure`](NodeConfig::same_structure)
/// is `==`, and it gives no initial values.
///
/// The comparison is between the kept declaration and the new one, never the
/// running node, which a declaration never is. A node whose `PartialEq` is not
/// reflexive (a NaN field) is rebuilt by every patch that declares it; a
/// session refuses a declaration that is not equal to itself. A node that needs
/// a float in its structure writes a config, whose initials are checked.
impl<F: Float, N: Node<F> + Clone + PartialEq + Send + 'static> NodeConfig<F> for ForkByClone<N> {
    type Node = Self;

    fn build(&self, _: &HostValues) -> Self {
        self.clone()
    }

    fn same_structure(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    fn initials(&self) -> Initials {
        Initials::default()
    }
}

/// A [`Node`] inserted **refusing every fork**: its [`IntoNode`] hands
/// the editor no [`ForkSource`], so a fork that needs it is
/// `ForkError::NotForkable` naming its key, never a copy that shares its
/// state.
///
/// The explicit spelling of "this node cannot be forked" — a node on a live
/// device ring, a unit too large to keep a second copy of, a test node that
/// never forks — because a bare [`Node`] has no `IntoNode` of its own and
/// cannot be inserted without saying ([`IntoNode`]'s docs). The other
/// answer is [`ForkByClone`]. Also takes an already boxed `Box<dyn Node>`.
///
/// ```
/// use tutti_buffers::MaxBlock;
/// use tutti_graph_node::{Prepare, Unforkable};
/// use tutti_graph::{Editor, ForkError, ForkTarget};
/// # use tutti_graph_node::{Cx, Io, Node, Shape, Status};
/// # use tutti_units::{SampleRate, Samples};
/// # use tutti_buffers::ChannelLayout;
/// # use tutti_graph_node::NodeKey;
/// # struct Silence;
/// # impl Node for Silence {
/// #     fn shape(&self) -> Shape { Shape::source_unassigned(ChannelLayout::MONO) }
/// #     fn prepare(&mut self, _: &Prepare) {}
/// #     fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status { Status::Modified }
/// #     fn reset(&mut self) {}
/// # }
/// let prepare = Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(256)));
/// let (mut editor, _exec) = Editor::new(prepare);
/// editor.insert(NodeKey(1), "silence", Unforkable(Silence));
/// editor
///     .declare_main_output(
///         tutti_buffers::ChannelSet::default_for(ChannelLayout::MONO),
///         editor.spec().main_output_id.next(),
///     )
///     .expect("a new id declares anything");
/// editor
///     .wire_outputs([Some(tutti_graph::PortSource::Node(tutti_graph::OutputPort::new(NodeKey(1), 0)))])
///     .expect("the node exists");
/// assert_eq!(
///     editor.fork(ForkTarget::MainOutput, prepare).err(),
///     Some(ForkError::NotForkable { key: NodeKey(1) }),
/// );
/// ```
#[derive(Clone, Debug)]
pub struct Unforkable<N>(pub N);

impl<F: Float, N: Node<F>> IntoNode<F> for Unforkable<N> {
    type Controls = ();

    fn kind() -> &'static str {
        std::any::type_name::<N>()
    }

    fn into_parts(self) -> NodeParts<(), F> {
        NodeParts::new(Box::new(self.0), (), None, None)
    }
}

impl IntoNode for Unforkable<Box<dyn Node>> {
    type Controls = ();

    fn kind() -> &'static str {
        std::any::type_name::<Box<dyn Node>>()
    }

    fn into_parts(self) -> NodeParts<()> {
        NodeParts::new(self.0, (), None, None)
    }
}
