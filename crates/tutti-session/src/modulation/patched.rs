//! The modulation a patch declares, as the session's modulation phase applies
//! it: the declarations lowered to `tutti_modulation`'s, with what feeds each
//! signal source, rebuilt by every patch.

use std::collections::BTreeMap;

use tutti_buffers::Float;
use tutti_graph::{EdgeId, Editor};
use tutti_modulation::{Declarations, RouteKey, SourceKey, TargetKey};

use super::OwnDeclarations;
use super::lower::Feed;
use super::state::{Names, SourceName, TargetName};

/// A patch's modulation, in the compile's terms.
#[derive(Debug, Default)]
pub(crate) struct PatchedMods {
    decls: Option<OwnDeclarations>,
    feeds: BTreeMap<SourceKey, Feed>,
    /// Set by a patch: the declarations are applied at the next update.
    dirty: bool,
}

impl PatchedMods {
    /// Holds what a patch declared, to be applied.
    pub(crate) fn set(&mut self, decls: Option<OwnDeclarations>, feeds: BTreeMap<SourceKey, Feed>) {
        self.decls = decls;
        self.feeds = feeds;
        self.dirty = true;
    }

    /// Whether the patch declares no modulation.
    pub(crate) fn is_empty(&self) -> bool {
        self.decls.is_none()
    }

    /// Whether a patch declared since the last call.
    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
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

    fn edge_of<F: Float>(&self, _: u64, _: &Editor<F>) -> Option<EdgeId> {
        None
    }

    fn feed_of(&self, source: SourceKey) -> Option<Feed> {
        self.feeds.get(&source).copied()
    }
}
