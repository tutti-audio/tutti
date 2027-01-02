use std::any::{Any, TypeId};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use tutti_graph::{AddError, Declaration, Graph, Node, NodeKey, PrepareError, RenderConfig};
use tutti_nodes_clip::ClipError;
use tutti_nodes_feedback::DelayTooLong;
use tutti_nodes_midi::tutti_midi_effects::MidiClipError;
use tutti_param::{Controls, Param, ParamCell, ParamList, ParamValue};

use crate::controls::AnyControls;
use crate::key::{Key, NodeId};
use crate::sample::SessionSample;
use crate::transport::SessionTransport;
use crate::values::Values;

/// A description of what should sound: nodes, the wires between them, and the values of their
/// parameters.
///
/// Make one with [`node`] and [`wire`], add [`Values`] to set the parameters, and join several in a
/// tuple, a `Vec` or an `Option` ([`IntoPatch`]) or with `collect`.
/// [`Session::patch`](crate::Session::patch) compares it with what sounds now, and changes only the
/// difference.
///
/// `F` is the type of the samples of the session that the patch is for. Where no type is written,
/// the session that the patch is handed to says which it is. A written type without it, such as
/// `Patch<Part>` in the signature of a function, means [`f32`]: an `f64` app writes
/// `Patch<Part, f64>`.
#[must_use = "a patch does nothing until a session gets it"]
pub struct Patch<Id = u32, F: SessionSample = f32> {
    pub(crate) nodes: Vec<PatchNode<Id, F>>,
    pub(crate) wires: Vec<PatchWire<Id>>,
    pub(crate) values: Vec<Values<Id>>,
}

pub(crate) struct PatchNode<Id, F: SessionSample> {
    pub(crate) id: Id,
    /// Leaves with the node that gets them.
    pub(crate) settings: Option<Box<dyn AnySettings>>,
    /// Takes the settings above. It is called only if they are not those of the running node.
    pub(crate) plan: PlanNode<F>,
}

pub(crate) struct PatchWire<Id> {
    pub(crate) from: Source<Id>,
    pub(crate) to: Target<Id>,
}

/// The settings of a [`node`], with the types of its controls and of `build`, so that another node
/// with equal settings is not taken for this one.
type NodeSettings<S, C, F> = (S, PhantomData<fn() -> (C, F)>);

type PlanNode<F> = Box<
    dyn Fn(
            &dyn AnySettings,
            Option<RunningNode<'_>>,
            &NodeContext,
        ) -> Result<PlannedNode<F>, PlanError>
        + Send,
>;

/// Why a node cannot be made or changed.
pub(crate) enum PlanError {
    Clip(ClipError),
    MidiClip(MidiClipError),
    Feedback(DelayTooLong),
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    PluginElsewhere,
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    Plugin(tutti_nodes_plugin::PluginNodeError),
}

impl From<ClipError> for PlanError {
    fn from(error: ClipError) -> Self {
        Self::Clip(error)
    }
}

impl From<MidiClipError> for PlanError {
    fn from(error: MidiClipError) -> Self {
        Self::MidiClip(error)
    }
}

/// What a session gives the nodes that it makes itself.
pub(crate) struct NodeContext {
    pub(crate) config: RenderConfig,
    pub(crate) transport: Arc<SessionTransport>,
}

/// The node that runs under the id of a node in a patch.
pub(crate) struct RunningNode<'a> {
    pub(crate) settings: &'a dyn AnySettings,
    pub(crate) controls: &'a dyn AnyControls,
}

impl<'a> RunningNode<'a> {
    /// Returns the settings and the controls, if they have these types.
    pub(crate) fn downcast<S: Any, C: Any>(self) -> Option<(&'a S, &'a C)> {
        let (settings, controls): (&dyn Any, &dyn Any) = (self.settings, self.controls);
        settings.downcast_ref().zip(controls.downcast_ref())
    }
}

/// What becomes of a node in a patch.
pub(crate) enum PlannedNode<F: SessionSample> {
    New(BuiltNode<F>),
    /// The running node stays. The function gives it the settings, once the patch is accepted.
    Kept(ChangeNode),
}

pub(crate) type ChangeNode = Box<dyn FnOnce() -> bool>;

/// A node that is built and not yet in the graph.
pub(crate) struct BuiltNode<F: SessionSample = f32> {
    pub(crate) controls: Arc<dyn AnyControls>,
    pub(crate) add: NodeToAdd<F>,
    pub(crate) when_accepted: Option<Box<dyn FnOnce()>>,
}

