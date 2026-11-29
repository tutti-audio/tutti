//! The modulation a patch declares: checked against the patch's nodes before
//! anything changes, then kept by app key and lowered to the compile's
//! declarations for the session's modulation phase.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tutti_graph::{EventOutputPort, NodeKey, ParamRange, PassError};
use tutti_modulation::{
    Law, Polarity, ProgramCompileError, RouteDecl, RouteKey, Scale, SignalKind, SourceKey,
    TargetDecl, TargetKey, TimeSource,
};
use tutti_rt::{Mint, Param};
use tutti_units::{Bipolar, ParamAddr};

use super::wire::Role;
use super::{Kept, PatchError, Planned};
use crate::modulation::lower::Feed as Lowered;
use crate::modulation::patched::PatchedMods;
use crate::modulation::{OwnDeclarations, Problem, SourceName, TargetName};
use crate::patch::KeyError;
use crate::patch::{End, Feed, ModDecls, ModKind, PatchFloat, Placed};
use crate::{AppKey, Session};

/// What the last patch declared of one source: the key its derived node and
/// routes are known by, and what it was.
struct KeptSource<K> {
    key: SourceKey,
    kind: ModKind<K>,
}

/// What the last patch declared of one route: the key it is known by, and the
/// cells its depth and its scale's depth are read from.
struct KeptRoute {
    key: RouteKey,
    depth: Param<Bipolar>,
    scale: Option<Param<Bipolar>>,
}

/// The keys the compile reports, as the patch's keys: what a problem names.
struct Named<K> {
    targets: BTreeMap<TargetKey, End<K>>,
    sources: BTreeMap<SourceKey, K>,
    routes: BTreeMap<RouteKey, (K, End<K>)>,
}

impl<K> Default for Named<K> {
    fn default() -> Self {
        Self {
            targets: BTreeMap::new(),
            sources: BTreeMap::new(),
            routes: BTreeMap::new(),
        }
    }
}

/// The modulation of the last patch, by app key.
pub(super) struct KeptMods<K> {
    /// Names sources and routes.
    minted: Mint,
    sources: BTreeMap<K, KeptSource<K>>,
    routes: BTreeMap<(K, End<K>), KeptRoute>,
    named: Named<K>,
}

impl<K> Default for KeptMods<K> {
    fn default() -> Self {
        Self {
            minted: Mint::new(),
            sources: BTreeMap::new(),
            routes: BTreeMap::new(),
            named: Named::default(),
        }
    }
}

impl<K> KeptMods<K> {
    /// Whether the last patch declared any modulation.
    pub(super) fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.routes.is_empty() && self.named.targets.is_empty()
    }
}

/// The kinds a source's kind changes between: one kind keeps its source, another
/// is a new one.
#[derive(PartialEq, Eq)]
enum Class {
    Lfo,
    Macro,
    Follower,
    Envelope,
}

impl<K> ModKind<K> {
    fn class(&self) -> Class {
        match self {
            Self::Time(TimeSource::Lfo { .. }) => Class::Lfo,
            Self::Time(TimeSource::Macro { .. }) => Class::Macro,
            Self::Signal(SignalKind::Follower(_), _) => Class::Follower,
            Self::Signal(SignalKind::NoteEnvelope(_), _) => Class::Envelope,
        }
    }
}

/// Why a patch's modulation is refused, with nothing changed: the node an end
/// or a feed names is not declared, or a declaration is made twice.
fn declared_node<K: AppKey, F: PatchFloat>(
    planned: &Planned<K, F>,
    key: &K,
) -> Result<(), PatchError<K>> {
    if planned.at.contains_key(key) {
        Ok(())
    } else {
        Err(PatchError::Undeclared(key.clone()))
    }
}

/// What the patch's modulation resolves to once it is checked: the range of
/// each end a route, a range or an automation names.
pub(super) struct Resolved<K> {
    ends: BTreeMap<End<K>, ParamRange>,
}

