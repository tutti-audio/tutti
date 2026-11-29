//! What the session reads of a declared node: its shape, and the controls of
//! the typed nodes that keep them.

use tutti_graph::IntoNode;
use tutti_units::{Samples, Tail};

use crate::{AppKey, Buses, Clock, Key, KeyError, Session};

/// A declared node's shape in the committed plan, read once by
/// [`Session::node`]. Counts are plain counts of ports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeFacts {
    latency: Samples,
    tail: Tail,
    inputs: usize,
    outputs: usize,
    buses: (Buses, Buses),
    event_inputs: usize,
}

impl NodeFacts {
    /// The latency the node reports, as the shape holds it: read when the node
    /// was inserted (prepared at the graph's rate) and moved since only by a
    /// re-prepare or a hosted plugin's latency change.
    pub fn latency(&self) -> Samples {
        self.latency
    }

    /// The tail the node reports.
    pub fn tail(&self) -> Tail {
        self.tail
    }

    /// The node's audio input port count.
    pub fn inputs(&self) -> usize {
        self.inputs
    }

    /// The node's audio output port count.
    pub fn outputs(&self) -> usize {
        self.outputs
    }

    /// The buses the node declares, input then output.
    pub fn buses(&self) -> (Buses, Buses) {
        self.buses
    }

    /// The node's event input count.
    pub fn event_inputs(&self) -> usize {
        self.event_inputs
    }
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// The facts of the node declared under `key`: latency, tail, port counts,
    /// buses and event inputs, as the plan the editor holds has them.
    ///
    /// # Errors
    ///
    /// [`KeyError`]: `Undeclared` for a key no patch declares, `Gone` for a
    /// node removed by hand.
    pub fn node(&self, key: &K) -> Result<NodeFacts, KeyError<K>> {
        let node = self.declared_any(key)?;
        let gone = || KeyError::Gone(key.clone());
        let graph = &self.graph;
        Ok(NodeFacts {
            latency: graph.node_latency(node).map_err(|_| gone())?,
            tail: graph.node_tail(node).map_err(|_| gone())?,
            inputs: graph.node_inputs(node).map_err(|_| gone())?,
            outputs: graph.node_outputs(node).map_err(|_| gone())?,
            buses: graph.node_buses(node).map_err(|_| gone())?,
            event_inputs: graph.node_event_inputs(node).map_err(|_| gone())?,
        })
    }

    /// The sampler handle of the node at `key`
    /// ([`Handled`](crate::Handled) names the nodes). `None` when the node is
    /// gone.
    ///
    /// The graph owns the handle for the node's life, so a handle's last drop
    /// (a streamed voice's release) waits until the node has left the render:
    /// after its removal's fade-out, or a replacement's crossfade.
    #[cfg(feature = "sampler")]
    pub fn handle<N: crate::Handled<C::Float>>(&self, key: &Key<N>) -> Option<&N::Controls> {
        self.graph.handle(key)
    }

    /// Band `band`'s largest gain reduction in the last block, the meter of
    /// the multiband compressor at `key`: [`Db::UNITY`](tutti_units::Db::UNITY)
    /// for no reduction. `None` when the node is gone or `band` is past its
    /// last band.
    pub fn gain_reduction<N>(&self, key: &Key<N>, band: usize) -> Option<tutti_units::Db>
    where
        N: IntoNode<C::Float, Controls = tutti_nodes::MultibandControls> + Send + 'static,
    {
        self.graph.gain_reduction(key, band)
    }

    /// Whether the streamed row `row` of the pool at `key` holds its stream's
    /// reader yet ([`StreamHold::Waiting`](tutti_sampler::StreamHold) until the
    /// voice that holds it is collected). `None` when the node is gone, for a
    /// resident row, and for a row whose voice is not installed.
    #[cfg(feature = "sampler")]
    pub fn stream_hold(
        &self,
        key: &Key<tutti_sampler::VoicePool<C::Float>>,
        row: tutti_sampler::SlotId,
    ) -> Option<tutti_sampler::StreamHold>
    where
        C::Float: tutti_sampler::SamplerFloat,
    {
        self.graph.stream_hold(key, row)
    }

    /// What the pool at `key` dropped or deferred since it was built. `None`
    /// when the node is gone.
    #[cfg(feature = "sampler")]
    pub fn pool_drops(
        &self,
        key: &Key<tutti_sampler::VoicePool<C::Float>>,
    ) -> Option<tutti_sampler::PoolDrops>
    where
        C::Float: tutti_sampler::SamplerFloat,
    {
        self.graph.pool_drops(key)
    }

    /// How many voices of the pool at `key` carry a spare vocoder for a loop
    /// wrap, as the pool's controls sent them. `None` when the node is gone.
    #[cfg(feature = "sampler")]
    pub fn pool_spares(&self, key: &Key<tutti_sampler::VoicePool<C::Float>>) -> Option<usize>
    where
        C::Float: tutti_sampler::SamplerFloat,
    {
        self.graph.pool_spares(key)
    }
}
