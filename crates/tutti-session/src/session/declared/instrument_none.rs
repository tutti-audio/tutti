//! The parts of a declared instrument on a build without the `midi` feature:
//! no declaration makes an instrument, so no key has parts. `instrument` is this
//! module's twin when the feature is on.

use std::convert::Infallible;

use tutti_graph_node::{NodeKey, Shape};
use tutti_units::{Amplitude, SampleRate};

use super::Kept;
use super::wire::Resolved;
use crate::Graph;
use crate::patch::PatchFloat;
use crate::patch::{Declaration, Fading};
use crate::{AnyAssign, AppKey, Clock, Session};

/// No instrument has parts.
pub(super) enum Parts {}

impl Parts {
    pub(super) fn strip(&self) -> NodeKey {
        match *self {}
    }

    pub(super) fn nodes(&self) -> [NodeKey; 2] {
        match *self {}
    }
}

/// No declaration makes parts.
pub(super) struct NewParts(Infallible);

impl NewParts {
    #[allow(
        clippy::extra_unused_type_parameters,
        reason = "the call names the graph's float, as the `midi` twin's does"
    )]
    pub(super) fn new<F: PatchFloat>(_: Amplitude, _: SampleRate) -> Self {
        unreachable!("a declaration is an instrument only with the `midi` feature")
    }

    pub(super) fn strip(&self) -> NodeKey {
        match self.0 {}
    }

    pub(super) fn shape(&self) -> Shape {
        match self.0 {}
    }

    pub(super) fn audio(&self, _: NodeKey, _: [u16; 2]) -> [Resolved; 2] {
        match self.0 {}
    }
}

impl<K: AppKey, C: Clock> Session<K, C> {
    pub(super) fn add_parts(
        &mut self,
        _: &mut Kept<K, C::Float>,
        _: K,
        _: NodeKey,
        _: [u16; 2],
        new: NewParts,
    ) {
        match new.0 {}
    }

    /// A declaration is never played, so a key has no parts to keep.
    pub(super) fn keep_parts(
        &mut self,
        _: &mut Kept<K, C::Float>,
        _: &K,
        _: NodeKey,
        _: Option<[u16; 2]>,
        _: Option<NewParts>,
        _: Option<Amplitude>,
        _: &Declaration<Graph<C::Float>>,
        _: &mut Vec<AnyAssign>,
    ) {
    }

    pub(super) fn take_out_parts(&mut self, parts: &Parts, _: Fading) {
        match *parts {}
    }
}
