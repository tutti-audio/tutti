//! MIDI routes as a part of a patch: which Group and channel of a MIDI source
//! reach which nodes the patch declares.

use std::collections::{BTreeMap, BTreeSet};

use tutti_graph_node::NodeKey;

use super::{
    Declarations, IntoPatch, Owner, PatchFloat, PatchTarget, Sealed, SessionEnd, WireEnds,
};
use crate::graph::Pending;
use crate::{
    ConnectError, EventInputPort, EventOutputPort, FollowedInput, Graph, Mention, MidiRouteRule,
    PatchError,
};

/// Where a set of routes takes its events from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RouteFrom<K> {
    /// Every input port, virtual input and network peer the session has, as
    /// it opens and closes ones.
    EveryInput,
    /// One node: an input port's, a virtual input's or a peer's end, or an
    /// app node's event output.
    Node(Owner<K>),
}

mod sealed {
    use crate::Owner;

    /// What names the node a set of routes reads.
    pub trait RouteSource<K> {
        /// The node it names.
        fn owner(self) -> Owner<K>;
    }
}

/// A node whose events a [`MidiRoutes`] routes: an input port
/// ([`MidiInput`](crate::MidiInput)) or a network peer
/// ([`PeerSource`](crate::PeerSource)) or a virtual input (feature
/// `midi-hardware`) by reference, or a [`Mention`] of an
/// app node with an event output. Sealed.
pub trait RouteSource<K>: sealed::RouteSource<K> {}

impl<K, T: sealed::RouteSource<K>> RouteSource<K> for T {}

impl<K, T: FollowedInput> sealed::RouteSource<K> for &T {
    fn owner(self) -> Owner<K> {
        Owner::Session(crate::midi_follow::sealed::FollowedInput::end(self))
    }
}

impl<K> sealed::RouteSource<K> for Mention<K> {
    fn owner(self) -> Owner<K> {
        Owner::App(self.0)
    }
}

/// The routes of one MIDI source, declared in a patch: rules that give nodes
/// the Group and channel of the source they name, and a fallback that takes
/// every port no armed rule covers.
///
/// A patch declares the whole route set: it replaces the last patch's, and a
/// patch with none leaves the session routing nothing. Routing is wiring, so a
/// route names the nodes it feeds as a wire does: a target that is not
/// declared, or takes no MIDI, refuses the patch
/// ([`PatchError::Undeclared`], [`PatchError::Wire`]), as does a source that is
/// not an end of the session now ([`PatchError::NoSuchEnd`]). Several
/// `MidiRoutes` of one source are one: their rules are the union, and only one
/// of them may have a fallback ([`PatchError::TwoFallbacks`]).
/// [`every_input`](Self::every_input) and a [`from`](Self::from) of one input
/// name that input twice: their feeds are a union, and an event reaches a
/// target once.
///
/// A source that closes after the patch reads silence, and a rule whose
/// target key a later patch drops takes nothing until a patch declares the
/// key again.
#[must_use = "routes are part of a patch only once `Session::patch` takes them"]
#[derive(Clone, Debug)]
pub struct MidiRoutes<K>(RouteDecl<K>);

/// The rules and fallbacks one [`MidiRoutes`] declares for its source.
#[derive(Clone, Debug)]
pub(crate) struct RouteDecl<K> {
    from: RouteFrom<K>,
    rules: Vec<MidiRouteRule<K>>,
    fallbacks: Vec<K>,
}

impl<K> MidiRoutes<K> {
    /// The routes of every input port, virtual input and network peer, following
    /// ones opened and closed after the patch: a port that opens later is routed
    /// without a new patch.
    pub fn every_input() -> Self {
        Self::of(RouteFrom::EveryInput)
    }

    /// The routes of `source`, an input port, a virtual input or a peer by
    /// reference, or a
    /// [`Mention`] of an app node whose event outputs carry the input
    /// layout's ports ([`SessionBuilder::midi_groups`](crate::SessionBuilder::midi_groups)).
    pub fn from(source: impl RouteSource<K>) -> Self {
        Self::of(RouteFrom::Node(sealed::RouteSource::owner(source)))
    }

    fn of(from: RouteFrom<K>) -> Self {
        Self(RouteDecl {
            from,
            rules: Vec::new(),
            fallbacks: Vec::new(),
        })
    }

