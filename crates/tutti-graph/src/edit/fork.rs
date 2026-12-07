//! [`Editor::fork`]: the engine half of a fork. A copy of the graph, or of the
//! part of it that feeds one node, is gathered on the control thread into a
//! [`PendingFork`] and built on any thread; the rules are documented on
//! [`Editor::fork`]. The node-facing half (sources, builds, probes) is
//! `node::fork`.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use tutti_buffers::Float;
use tutti_units::{Gain, SampleRate};

use crate::CompileError;
use crate::edit::editor::{CommitError, Editor};
use crate::exec::Executor;
use crate::model::spec::{EventInputPort, GraphSpec};
use crate::model::values::GraphValues;
use crate::{Edge, EdgeId, FeedbackFrom, InputPort, OutputPort, PortSource, Topology};
use tutti_graph_node::{ForkCause, ForkFault, Forked, Node, NodeKey, NodeParts, Prepare, Wake};

/// A pinned unit ([`ForkBuild::pinned`](tutti_graph_node::ForkBuild::pinned)) as the fork holds it from the gather
/// on: the unit, delegated to, and the thread that gathered it.
///
/// **Leaked, not dropped, when it is dropped off its thread while that
/// thread unwinds a panic**: a deferred build, a unit's `prepare`, a hook's edit or
/// a render that panics on a worker unwinds through whatever holds the fork,
/// and dropping a pinned unit there would run its teardown off the thread it
/// is confined to (an in-process VST2 plugin's `effClose`, which debug
/// builds abort on). A guard on the unit itself covers every such panic,
/// wherever the fork is by then, where catching the unwind in
/// [`PendingFork::build`] would cover the build alone (a panic in the render
/// unwinds through the caller's frames, not the build's) and would have to
/// keep every unit outside the caught closure. A panic is already a failed
/// fork; leaking its pinned units is the price of not closing them on the
/// wrong thread. Any other drop is an ordinary one, wherever it happens: the
/// owner's rule is to drop the fork on the gathering thread.
struct PinnedUnit<F: Float> {
    node: Option<Box<dyn Node<F>>>,
    home: std::thread::ThreadId,
}

impl<F: Float> PinnedUnit<F> {
    fn here(node: Box<dyn Node<F>>) -> Self {
        Self {
            node: Some(node),
            home: std::thread::current().id(),
        }
    }

    fn get(&self) -> &dyn Node<F> {
        self.node.as_deref().expect("present until dropped")
    }

    fn get_mut(&mut self) -> &mut dyn Node<F> {
        self.node.as_deref_mut().expect("present until dropped")
    }
}

impl<F: Float> Node<F> for PinnedUnit<F> {
    fn shape(&self) -> tutti_graph_node::Shape {
        self.get().shape()
    }
    fn bind_wake(&mut self, wake: Wake) {
        self.get_mut().bind_wake(wake);
    }
    fn prepare(&mut self, p: &Prepare) {
        self.get_mut().prepare(p);
    }
    fn process(
        &mut self,
        cx: &tutti_graph_node::Cx<'_>,
        io: tutti_graph_node::Io<'_, F>,
    ) -> tutti_graph_node::Status {
        self.get_mut().process(cx, io)
    }
    fn reset(&mut self) {
        self.get_mut().reset();
    }
    fn poll_parked(&mut self) {
        self.get_mut().poll_parked();
    }
    fn param_base(&self, port: usize) -> Option<f64> {
        self.get().param_base(port)
    }
}

impl<F: Float> Drop for PinnedUnit<F> {
    fn drop(&mut self) {
        if std::thread::panicking()
            && std::thread::current().id() != self.home
            && let Some(node) = self.node.take()
        {
            std::mem::forget(node);
        }
    }
}

/// A unit of a [`PendingFork`], at the stage the gather left it.
enum Unit<F: Float> {
    /// Built and prepared on the gathering thread ([`ForkBuild::pinned`](tutti_graph_node::ForkBuild::pinned)),
    /// with the fresh [`Wake`] it was prepared with.
    Prepared(Forked<F>, Wake),
    /// Built, not prepared ([`ForkBuild::ready`](tutti_graph_node::ForkBuild::ready)).
    Built(Forked<F>),
    /// Not built ([`ForkBuild::deferred`](tutti_graph_node::ForkBuild::deferred)).
    Deferred(Box<dyn FnOnce() -> Result<Forked<F>, ForkCause> + Send>),
}

