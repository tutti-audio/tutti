//! The swaps of a declared node that wait out a re-prepare: the declaration
//! the node runs until each one lands.

use super::Kept;
use crate::patch::{Declaration, PatchFloat};
use crate::{Graph, ReplaceRefused};

impl<K: Ord, F: PatchFloat> Kept<K, F> {
    /// Keeps `declaration` as `key`'s once its swap is accepted. A swap that
    /// waits out a re-prepare (`waits`) is not in force yet: the declaration
    /// it replaced is noted until [`swap_ended`](Self::swap_ended) sees how it
    /// ended.
    pub(super) fn swapped(&mut self, key: &K, declaration: Declaration<Graph<F>>, waits: bool) {
        let stored = self.nodes.get_mut(key).expect("a swap has its old node");
        let before = std::mem::replace(&mut stored.declaration, declaration);
        if waits {
            stored.waiting.push_back(before);
        }
    }

    /// The oldest waiting swap of `key` ended: it landed (`Ok`) and is in
    /// force, or it was refused when it landed and the node runs the
    /// declaration before it (the next waiting swap's, when one follows). A
    /// swap dropped with its node leaves nothing: the entry goes with the node.
    pub(crate) fn swap_ended(&mut self, key: &K, outcome: Result<(), &ReplaceRefused>) {
        let Some(stored) = self.nodes.get_mut(key) else {
            return;
        };
        let Some(before) = stored.waiting.pop_front() else {
            return;
        };
        if outcome.is_ok() {
            return;
        }
        match stored.waiting.front_mut() {
            Some(next) => *next = before,
            None => stored.declaration = before,
        }
    }
}
