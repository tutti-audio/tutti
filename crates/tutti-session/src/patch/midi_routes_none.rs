//! [`RouteDecls`] without the `midi` feature: a patch declares no routes.

use tutti_graph_node::NodeKey;

use super::{PatchFloat, SessionEnd};
use crate::graph::Pending;
use crate::{Graph, PatchError};

/// No routes.
#[derive(Debug)]
pub(crate) struct RouteDecls<K>(std::marker::PhantomData<fn() -> K>);

impl<K> Default for RouteDecls<K> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<K> RouteDecls<K> {
    pub(crate) fn is_empty(&self) -> bool {
        true
    }

    pub(crate) fn extend(&mut self, _: Self) {}

    /// No session end is read.
    pub(crate) fn session_ends(&self) -> impl Iterator<Item = &SessionEnd> {
        std::iter::empty()
    }

    /// Nothing to refuse.
    pub(crate) fn check<F: PatchFloat>(
        &self,
        _: &Graph<F>,
        _: Pending<'_>,
        _: impl Fn(&K) -> Option<NodeKey>,
        _: impl Fn(&SessionEnd) -> Option<NodeKey>,
    ) -> Result<(), PatchError<K>> {
        Ok(())
    }
}