/// A fork gathered on the control thread and not yet built
/// ([`Editor::fork_gather`]): the spec as the live graph held it, and each
/// node's unit or the build that makes it.
///
/// `Send`, and holds nothing of the live graph: build it on a worker
/// ([`build`](Self::build)) while the control thread goes on, and later edits
/// of the live editor do not reach it. Dropping it drops every unit it holds,
/// pinned ones included, so drop it where those belong.
pub struct PendingFork<F: Float = f32> {
    prepare: Prepare,
    event_capacity: usize,
    /// The fork's spec, but for what the inserts write (each node's shape
    /// figures, generations).
    spec: GraphSpec,
    /// The mode and mix each unit starts steady in.
    values: GraphValues,
    units: Vec<(NodeKey, Unit<F>)>,
}

/// What a failed [`PendingFork::build`] had built: every unit (pinned ones
/// included), and the half-built pair if it got that far. It has no use but
/// to be **dropped where its pinned units belong** (for an in-process VST2
/// plugin, the main thread), which is why the build hands it back rather than
/// dropping it on its own thread.
pub struct ForkRemains<F: Float = f32> {
    units: Vec<Forked<F>>,
    graph: Option<Box<(Editor<F>, Executor<F>)>>,
}

impl<F: Float> ForkRemains<F> {
    /// Whether it holds nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.graph.is_none()
    }
}

impl<F: Float> fmt::Debug for ForkRemains<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForkRemains")
            .field("units", &self.units.len())
            .field("graph", &self.graph.is_some())
            .finish()
    }
}

impl<F: Float> fmt::Debug for PendingFork<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingFork")
            .field(
                "nodes",
                &self.units.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            )
            .field("deferred", &self.deferred())
            .finish_non_exhaustive()
    }
}

impl<F: Float> PendingFork<F> {
    /// How many units the build still has to make ([`ForkBuild::deferred`](tutti_graph_node::ForkBuild::deferred)).
    pub fn deferred(&self) -> usize {
        self.units
            .iter()
            .filter(|(_, u)| matches!(u, Unit::Deferred(_)))
            .count()
    }

    /// The other half of [`Editor::fork_gather`], on any thread: run each
    /// deferred build in key order, prepare every unit the gather left
    /// unprepared, and install the fork, as [`Editor::fork`] returns it.
    ///
    /// # Errors
    ///
    /// [`ForkError::Source`] naming the first deferred build, in key order,
    /// that fails (no later one runs), or [`ForkError::Commit`]. Either way
    /// nothing is installed, and everything built so far comes back as
    /// [`ForkRemains`], for the caller to drop where its pinned units belong.
    pub fn build(self) -> Result<(Editor<F>, Executor<F>), (ForkError, ForkRemains<F>)> {
        let Self {
            prepare,
            event_capacity,
            spec,
            values,
            units,
        } = self;
        // Every deferred build first, so a failure installs nothing.
        let mut built = Vec::with_capacity(units.len());
        let mut failed = None;
        for (key, unit) in units {
            let unit = match unit {
                Unit::Deferred(build) if failed.is_none() => match build() {
                    Ok(forked) => (forked, None),
                    Err(cause) => {
                        failed = Some(ForkError::Source { key, cause });
                        continue;
                    }
                },
                // Not run: the fork has already failed.
                Unit::Deferred(_) => continue,
                Unit::Built(forked) => (forked, None),
                Unit::Prepared(forked, wake) => (forked, Some(wake)),
            };
            built.push((key, unit));
        }
        if let Some(error) = failed {
            let units = built.into_iter().map(|(_, (forked, _))| forked).collect();
            return Err((error, ForkRemains { units, graph: None }));
        }

        let (mut editor, mut executor) = Editor::<F>::with_event_capacity(prepare, event_capacity);
        // Before the nodes are placed: a placed node's cells start from the
        // values.
        *editor.values_mut() = values;
        for (key, (forked, wake)) in built {
            let kind = &spec.topology.nodes[&key].kind;
            // Not forkable itself (module docs: a fork is not a fork source).
            // The fork's editor holds no wiring yet (it is copied in below),
            // so a placement unwires nothing.
            let unwired = if let Some(wake) = wake {
                editor.insert_prepared(key, kind, forked.node, wake)
            } else {
                editor
                    .insert(key, kind, NodeParts::new(forked.node, (), None, None))
                    .unwired
            };
            debug_assert!(unwired.is_empty());
            if let Some(health) = forked.health {
                editor.watch_fork(key, health);
            }
        }
        let fork = editor.spec_mut();
        fork.topology.inputs = spec.topology.inputs;
        fork.topology.outputs = spec.topology.outputs;
        fork.main_output = spec.main_output;
        fork.main_output_id = spec.main_output_id;
        fork.topology.edges = spec.topology.edges;
        fork.events = spec.events;
        fork.required_resolution = spec.required_resolution;
        fork.params = spec.params;
        fork.mixes = spec.mixes;
        editor.enter_gains(spec.gains);
        if let Err(e) = editor.commit() {
            let remains = ForkRemains {
                units: Vec::new(),
                graph: Some(Box::new((editor, executor))),
            };
            return Err((ForkError::Commit(e), remains));
        }
        executor.apply_pending();
        editor.collect();
        Ok((editor, executor))
    }
}

