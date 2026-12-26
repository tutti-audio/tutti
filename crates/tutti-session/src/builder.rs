use std::fmt;
use std::sync::Arc;

use tutti_graph::{ChannelMap, Graph, GraphBuildError, MaxBlock, RenderMode, Renderer, SampleRate};

use crate::driver::Driver;
use crate::key::NodeId;
use crate::nodes::Nodes;
use crate::offline::Offline;
use crate::output::{FindOutput, OutputConfig, OutputState};
use crate::session::{Session, Shared};
use crate::speakers::{SpeakerOutput, add_speakers};

/// The settings of a [`Session`], from [`Session::builder`].
#[derive(Clone)]
#[must_use = "a builder does nothing until it makes a session"]
pub struct SessionBuilder {
    sample_rate: SampleRate,
    max_block: MaxBlock,
    speakers: ChannelMap,
    output: FindOutput,
}

/// What a session is made of.
struct Parts<Id> {
    shared: Arc<Shared<Id>>,
    renderer: Renderer<f32>,
    outputs: Vec<SpeakerOutput>,
}

impl SessionBuilder {
    pub(crate) fn new() -> Self {
        let default = tutti_graph::RenderConfig::default();
        Self {
            sample_rate: default.sample_rate(),
            max_block: default.max_block(),
            speakers: ChannelMap::STEREO,
            #[cfg(feature = "cpal")]
            output: Arc::new(OutputConfig::default_device),
            #[cfg(not(feature = "cpal"))]
            output: Arc::new(|| None),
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
    ///
    /// They need not be those of the device. Each channel plays on the speaker of the same name. If the
    /// channels of the device are numbered, as on an audio interface, they play in order.
    ///
    /// On a device without one of the speakers, the sound is mixed to the widest layout that the
    /// device has, from 7.1.4 to mono. Stereo is mixed by ITU-R BS.775, and the others in the same
    /// way. The low-frequency channel is left out if the device has none.
    ///
    /// Mixing adds channels up without turning them down: 5.1 can be 2.4 times as loud on each side
    /// of a stereo device, and is clipped there above full scale.
    ///
    /// Numbered and ambisonic channels, and unknown speakers, cannot be mixed down. A device with
    /// fewer is refused with [`OutputError::Channels`](crate::OutputError::Channels).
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
        let Parts {
            shared, renderer, ..
        } = self.shared(RenderMode::Offline)?;
        let offline = Offline::new(renderer, Arc::clone(&shared));
        Ok((Session::new(shared), offline))
    }

    /// Creates the graph with its outputs, and what renders it.
    fn shared<Id>(&self, mode: RenderMode) -> Result<Parts<Id>, GraphBuildError> {
        let parts = Graph::builder()
            .sample_rate(self.sample_rate)
            .max_block(self.max_block)
            .mode(mode)
            .build()?;
        let mut graph = parts.graph;
        let for_device = mode == RenderMode::Realtime;
        let (inputs, outputs) = add_speakers(&mut graph, self.speakers, for_device);
        let shared = Shared::new(graph, Nodes::new(inputs));
        Ok(Parts {
            shared: Arc::new(shared),
            renderer: parts.renderer,
            outputs,
        })
    }
}

impl SessionBuilder {
    /// Sets where the session plays. The default is the default output of the system, with the
    /// feature `cpal`. Without it there is none, and the session plays on no device until this is set.
    ///
    /// The session calls `find` whenever it needs an output: at the start, when the device is lost, and
    /// after [`Session::reopen_output`]. So it decides, too, what happens when the user unplugs the
    /// headphones. While it returns `None`, nothing is heard, and it is called again every second.
    ///
    /// It runs on the thread of the [`Driver`], and may take its time to look for a device. But it must
    /// not wait for the session, such as for an [`Applied`](crate::Applied) or its future: that panics, and the output
    /// is lost with [`OutputError::FindPanicked`](crate::OutputError::FindPanicked).
    /// And it must not hold a [`Session`], which would then never be the last one.
    ///
    /// # Examples
    ///
    #[cfg_attr(feature = "cpal", doc = "```no_run")]
    #[cfg_attr(not(feature = "cpal"), doc = "```ignore")]
    /// use std::sync::{Arc, Mutex};
    /// use tutti_session::tutti_cpal::cpal::{self, traits::HostTrait};
    /// use tutti_session::tutti_cpal::Device;
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::{OutputConfig, Session};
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
    ///         Some(OutputConfig::new(Device::new(device)).buffer_size(Samples::new(256)))
    ///     })
    ///     .start()?;
    /// # session.patch(tutti_session::Patch::<u32>::new())?;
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
    /// Without the feature `cpal`, it plays only on what [`output`](Self::output) gives, and otherwise on
    /// nothing.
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
        let Parts {
            shared,
            renderer,
            outputs,
        } = self.shared(RenderMode::Realtime)?;
        shared.output.set_state(OutputState::Opening);
        let driver = Driver::new(renderer, outputs, self.output, Arc::clone(&shared));
        Ok((Session::new(shared), driver))
    }
}

impl fmt::Debug for SessionBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionBuilder")
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("speakers", &self.speakers)
            .finish_non_exhaustive()
    }
}

/// Why a session could not be started.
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
