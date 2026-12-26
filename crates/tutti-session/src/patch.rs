use std::any::Any;
use std::fmt;
use std::sync::Arc;

use tutti_graph::{AddError, Declaration, Graph, Node, NodeKey, PrepareError};
use tutti_param::{Controls, Param, ParamCell, ParamValue};

use crate::key::{AnyKey, Key, NodeId};
use crate::nodes::AnyControls;
use crate::values::SavedValues;

/// A description of what should sound: nodes, the wires between them, and the values of their
/// parameters.
///
/// Make one with [`node`], [`wire`] and [`values`], and join several in a tuple, a `Vec` or an `Option`
/// ([`IntoPatch`]) or with `collect`. [`Session::patch`](crate::Session::patch) compares it with
/// what sounds now, and changes only the difference.
#[must_use = "a patch does nothing until a session gets it"]
pub struct Patch<Id> {
    pub(crate) nodes: Vec<NodePart<Id>>,
    pub(crate) wires: Vec<WirePart<Id>>,
    pub(crate) values: Vec<(AnyKey<Id>, SavedValues)>,
}

pub(crate) struct NodePart<Id> {
    pub(crate) key: AnyKey<Id>,
    pub(crate) settings: Box<dyn Settings>,
    pub(crate) build: Box<dyn FnOnce() -> Built + Send>,
}

pub(crate) struct WirePart<Id> {
    pub(crate) from: Source<Id>,
    pub(crate) to: Target<Id>,
}

/// A node that is built and not yet in the graph.
pub(crate) struct Built {
    pub(crate) controls: Arc<dyn AnyControls>,
    pub(crate) add: AddNode,
}

pub(crate) type AddNode =
    Box<dyn FnOnce(&mut Graph<f32>, NodeKey) -> Result<Declaration, PrepareError>>;

/// Describes a node: `build` makes it, and its controls, from `settings`.
///
/// While the settings under a key stay equal, the running node is kept and `build` is not called.
/// When they change, a new node takes the place of the old one, and its parameters start with the
/// values that the old ones have now.
///
/// So put into the settings what a node has to be built again for. Change everything else through
/// its [controls](crate::Session::controls).
///
/// Settings with a NaN in them equal nothing, so the node is built again by every patch.
///
/// The session calls `build`, and compares the settings, while it makes the patch. They may read the
/// session, but must not call [`patch`](crate::Session::patch), which would wait for itself. The same
/// is true of the node's `prepare`, and of what runs when it is dropped.
pub fn node<C, Id, S, N>(
    key: Key<C, Id>,
    settings: S,
    build: impl FnOnce(&S) -> (N, C) + Send + 'static,
) -> Patch<Id>
where
    C: Controls + Any + Clone + Send + Sync,
    Id: NodeId,
    S: PartialEq + Clone + Send + 'static,
    N: Node<f32> + 'static,
{
    let of = settings.clone();
    let build = Box::new(move || {
        let (node, controls) = build(&of);
        Built {
            controls: Arc::new(controls),
            add: Box::new(move |graph, key| {
                graph.add(key, node).map_err(|error| match error {
                    AddError::Prepare(error, _) => error,
                    error => unreachable!("the key is new: {error}"),
                })
            }),
        }
    });
    Patch {
        nodes: vec![NodePart {
            key: key.any(),
            settings: Box::new(settings),
            build,
        }],
        ..Patch::new()
    }
}

/// Describes a wire that carries sound from the output of a node to `to`: the [`Speakers`], the
/// [`Key`] of a node, or one of its parameters ([`Key::param`]).
///
/// Wires into one input are summed. The same wire twice is one wire.
pub fn wire<Id>(from: impl Into<Source<Id>>, to: impl Into<Target<Id>>) -> Patch<Id> {
    Patch {
        wires: vec![WirePart {
            from: from.into(),
            to: to.into(),
        }],
        ..Patch::new()
    }
}

/// Sets the parameters of the node at `key` to `values`, to open a project or to undo.
///
/// A new node has them from its first sound on, and a running one gets them when it is patched. So
/// leave this out of a patch that should not move what the user has set in the meantime, or read
/// the values first ([`Session::values`](crate::Session::values)).
///
/// A parameter without a saved value is not changed. A saved value that does not fit the node is
/// skipped, and [`SavedValues::check`] tells which do not.
///
/// # Examples
///
/// ```
/// use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti_session::{Key, Patch, SavedValues, Session, Speakers, node, values, wire};
/// use tutti_units::{Amplitude, Hz};
///
/// const TONE: Key<OscillatorControls, u32> = Key::new(1);
///
/// fn song(saved: SavedValues) -> Patch<u32> {
///     let tone = node(TONE, OscillatorWave::Sine, |wave| {
///         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.5).unwrap())
///     });
///     Patch::from_iter([tone, values(TONE, saved)])
/// }
///
/// let (session, _offline) = Session::builder().offline()?;
/// session.patch(song(SavedValues::new()))?;
/// session.controls(TONE)?.frequency.store(Hz::new(220.0));
/// let saved = session.values(TONE)?;
///
/// let (opened, _offline) = Session::builder().offline()?;
/// opened.patch(song(saved))?;
/// assert_eq!(opened.controls(TONE)?.frequency.load(), Hz::new(220.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn values<Id>(key: impl Into<AnyKey<Id>>, values: SavedValues) -> Patch<Id> {
    Patch {
        values: vec![(key.into(), values)],
        ..Patch::new()
    }
}

/// What the session plays: its audio output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Speakers;