/// What [`Editor::fork`] copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkTarget {
    /// The graph as the main outputs hear it, outputs as they are: every
    /// node an output reaches, walking back along audio, feedback and event
    /// edges. A node no output reaches is not forked, and need not be
    /// forkable.
    MainOutput,
    /// The sub-graph feeding this node, with every main output reading it
    /// (see "Forking one node" on [`Editor::fork`]).
    Node(NodeKey),
}

/// Why [`Editor::fork`] failed. Nothing was built.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ForkError {
    /// A node the fork needs has no [`ForkSource`](tutti_graph_node::ForkSource) for the unit now at its
    /// key: it was inserted as something that did not hand one over (an
    /// [`Unforkable`](tutti_graph_node::Unforkable) node — a mic monitor, a live disk voice), or its
    /// generation moved on without a new source. The first such key, in
    /// key order.
    NotForkable {
        /// The node.
        key: NodeKey,
    },
    /// [`ForkTarget::Node`] names a key with no node.
    NoSuchNode {
        /// The key.
        key: NodeKey,
    },
    /// [`ForkTarget::Node`] names a node with no audio outputs, or the graph
    /// has no main outputs to point at it: there is nothing to render
    NoOutputs {
        /// The node.
        key: NodeKey,
    },
    /// A node's [`ForkSource`](tutti_graph_node::ForkSource) could not produce its unit — a hosted plugin
    /// whose fresh instance failed to load, or refused the live instance's
    /// state. The first such key, in key order. Nothing is kept: every unit
    /// forked before it is dropped with the half-built pair.
    Source {
        /// The node.
        key: NodeKey,
        /// The source's error.
        cause: ForkCause,
    },
    /// A node the fork needs does not run at the fork's sample rate
    /// ([`Shape::with_rates`](tutti_graph_node::Shape::with_rates)). The first such key,
    /// in key order; nothing is built.
    RateUnsupported {
        /// The node.
        key: NodeKey,
        /// The rates it runs at.
        supported: tutti_graph_node::SampleRates,
        /// The fork's rate.
        rate: SampleRate,
    },
    /// The forked graph did not commit — the spec as the editor holds it is
    /// invalid (an uncommitted edit), or does not compile at the fork's
    /// [`Prepare`] (a feedback delay shorter than its `MaxBlock`).
    Commit(CommitError),
}

impl fmt::Display for ForkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotForkable { key } => write!(f, "node {key:?} cannot be forked"),
            Self::NoSuchNode { key } => write!(f, "no node at {key:?}"),
            Self::NoOutputs { key } => write!(f, "node {key:?} has no audio outputs"),
            Self::Source { key, cause } => {
                write!(f, "node {key:?} could not be forked: {cause}")
            }
            Self::RateUnsupported {
                key,
                supported,
                rate,
            } => write!(
                f,
                "node {key:?} runs at {supported}, not at the fork's {rate}"
            ),
            Self::Commit(e) => write!(f, "the forked graph did not commit: {e}"),
        }
    }
}

impl Error for ForkError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Source { cause, .. } => Some(cause.get()),
            _ => None,
        }
    }
}

