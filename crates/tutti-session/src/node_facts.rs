//! What the session reads of a declared node: its shape, and the controls of
//! the typed nodes that keep them.

use tutti_graph_node::{IntoNode, NodeConfig};
use tutti_units::{Samples, Tail};

use crate::{AppKey, Buses, Clock, KeyError, Session};

/// A declared node's shape in the committed plan, read once by
/// [`Session::node`]. Counts are plain counts of ports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeFacts {
    latency: Samples,
    tail: Tail,
    inputs: usize,
    outputs: usize,
    input_buses: Buses,
    output_buses: Buses,
    event_inputs: usize,
}

impl NodeFacts {
    /// The latency the node reports, as the shape holds it: read when the node
    /// was inserted (prepared at the graph's rate) and moved since only by a
    /// re-prepare or a hosted plugin's latency change.
    #[must_use]
    pub fn latency(&self) -> Samples {
        self.latency
    }

    /// The tail the node reports.
    #[must_use]
    pub fn tail(&self) -> Tail {
        self.tail
    }

    /// The node's audio input port count.
    #[must_use]
    pub fn inputs(&self) -> usize {
        self.inputs
    }

    /// The node's audio output port count.
    #[must_use]
    pub fn outputs(&self) -> usize {
        self.outputs
    }

    /// The input buses the node declares.
    #[must_use]
    pub fn input_buses(&self) -> Buses {
        self.input_buses
    }

    /// The output buses the node declares.
    #[must_use]
    pub fn output_buses(&self) -> Buses {
        self.output_buses
    }

    /// The node's event input count.
    #[must_use]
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
        let shape = self
            .graph
            .shape_of(node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        Ok(NodeFacts {
            latency: shape.latency.samples(),
            tail: shape.tail,
            inputs: usize::from(shape.audio_in().count()),
            outputs: usize::from(shape.audio_out().count()),
            input_buses: *shape.buses_in(),
            output_buses: *shape.buses_out(),
            event_inputs: usize::from(shape.event_in),
        })
    }

    /// The sampler handle of the node declared under `key` with the config
    /// `Cfg` ([`Handled`](crate::Handled) names the nodes).
    ///
    /// The graph owns the handle for the node's life, so a handle's last drop
    /// (a streamed voice's release) waits until the node has left the render:
    /// after its removal's fade-out, or a replacement's crossfade.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`key`](Self::key) answers.
    #[cfg(feature = "sampler")]
    pub fn handle<Cfg>(
        &self,
        key: &K,
    ) -> Result<&<Cfg::Node as tutti_graph_node::IntoNode<C::Float>>::Controls, KeyError<K>>
    where
        Cfg: NodeConfig<C::Float>,
        Cfg::Node: crate::Handled<C::Float>,
    {
        let node = self.key::<Cfg>(key)?;
        self.graph
            .handle(&node)
            .ok_or_else(|| KeyError::Gone(key.clone()))
    }

    /// The readings of the following input declared under `key`: the ratio its
    /// node reads the ring at, the fill it holds and the frames it padded.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`input`](Self::input) answers: `OtherKind` for an input
    /// that does not follow its producer.
    #[cfg(feature = "capture")]
    pub fn input_follow(&self, key: &K) -> Result<tutti_nodes::InletFollowControls, KeyError<K>> {
        let node = self
            .input::<tutti_nodes::InletFollowNode<C::Float>>(key)?
            .node();
        self.graph
            .controls(&node)
            .cloned()
            .ok_or_else(|| KeyError::Gone(key.clone()))
    }

    /// Band `band`'s largest gain reduction in the last block, the meter of
    /// the multiband compressor declared under `key`:
    /// [`Db::UNITY`](tutti_units::Db::UNITY) for no reduction. `None` when
    /// `band` is past its last band.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`key`](Self::key) answers.
    pub fn gain_reduction<Cfg>(
        &self,
        key: &K,
        band: usize,
    ) -> Result<Option<tutti_units::Db>, KeyError<K>>
    where
        Cfg: NodeConfig<C::Float>,
        Cfg::Node: IntoNode<C::Float, Controls = tutti_nodes::MultibandControls>,
    {
        let node = self.key::<Cfg>(key)?;
        match self.graph.controls(&node) {
            Some(controls) => {
                Ok((band < controls.bands()).then(|| controls.gain_reduction_db(band)))
            }
            None => Err(KeyError::Gone(key.clone())),
        }
    }

    /// Whether the streamed row `row` of the pool declared under `key` holds
    /// its stream's reader yet ([`StreamHold::Waiting`](tutti_sampler::StreamHold)
    /// until the voice that holds it is collected). `None` for a resident row,
    /// a row no voice is installed in, and a row the pool lacks.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`key`](Self::key) answers.
    #[cfg(feature = "sampler")]
    pub fn stream_hold<Cfg>(
        &self,
        key: &K,
        row: tutti_sampler::SlotId,
    ) -> Result<Option<tutti_sampler::StreamHold>, KeyError<K>>
    where
        Cfg: NodeConfig<C::Float, Node = tutti_sampler::VoicePool<C::Float>>,
        C::Float: tutti_sampler::SamplerFloat,
    {
        let node = self.key::<Cfg>(key)?;
        match self.graph.controls(&node) {
            Some(controls) => Ok(controls.hold(row)),
            None => Err(KeyError::Gone(key.clone())),
        }
    }

    /// What the pool declared under `key` dropped or deferred since it was
    /// built.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`key`](Self::key) answers.
    #[cfg(feature = "sampler")]
    pub fn pool_drops<Cfg>(&self, key: &K) -> Result<tutti_sampler::PoolDrops, KeyError<K>>
    where
        Cfg: NodeConfig<C::Float, Node = tutti_sampler::VoicePool<C::Float>>,
        C::Float: tutti_sampler::SamplerFloat,
    {
        let node = self.key::<Cfg>(key)?;
        self.graph
            .pool_drops(&node)
            .ok_or_else(|| KeyError::Gone(key.clone()))
    }

    /// How many voices of the pool declared under `key` carry a spare vocoder
    /// for a loop wrap, as the pool's controls sent them.
    ///
    /// # Errors
    ///
    /// [`KeyError`], as [`key`](Self::key) answers.
    #[cfg(feature = "sampler")]
    pub fn pool_spares<Cfg>(&self, key: &K) -> Result<usize, KeyError<K>>
    where
        Cfg: NodeConfig<C::Float, Node = tutti_sampler::VoicePool<C::Float>>,
        C::Float: tutti_sampler::SamplerFloat,
    {
        let node = self.key::<Cfg>(key)?;
        self.graph
            .pool_spares(&node)
            .ok_or_else(|| KeyError::Gone(key.clone()))
    }
}