/// Refuses the modulation `mods` declares when the patch's nodes cannot take
/// it, with nothing changed: a key no part declares, a param the declared node
/// is not the config type of, a second route, range or automation on one, and
/// an end with no range to take its depth of. What it accepts is resolved
/// here, once: each end's range.
pub(super) fn check_mods<K: AppKey, F: PatchFloat>(
    planned: &Planned<K, F>,
    kept: &Kept<K, F>,
    mods: &ModDecls<K>,
) -> Result<Resolved<K>, PatchError<K>> {
    let declaration = |key: &K| {
        planned
            .nodes
            .iter()
            .find(|p| &p.key == key)
            .map(|p| &p.declaration)
            .or_else(|| kept.nodes.get(key).map(|stored| &stored.declaration))
    };
    let config_type = |key: &K| -> Option<TypeId> {
        declaration(key)?
            .body
            .node()
            .map(|config| config.config_type())
    };
    let placed = |at: &Placed<K>| -> Result<(), PatchError<K>> {
        declared_node(planned, at.key())?;
        match at {
            Placed::Param { key, owner, .. } if config_type(key) != Some(*owner) => {
                Err(PatchError::NoSuchParam(at.end()))
            }
            #[cfg(feature = "plugin")]
            Placed::Plugin { key, .. }
                if declaration(key).is_none_or(|d| d.body.plugin().is_none()) =>
            {
                Err(PatchError::NoSuchParam(at.end()))
            }
            _ => Ok(()),
        }
    };
    let mut sources: BTreeMap<&K, bool> = BTreeMap::new();
    for m in &mods.modulators {
        if sources
            .insert(&m.key, matches!(m.kind, ModKind::Time(_)))
            .is_some()
        {
            return Err(PatchError::DuplicateKey(m.key.clone()));
        }
        if let ModKind::Signal(_, feed) = &m.kind {
            declared_node(planned, feed.key())?;
        }
    }
    let mut ranges = BTreeMap::new();
    for r in &mods.ranges {
        placed(&r.at)?;
        if ranges.insert(r.at.end(), r.bounds).is_some() {
            return Err(PatchError::DuplicateRange(r.at.end()));
        }
    }
    let mut ends = BTreeMap::new();
    // The end's range, refused when it has none.
    let mut resolve = |at: &Placed<K>| -> Result<(), PatchError<K>> {
        let end = at.end();
        let Some(range) = ranges.get(&end).copied().or(at.whole()) else {
            return Err(PatchError::NoRange(end));
        };
        ends.insert(end, range);
        Ok(())
    };
    let mut automated = BTreeSet::new();
    for a in &mods.automation {
        placed(&a.at)?;
        if !automated.insert(a.at.end()) {
            return Err(PatchError::DuplicateAutomation(a.at.end()));
        }
        resolve(&a.at)?;
    }
    let mut routed = BTreeSet::new();
    for r in &mods.routes {
        if !sources.contains_key(&r.source) {
            return Err(PatchError::Undeclared(r.source.clone()));
        }
        if let Some(scale) = &r.scale
            && !sources.get(&scale.source).copied().unwrap_or(false)
        {
            return Err(PatchError::Undeclared(scale.source.clone()));
        }
        placed(&r.at)?;
        if !routed.insert((&r.source, r.at.end())) {
            return Err(PatchError::DuplicateRoute {
                source: r.source.clone(),
                end: r.at.end(),
            });
        }
        resolve(&r.at)?;
    }
    for r in &mods.ranges {
        resolve(&r.at)?;
    }
    Ok(Resolved { ends })
}

impl<K: AppKey, F: PatchFloat> Kept<K, F> {
    /// The compile's key of `end`, on the node the patch committed for its key:
    /// a plugin's node is the one its install made.
    fn target(&self, end: &End<K>) -> TargetKey {
        match end {
            End::Param(key, addr) => {
                TargetKey::param(self.nodes[key].node.0, ParamAddr::from(*addr))
            }
            End::Mix(key) => TargetKey::mix(self.nodes[key].node.0),
            #[cfg(feature = "plugin")]
            End::Plugin(key, id) => TargetKey::param(self.nodes[key].node.0, ParamAddr::Id(*id)),
        }
    }

    /// What feeds a source, in the graph's nodes.
    fn lowered_feed(&self, feed: &Feed<K>) -> Lowered {
        match feed {
            Feed::Audio(key) => Lowered::Audio(self.at(key, Role::Strip)),
            Feed::Events(key, port) => {
                Lowered::Events(EventOutputPort::new(self.nodes[key].node, *port))
            }
        }
    }