/// Puts a node into the graph, where it can be two nodes: then the first has the inputs, and the
/// second the outputs.
pub(crate) struct NodeToAdd<F: SessionSample = f32> {
    pub(crate) input_part: AddToGraph<F>,
    pub(crate) output_part: Option<AddToGraph<F>>,
}

pub(crate) type AddToGraph<F> =
    Box<dyn FnOnce(&mut Graph<F>, NodeKey) -> Result<Declaration, PrepareError>>;

impl<F: SessionSample> BuiltNode<F> {
    pub(crate) fn new<N, C>(node: N, controls: C) -> Self
    where
        N: Node<F> + 'static,
        C: Controls + Any + Send + Sync,
    {
        Self {
            controls: Arc::new(controls),
            add: NodeToAdd {
                input_part: add_to_graph(node),
                output_part: None,
            },
            when_accepted: None,
        }
    }

    /// Makes one node of two, which know of each other: `input` takes the sound in, and `output`
    /// puts it out.
    pub(crate) fn with_two_parts<C>(
        input: impl Node<F> + 'static,
        output: impl Node<F> + 'static,
        controls: C,
    ) -> Self
    where
        C: Controls + Any + Send + Sync,
    {
        let mut built = Self::new(input, controls);
        built.add.output_part = Some(add_to_graph(output));
        built
    }

    /// Calls `start` once the session has accepted the patch, outside its locks.
    #[cfg(any(feature = "midi", all(feature = "plugin", not(target_family = "wasm"))))]
    pub(crate) fn when_accepted(mut self, start: impl FnOnce() + 'static) -> Self {
        self.when_accepted = Some(Box::new(start));
        self
    }
}

fn add_to_graph<F: SessionSample>(node: impl Node<F> + 'static) -> AddToGraph<F> {
    Box::new(move |graph, key| {
        graph.add(key, node).map_err(|error| match error {
            AddError::Prepare(error, _) => error,
            error => unreachable!("the key is new: {error}"),
        })
    })
}

/// Describes a node: `build` makes it, and its controls, from `settings`.
///
/// While the settings under a key stay equal, and `build` is the same function or closure, the
/// running node is kept and `build` is not called. When they change, a new node takes the place of
/// the old one, and its parameters start with the values that the old ones have now, except where
/// the new settings give one another first value. The node is also built again when the key has
/// another type of controls, and then the parameters start with their own values.
///
/// So put into the settings what a node has to be built again for. Change everything else through
/// its [controls](crate::Session::controls). `build` cannot use variables from around it, because a
/// change to one would not be noticed. That does not compile, though `cargo check` does not say so:
///
/// ```compile_fail,E0080
/// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// # use tutti_session::{Key, Patch, node};
/// # use tutti_units::{Amplitude, Hz};
/// # const TONE: Key<OscillatorControls> = Key::new(1);
/// # let amplitude = Amplitude::new(0.1).unwrap();
/// let pitch = Hz::new(440.0);
/// let tone = node(TONE, OscillatorWave::Sine, move |wave| {
///     # let amplitude = Amplitude::new(0.1).unwrap();
///     Oscillator::new(*wave, pitch, amplitude)
/// });
/// ```
///
/// With the pitch in the settings, the node is built again when it changes:
///
/// ```
/// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// # use tutti_session::{Key, Patch, node};
/// # use tutti_units::{Amplitude, Hz};
/// # const TONE: Key<OscillatorControls> = Key::new(1);
/// let pitch = Hz::new(440.0);
/// let tone = node(TONE, (OscillatorWave::Sine, pitch), |(wave, pitch)| {
///     # let amplitude = Amplitude::new(0.1).unwrap();
///     Oscillator::new(*wave, *pitch, amplitude)
/// });
/// # let _: Patch = tone;
/// ```
///
/// What cannot be compared goes into [`Uncompared`]. A change to a `static` that `build` reads, or
/// behind an `Arc` in the settings, is not noticed either.
///
/// Write `build` as a plain function if it is in a generic function, or in one with an `impl Trait`
/// argument. There a closure is another one for each type that the function is called with, so the
/// node can be built again although nothing changed.
///
/// Settings with a NaN in them equal nothing, so the node is built again by every patch.
///
/// The session calls `build`, and compares the settings, while it makes the patch. They may read
/// the session, but must not call [`patch`](crate::Session::patch), which would wait for itself.
/// The same is true of the node's `prepare`, and of what runs when the node is dropped. What runs
/// when its controls or its settings are dropped may do both. If `build` panics, so does `patch`,
/// and nothing changes.
pub fn node<C, Id, S, N, B, F>(key: Key<C, Id>, settings: S, build: B) -> Patch<Id, F>
where
    C: Controls + Any + Send + Sync,
    Id: NodeId,
    S: PartialEq + Send + 'static,
    N: Node<F> + 'static,
    B: Fn(&S) -> (N, C) + Send + 'static,
    F: SessionSample,
{
    const {
        assert!(
            size_of::<B>() == 0,
            "`build` uses a variable from around it: put it into the settings, which are compared"
        );
    }
    let settings = (settings, PhantomData::<fn() -> (C, B)>);
    let plan = move |(settings, _): &NodeSettings<S, C, B>,
                     _: Option<RunningNode<'_>>,
                     _: &NodeContext| {
        let (node, controls) = build(settings);
        Ok(PlannedNode::New(BuiltNode::new(node, controls)))
    };
    Patch::with_node(key.id().clone(), settings, plan)
}

