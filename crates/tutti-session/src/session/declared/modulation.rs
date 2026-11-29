//! The modulation a patch declares: checked against the patch's nodes before
//! anything changes, then kept by app key and lowered to the compile's
//! declarations for the session's modulation phase.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tutti_graph::{EventOutputPort, NodeKey, PassError};
use tutti_modulation::{
    Law, Polarity, ProgramCompileError, RouteDecl, RouteKey, RouteSource, Scale, SignalKey,
    SignalKind, TargetDecl, TargetKey, TimeKey, TimeSource,
};
use tutti_rt::Param;
use tutti_units::ParamRange;
use tutti_units::{Bipolar, ParamAddr};

use super::wire::{KeptWire, Role};
use super::{Kept, PatchError, Planned};
use crate::modulation::lower::Feed as Lowered;
use crate::modulation::patched::{Live, PatchedMods};
use crate::modulation::{AutomationTake, OpenTake, Problem};
use crate::patch::KeyError;
use crate::patch::{
    ChannelEnds, Curve, End, Feed, ModDecls, ModEnd, ModKind, PatchFloat, Placed, WireId, end_of,
};
use crate::value::{
    Automation, Bounds, Declared, DepthKey, DepthSlot, Edited, Field, PublishedSlot, ShapeKey,
    SlotId, SourceRef, ValueTable,
};
use crate::{
    AppKey, AutomationTarget, ChannelEdge, CurveTarget, DepthTarget, PolarityTarget, RangeTarget,
    Session,
};

/// What the last patch declared of one source: the key its derived node and
/// routes are known by, and what it was.
struct KeptSource<K> {
    key: SourceRef,
    kind: ModKind<K>,
}

/// The values the last patch declared of one route: what a patch compares
/// its own against, whatever the app wrote since.
#[derive(Clone, Copy, PartialEq)]
struct RouteValues {
    depth: Bipolar,
    scale_depth: Option<Bipolar>,
    polarity: Polarity,
    curve: Law,
    scale_polarity: Option<Polarity>,
}

/// A scale's polarity cell and the slot its writes are staged in.
type ScalePolarity = (Arc<Declared<Polarity>>, Arc<PublishedSlot<Field<Polarity>>>);

/// What the last patch declared of one route: the key it is known by, the
/// cells its values are read from and written to, the values it declared
/// them at, and the target they are named by.
struct KeptRoute {
    key: RouteKey,
    depth: Param<Bipolar>,
    scale: Option<Param<Bipolar>>,
    polarity: Arc<Declared<Polarity>>,
    curve: Arc<Declared<Law>>,
    /// The staging slots of `polarity` and `curve`, registered again by every
    /// patch so a write not yet published stands.
    polarity_slot: Arc<PublishedSlot<Field<Polarity>>>,
    curve_slot: Arc<PublishedSlot<Field<Law>>>,
    /// The scale's polarity cell and its staging slot, while the route is
    /// scaled.
    scale_polarity: Option<ScalePolarity>,
    declared: RouteValues,
    target: TargetKey,
}

/// What the last patch declared of one range: its cell, the bounds it declared
/// the cell at, and the target they are named by.
struct KeptRange {
    cell: Arc<Bounds>,
    declared: ParamRange,
    target: TargetKey,
}

/// What the last patch declared of one automation: its cell and curve, whether
/// a take is open on it, and the take.
struct KeptAutomation {
    target: TargetKey,
    curve: Curve,
    open: Arc<Declared<bool>>,
    take: Option<Box<dyn OpenTake>>,
}