    /// Keeps the modulation `mods` declares, after the patch's nodes are in
    /// the graph, and lowers it: a source keeps its key through a change of
    /// its values or its feed, and a source of another kind is a new one; a
    /// route keeps its key and its depth cells for as long as its source and
    /// end are declared. `None` when neither this patch nor the last declared
    /// any.
    pub(super) fn keep_mods(
        &mut self,
        mods: ModDecls<K>,
        resolved: &Resolved<K>,
    ) -> Option<PatchedMods> {
        if mods.is_empty() && self.mods.is_empty() {
            return None;
        }
        let mut old = std::mem::take(&mut self.mods);
        let mut next = KeptMods {
            minted: std::mem::take(&mut old.minted),
            ..KeptMods::default()
        };
        let mut time = Vec::new();
        let mut signals = Vec::new();
        let mut feeds = BTreeMap::new();
        for m in mods.modulators {
            let key = match old.sources.get(&m.key) {
                Some(kept) if kept.kind.class() == m.kind.class() => kept.key,
                _ => SourceKey(next.minted.mint().get()),
            };
            match &m.kind {
                ModKind::Time(source) => time.push((key, source.clone())),
                ModKind::Signal(kind, feed) => {
                    signals.push((key, *kind));
                    feeds.insert(key, self.lowered_feed(feed));
                }
            }
            next.named.sources.insert(key, m.key.clone());
            next.sources.insert(m.key, KeptSource { key, kind: m.kind });
        }
        let source_key = |next: &KeptMods<K>, key: &K| next.sources[key].key;
        let mut targets: BTreeMap<TargetKey, TargetDecl> = BTreeMap::new();
        // The target of an end `check_mods` resolved.
        let declare =
            |end: &End<K>, named: &mut Named<K>, targets: &mut BTreeMap<TargetKey, TargetDecl>| {
                let range = resolved.ends[end];
                let target = self.target(end);
                named.targets.insert(target, end.clone());
                targets.entry(target).or_insert(TargetDecl {
                    min: range.min(),
                    max: range.max(),
                    automation: None,
                });
                target
            };
        for r in &mods.ranges {
            declare(&r.at.end(), &mut next.named, &mut targets);
        }
        for a in &mods.automation {
            let target = declare(&a.at.end(), &mut next.named, &mut targets);
            targets
                .get_mut(&target)
                .expect("declared just above")
                .automation = Some(Arc::clone(&a.curve));
        }
        let mut routes = Vec::new();
        for r in mods.routes {
            let end = r.at.end();
            let id = (r.source.clone(), end.clone());
            let target = declare(&end, &mut next.named, &mut targets);
            let kept = old.routes.remove(&id);
            let (key, depth, scale_depth) = match kept {
                Some(kept) => (kept.key, kept.depth, kept.scale),
                None => (
                    RouteKey(next.minted.mint().get()),
                    Param::new(r.depth),
                    None,
                ),
            };
            depth.store(r.depth);
            let scale_depth = r.scale.as_ref().map(|scale| {
                let cell = scale_depth.unwrap_or_else(|| Param::new(scale.depth));
                cell.store(scale.depth);
                cell
            });
            let decl = RouteDecl {
                source: source_key(&next, &r.source),
                to: target,
                depth: depth.handle(),
                polarity: r.polarity,
                curve: r.curve,
                scale: r
                    .scale
                    .as_ref()
                    .zip(scale_depth.as_ref())
                    .map(|(scale, cell)| Scale {
                        source: source_key(&next, &scale.source),
                        depth: cell.handle(),
                        polarity: Polarity::Bipolar,
                        curve: Law::Linear,
                    }),
            };
            routes.push((key, decl));
            next.named.routes.insert(key, id.clone());
            next.routes.insert(
                id,
                KeptRoute {
                    key,
                    depth,
                    scale: scale_depth,
                },
            );
        }
        let declared = !next.is_empty() || !time.is_empty() || !signals.is_empty();
        self.mods = next;
        let decls = declared.then(|| OwnDeclarations {
            time,
            signals,
            routes,
            targets: targets.into_iter().collect(),
        });
        let mut patched = PatchedMods::default();
        patched.set(decls, feeds);
        Some(patched)
    }
}

