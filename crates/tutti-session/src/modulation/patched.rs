//! The modulation a patch declares, as the session's modulation phase applies
//! it: the declarations lowered to `tutti_modulation`'s, with what feeds each
//! signal source, rebuilt by every patch.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_buffers::Float;
use tutti_graph::{EdgeId, Editor};
use tutti_modulation::{
    Declarations, Law, Polarity, RouteDecl, RouteKey, RouteSource, SignalKey, SignalKind,
    TargetDecl, TargetKey, TimeKey, TimeSource,
};

use super::lower::Feed;
use crate::ChannelEdge;
use crate::graph::Graph;
use crate::value::{AutomationCell, Bounds, Declared, Edited};

/// The values of a patch's declarations the app writes between patches: the
/// fields their targets write, which the next apply reads again.
#[derive(Default)]
pub(crate) struct Live {
    /// Each route's polarity and law.
    pub(crate) shapes: BTreeMap<RouteKey, (Arc<Declared<Polarity>>, Arc<Declared<Law>>)>,
    /// Each scaled route's scale polarity.
    pub(crate) scale_polarities: BTreeMap<RouteKey, Arc<Declared<Polarity>>>,
    /// Each declared range.
    pub(crate) bounds: BTreeMap<TargetKey, Arc<Bounds>>,
    /// Each declared automation's curve, and whether a take is open on it
    /// (the knob plays until it finishes).
    pub(crate) automation: BTreeMap<TargetKey, (Arc<dyn AutomationCell>, Arc<Declared<bool>>)>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").finish_non_exhaustive()
    }
}

/// A patch's modulation, in the compile's terms.
#[derive(Debug, Default)]
pub(crate) struct PatchedMods {
    pub(crate) time: Vec<(TimeKey, TimeSource)>,
    pub(crate) signals: Vec<(SignalKey, SignalKind)>,
    pub(crate) routes: Vec<(RouteKey, RouteDecl)>,
    pub(crate) targets: Vec<(TargetKey, TargetDecl)>,
    /// What feeds each signal source.
    pub(crate) feeds: BTreeMap<SignalKey, Feed>,
    /// The edge each wire-gain target key names.
    pub(crate) edges: BTreeMap<u64, ChannelEdge>,
    pub(crate) live: Live,
    /// Set by a write to a declared value: the declarations are read again.
    pub(crate) edited: Edited,
    /// Set by a patch: the declarations are applied at the next update.
    pub(crate) dirty: bool,
}

impl PatchedMods {
    /// Whether the patch declares no modulation.
    pub(crate) fn is_empty(&self) -> bool {
        self.time.is_empty()
            && self.signals.is_empty()
            && self.routes.is_empty()
            && self.targets.is_empty()
    }

    /// Whether a patch declared, or a value was written, since the last call.
    pub(crate) fn take_dirty(&mut self) -> bool {
        if self.edited.swap(false, Ordering::AcqRel) {
            self.read_live();
            self.dirty = true;
        }
        std::mem::take(&mut self.dirty)
    }

    /// Reads the written fields into the declarations.
    fn read_live(&mut self) {
        for (key, route) in &mut self.routes {
            if let Some((polarity, curve)) = self.live.shapes.get(key) {
                route.polarity = polarity.get();
                route.curve = curve.get();
            }
            if let (
                RouteSource::Time {
                    scale: Some(scale), ..
                },
                Some(polarity),
            ) = (&mut route.source, self.live.scale_polarities.get(key))
            {
                scale.polarity = polarity.get();
            }
        }
        for (key, target) in &mut self.targets {
            if let Some(bounds) = self.live.bounds.get(key) {
                target.range = bounds.get();
            }
            if let Some((cell, open)) = self.live.automation.get(key) {
                target.automation = (!open.get()).then(|| cell.curve());
            }
        }
    }

    /// The declarations the compile takes.
    pub(crate) fn declarations(&self) -> Declarations<'_> {
        Declarations {
            time: &self.time,
            signals: &self.signals,
            routes: &self.routes,
            targets: &self.targets,
        }
    }
}

impl PatchedMods {
    /// The target `route` drives.
    pub(crate) fn route_target(&self, route: RouteKey) -> Option<TargetKey> {
        let (_, decl) = self.routes.iter().find(|(k, _)| *k == route)?;
        Some(decl.to)
    }

    /// The edge a target key of an edge names: the edge `editor` holds on its
    /// ports, by the rule the graph's own edge readers use.
    pub(super) fn edge_of<F: Float>(&self, key: u64, editor: &Editor<F>) -> Option<EdgeId> {
        Graph::<F>::held_edge_id_in(editor, self.edges.get(&key).copied()?)
    }

    /// What feeds source `source`.
    pub(super) fn feed_of(&self, source: SignalKey) -> Option<Feed> {
        self.feeds.get(&source).copied()
    }
}