/// A part of the settings of a [`node`] that is not compared: every value of it equals every other.
///
/// A change to it alone is not noticed, and the running node keeps the value it was built with. So
/// use it for what cannot be compared, or stays the same as long as the session does.
///
/// # Examples
///
/// ```
/// use tutti_nodes_metronome::{Metronome, MetronomeControls};
/// use tutti_session::{Key, Session, Speakers, Uncompared, node, wire};
///
/// const CLICK: Key<MetronomeControls> = Key::new(1);
///
/// # let (session, _offline) = Session::builder().offline()?;
/// let source = session.transport().source();
/// session.patch((
///     node(CLICK, Uncompared(source), |source| Metronome::new(source.0.clone())),
///     wire(CLICK, Speakers),
/// ))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Uncompared<T>(pub T);

impl<T> PartialEq for Uncompared<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Uncompared<T> {}

/// The controls of a node that has no parameters.
///
/// # Examples
///
/// Playing a surround source on stereo speakers, which has to be asked for:
///
/// ```
/// # use tutti_buffers::SoundSystem;
/// # use tutti_nodes_filter::{Response, Svf, SvfControls};
/// use tutti_nodes_spatial::Fold;
/// use tutti_session::tutti_graph::ChannelMap;
/// use tutti_session::{Key, NoControls, Session, Speakers, node, wire};
/// # use tutti_units::{Hz, Q};
///
/// # const FILM: Key<SvfControls> = Key::new(1);
/// const FOLD: Key<NoControls> = Key::new(2);
///
/// # let (session, _offline) = Session::builder().offline()?;
/// let surround = ChannelMap::from(SoundSystem::Surround51);
/// # let film = node(FILM, surround, |surround| {
/// #     Svf::new(*surround, Response::LowPass, Hz::new(1_000.0), Q::BUTTERWORTH)
/// # });
/// session.patch((
///     film,
///     node(FOLD, surround, |from| {
///         let fold = Fold::new(from, &ChannelMap::STEREO);
///         (fold.expect("both are speakers"), NoControls)
///     }),
///     wire(FILM, FOLD),
///     wire(FOLD, Speakers),
/// ))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoControls;

impl Controls for NoControls {
    fn list(&self, _: &mut ParamList) {}
}

/// Describes a wire from the output of a node to `to`: the [`Speakers`], the [`Key`] of a node, or
/// one of its parameters ([`Key::param`]).
///
/// A wire between two keys carries sound. If the first node has only events to give, such as
/// [`notes`](crate::notes()), it carries those. For the events of a node that has sound too, start
/// the wire at its [`Key::event_output`] or end it at a [`Key::event_input`].
///
/// Wires into one input are summed. The same wire twice is one wire.
///
/// # Examples
///
/// A slow wave that moves the pitch of a tone, which goes to the speakers:
///
/// ```
/// use tutti_nodes_oscillator::OscillatorControls;
/// use tutti_session::{Key, Speakers, wire};
///
/// const SLOW: Key<OscillatorControls> = Key::new(1);
/// const TONE: Key<OscillatorControls> = Key::new(2);
///
/// let wires = (
///     wire(SLOW, TONE.param(|tone| &tone.frequency)),
///     wire(TONE, Speakers),
/// );
/// # let _: tutti_session::Patch = tutti_session::IntoPatch::into_patch(wires);
/// ```
pub fn wire<Id, F: SessionSample>(
    from: impl Into<Source<Id>>,
    to: impl Into<Target<Id>>,
) -> Patch<Id, F> {
    Patch {
        wires: vec![PatchWire {
            from: from.into(),
            to: to.into(),
        }],
        ..Patch::new()
    }
}

