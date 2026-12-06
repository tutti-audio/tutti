/// A stable identity for a node, chosen by the **author** of the topology.
///
/// A `NodeKey` is supplied from outside (a document
/// node id, a test's literal), so it stays the same across any number of
/// recompiles and across a crossfade that replaces the node: a handle a caller
/// stored never goes stale. The runtime's own id is derived from it while
/// compiling and never escapes.
///
/// A host with no id of its own to supply takes one from
/// [`NodeKey::fresh`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeKey(pub u64);

impl NodeKey {
    /// Returns a key no earlier call in this process returned: a
    /// process-wide counter from 1, one step per call, from any thread.
    ///
    /// Unique among its own calls only. A key a host writes itself (an
    /// `Entity`'s bits, a literal) is not reserved against it, so a host
    /// mixing the two keeps them in ranges that cannot meet.
    pub fn fresh() -> Self {
        static NEXT: tutti_rt::Mint = tutti_rt::Mint::new();
        Self(NEXT.mint().get())
    }
}