/// Where a wire starts: an audio output of a node.
#[derive(Clone, Debug)]
pub struct Source<Id> {
    pub(crate) key: AnyKey<Id>,
    pub(crate) index: usize,
}

impl<Id> Source<Id> {
    pub(crate) const fn new(key: AnyKey<Id>, index: usize) -> Self {
        Self { key, index }
    }
}

impl<C: Any, Id: NodeId> From<Key<C, Id>> for Source<Id> {
    fn from(key: Key<C, Id>) -> Self {
        key.output(0)
    }
}

/// Where a wire ends: the [`Speakers`], an audio input of a node or one of its parameters.
#[derive(Debug)]
pub struct Target<Id>(pub(crate) TargetKind<Id>);

#[derive(Debug)]
pub(crate) enum TargetKind<Id> {
    Speakers,
    Input(AnyKey<Id>, usize),
    Param(AnyKey<Id>, ParamOf),
}

impl<Id> Target<Id> {
    pub(crate) const fn input(key: AnyKey<Id>, index: usize) -> Self {
        Self(TargetKind::Input(key, index))
    }

    pub(crate) const fn param(key: AnyKey<Id>, param: ParamOf) -> Self {
        Self(TargetKind::Param(key, param))
    }
}

impl<Id> From<Speakers> for Target<Id> {
    fn from(_: Speakers) -> Self {
        Self(TargetKind::Speakers)
    }
}

impl<C: Any, Id: NodeId> From<Key<C, Id>> for Target<Id> {
    fn from(key: Key<C, Id>) -> Self {
        key.input(0)
    }
}

/// Finds the cell of one parameter in the controls of a node.
pub(crate) struct ParamOf(Box<FindCell>);

type FindCell = dyn Fn(&dyn Any) -> ParamCell + Send;

impl ParamOf {
    pub(crate) fn new<C: Any, V: ParamValue>(
        param: impl Fn(&C) -> &Param<V> + Send + 'static,
    ) -> Self {
        Self(Box::new(move |controls| {
            let controls = controls.downcast_ref();
            param(controls.expect("the key has the type of the controls")).to_cell()
        }))
    }

    pub(crate) fn cell(&self, controls: &dyn Any) -> ParamCell {
        (self.0)(controls)
    }
}

impl fmt::Debug for ParamOf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ParamOf(..)")
    }
}

/// Settings of any type, which can only be compared.
pub(crate) trait Settings: Any + Send {
    fn is_equal(&self, other: &dyn Settings) -> bool;
}

impl<S: PartialEq + Send + 'static> Settings for S {
    fn is_equal(&self, other: &dyn Settings) -> bool {
        let other: &dyn Any = other;
        other.downcast_ref::<S>() == Some(self)
    }
}

impl<Id> Patch<Id> {
    /// Creates a patch with nothing in it: silence.
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            wires: Vec::new(),
            values: Vec::new(),
        }
    }
}

impl<Id> Default for Patch<Id> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id: fmt::Debug> fmt::Debug for Patch<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let nodes: Vec<_> = self.nodes.iter().map(|node| &node.key).collect();
        let wires: Vec<_> = self.wires.iter().map(|w| (&w.from, &w.to)).collect();
        f.debug_struct("Patch")
            .field("nodes", &nodes)
            .field("wires", &wires)
            .field("values", &self.values)
            .finish()
    }
}

/// What can be made into a [`Patch`]: a patch, and a tuple, an array, a `Vec` or an `Option` of
/// them.
pub trait IntoPatch<Id> {
    /// Returns the patch.
    fn into_patch(self) -> Patch<Id>;
}

impl<Id> IntoPatch<Id> for Patch<Id> {
    fn into_patch(self) -> Patch<Id> {
        self
    }
}

impl<Id, P: IntoPatch<Id>> IntoPatch<Id> for Vec<P> {
    fn into_patch(self) -> Patch<Id> {
        self.into_iter().collect()
    }
}

impl<Id, P: IntoPatch<Id>, const N: usize> IntoPatch<Id> for [P; N] {
    fn into_patch(self) -> Patch<Id> {
        self.into_iter().collect()
    }
}

impl<Id, P: IntoPatch<Id>> IntoPatch<Id> for Option<P> {
    fn into_patch(self) -> Patch<Id> {
        self.into_iter().collect()
    }
}

impl<Id, P: IntoPatch<Id>> FromIterator<P> for Patch<Id> {
    fn from_iter<I: IntoIterator<Item = P>>(parts: I) -> Self {
        let mut all = Self::new();
        all.extend(parts);
        all
    }
}

impl<Id, P: IntoPatch<Id>> Extend<P> for Patch<Id> {
    fn extend<I: IntoIterator<Item = P>>(&mut self, parts: I) {
        for part in parts {
            let part = part.into_patch();
            self.nodes.extend(part.nodes);
            self.wires.extend(part.wires);
            self.values.extend(part.values);
        }
    }
}

macro_rules! tuples {
    ($($name:ident)*) => {
        impl<Id, $($name: IntoPatch<Id>),*> IntoPatch<Id> for ($($name,)*) {
            fn into_patch(self) -> Patch<Id> {
                #[allow(non_snake_case, reason = "each field has the name of its type")]
                let ($($name,)*) = self;
                Patch::from_iter([$($name.into_patch()),*])
            }
        }
    };
}

tuples!(A);
tuples!(A B);
tuples!(A B C);
tuples!(A B C D);
tuples!(A B C D E);
tuples!(A B C D E F);
tuples!(A B C D E F G);
tuples!(A B C D E F G H);