/// One reason a patch's modulation is not doing what was declared, as
/// [`Session::modulation_problems`] lists it: the keys the patch declared it
/// under.
#[derive(Clone, Debug, PartialEq, Error)]
#[non_exhaustive]
pub enum ModProblem<K> {
    /// The declarations do not compile.
    #[error("modulation does not compile: {cause}")]
    Uncompilable {
        /// Why.
        cause: ProgramCompileError,
        /// The end the cause names, or the one of the route it names.
        at: Option<End<K>>,
    },
    /// A route from a source whose input is downstream of the route's own end:
    /// its edge would close a cycle. The patch refuses the cycles its own
    /// declarations make ([`PatchError::ModulationCycle`](crate::PatchError)); this
    /// one closes later, through an edge made by hand (`Graph::connect`) after
    /// the patch.
    #[error("the route from {source:?} into {end:?} closes a cycle")]
    Cycle {
        /// The route's source.
        source: K,
        /// The route's end.
        end: End<K>,
    },
    /// A param end whose node does not have the param now. The patch refuses a
    /// node of another config type
    /// ([`PatchError::NoSuchParam`](crate::PatchError)); this arises later, for a
    /// param the config declares only when it gives a value (an `Option` param
    /// left out), or a node swapped by hand.
    #[error("{end:?} is not a param its node declares")]
    NoSuchParam {
        /// The end.
        end: End<K>,
    },
    /// A mix end on a node with no pass: the dry side of the mix would be a
    /// guess.
    #[error("no mix without a pass at {end:?}: {error}")]
    Unplaced {
        /// The end.
        end: End<K>,
        /// What the node would need to declare.
        error: PassError,
    },
    /// A note envelope fed from an event output its node does not have.
    #[error("{source:?} has a feed it cannot take")]
    WrongFeed {
        /// The source.
        source: K,
    },
    /// An end the last apply could not resolve: no node, or a node not
    /// committed yet.
    #[error("{end:?} is unresolved after {waited:?}")]
    Unresolved {
        /// The end.
        end: End<K>,
        /// How long it has been unresolved, as of the last apply.
        waited: Duration,
    },
    /// A follower the last apply could not feed.
    #[error("{source:?} cannot be fed: its node is not there")]
    Unfed {
        /// The source.
        source: K,
    },
    /// The session's own declarations and the patch's both hold modulation.
    #[error("`mods_mut` and a patch both declare modulation")]
    TwoDeclarers,
}

impl<K: AppKey, C: crate::Clock> Session<K, C> {
    /// Why the modulation a patch declared is not doing what it says, by the
    /// keys it was declared under: a refusal, an end or a source still
    /// waiting for its node. Empty while it applies and every lane is built.
    #[must_use]
    pub fn modulation_problems(&self) -> Vec<ModProblem<K>> {
        let named = &self.declared.mods.named;
        let end = |name: &TargetName| match name {
            TargetName::Declared(target) => named.targets.get(target).cloned(),
            _ => None,
        };
        let source = |name: &SourceName| match name {
            SourceName::Declared(key) => named.sources.get(key).cloned(),
            _ => None,
        };
        self.mods
            .state
            .problems()
            .filter_map(|problem| {
                Some(match problem {
                    Problem::Uncompilable { cause, at } => ModProblem::Uncompilable {
                        cause: *cause,
                        at: at.as_ref().and_then(end),
                    },
                    Problem::Cycle { route, .. } => {
                        let (source, end) = named.routes.get(&RouteKey(route.get()))?.clone();
                        ModProblem::Cycle { source, end }
                    }
                    Problem::NoSuchParam { target } => {
                        ModProblem::NoSuchParam { end: end(target)? }
                    }
                    Problem::NoSuchEventInput { target } => {
                        ModProblem::NoSuchParam { end: end(target)? }
                    }
                    Problem::Unplaced { target, error } => ModProblem::Unplaced {
                        end: end(target)?,
                        error: *error,
                    },
                    Problem::WrongFeed { source: name } => ModProblem::WrongFeed {
                        source: source(name)?,
                    },
                    Problem::Unresolved { target, waited } => ModProblem::Unresolved {
                        end: end(target)?,
                        waited: *waited,
                    },
                    Problem::Unfed { source: name } => ModProblem::Unfed {
                        source: source(name)?,
                    },
                    Problem::TwoDeclarers => ModProblem::TwoDeclarers,
                })
            })
            .collect()
    }

    /// The node of the signal source declared under `key` (a follower's, a
    /// note envelope's): `None` for a time source, and while a signal source
    /// has no node yet.
    ///
    /// # Errors
    ///
    /// [`KeyError::Undeclared`] when the last patch declared no source under
    /// `key`.
    pub fn modulator_node(&self, key: &K) -> Result<Option<NodeKey>, KeyError<K>> {
        let Some(source) = self.declared.mods.sources.get(key) else {
            return Err(KeyError::Undeclared(key.clone()));
        };
        Ok(self
            .mods
            .state
            .source_node(crate::modulation::source_id(source.key)))
    }
}