impl<F: Float> Editor<F> {
    /// A new editor/executor pair running a copy of `target` that shares no
    /// state with this graph, prepared for `prepare`, already installed (the
    /// executor is running its plan and the editor has nothing in flight).
    /// The live graph is not touched: this reads the spec and the fork
    /// sources, and sends nothing.
    ///
    /// Use it for an offline export rendered on a worker thread while the
    /// live graph plays, or for a live duplicate. Control thread; allocates.
    ///
    /// # Where a forked unit comes from
    ///
    /// Once a unit is inserted it belongs to the executor, so the graph keeps
    /// no copy of it. A node that can be forked hands the editor a
    /// [`ForkSource`](tutti_graph_node::ForkSource) when it is inserted
    /// ([`IntoNode::into_parts`](tutti_graph_node::IntoNode::into_parts)): a
    /// control-side object that produces a fresh unit on demand. The sources
    /// this crate provides are [`ForkByClone`](tutti_graph_node::ForkByClone) (a clone taken at insert, for
    /// a node whose `Clone` shares nothing) and
    /// [`ParamFork`](tutti_graph_node::ParamFork) (a [`ParamNode`](tutti_graph_node::ParamNode)
    /// rebuilt from the values last set through its
    /// [`ParamSet`](tutti_graph_node::ParamSet)); a node may bring its own (a hosted
    /// plugin's state transfer). A node inserted as [`Unforkable`](tutti_graph_node::Unforkable) has none,
    /// and a fork that needs it fails with [`ForkError::NotForkable`] —
    /// never a copy that quietly shares state with the live node. A graph
    /// node reads time from its block's [`Env`](tutti_graph_node::Env), so a fork
    /// reads its render's `Env`: the fork's renderer hands it the render's
    /// transport.
    ///
    /// # What a fork has, and what it does not
    ///
    /// - **The graph value** as this editor holds it — its
    ///   [`spec`](Self::spec), including edits not yet committed. Wiring,
    ///   event edges, resolution marks, param edges and parameter values
    ///   are copied; generations start again at 0. A driven param reads its
    ///   base until its (forked) event source first sends, with no declick:
    ///   **a fresh source sends its current value on its first block**. A control lane does (it has
    ///   nothing in flight); a hand-wired source either answers
    ///   [`EventKind::Resync`](tutti_graph_node::EventKind::Resync), which a host
    ///   schedules into the fork's executor as into the live one, or drives
    ///   the param's knob instead, which a fork copies.
    /// - **Fresh units** from each node's fork source, prepared for
    ///   `prepare` (a render may run at a different rate or block size from
    ///   the device). Latency and tail are probed again at that `Prepare`, so
    ///   a figure set with [`set_latency`](Self::set_latency) is not carried
    ///   over.
    /// - **The prepare's [`RenderMode`](tutti_graph_node::RenderMode).** Each source is handed it: one that
    ///   renders differently offline reads it (a hosted plugin is told it
    ///   renders offline; a sampler's disk voice refuses
    ///   [`Realtime`](tutti_graph_node::RenderMode::Realtime)).
    /// - **No timeline.** A forked node reads musical time from its block's
    ///   `Env`, which the fork's executor hands it like the live one's.
    /// - **No state.** Delay rings, feedback edges' captured
    ///   blocks and event FIFOs start silent, so a feedback loop in a fork
    ///   does not carry the live loop's circulating signal. The executor's
    ///   clock starts at frame 0, and no scheduled command is copied.
    /// - **No controls, and no link back.** A node's controls still steer the
    ///   live node only. **A fork is not itself forkable**: its nodes are
    ///   inserted without fork sources. Fork the live editor again instead.
    /// - **No limits.** [`Limits`](crate::Limits) start at `NONE`; a host
    ///   that runs a live duplicate sets its own.
    ///
    /// # Forking one node
    ///
    /// [`ForkTarget::Node`] forks the node and **exactly** what feeds it —
    /// every node it reaches walking back along audio, feedback and event
    /// edges — and nothing else: a sibling branch that does not feed it need
    /// not be forkable. Every main output of the fork reads the node:
    /// output channel `c` reads the node's port `min(c, outs - 1)`, so a mono
    /// node fans out to every channel and a wider graph **clamps** its extra
    /// channels to the node's last port (stereo into six is L R R R R R).
    /// That differs on purpose from [`GraphBuilder::pipe_output`](crate::GraphBuilder::pipe_output)'s wrap
    /// (`c % outs`). The fork keeps the live graph's main input width.
    ///
    /// # When a forked unit fails
    ///
    /// A unit forked from outside the process — a hosted plugin in a server
    /// of its own — can fail **while it renders**, and silence is a valid
    /// output, so on its own such a render would finish and write a silent
    /// file. A source may therefore hand over a [`ForkHealth`](tutti_graph_node::ForkHealth) probe with the
    /// unit ([`Forked::health`]), and [`fork_health`](Self::fork_health)
    /// on the forked editor reports the first [`ForkFault`]. **A renderer of
    /// a fork checks it after rendering** and turns a fault into a failed
    /// render. A unit that faults keeps rendering silence without further
    /// waiting, so a failed render ends promptly.
    ///
    /// # Off the control thread: [`fork_gather`](Self::fork_gather)
    ///
    /// This is [`fork_gather`](Self::fork_gather) and
    /// [`PendingFork::build`] in one call, on one thread. A host that must
    /// not stall its control thread for a slow source (a hosted plugin's
    /// fork launches a `plugin-server` and transfers its state: half a
    /// second or more) gathers there and builds on a worker.
    ///
    /// # Errors
    ///
    /// Nothing is built when this fails. [`ForkError::NotForkable`] names the
    /// first node the fork needs that has no fork source (checked before any
    /// unit is forked); [`ForkError::NoSuchNode`] and [`ForkError::NoOutputs`]
    /// reject a [`ForkTarget::Node`] with nothing to render; and a source that
    /// fails, or a copy that does not compile, is reported as the matching
    /// variant ([`ForkError::Source`] names the first source whose gather
    /// fails, else the first whose build does; see
    /// [`fork_gather`](Self::fork_gather)).
    pub fn fork(
        &self,
        target: ForkTarget,
        prepare: Prepare,
    ) -> Result<(Editor<F>, Executor<F>), ForkError> {
        // Whatever was built is dropped here, on the thread that gathered
        // it, which is where a pinned unit belongs.
        self.fork_gather(target, prepare)?
            .build()
            .map_err(|(error, _remains)| error)
    }

