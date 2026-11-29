//! The modulation a patch declares, as the session's modulation phase applies
//! it: the declarations lowered to `tutti_modulation`'s, with what feeds each
//! signal source, rebuilt by every patch.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tutti_buffers::Float;
use tutti_graph::{EdgeId, Editor};
use tutti_modulation::{Declarations, Law, Polarity, RouteKey, SourceKey, TargetKey};

use super::OwnDeclarations;
use super::lower::Feed;
use super::state::{Names, SourceName, TargetName};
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
    decls: Option<OwnDeclarations>,
    feeds: BTreeMap<SourceKey, Feed>,
    /// The edge each wire-gain target key names.
    edges: BTreeMap<u64, ChannelEdge>,
    live: Live,
    /// Set by a write to a declared value: the declarations are read again.
    edited: Edited,
    /// Set by a patch: the declarations are applied at the next update.
    dirty: bool,
}

impl PatchedMods {
    /// Holds what a patch declared, to be applied.
    pub(crate) fn set(
        &mut self,
        decls: Option<OwnDeclarations>,
        feeds: BTreeMap<SourceKey, Feed>,
        edges: BTreeMap<u64, ChannelEdge>,
        live: Live,
        edited: Edited,
    ) {
        self.decls = decls;
        self.feeds = feeds;
        self.edges = edges;
        self.live = live;
        self.edited = edited;
        self.dirty = true;
    }

    /// Whether the patch declares no modulation.
    pub(crate) fn is_empty(&self) -> bool {
        self.decls.is_none()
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
        let Some(decls) = &mut self.decls else { return };
        for (key, route) in &mut decls.routes {
            if let Some((polarity, curve)) = self.live.shapes.get(key) {
                route.polarity = polarity.get();
                route.curve = curve.get();
            }
            if let (Some(scale), Some(polarity)) =
                (&mut route.scale, self.live.scale_polarities.get(key))
            {
                scale.polarity = polarity.get();
            }
        }
        for (key, target) in &mut decls.targets {
            if let Some(bounds) = self.live.bounds.get(key) {
                (target.min, target.max) = bounds.get();
            }
            if let Some((cell, open)) = self.live.automation.get(key) {
                target.automation = (!open.get()).then(|| cell.curve());
            }
        }
    }

    /// The declarations the compile takes.
    pub(crate) fn declarations(&self) -> Declarations<'_> {
        self.decls.as_ref().map_or(
            Declarations {
                time: &[],
                signals: &[],
                routes: &[],
                targets: &[],
            },
            OwnDeclarations::borrow,
        )
    }
}

impl Names for PatchedMods {
    fn target_name(&self, key: TargetKey) -> Option<TargetName> {
        Some(TargetName::Declared(key))
    }

    fn source_name(&self, key: SourceKey) -> SourceName {
        SourceName::Declared(key)
    }

    fn route_target_name(&self, route: RouteKey) -> Option<TargetName> {
        let (_, decl) = self
            .decls
            .as_ref()?
            .routes
            .iter()
            .find(|(k, _)| *k == route)?;
        Some(TargetName::Declared(decl.to))
    }

    fn edge_of<F: Float>(&self, key: u64, editor: &Editor<F>) -> Option<EdgeId> {
        Graph::<F>::held_edge_id_in(editor, self.edges.get(&key).copied()?)
    }

    fn feed_of(&self, source: SourceKey) -> Option<Feed> {
        self.feeds.get(&source).copied()
    }
}
