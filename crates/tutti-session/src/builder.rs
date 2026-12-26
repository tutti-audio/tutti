use std::fmt;
use std::sync::Arc;

use tutti_graph::{
    ChannelMap, Graph, GraphBuildError, MaxBlock, NodeKey, RenderMode, Renderer, SampleRate,
};

#[cfg(feature = "cpal")]
use crate::driver::Driver;
use crate::key::NodeId;
use crate::nodes::Nodes;
use crate::offline::Offline;
#[cfg(feature = "cpal")]
use crate::output::{FindOutput, OutputConfig, OutputState, SpeakerChannels};
use crate::session::{Session, Shared};

/// The output of the graph that the speakers play.
const SPEAKERS: NodeKey = NodeKey::new(0);

/// The settings of a [`Session`], from [`Session::builder`].
#[derive(Clone)]
#[must_use = "a builder does nothing until it makes a session"]
pub struct Builder {
    sample_rate: SampleRate,
    max_block: MaxBlock,
    speakers: ChannelMap,
    #[cfg(feature = "cpal")]
    output: FindOutput,
}

impl Builder {
    pub(crate) fn new() -> Self {
        let default = tutti_graph::RenderConfig::default();
        Self {
            sample_rate: default.sample_rate(),
            max_block: default.max_block(),
            speakers: ChannelMap::STEREO,
            #[cfg(feature = "cpal")]
            output: Arc::new(OutputConfig::default_device),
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
        let (shared, renderer) = self.shared(RenderMode::Offline)?;
        let offline = Offline::new(renderer, Arc::clone(&shared));
        Ok((Session::new(shared), offline))
    }

    /// Creates the graph with its output, and what renders it.
    fn shared<Id>(
        &self,
        mode: RenderMode,
    ) -> Result<(Arc<Shared<Id>>, Renderer<f32>), GraphBuildError> {
        let parts = Graph::builder()
            .sample_rate(self.sample_rate)
            .max_block(self.max_block)
            .mode(mode)
            .build()?;
        let mut graph = parts.graph;
        let speakers = graph
            .add_output(SPEAKERS, self.speakers)
            .unwrap_or_else(|error| unreachable!("an empty graph has no key: {error}"));
        let shared = Shared::new(graph, Nodes::new(speakers));
        Ok((Arc::new(shared), parts.renderer))
    }
}

#[cfg(feature = "cpal")]
impl Builder {
    /// Sets where the session plays. The default is [`OutputConfig::default_device`].
    ///
    /// The session calls `find` whenever it needs an output: at the start, when the device is lost, and
    /// after [`Session::reopen_output`]. So it decides, too, what happens when the user unplugs the
    /// headphones. While it returns `None`, nothing is heard, and it is called again every second.
    ///
    /// It runs on the thread of the [`Driver`], and may take its time to look for a device. But it must
    /// not wait for the session, such as for an [`Applied`](crate::Applied), which would never end.
    /// And it must not hold a [`Session`], which would then never be the last one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::{Arc, Mutex};
    /// use tutti_session::cpal::traits::HostTrait;
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::{OutputConfig, Session, cpal};
    ///
    /// // What the user chose in the settings of the app.
    /// let chosen: Arc<Mutex<Option<cpal::DeviceId>>> = Arc::default();
    ///
    /// let find = Arc::clone(&chosen);
    /// let session = Session::builder()
    ///     .output(move || {
    ///         let device = match &*find.lock().unwrap() {
    ///             Some(id) => cpal::default_host().device_by_id(id)?,
    ///             None => cpal::default_host().default_output_device()?,
    ///         };
    ///         Some(OutputConfig::new(device).buffer(Samples::new(256)))
    ///     })
    ///     .start::<u32>()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn output(
        mut self,
        find: impl Fn() -> Option<OutputConfig> + Send + Sync + 'static,
    ) -> Self {
        self.output = Arc::new(find);
        self
    }

    /// Creates a session that plays on a sound card, and a thread that keeps it running until the last
    /// [`Session`] is dropped.
    ///
    /// It does not wait for the sound card. If there is none, or it cannot play at the session's sample
    /// rate, the session tries again every second: see [`Session::output_state`] and
    /// [`Session::events`].
    ///
    /// # Errors
    ///
    /// [`StartError`], if a thread cannot be started.
    pub fn start<Id: NodeId>(self) -> Result<Session<Id>, StartError> {
        let (session, driver) = self.build()?;
        std::thread::Builder::new()
            .name("tutti-session".to_owned())
            .spawn(|| driver.run())
            .map_err(StartError::Thread)?;
        Ok(session)
    }

    /// Creates a session that plays on a sound card, and the [`Driver`] that keeps it running, for an
    /// app that has a thread or a loop of its own for it.
    ///
    /// # Errors
    ///
    /// [`GraphBuildError`], if the threads that render cannot be started.
    pub fn build<Id: NodeId>(self) -> Result<(Session<Id>, Driver<Id>), GraphBuildError> {
        let (shared, renderer) = self.shared(RenderMode::Realtime)?;
        shared.output.set_state(OutputState::Opening);
        let speakers = SpeakerChannels {
            key: SPEAKERS,
            count: u16::try_from(self.speakers.channels().count()).unwrap_or(u16::MAX),
        };
        let driver = Driver::new(renderer, speakers, self.output, Arc::clone(&shared));
        Ok((Session::new(shared), driver))
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("speakers", &self.speakers)
            .finish_non_exhaustive()
    }
}

/// Why a session could not be started.
#[cfg(feature = "cpal")]
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// The threads that render could not be started.
    #[error("the graph could not be built")]
    Graph(#[from] GraphBuildError),
    /// The thread that keeps the session running could not be started.
    #[error("the thread of the session could not be started")]
    Thread(#[source] std::io::Error),
}