    /// The control-thread half of [`fork`](Self::fork): everything the fork
    /// must read of the live graph, read **now**, into a [`PendingFork`] that
    /// shares nothing with this editor and builds on any thread
    /// ([`PendingFork::build`]).
    ///
    /// The fork is the live graph **as it is at this call**: a later edit of
    /// this editor (a rewire, an insert) does not reach it, however long the
    /// build waits, and nor does anything a source reads in its gather — a
    /// param set through a [`ParamNode`](tutti_graph_node::ParamNode)'s
    /// [`ParamSet`](tutti_graph_node::ParamSet) ([`ParamFork`](tutti_graph_node::ParamFork) reads
    /// the values here and detaches its cells), a hosted plugin's
    /// state. A source's unit can only be as detached as the source makes
    /// it: a [`ForkByClone`](tutti_graph_node::ForkByClone) node whose clone shares a live `Param` cell
    /// shares it with the fork too (the promise `ForkByClone` asks of its
    /// node is that it shares nothing).
    ///
    /// # What runs here, and what runs in the build
    ///
    /// Here, on this thread: the spec is copied, and each node's [`ForkSource::gather`](tutti_graph_node::ForkSource::gather)
    /// runs, in key order. What a source does there is its own declaration
    /// ([`ForkBuild`](tutti_graph_node::ForkBuild)):
    ///
    /// - [`ForkBuild::pinned`](tutti_graph_node::ForkBuild::pinned): the unit is built **and prepared** here, for
    ///   a unit whose construction and `prepare` are confined to one thread
    ///   (an in-process VST2 plugin: the main thread). The default for a
    ///   source that does not say.
    /// - [`ForkBuild::ready`](tutti_graph_node::ForkBuild::ready): the unit is built here (a clone of a template
    ///   is the snapshot), and prepared by the build.
    /// - [`ForkBuild::deferred`](tutti_graph_node::ForkBuild::deferred): the source captured what it must read now
    ///   (a hosted plugin's saved state) and the build makes the unit (a
    ///   `plugin-server` launch), on whichever thread calls it.
    ///
    /// The live executor is not touched: nothing is sent, and nothing the
    /// audio thread writes is read here.
    ///
    /// Call on the control thread, as [`fork`](Self::fork). Drop what it
    /// returns, and what a failed build hands back, where a pinned unit's own
    /// rule allows (for an in-process VST2 plugin, the main thread): a pinned
    /// unit is dropped with it.
    ///
    /// # Errors
    ///
    /// As [`fork`](Self::fork), for the part that runs here:
    /// [`ForkError::NotForkable`], [`ForkError::NoSuchNode`],
    /// [`ForkError::NoOutputs`], and [`ForkError::Source`] for the first
    /// source, in key order, whose **gather** fails. Every unit already built
    /// is dropped here before this returns. A deferred build's failure is
    /// [`PendingFork::build`]'s to report.
    pub fn fork_gather(
        &self,
        target: ForkTarget,
        prepare: Prepare,
    ) -> Result<PendingFork<F>, ForkError> {
        // A bus edge is its lanes in the fork: it forks the lowered spec, so
        // the lanes are edges (and its weights are gains) like any other.
        let lowered = if !self.spec().has_bus_edges() {
            None
        } else {
            Some(
                self.spec()
                    .lowered(self.shapes())
                    .map_err(|e| ForkError::Commit(CommitError::Compile(CompileError::Bus(e))))?,
            )
        };
        let live = lowered.as_ref().map_or_else(|| self.spec(), |l| &l.spec);
        // A fork starts steady: a declick fade the live graph is in the middle
        // of is over in it (an edge fading out is gone).
        let settled = live.settled(|id| {
            lowered
                .as_ref()
                .and_then(|l| l.fades.get(&id).copied())
                .unwrap_or_else(|| self.values().fade(id))
        });
        let live = settled.as_ref().unwrap_or(live);
        let (keys, outputs) = match target {
            // What the main outputs hear, and nothing else: a node no
            // output reaches renders nothing into the fork, so it is neither
            // copied nor asked to be forkable (an unrouted mic monitor does
            // not refuse the export; an unrouted plugin launches no server).
            // The same reachability `graph_tail` folds over.
            ForkTarget::MainOutput => (Self::heard(live), live.topology.outputs.clone()),
            ForkTarget::Node(key) => {
                let Some(shape) = self.shapes().get(&key) else {
                    return Err(ForkError::NoSuchNode { key });
                };
                let outs = shape.audio_out().count();
                if outs == 0 || live.topology.outputs.is_empty() {
                    return Err(ForkError::NoOutputs { key });
                }
                // Clamp, not wrap (see `Editor::fork`'s docs).
                let outputs = (0..live.topology.outputs.len())
                    .map(|c| {
                        vec![PortSource::Node(OutputPort::new(
                            key,
                            (c as u16).min(outs - 1),
                        ))]
                    })
                    .collect();
                (Self::upstream(live, [key]), outputs)
            }
        };
        // Before any unit is prepared: a node that cannot run at the fork's
        // rate refuses it whole.
        if let Some((key, supported)) =
            self.first_unsupported_rate(keys.iter().copied(), prepare.sample_rate())
        {
            return Err(ForkError::RateUnsupported {
                key,
                supported,
                rate: prepare.sample_rate(),
            });
        }
        // Every source first, so a refusal forks nothing (a fork may clone a
        // large unit, and would be thrown away).
        let mut sources = Vec::with_capacity(keys.len());
        for &key in &keys {
            match self.fork_source(key) {
                Some((generation, source)) if generation == live.generation(key) => {
                    sources.push((key, source))
                }
                Some((generation, _)) => {
                    // Every path that places a unit (insert, replace) sets
                    // or clears its source with the generation it assigns,
                    // so this is a generation moved some other way (a
                    // `package` placing units the editor never saw). Forking the old
                    // unit would be a copy of something no longer there.
                    debug_assert!(
                        false,
                        "fork source for {key:?} is from generation {generation}, the spec is at {}",
                        live.generation(key)
                    );
                    return Err(ForkError::NotForkable { key });
                }
                None => return Err(ForkError::NotForkable { key }),
            }
        }

        // The fork's spec as the live one holds it now: the nodes (their
        // kinds and param values), and every edge into a forked node. An
        // edge into a forked node comes from a forked node, a main input
        // or silence: `upstream` closed the set over every edge kind. A
        // driven param's source is upstream of its node too (`upstream`
        // walks it), so the fork drives it as the live graph does.
        let spec = GraphSpec {
            topology: Topology {
                nodes: keys
                    .iter()
                    .map(|key| (*key, live.topology.nodes[key].clone()))
                    .collect(),
                edges: live
                    .topology
                    .edges
                    .iter()
                    .filter(|(at, _)| keys.contains(&at.node))
                    .map(|(at, e)| (*at, e.clone()))
                    .collect(),
                outputs,
                inputs: live.topology.inputs,
                // A fork carries no tap (audio or event) and no meter: the live
                // consumer's ring and cells are the live executor's, and an
                // export opens its own on the fork.
                taps: BTreeMap::new(),
                event_taps: BTreeMap::new(),
                meters: BTreeMap::new(),
            },
            events: live
                .events
                .iter()
                .filter(|(at, _)| keys.contains(&at.node))
                .map(|(at, e)| (*at, e.clone()))
                .collect(),
            // Generations start again at 0: the build's inserts set them.
            generations: BTreeMap::new(),
            required_resolution: live
                .required_resolution
                .iter()
                .filter(|((at, _), _)| keys.contains(&at.node))
                .map(|(k, r)| (*k, *r))
                .collect(),
            params: live
                .params
                .iter()
                .filter(|(at, _)| keys.contains(&at.node()))
                .map(|(at, from)| (*at, *from))
                .collect(),
            mixes: live
                .mixes
                .iter()
                .filter(|(at, _)| keys.contains(&at.0))
                .map(|(at, from)| (*at, *from))
                .collect(),
            gains: BTreeMap::new(),
            // The fork is of the lowered spec: a bus edge is already its
            // lanes.
            bus_edges: BTreeMap::new(),
            // The live main output, declared under the first id past the empty
            // one, as a fresh build declares it.
            main_output: live.main_output,
            main_output_id: crate::MainOutputId::GENESIS.next(),
            main_output_sources: Vec::new(),
        };
        // The edge gains whose edge the fork kept (an output channel the
        // fork rewired to one node has none): the fork sums as the live graph
        // does, each lane starting at its base and range.
        let mut spec = spec;
        spec.gains = live
            .gains
            .iter()
            .filter(|(id, _)| spec.has_edge(**id))
            .map(|(id, g)| (*id, *g))
            .collect();
        // Each unit starts steady in the mode the live graph holds, with no
        // fade: an export hears the state, not a toggle. The mix is the live
        // cell's (a driving lane's knob writes it, so the editor's value may
        // be behind): the fork starts at the base, a lane's value being the
        // fork's own route's to give.
        let mut values = GraphValues::default();
        for &key in &keys {
            values.set_mode(key, self.mode(key));
            values.set_mix(key, self.mix(key));
        }
        self.values()
            .copy_ranges(&mut values, |node| keys.contains(&node));
        for &id in spec.gains.keys() {
            // A lane a bus edge made has the fold's weight and no range of
            // its own; an author's lane has the live base (a lane's knob
            // writes the cell).
            let base = match lowered.as_ref().and_then(|l| l.lanes.get(&id)) {
                Some(&weight) => weight,
                None => self.edge_gain(id).unwrap_or(Gain::UNITY),
            };
            values.set_base(id, base);
            values.set_gain_range(id, self.values().gain_range(id));
        }

        let mode = prepare.render_mode();
        let mut units = Vec::with_capacity(sources.len());
        for (key, source) in sources {
            let build = source
                .gather(mode)
                .map_err(|cause| ForkError::Source { key, cause })?;
            let unit = build.fold(
                |mut forked| {
                    // Here, on the gathering thread: the unit's own rule.
                    let wake = Wake::new();
                    forked.node.bind_wake(wake.clone());
                    forked.node.prepare(&prepare);
                    forked.node = Box::new(PinnedUnit::here(forked.node));
                    Unit::Prepared(forked, wake)
                },
                Unit::Built,
                Unit::Deferred,
            );
            units.push((key, unit));
        }
        Ok(PendingFork {
            prepare,
            event_capacity: self.event_capacity(),
            spec,
            values,
            units,
        })
    }