    /// Adds `rule`.
    pub fn rule(mut self, rule: MidiRouteRule<K>) -> Self {
        self.0.rules.push(rule);
        self
    }

    /// Sends every port no armed rule covers to `target`.
    pub fn fallback(mut self, target: &K) -> Self
    where
        K: Clone,
    {
        self.0.fallbacks.push(target.clone());
        self
    }
}

impl<K, G: PatchTarget> IntoPatch<K, G> for MidiRoutes<K> {
    fn add_to(self, patch: &mut Declarations<K, G>, _: Sealed) {
        patch.routes.0.push(self.0);
    }
}

/// What a patch's [`MidiRoutes`] declare.
#[derive(Debug)]
pub(crate) struct RouteDecls<K>(Vec<RouteDecl<K>>);

impl<K> Default for RouteDecls<K> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

/// The rules and the fallback of one source, as the session keeps them.
#[derive(Debug)]
pub(crate) struct RouteSet<K> {
    pub(crate) rules: Vec<MidiRouteRule<K>>,
    pub(crate) fallback: Option<K>,
}

impl<K> RouteDecls<K> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// The session ends the routes read.
    pub(crate) fn session_ends(&self) -> impl Iterator<Item = &SessionEnd> {
        self.0.iter().filter_map(|part| match &part.from {
            RouteFrom::Node(Owner::Session(end)) => Some(end),
            _ => None,
        })
    }
}

impl<K: Ord + Clone> RouteDecls<K> {
    /// The routes by source: one set for the `MidiRoutes` that share one.
    /// [`check`](Self::check) refuses a source with two fallbacks.
    pub(crate) fn into_sets(self) -> BTreeMap<RouteFrom<K>, RouteSet<K>> {
        let mut sets: BTreeMap<RouteFrom<K>, RouteSet<K>> = BTreeMap::new();
        for part in self.0 {
            let set = sets.entry(part.from).or_insert_with(|| RouteSet {
                rules: Vec::new(),
                fallback: None,
            });
            set.rules.extend(part.rules);
            set.fallback = part.fallbacks.into_iter().last().or(set.fallback.take());
        }
        sets
    }

    /// Refuses a route the declared nodes and the session cannot make, with
    /// nothing changed. `node_of` names the node a declared key has once the
    /// patch is applied, `end_of` the node a session end names now.
    ///
    /// # Errors
    ///
    /// [`PatchError::TwoFallbacks`], [`PatchError::NoSuchEnd`],
    /// [`PatchError::Undeclared`] and [`PatchError::Wire`] for a source or a
    /// target without an event output or input.
    pub(crate) fn check<F: PatchFloat>(
        &self,
        graph: &Graph<F>,
        pending: Pending<'_>,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        end_of: impl Fn(&SessionEnd) -> Option<NodeKey>,
    ) -> Result<(), PatchError<K>> {
        let mut with_fallback = BTreeSet::new();
        for part in &self.0 {
            for fallback in &part.fallbacks {
                if !with_fallback.insert(&part.from) {
                    return Err(PatchError::TwoFallbacks(fallback.clone()));
                }
            }
            let source = match &part.from {
                RouteFrom::EveryInput => None,
                RouteFrom::Node(Owner::App(key)) => Some((
                    node_of(key).ok_or_else(|| PatchError::Undeclared(key.clone()))?,
                    Owner::App(key.clone()),
                )),
                RouteFrom::Node(Owner::Session(end)) => Some((
                    end_of(end).ok_or_else(|| PatchError::NoSuchEnd(end.clone()))?,
                    Owner::Session(end.clone()),
                )),
            };
            let targets = part.rules.iter().flat_map(MidiRouteRule::targets);
            for target in targets.chain(&part.fallbacks) {
                let node = node_of(target).ok_or_else(|| PatchError::Undeclared(target.clone()))?;
                let to = EventInputPort::new(node, 0);
                let (checked, from) = match &source {
                    Some((source, owner)) => (
                        graph.check_event_wire(pending, EventOutputPort::new(*source, 0), to),
                        owner.clone(),
                    ),
                    None => (
                        graph.check_event_in(pending, to),
                        Owner::App(target.clone()),
                    ),
                };
                checked.map_err(|cause: ConnectError| PatchError::Wire {
                    ends: WireEnds::Event(from, 0, Owner::App(target.clone()), 0),
                    cause,
                })?;
            }
        }
        Ok(())
    }
}