/// What the session plays: its audio output.
///
/// A wire to them has their channels
/// ([`SessionBuilder::speakers`](crate::SessionBuilder::speakers), stereo by default), or is mono.
/// Mono plays on the centre speaker, or at full level on both front ones if there is none. It does
/// not fit numbered or ambisonic channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Speakers;

/// Where a wire starts: an output of a node.
#[derive(Clone, Debug)]
pub struct Source<Id> {
    pub(crate) id: Id,
    pub(crate) port: PortChoice,
    /// The type of the controls that the key has.
    pub(crate) controls: TypeId,
}

/// Which input or output of a node a wire names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortChoice {
    /// The first one, for sound or for events, whichever fits the other end.
    First,
    Audio(usize),
    Event(usize),
}

impl<Id> Source<Id> {
    pub(crate) const fn new(id: Id, port: PortChoice, controls: TypeId) -> Self {
        Self { id, port, controls }
    }
}

impl<C: Any, Id: NodeId> From<Key<C, Id>> for Source<Id> {
    fn from(key: Key<C, Id>) -> Self {
        Self::new(key.id().clone(), PortChoice::First, TypeId::of::<C>())
    }
}

/// Where a wire ends: the [`Speakers`], an input of a node or one of its parameters.
#[derive(Debug)]
pub struct Target<Id>(pub(crate) TargetKind<Id>);

#[derive(Debug)]
pub(crate) enum TargetKind<Id> {
    Speakers,
    /// With the type of the controls that the key has.
    Input(Id, PortChoice, TypeId),
    Param(Id, ParamFinder),
}

impl<Id> Target<Id> {
    pub(crate) const fn input(id: Id, port: PortChoice, controls: TypeId) -> Self {
        Self(TargetKind::Input(id, port, controls))
    }

    pub(crate) const fn param(id: Id, param: ParamFinder) -> Self {
        Self(TargetKind::Param(id, param))
    }
}

impl<Id> From<Speakers> for Target<Id> {
    fn from(_: Speakers) -> Self {
        Self(TargetKind::Speakers)
    }
}

impl<C: Any, Id: NodeId> From<Key<C, Id>> for Target<Id> {
    fn from(key: Key<C, Id>) -> Self {
        Self::input(key.id().clone(), PortChoice::First, TypeId::of::<C>())
    }
}

/// Finds the cell of one parameter in the controls of a node.
pub(crate) struct ParamFinder(Box<FindParamCell>);

/// Returns `None` for controls of another type.
type FindParamCell = dyn Fn(&dyn Any) -> Option<ParamCell> + Send;

impl ParamFinder {
    pub(crate) fn new<C: Any, V: ParamValue>(
        param: impl Fn(&C) -> &Param<V> + Send + 'static,
    ) -> Self {
        Self(Box::new(move |controls| {
            controls
                .downcast_ref()
                .map(|controls| param(controls).to_cell())
        }))
    }

    pub(crate) fn find_cell(&self, controls: &dyn Any) -> Option<ParamCell> {
        (self.0)(controls)
    }
}

impl fmt::Debug for ParamFinder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ParamFinder(..)")
    }
}

/// Settings of any type, which can only be compared.
pub(crate) trait AnySettings: Any + Send {
    fn is_equal(&self, other: &dyn AnySettings) -> bool;
}

impl<S: PartialEq + Send + 'static> AnySettings for S {
    fn is_equal(&self, other: &dyn AnySettings) -> bool {
        let other: &dyn Any = other;
        other.downcast_ref::<S>() == Some(self)
    }
}

