//! The reverse of the patch's keys: the key each node of the patch was
//! declared under, which the session's events name their node by.

use std::collections::BTreeMap;

use tutti_graph_node::NodeKey;

/// The key of each node the patch made, and of the nodes beside it that belong
/// to its key (an instrument's queue and strip).
pub(crate) struct Names<K> {
    /// The key of each node in the graph the last patch made.
    held: BTreeMap<NodeKey, K>,
    /// The entries `held` lost since the last update ended: a node a patch
    /// removed still has its key for the events of the update that reports its
    /// removal.
    leaving: BTreeMap<NodeKey, K>,
}

impl<K> Default for Names<K> {
    fn default() -> Self {
        Self {
            held: BTreeMap::new(),
            leaving: BTreeMap::new(),
        }
    }
}

impl<K: Clone> Names<K> {
    /// The nodes of the patch just made, each with its key: a node the last
    /// patch had and this one does not leaves, and keeps its key until the
    /// update ends.
    pub(crate) fn sync<'a>(&mut self, nodes: impl Iterator<Item = (NodeKey, &'a K)>)
    where
        K: 'a,
    {
        let held: BTreeMap<NodeKey, K> = nodes.map(|(node, key)| (node, key.clone())).collect();
        for (node, key) in std::mem::replace(&mut self.held, held) {
            if !self.held.contains_key(&node) {
                self.leaving.insert(node, key);
            }
        }
    }

    /// The key `node` was declared under, while it is in the graph or until the
    /// update that follows its removal ends: `None` for a node no key names.
    pub(crate) fn of(&self, node: NodeKey) -> Option<K> {
        self.held.get(&node).or(self.leaving.get(&node)).cloned()
    }

    /// The events of the update are handed over: removed nodes are forgotten.
    pub(crate) fn forget_leaving(&mut self) {
        self.leaving.clear();
    }
}