/// The keys the compile reports, as the patch's keys: what a problem names.
struct Named<K> {
    targets: BTreeMap<TargetKey, End<K>>,
    /// The signal sources: the only ones a problem names.
    sources: BTreeMap<SignalKey, K>,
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
    sources: BTreeMap<K, KeptSource<K>>,
    routes: BTreeMap<(K, End<K>), KeptRoute>,
    /// The target each declared range's value is named by.
    ranges: BTreeMap<End<K>, KeptRange>,
    automation: BTreeMap<End<K>, KeptAutomation>,
    /// The key the compile is given for each wire whose gain is an end: minted
    /// once, kept for as long as the wire is declared.
    edges: BTreeMap<ChannelEnds<K>, u64>,
    /// The inverse of `edges`, with the edge each wire is now.
    edge_refs: BTreeMap<u64, ChannelEdge>,
    /// Set by a write to a declared value: the patch's declarations are read
    /// again at the next apply.
    edited: Edited,
    /// What this keeping registered in the value table.
    slots: Vec<SlotId>,
    named: Named<K>,
}

impl<K> Default for KeptMods<K> {
    fn default() -> Self {
        Self {
            sources: BTreeMap::new(),
            routes: BTreeMap::new(),
            ranges: BTreeMap::new(),
            automation: BTreeMap::new(),
            edges: BTreeMap::new(),
            edge_refs: BTreeMap::new(),
            edited: Edited::default(),
            slots: Vec::new(),
            named: Named::default(),
        }
    }
}