impl<Id, F: SessionSample> Patch<Id, F> {
    /// Creates a patch with nothing in it: silence.
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            wires: Vec::new(),
            values: Vec::new(),
        }
    }

    /// Creates a patch with one node, of which `plan` says what becomes of it.
    pub(crate) fn with_node<S, B>(id: Id, settings: S, plan: B) -> Self
    where
        S: PartialEq + Send + 'static,
        B: Fn(&S, Option<RunningNode<'_>>, &NodeContext) -> Result<PlannedNode<F>, PlanError>
            + Send
            + 'static,
    {
        let plan = move |settings: &dyn AnySettings,
                         running: Option<RunningNode<'_>>,
                         context: &NodeContext| {
            let settings: &dyn Any = settings;
            let settings = settings.downcast_ref();
            plan(
                settings.expect("the settings are those of this node"),
                running,
                context,
            )
        };
        Self {
            nodes: vec![PatchNode {
                id,
                settings: Some(Box::new(settings)),
                plan: Box::new(plan),
            }],
            ..Self::new()
        }
    }
}

impl<Id, F: SessionSample> Default for Patch<Id, F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id: fmt::Debug, F: SessionSample> fmt::Debug for Patch<Id, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let nodes: Vec<_> = self.nodes.iter().map(|node| &node.id).collect();
        let wires: Vec<_> = self
            .wires
            .iter()
            .map(|wire| (&wire.from, &wire.to))
            .collect();
        f.debug_struct("Patch")
            .field("nodes", &nodes)
            .field("wires", &wires)
            .field("values", &self.values)
            .finish()
    }
}

/// What can be made into a [`Patch`]: a patch, [`Values`], and a tuple, an array, a `Vec` or an
/// `Option` of them. A tuple has up to eight, and can hold other tuples.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a patch for this session",
    label = "not a patch for this session",
    note = "a patch is a `Patch`, `Values`, or a tuple of up to eight, an array, a `Vec` or an \
            `Option` of them",
    note = "in an `f64` session, a `Patch<Id>`, which is of `f32`, does not fit, nor a node that \
            takes `f32` alone: see `SessionBuilder::sample_type`"
)]
pub trait IntoPatch<Id, F: SessionSample = f32> {
    /// Returns the patch.
    fn into_patch(self) -> Patch<Id, F>;
}

impl<Id, F: SessionSample> IntoPatch<Id, F> for Patch<Id, F> {
    fn into_patch(self) -> Patch<Id, F> {
        self
    }
}

impl<Id, F: SessionSample> IntoPatch<Id, F> for Values<Id> {
    fn into_patch(self) -> Patch<Id, F> {
        Patch {
            values: vec![self],
            ..Patch::new()
        }
    }
}

impl<Id, F: SessionSample, P: IntoPatch<Id, F>> IntoPatch<Id, F> for Vec<P> {
    fn into_patch(self) -> Patch<Id, F> {
        self.into_iter().collect()
    }
}

impl<Id, F: SessionSample, P: IntoPatch<Id, F>, const N: usize> IntoPatch<Id, F> for [P; N] {
    fn into_patch(self) -> Patch<Id, F> {
        self.into_iter().collect()
    }
}

impl<Id, F: SessionSample, P: IntoPatch<Id, F>> IntoPatch<Id, F> for Option<P> {
    fn into_patch(self) -> Patch<Id, F> {
        self.into_iter().collect()
    }
}

impl<Id, F: SessionSample, P: IntoPatch<Id, F>> FromIterator<P> for Patch<Id, F> {
    fn from_iter<I: IntoIterator<Item = P>>(parts: I) -> Self {
        let mut patch = Self::new();
        patch.extend(parts);
        patch
    }
}

impl<Id, F: SessionSample, P: IntoPatch<Id, F>> Extend<P> for Patch<Id, F> {
    fn extend<I: IntoIterator<Item = P>>(&mut self, parts: I) {
        for part in parts {
            let part = part.into_patch();
            self.nodes.extend(part.nodes);
            self.wires.extend(part.wires);
            self.values.extend(part.values);
        }
    }
}

macro_rules! impl_into_patch {
    ($($name:ident)*) => {
        impl<Id, Sample: SessionSample, $($name: IntoPatch<Id, Sample>),*> IntoPatch<Id, Sample> for ($($name,)*) {
            fn into_patch(self) -> Patch<Id, Sample> {
                #[allow(non_snake_case, reason = "each field has the name of its type")]
                let ($($name,)*) = self;
                Patch::from_iter([$($name.into_patch()),*])
            }
        }
    };
}

impl_into_patch!(A);
impl_into_patch!(A B);
impl_into_patch!(A B C);
impl_into_patch!(A B C D);
impl_into_patch!(A B C D E);
impl_into_patch!(A B C D E F);
impl_into_patch!(A B C D E F G);
impl_into_patch!(A B C D E F G H);