    /// Whether every forked unit of this (forked) editor is still rendering
    /// what the graph describes: the first [`ForkFault`] in key order, or
    /// `Ok`. Always `Ok` on an editor that was not made by
    /// [`fork`](Self::fork), and on a fork whose units cannot fail at run
    /// time. See "When a forked unit fails" on [`fork`](Self::fork).
    ///
    /// A renderer checks it **after** rendering (and may between spans): a
    /// fault means the output past some point is silence, and the render must
    /// be reported as failed, not written as if it had succeeded.
    ///
    /// # Errors
    ///
    /// The first [`ForkFault`] reported by a forked unit's health probe, in
    /// key order.
    pub fn fork_health(&self) -> Result<(), ForkFault> {
        for (key, probe) in self.fork_probes() {
            if let Some((kind, cause)) = probe.fault() {
                return Err(ForkFault { key, kind, cause });
            }
        }
        Ok(())
    }

    /// What the main outputs hear, and nothing else: every node an output
    /// (or the lane that drives the gain of an output edge) reads, and
    /// everything upstream of those. The set a main output fork copies.
    fn heard(live: &GraphSpec) -> BTreeSet<NodeKey> {
        Self::upstream(
            live,
            live.topology
                .outputs
                .iter()
                .flatten()
                .filter_map(|s| match s {
                    PortSource::Node(p) => Some(p.node),
                    _ => None,
                })
                .chain(
                    // The lanes that drive the gain of an output edge are
                    // heard through it: roots too.
                    live.gains
                        .iter()
                        .filter(|(id, _)| matches!(id, EdgeId::Output { .. }))
                        .filter_map(|(_, g)| g.source.map(|s| s.node)),
                ),
        )
    }