impl<K> KeptMods<K> {
    /// Finishes the takes that are finished: each finish is its automation's
    /// value from then on.
    pub(super) fn close_takes(&mut self) {
        for automation in self.automation.values_mut() {
            if automation
                .take
                .as_mut()
                .is_some_and(|take| take.is_finished())
                && let Some(take) = automation.take.take()
            {
                take.finish_into(&*automation.curve.cell);
                automation.open.set(false);
            }
        }
    }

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
    wires: &BTreeMap<WireId<K>, KeptWire>,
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
            // A patch keeps one edge, direct or feedback, on a pair of ports
            // (`Graph::held_edge_id_in`), so the ends name the wire.
            Placed::Gain(ends) if !wires.keys().any(|id| id.is_channel(ends)) => {
                Err(PatchError::NoSuchWire(at.end()))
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
        // A scale takes a time source on both sides.
        if let Some(scale) = &r.scale {
            for time in [&scale.source, &r.source] {
                match sources.get(time) {
                    None => return Err(PatchError::Undeclared(time.clone())),
                    Some(false) => return Err(PatchError::NotATimeSource(time.clone())),
                    Some(true) => {}
                }
            }
        }
        placed(&r.at)?;
        if !routed.insert((&r.source, r.at.end())) {
            return Err(PatchError::DuplicateRoute {
                from: r.source.clone(),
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
    /// What feeds a source, in the graph's nodes.
    fn lowered_feed(&self, feed: &Feed<K>) -> Lowered {
        match feed {
            Feed::Audio(key) => Lowered::Audio(self.at(key, Role::Strip)),
            Feed::Events(key, port) => {
                Lowered::Events(EventOutputPort::new(self.nodes[key].node, *port))
            }
        }
    }

    /// The compile's key for the end `at`, which names its values too, on the
    /// nodes the patch committed (a plugin's node is the one
    /// its install made). A wire's gain is
    /// keyed by a number minted for the wire and kept while it is declared.
    fn target(
        &self,
        at: &Placed<K>,
        old: &BTreeMap<ChannelEnds<K>, u64>,
        mint: &dyn Fn() -> u64,
        next: &mut KeptMods<K>,
    ) -> TargetKey {
        match at {
            Placed::Param { key, addr, .. } => {
                TargetKey::param(self.at(key, Role::Node).0, ParamAddr::from(*addr))
            }
            Placed::Mix(key) => TargetKey::mix(self.at(key, Role::Node).0),
            Placed::Gain(ends) => {
                let (from, to) = ends.resolve(Role::Strip, |key, role| self.at(key, role));
                let edge = ChannelEdge::new(from, to);
                let key = match next.edges.get(ends).or_else(|| old.get(ends)) {
                    Some(&key) => key,
                    None => mint(),
                };
                next.edges.insert(ends.clone(), key);
                next.edge_refs.insert(key, edge);
                TargetKey::edge(key)
            }
            // A plugin's node is the one its install made, once the patch's
            // nodes are in the graph.
            #[cfg(feature = "plugin")]
            Placed::Plugin { key, id } => {
                TargetKey::param(self.at(key, Role::Node).0, ParamAddr::Id(*id))
            }
        }
    }

    /// Keeps the modulation `mods` declares, after the patch's nodes are in
    /// the graph, and lowers it: a source keeps its key through a change of
    /// its values or its feed, and a source of another kind is a new one; a
    /// route keeps its key and its value cells for as long as its source and
    /// end are declared. Each declared value is registered in `table` as the
    /// target that writes it.
    ///
    /// A patch writes a declared value (a route's depth, polarity and curve,
    /// a scale's depth, a range, an automation's curve) only when its route,
    /// range or automation is new, or its source is, or the value differs from
    /// the one the last patch declared; otherwise the cell keeps what it holds,
    /// an app's write included, and so does a write staged and not yet
    /// published (the staging slot is kept). A value the patch changes
    /// replaces both the cell's and a staged write against it. `None` when
    /// neither this patch nor the last declared any.
    pub(super) fn keep_mods(
        &mut self,
        mods: ModDecls<K>,
        resolved: &Resolved<K>,
        table: &ValueTable,
        mint: &dyn Fn() -> u64,
    ) -> Option<PatchedMods> {
        if mods.is_empty() && self.mods.is_empty() {
            return None;
        }
        let mut old = std::mem::take(&mut self.mods);
        table.unprovide(&old.slots);
        let old_edges = std::mem::take(&mut old.edges);
        let mut next = KeptMods {
            edited: Arc::clone(&old.edited),
            ..KeptMods::default()
        };
        let mut live = Live::default();
        let mut time = Vec::new();
        let mut signals = Vec::new();
        let mut feeds = BTreeMap::new();
        // The sources that are new: a route from one declares its values anew.
        let mut fresh = BTreeSet::new();
        for m in mods.modulators {
            let kept = old
                .sources
                .get(&m.key)
                .filter(|kept| kept.kind.class() == m.kind.class())
                .map(|kept| kept.key);
            let mut new = || {
                fresh.insert(m.key.clone());
                mint()
            };
            let key = match &m.kind {
                ModKind::Time(source) => {
                    let key = kept
                        .and_then(SourceRef::time)
                        .unwrap_or_else(|| TimeKey(new()));
                    time.push((key, source.clone()));
                    SourceRef::Time(key)
                }
                ModKind::Signal(kind, feed) => {
                    let key = kept
                        .and_then(SourceRef::signal)
                        .unwrap_or_else(|| SignalKey(new()));
                    signals.push((key, *kind));
                    feeds.insert(key, self.lowered_feed(feed));
                    next.named.sources.insert(key, m.key.clone());
                    SourceRef::Signal(key)
                }
            };
            next.sources.insert(m.key, KeptSource { key, kind: m.kind });
        }
        let mut targets: BTreeMap<TargetKey, TargetDecl> = BTreeMap::new();
        // The target of an end `check_mods` resolved.
        let declare = |at: &Placed<K>,
                       next: &mut KeptMods<K>,
                       targets: &mut BTreeMap<TargetKey, TargetDecl>|
         -> TargetKey {
            let end = at.end();
            let target = self.target(at, &old_edges, mint, next);
            let range = resolved.ends[&end];
            next.named.targets.insert(target, end);
            targets.entry(target).or_insert(TargetDecl {
                range,
                automation: None,
            });
            target
        };
        let mut slots = Vec::new();
        for r in &mods.ranges {
            let target = declare(&r.at, &mut next, &mut targets);
            let declared = r.bounds;
            let end = r.at.end();
            let bounds = match old.ranges.remove(&end) {
                Some(kept) => {
                    if kept.declared != declared {
                        kept.cell.set(declared);
                    }
                    kept.cell
                }
                None => Declared::new(declared, &next.edited),
            };
            let decl = targets.get_mut(&target).expect("declared just above");
            decl.range = bounds.get();
            let id = SlotId::Range(target);
            (r.provide)(table, id, Arc::clone(&bounds));
            slots.push(id);
            live.bounds.insert(target, Arc::clone(&bounds));
            next.ranges.insert(
                end,
                KeptRange {
                    cell: bounds,
                    declared,
                    target,
                },
            );
        }
        for a in &mods.automation {
            let target = declare(&a.at, &mut next, &mut targets);
            let end = a.at.end();
            let id = SlotId::Automation(target);
            let kept = old.automation.remove(&end);
            let curve = (a.make)(
                &next.edited,
                table,
                id,
                kept.as_ref().map(|kept| &kept.curve),
            );
            let cell = Arc::clone(&curve.cell);
            slots.push(id);
            let take = kept.and_then(|kept| kept.take);
            let open = Declared::new(take.is_some(), &next.edited);
            targets
                .get_mut(&target)
                .expect("declared just above")
                .automation = take.is_none().then(|| cell.curve());
            live.automation
                .insert(target, (Arc::clone(&cell), Arc::clone(&open)));
            next.automation.insert(
                end,
                KeptAutomation {
                    target,
                    curve,
                    open,
                    take,
                },
            );
        }
        let mut routes = Vec::new();
        for r in mods.routes {
            let end = r.at.end();
            let id = (r.source.clone(), end.clone());
            let target = declare(&r.at, &mut next, &mut targets);
            let kept = old.routes.remove(&id);
            let declared = RouteValues {
                depth: r.depth,
                scale_depth: r.scale.as_ref().map(|scale| scale.depth),
                polarity: r.polarity,
                curve: r.curve,
                scale_polarity: r.scale.as_ref().map(|scale| scale.polarity),
            };
            // The values the patch writes: all of a new route's, and of one
            // whose source (or scale's) is new, else those that changed.
            let renewed = fresh.contains(&r.source)
                || r.scale.as_ref().is_some_and(|s| fresh.contains(&s.source));
            let (key, depth, scale_depth, polarity, curve, kept_scale_polarity, last) = match kept {
                Some(kept) => (
                    kept.key,
                    kept.depth,
                    kept.scale,
                    (kept.polarity, kept.polarity_slot),
                    (kept.curve, kept.curve_slot),
                    kept.scale_polarity,
                    (!renewed).then_some(kept.declared),
                ),
                None => {
                    let polarity = Declared::new(r.polarity, &next.edited);
                    let curve = Declared::new(r.curve, &next.edited);
                    (
                        RouteKey(mint()),
                        Param::new(r.depth),
                        None,
                        (Arc::clone(&polarity), PublishedSlot::new(Field(polarity))),
                        (Arc::clone(&curve), PublishedSlot::new(Field(curve))),
                        None,
                        None,
                    )
                }
            };
            let ((polarity, polarity_slot), (curve, curve_slot)) = (polarity, curve);
            if last.is_none_or(|last| last.depth != declared.depth) {
                depth.store(declared.depth);
            }
            if last.is_none_or(|last| last.polarity != declared.polarity) {
                polarity_slot.discard_pending();
                polarity.set(declared.polarity);
            }
            if last.is_none_or(|last| last.curve != declared.curve) {
                curve_slot.discard_pending();
                curve.set(declared.curve);
            }
            let scale_depth = r.scale.as_ref().map(|scale| {
                let (cell, made) = match scale_depth {
                    Some(cell) => (cell, false),
                    None => (Param::new(scale.depth), true),
                };
                if made || last.is_none_or(|last| last.scale_depth != declared.scale_depth) {
                    cell.store(scale.depth);
                }
                cell
            });
            let source = next.sources[&r.source].key;
            let scale_polarity = declared.scale_polarity.map(|value| {
                let (made, (cell, slot)) = match kept_scale_polarity {
                    Some(kept) => (false, kept),
                    None => {
                        let cell = Declared::new(value, &next.edited);
                        (true, (Arc::clone(&cell), PublishedSlot::new(Field(cell))))
                    }
                };
                if made || last.is_none_or(|last| last.scale_polarity != declared.scale_polarity) {
                    slot.discard_pending();
                    cell.set(value);
                }
                (cell, slot)
            });
            let shape = ShapeKey::Route(key);
            let [depth_slot, polarity_id, curve_id] = [
                SlotId::RouteDepth(DepthKey(source, target)),
                SlotId::RoutePolarity(shape),
                SlotId::RouteCurve(shape),
            ];
            table.provide(
                depth_slot,
                Arc::new(DepthSlot(depth.handle())) as crate::value::SlotCell<Bipolar>,
            );
            table.provide_staged(polarity_id, Arc::clone(&polarity_slot));
            table.provide_staged(curve_id, Arc::clone(&curve_slot));
            slots.extend([depth_slot, polarity_id, curve_id]);
            if let Some((_, slot)) = scale_polarity.as_ref() {
                let id = SlotId::RoutePolarity(ShapeKey::Scale(key));
                table.provide_staged(id, Arc::clone(slot));
                slots.push(id);
            }
            live.shapes
                .insert(key, (Arc::clone(&polarity), Arc::clone(&curve)));
            let decl =
                RouteDecl {
                    source: match source {
                        // `check_mods` resolved a scale's source, and a scaled
                        // route's own, as time sources.
                        SourceRef::Time(key) => RouteSource::Time {
                            key,
                            scale: r.scale.as_ref().zip(scale_depth.as_ref()).map(
                                |(scale, cell)| Scale {
                                    source: next.sources[&scale.source]
                                        .key
                                        .time()
                                        .expect("checked: a scale's source is a time source"),
                                    depth: cell.handle(),
                                    polarity: scale_polarity
                                        .as_ref()
                                        .map_or(Polarity::Bipolar, |(cell, _)| cell.get()),
                                    curve: Law::Linear,
                                },
                            ),
                        },
                        SourceRef::Signal(key) => RouteSource::Signal(key),
                    },
                    to: target,
                    depth: depth.handle(),
                    polarity: polarity.get(),
                    curve: curve.get(),
                };
            if let Some((cell, _)) = &scale_polarity {
                live.scale_polarities.insert(key, Arc::clone(cell));
            }
            routes.push((key, decl));
            next.named.routes.insert(key, id.clone());
            next.routes.insert(
                id,
                KeptRoute {
                    key,
                    depth,
                    scale: scale_depth,
                    polarity,
                    curve,
                    polarity_slot,
                    curve_slot,
                    scale_polarity,
                    declared,
                    target,
                },
            );
        }
        let edges = next.edge_refs.clone();
        next.slots = slots;
        let edited = Arc::clone(&next.edited);
        self.mods = next;
        Some(PatchedMods {
            time,
            signals,
            routes,
            targets: targets.into_iter().collect(),
            feeds,
            edges,
            live,
            edited,
            dirty: true,
        })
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
}

/// Why a write or a take by `(K, end)` found nothing declared to write to: the
/// last patch declared no such route, range or automation.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ModTargetError<K> {
    /// No route from the modulator into the end.
    #[error("no route from {modulator:?} into {end:?} is declared")]
    NoRoute {
        /// The route's source.
        modulator: K,
        /// The route's end.
        end: End<K>,
    },
    /// The route from the modulator into the end has no scale.
    #[error("the route from {modulator:?} into {end:?} has no scale")]
    NoScale {
        /// The route's source.
        modulator: K,
        /// The route's end.
        end: End<K>,
    },
    /// The end has no declared range.
    #[error("{0:?} has no declared range")]
    NoRange(End<K>),
    /// The end has no declared automation.
    #[error("{0:?} has no declared automation")]
    NoAutomation(End<K>),
}

/// A declared route as its values are named: its source, itself, and the
/// target it drives.
struct RouteIds {
    source: SourceRef,
    route: RouteKey,
    target: TargetKey,
}

impl<K: AppKey, C: crate::Clock> Session<K, C> {
    /// The route the last patch declared from `source` into `end`, as its
    /// values are named.
    fn route_ids<E: ModEnd<K>>(&self, source: &K, end: &E) -> Result<RouteIds, ModTargetError<K>> {
        let end = end_of(end);
        let mods = &self.declared.mods;
        let route = mods.routes.get(&(source.clone(), end.clone()));
        match (route, mods.sources.get(source)) {
            (Some(route), Some(declared)) => Ok(RouteIds {
                source: declared.key,
                route: route.key,
                target: route.target,
            }),
            _ => Err(ModTargetError::NoRoute {
                modulator: source.clone(),
                end,
            }),
        }
    }

    /// The depth of the route the last patch declared from `source` into
    /// `end`, a fraction of the end's range. A write lands at once and plans
    /// nothing, and stands until a patch declares another depth than the last
    /// patch did.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoRoute`] when the last patch declared no such route.
    pub fn depth_of<E: ModEnd<K>>(
        &self,
        source: &K,
        end: &E,
    ) -> Result<DepthTarget, ModTargetError<K>> {
        let ids = self.route_ids(source, end)?;
        Ok(DepthTarget::new(DepthKey(ids.source, ids.target)))
    }

    /// The polarity of the route the last patch declared from `source` into
    /// `end`. A write stands until a patch declares another polarity than the
    /// last patch did.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoRoute`] when the last patch declared no such route.
    pub fn polarity_of<E: ModEnd<K>>(
        &self,
        source: &K,
        end: &E,
    ) -> Result<PolarityTarget, ModTargetError<K>> {
        Ok(PolarityTarget::new(ShapeKey::Route(
            self.route_ids(source, end)?.route,
        )))
    }

    /// The polarity of the scale of the route the last patch declared from
    /// `source` into `end`: how the scale's source maps onto the scale.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoRoute`] when the last patch declared no such route,
    /// [`ModTargetError::NoScale`] when the route is not scaled.
    pub fn scale_polarity_of<E: ModEnd<K>>(
        &self,
        source: &K,
        end: &E,
    ) -> Result<PolarityTarget, ModTargetError<K>> {
        let ids = self.route_ids(source, end)?;
        let scaled = self
            .declared
            .mods
            .routes
            .get(&(source.clone(), end_of(end)))
            .is_some_and(|route| route.scale.is_some());
        if scaled {
            Ok(PolarityTarget::new(ShapeKey::Scale(ids.route)))
        } else {
            Err(ModTargetError::NoScale {
                modulator: source.clone(),
                end: end_of(end),
            })
        }
    }

    /// The law of the route the last patch declared from `source` into `end`.
    /// A write stands until a patch declares another law than the last patch
    /// did.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoRoute`] when the last patch declared no such route.
    pub fn curve_of<E: ModEnd<K>>(
        &self,
        source: &K,
        end: &E,
    ) -> Result<CurveTarget, ModTargetError<K>> {
        Ok(CurveTarget::new(ShapeKey::Route(
            self.route_ids(source, end)?.route,
        )))
    }

    /// The range the last patch declared on `end`, in the end's unit. A write
    /// stands until a patch declares another range than the last patch did.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoRange`] when the last patch declared none on `end`.
    pub fn range_of<E: ModEnd<K>>(
        &self,
        end: &E,
    ) -> Result<RangeTarget<E::Unit>, ModTargetError<K>> {
        let end = end_of(end);
        let target = self
            .declared
            .mods
            .ranges
            .get(&end)
            .map(|range| range.target);
        target
            .map(RangeTarget::new)
            .ok_or(ModTargetError::NoRange(end))
    }

    /// The automation the last patch declared on `end`, whose value a finished
    /// take ([`record_automation`](Self::record_automation)) writes. A write
    /// or a finished take stands until a patch declares another curve than
    /// the last patch did.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoAutomation`] when the last patch declared none on
    /// `end`.
    pub fn automation_of<E: ModEnd<K>>(
        &self,
        end: &E,
    ) -> Result<AutomationTarget<E::Unit>, ModTargetError<K>> {
        let end = end_of(end);
        self.declared
            .mods
            .automation
            .get(&end)
            .map(|kept| AutomationTarget::new(kept.target))
            .ok_or(ModTargetError::NoAutomation(end))
    }

    /// Opens a recording take on `end`'s declared automation: until it is
    /// finished the knob plays, then its trajectory is the automation's value
    /// ([`automation_of`](Self::automation_of)),
    /// for the app to declare again in its next patch. A patch that declares
    /// the automation again before then writes its own curve and keeps the
    /// take. A take recorded while one is open replaces it, and the open
    /// one's recording is dropped.
    ///
    /// # Errors
    ///
    /// [`ModTargetError::NoAutomation`] when the last patch declared none on
    /// `end`, or declared it in another unit (an end kept from a node its key
    /// no longer names); the take is dropped.
    pub fn record_automation<E: ModEnd<K>>(
        &mut self,
        end: &E,
        take: AutomationTake<E::Unit>,
    ) -> Result<(), ModTargetError<K>> {
        let end = end_of(end);
        match self.declared.mods.automation.get_mut(&end) {
            Some(kept) if kept.curve.cell.as_any().is::<Automation<E::Unit>>() => {
                kept.take = Some(Box::new(take));
                kept.open.set(true);
                Ok(())
            }
            _ => Err(ModTargetError::NoAutomation(end)),
        }
    }

    /// The open take on `end`, to feed its recorder; `None` when no take is
    /// open on it.
    pub fn automation_take_mut<E: ModEnd<K>>(
        &mut self,
        end: &E,
    ) -> Option<&mut AutomationTake<E::Unit>> {
        self.declared
            .mods
            .automation
            .get_mut(&end_of(end))?
            .take
            .as_mut()?
            .as_any_mut()
            .downcast_mut()
    }

    /// Why the modulation a patch declared is not doing what it says, by the
    /// keys it was declared under: a refusal, an end or a source still
    /// waiting for its node. Empty while it applies and every lane is built.
    #[must_use]
    pub fn modulation_problems(&self) -> Vec<ModProblem<K>> {
        self.mods
            .state
            .problems()
            .filter_map(|problem| self.declared.mod_problem(problem))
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
        Ok(source
            .key
            .signal()
            .and_then(|key| self.mods.state.source_node(key)))
    }
}

impl<K: Clone + Ord, F: PatchFloat> Kept<K, F> {
    /// `problem` by the keys the last patch declared its targets, routes and
    /// sources under: what both the problems list and the update's events
    /// report. `None` for a problem whose target, route or source the patch
    /// does not name.
    pub(crate) fn mod_problem(&self, problem: &Problem) -> Option<ModProblem<K>> {
        let named = &self.mods.named;
        let end = |target: &TargetKey| named.targets.get(target).cloned();
        let source = |key: &SignalKey| named.sources.get(key).cloned();
        Some(match problem {
            Problem::Uncompilable { cause, at } => ModProblem::Uncompilable {
                cause: *cause,
                at: at.as_ref().and_then(end),
            },
            Problem::Cycle { route, .. } => {
                let (source, end) = named.routes.get(route)?.clone();
                ModProblem::Cycle { source, end }
            }
            Problem::NoSuchParam { target } | Problem::NoSuchEventInput { target } => {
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
        })
    }
}
