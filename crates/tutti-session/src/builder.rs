use std::sync::Arc;

use tutti_graph::{ChannelMap, Graph, GraphBuildError, MaxBlock, NodeKey, RenderMode, SampleRate};

use crate::key::NodeId;
use crate::nodes::Nodes;
use crate::offline::Offline;
use crate::session::{Session, Shared};

/// The settings of a [`Session`], from [`Session::builder`].
#[derive(Clone, Debug)]
#[must_use = "a builder does nothing until it makes a session"]
pub struct Builder {
    sample_rate: SampleRate,
    max_block: MaxBlock,
    speakers: ChannelMap,
}

impl Builder {
    pub(crate) fn new() -> Self {
        let default = tutti_graph::RenderConfig::default();
        Self {
            sample_rate: default.sample_rate(),
            max_block: default.max_block(),
            speakers: ChannelMap::STEREO,
        }
    }

    /// Sets the sample rate. The default is 48 kHz.
    pub fn sample_rate(mut self, sample_rate: SampleRate) -> Self {
        self.sample_rate = sample_rate;
        self
    }

    /// Sets the most frames that are rendered at once. The default is 512.
    pub fn max_block(mut self, max_block: MaxBlock) -> Self {
        self.max_block = max_block;
        self
    }

    /// Sets the channels of the [`Speakers`](crate::Speakers). The default is stereo.
    pub fn speakers(mut self, channels: ChannelMap) -> Self {
        self.speakers = channels;
        self
    }

    /// Creates a session that plays on no device. The sound comes from [`Offline::render`], as fast
    /// as the computer can make it.
    ///
    /// # Errors
    ///
    /// [`GraphBuildError`], if the threads that render cannot be started.
    pub fn offline<Id: NodeId>(self) -> Result<(Session<Id>, Offline<Id>), GraphBuildError> {
        let parts = Graph::builder()
            .sample_rate(self.sample_rate)
            .max_block(self.max_block)
            .mode(RenderMode::Offline)
            .build()?;
        let mut graph = parts.graph;
        let speakers = graph
            .add_output(NodeKey::new(0), self.speakers)
            .unwrap_or_else(|error| unreachable!("an empty graph has no key: {error}"));
        let shared = Arc::new(Shared::new(graph, Nodes::new(speakers)));
        let offline = Offline::new(parts.renderer, Arc::clone(&shared));
        Ok((Session::new(shared), offline))
    }
}