    /// Whether `node` is in what a [`ForkTarget::MainOutput`] fork copies: it is
    /// read by a main output, or feeds (by audio, feedback, event, param or
    /// edge gain) a node that is. A node no output reaches renders nothing
    /// into a main output fork, so it is not in one.
    ///
    /// # Errors
    ///
    /// [`ForkError::Commit`] when the spec's bus edges do not lower (the
    /// refusal a fork of it would give).
    pub fn reaches_outputs(&self, node: NodeKey) -> Result<bool, ForkError> {
        let lowered = if !self.spec().has_bus_edges() {
            None
        } else {
            Some(
                self.spec()
                    .lowered(self.shapes())
                    .map_err(|e| ForkError::Commit(CommitError::Compile(CompileError::Bus(e))))?,
            )
        };
        let live = lowered.as_ref().map_or_else(|| self.spec(), |l| &l.spec);
        Ok(Self::heard(live).contains(&node))
    }

    /// `roots` and every node that feeds them, walking back along audio,
    /// feedback, event and param edges.
    fn upstream(spec: &GraphSpec, roots: impl IntoIterator<Item = NodeKey>) -> BTreeSet<NodeKey> {
        let mut seen: BTreeSet<NodeKey> = roots.into_iter().collect();
        let mut stack: Vec<NodeKey> = seen.iter().copied().collect();
        while let Some(node) = stack.pop() {
            let audio = spec
                .topology
                .edges
                .range(InputPort::new(node, 0)..=InputPort::new(node, u16::MAX))
                .flat_map(|(_, es)| es)
                .filter_map(|e| match *e {
                    Edge::Direct(PortSource::Node(p))
                    | Edge::Feedback(FeedbackFrom { from: p, .. }) => Some(p.node),
                    Edge::Direct(_) => None,
                });
            let events = spec
                .events
                .range(EventInputPort::new(node, 0)..=EventInputPort::new(node, u16::MAX))
                .flat_map(|(_, sources)| sources.iter().map(|e| e.from().node));
            let params = spec
                .params
                .iter()
                .filter(|(at, _)| at.node() == node)
                .map(|(_, from)| from.node);
            let mixes = spec
                .mixes
                .iter()
                .filter(|(at, _)| at.0 == node)
                .map(|(_, from)| from.node);
            // The lanes that drive the gain of an edge into the node.
            let gains = spec
                .gains
                .iter()
                .filter(|(id, _)| matches!(id, EdgeId::Port { at, .. } if at.node == node))
                .filter_map(|(_, g)| g.source.map(|s| s.node));
            for from in audio
                .chain(events)
                .chain(params)
                .chain(mixes)
                .chain(gains)
                .collect::<Vec<_>>()
            {
                if seen.insert(from) {
                    stack.push(from);
                }
            }
        }
        seen
    }
}
