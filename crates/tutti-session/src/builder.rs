use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use tutti_audio_device::{ConnectionConfig, ConnectionState};
use tutti_audio_device::{GraphOutput, InputDevice, OutputDevice};
use tutti_graph::{
    ChannelMap, Graph, GraphBuildError, MaxBlock, RenderMode, Renderer, SampleRate, WorkQueue,
};

use crate::background_threads;
use crate::completion::IS_WEB_PAGE;
use crate::driver::Driver;
use crate::input::InputDevices;
use crate::key::NodeId;
use crate::nodes::Nodes;
use crate::offline::Offline;
use crate::output::{OutputDevices, SessionOutput};
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
use crate::plugin::Plugins;
use crate::sample::SessionSample;
use crate::session::{Session, SessionState};
use crate::speakers::add_speakers;

/// A session, and what renders it on request.
type OfflineSession<Id, F> = (Session<Id, F>, Offline<Id, F>);

/// A session, and what the app has to poll for it.
type DrivenSession<Id, F> = (Session<Id, F>, Driver<Id, F>);

/// The settings of a [`Session`], from [`Session::builder`].
///
/// `F` is the type of the samples that the session will have, which
/// [`sample_type`](Self::sample_type) sets.
#[derive(Clone)]
#[must_use = "a builder does nothing until it makes a session"]
pub struct SessionBuilder<F: SessionSample = f32> {
    sample: PhantomData<fn() -> F>,
    sample_rate: SampleRate,
    max_block: MaxBlock,
    speakers: ChannelMap,
    output: ConnectionConfig,
    output_devices: OutputDevices,
    input_devices: InputDevices,
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    plugins: Option<Plugins>,
}

/// What a session is made of.
struct SessionParts<Id, F: SessionSample> {
    session_state: Arc<SessionState<Id, F>>,
    renderer: Renderer<F>,
    graph_outputs: Vec<GraphOutput>,
    work_queue: WorkQueue,
}

impl SessionBuilder {
    pub(crate) fn new() -> Self {
        let default = tutti_graph::RenderConfig::default();
        Self {
            sample: PhantomData,
            sample_rate: default.sample_rate(),
            max_block: default.max_block(),
            speakers: ChannelMap::STEREO,
            output: ConnectionConfig::new(),
            output_devices: OutputDevices::System,
            input_devices: InputDevices::System,
            #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
            plugins: None,
        }
    }
}

impl<F: SessionSample> SessionBuilder<F> {
    /// Sets the sample rate. The default is 48 kHz.
    ///
    /// # Examples
    ///
    /// A session for a CD, which has 44,100 frames per second:
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_graph::SampleRate;
    ///
    /// let rate = SampleRate::new(44_100.0).unwrap();
    /// let (session, _offline) = Session::builder().sample_rate(rate).offline::<u32>()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn sample_rate(mut self, sample_rate: SampleRate) -> Self {
        self.sample_rate = sample_rate;
        self
    }

    /// Sets the most frames that are rendered at once. The default is 512.
    ///
    /// A device asks for as many, unless [`ConnectionConfig::buffer_size`] says otherwise. Fewer
    /// mean less delay between a change and hearing it, and more work.
    ///
    /// It is used like [`sample_rate`](Self::sample_rate), which has an example.
    pub fn max_block(mut self, max_block: MaxBlock) -> Self {
        self.max_block = max_block;
        self
    }

    /// Sets the type of the samples of the session. The default is `f32`.
    ///
    /// The whole graph then computes with that type: what its nodes get and give, what
    /// [`Session::load`] makes of a file, what a [`Recording`](crate::Recording) yields and what
    /// [`Offline::render`](crate::Offline::render) hands out.
    ///
    /// `f64` is worth it where rounding adds up, as in long chains of filters at low frequencies.
    /// What is heard does not get finer by itself: a sound card's converters have 24 useful bits at
    /// most, which an `f32` already holds.
    ///
    /// It costs memory and speed. Every buffer of the graph and every loaded or streamed sound is
    /// twice as large, and where the processor computes several samples at once (SIMD), it does
    /// half as many.
    ///
    /// # Examples
    ///
    /// A low filter in `f64`:
    ///
    /// ```
    /// use tutti_nodes_filter::{Response, Svf, SvfControls};
    /// use tutti_session::tutti_graph::ChannelMap;
    /// use tutti_session::{Key, Session, Speakers, node, wire};
    /// use tutti_units::{Hz, Q};
    ///
    /// const RUMBLE: Key<SvfControls> = Key::new(1);
    ///
    /// let (session, _offline) = Session::builder().sample_type::<f64>().offline()?;
    /// session.patch((
    ///     node(RUMBLE, ChannelMap::MONO, |channels| {
    ///         Svf::new(*channels, Response::LowPass, Hz::new(30.0), Q::BUTTERWORTH)
    ///     }),
    ///     wire(RUMBLE, Speakers),
    /// ))?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// A node that is written for `f32` alone does not go into an `f64` session:
    ///
    /// ```compile_fail,E0277
    /// use tutti_session::tutti_graph::{Declaration, Node, PrepareContext, PrepareError, Processor};
    /// use tutti_session::{Key, NoControls, Session, node};
    ///
    /// struct SingleOnly;
    ///
    /// impl Node<f32> for SingleOnly {
    ///     fn prepare(
    ///         &mut self,
    ///         _: &mut PrepareContext<'_>,
    ///     ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
    ///         unimplemented!()
    ///     }
    /// }
    ///
    /// const ONLY: Key<NoControls> = Key::new(1);
    ///
    /// let (session, _offline) = Session::builder().sample_type::<f64>().offline()?;
    /// session.patch(node(ONLY, (), |()| (SingleOnly, NoControls)))?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn sample_type<G: SessionSample>(self) -> SessionBuilder<G> {
        SessionBuilder {
            sample: PhantomData,
            sample_rate: self.sample_rate,
            max_block: self.max_block,
            speakers: self.speakers,
            output: self.output,
            output_devices: self.output_devices,
            input_devices: self.input_devices,
            #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
            plugins: self.plugins,
        }
    }

    /// Sets the channels of the [`Speakers`](crate::Speakers). The default is stereo.
    ///
    /// They need not be those of the device. Each channel plays on the speaker of the same name. If
    /// the channels of the device are numbered, as on an audio interface, they play in order.
    ///
    /// On a device without one of the speakers, the sound is mixed to the widest layout that the
    /// device has, from 7.1.4 to mono. Stereo is mixed by ITU-R BS.775, and the others in the same
    /// way. The low-frequency channel is left out if the device has none.
    ///
    /// Mixing adds channels up without turning them down: 5.1 can be 2.4 times as loud on each side
    /// of a stereo device, and is clipped there above full scale.
    ///
    /// Numbered and ambisonic channels, and unknown speakers, cannot be mixed down. A device with
    /// fewer is refused with
    /// [`ConnectionError::ChannelMismatch`](crate::ConnectionError::ChannelMismatch).
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_buffers::SoundSystem;
    /// use tutti_session::tutti_graph::{ChannelMap, Samples};
    ///
    /// let surround = ChannelMap::from(SoundSystem::Surround51);
    /// let (_session, mut offline) = Session::builder().speakers(surround).offline::<u32>()?;
    /// offline.render(Samples::new(64), |block| assert_eq!(block.channels().count(), 6));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn speakers(mut self, channels: ChannelMap) -> Self {
        self.speakers = channels;
        self
    }

    /// Lets the session load audio plugins, as `plugins` says.
    ///
    /// Without it, [`Session::load_plugin`] ends with an error. [`Session::load_plugin`] has an
    /// example.
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    pub fn plugins(mut self, plugins: Plugins) -> Self {
        self.plugins = Some(plugins);
        self
    }

    /// Creates a session that plays on no device. The sound comes from [`Offline::render`], as fast
    /// as the computer can make it.
    ///
    /// # Errors
    ///
    /// [`GraphBuildError`], if the threads that render cannot be started.
    ///
    /// # Examples
    ///
    /// See [`Offline::render`] for one with sound in it.
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_graph::Samples;
    ///
    /// let (_session, mut offline) = Session::builder().offline::<u32>()?;
    /// // Nothing is patched, so this is silence.
    /// offline.render(Samples::new(64), |block| assert!(block.plane(0).iter().all(|v| *v == 0.0)));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn offline<Id: NodeId>(self) -> Result<OfflineSession<Id, F>, GraphBuildError> {
        let SessionParts {
            session_state,
            renderer,
            ..
        } = self.build_parts(RenderMode::Offline)?;
        let offline = Offline::new(renderer, Arc::clone(&session_state), self.speakers);
        Ok((Session::new(session_state), offline))
    }

    /// Creates the graph with its outputs, and what renders it.
    fn build_parts<Id: NodeId>(
        &self,
        mode: RenderMode,
    ) -> Result<SessionParts<Id, F>, GraphBuildError> {
        let graph_parts = Graph::<F>::builder()
            .sample_rate(self.sample_rate)
            .max_block(self.max_block)
            .mode(mode)
            .build()?;
        let mut graph = graph_parts.graph;
        let is_for_device = mode == RenderMode::Realtime;
        let (speaker_inputs, graph_outputs) =
            add_speakers(&mut graph, self.speakers, is_for_device);
        let output_state = is_for_device.then_some(ConnectionState::Opening);
        let output = SessionOutput::new(output_state, self.output.clone());
        let session_state = SessionState::new(
            graph,
            Nodes::new(speaker_inputs),
            output,
            graph_parts.work_queue.clone(),
        );
        #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
        let session_state = session_state.with_plugins(self.plugins.clone());
        Ok(SessionParts {
            session_state: Arc::new(session_state),
            renderer: graph_parts.renderer,
            graph_outputs,
            work_queue: graph_parts.work_queue,
        })
    }
}

impl<F: SessionSample> SessionBuilder<F> {
    /// Sets which device the session plays on, and how. The default is the default output of the
    /// system.
    ///
    /// [`Session::set_output`] changes it later.
    ///
    /// If another device becomes the default of the system while the session plays on it, the
    /// sound moves there. While a chosen [device](ConnectionConfig::device) is missing or does not
    /// open, the default one plays, or else any other, unless the config is
    /// [`without_fallback`](ConnectionConfig::without_fallback). The ids of the sound cards are
    /// those of `tutti_cpal::Device::outputs`.
    ///
    /// Without chosen [channels](ConnectionConfig::channels), each speaker is found by its name.
    /// With them, there have to be as many as the [`Speakers`](crate::Speakers) have, or as a
    /// layout has that they can be mixed to. The first plays the first speaker, and so on.
    ///
    /// A device plays at the session's sample rate if it can. If it cannot, it plays at its own
    /// rate and the sound is converted. That takes a little work, delays it by about 130 frames of
    /// the lower rate (3 ms at 44.1 kHz, 16 ms at 8 kHz), and removes what is above half of that
    /// rate or close to it. [`exact_sample_rate`](ConnectionConfig::exact_sample_rate) refuses
    /// such a device instead.
    ///
    /// # Examples
    ///
    /// The device from the settings of the app:
    ///
    /// ```no_run
    /// use tutti_session::{ConnectionConfig, Session};
    ///
    /// # let saved = ConnectionConfig::new();
    /// let session = Session::builder().output(saved).start()?;
    /// # session.patch(tutti_session::Patch::<u32>::new())?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn output(mut self, config: ConnectionConfig) -> Self {
        self.output = config;
        self
    }

    /// Plays on the devices that `find_devices` returns, instead of the sound cards of the system.
    ///
    /// It is for devices of the app's own, such as one that sends the sound over a network, and for
    /// tests. The function returns the devices there are now, the default one first. The
    /// [`ConnectionConfig`] chooses among them by their [`output_id`](OutputDevice::output_id).
    ///
    /// The session calls it every two seconds, and when a device is lost. It runs on the thread of
    /// the [`Driver`], and may take its time. A panic in it counts as no device. It must not wait
    /// for the session, such as for an [`Applied`](crate::Applied) or its future: that panics. And
    /// it must not hold a [`Session`], which would then never be the last one.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::Session;
    /// use tutti_session::tutti_audio_device::SilentDevice;
    ///
    /// let session = Session::builder().output_devices(|| [SilentDevice]).start()?;
    /// # session.patch(tutti_session::Patch::<u32>::new())?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn output_devices<D, I>(
        mut self,
        find_devices: impl Fn() -> I + Send + Sync + 'static,
    ) -> Self
    where
        D: OutputDevice + 'static,
        I: IntoIterator<Item = D>,
    {
        self.output_devices = OutputDevices::new(move |_| find_devices().into_iter().collect());
        self
    }

    /// Records from the devices that `find_devices` returns, instead of the sound cards of the
    /// system.
    ///
    /// Each [`input`](crate::input) of a patch chooses among them with its
    /// [`ConnectionConfig`], by their [`input_id`](InputDevice::input_id). The rest
    /// is as for [`output_devices`](Self::output_devices).
    pub fn input_devices<D, I>(
        mut self,
        find_devices: impl Fn() -> I + Send + Sync + 'static,
    ) -> Self
    where
        D: InputDevice + 'static,
        I: IntoIterator<Item = D>,
    {
        self.input_devices = InputDevices::new(move |_| find_devices().into_iter().collect());
        self
    }

    /// Creates a session that plays on a sound card, and keeps it running on a thread of its own
    /// until the last [`Session`] is dropped.
    ///
    /// Without the feature `cpal`, it plays only on what [`output_devices`](Self::output_devices)
    /// gives, and otherwise on nothing.
    ///
    /// It does not wait for the sound card. If there is none, the session goes on looking for one:
    /// see [`Session::output_state`] and [`Session::events`].
    ///
    /// In a web page, which has no threads, the session is kept running by a timer of the page.
    /// This needs the feature `wasm-bindgen`. [In a web page](crate#in-a-web-page) says when to
    /// call it.
    ///
    /// [`output`](Self::output) has an example.
    ///
    /// # Errors
    ///
    /// [`StartError`], if a thread cannot be started.
    pub fn start<Id: NodeId>(self) -> Result<Session<Id, F>, StartError> {
        let (session, driver) = self.build()?;
        #[cfg(all(
            target_arch = "wasm32",
            target_os = "unknown",
            feature = "wasm-bindgen"
        ))]
        crate::web::run_in_page(driver);
        #[cfg(not(all(
            target_arch = "wasm32",
            target_os = "unknown",
            feature = "wasm-bindgen"
        )))]
        std::thread::Builder::new()
            .name("tutti-session".to_owned())
            .spawn(|| driver.run())
            .map_err(StartError::Thread)?;
        Ok(session)
    }

    /// Creates a session that plays on a sound card, and the [`Driver`] that keeps it running, for
    /// an app that has a thread or a loop of its own for it. [`Driver`] has an example.
    ///
    /// # Errors
    ///
    /// [`GraphBuildError`], if the threads that render cannot be started.
    pub fn build<Id: NodeId>(self) -> Result<DrivenSession<Id, F>, GraphBuildError> {
        let SessionParts {
            session_state,
            renderer,
            graph_outputs,
            work_queue,
        } = self.build_parts(RenderMode::Realtime)?;
        let has_threads = !IS_WEB_PAGE && background_threads::start(&work_queue, &session_state);
        let driver = Driver::new(
            renderer,
            graph_outputs,
            &self.output_devices,
            self.input_devices.clone(),
            Arc::clone(&session_state),
            !has_threads,
        );
        Ok((Session::new(session_state), driver))
    }
}

impl<F: SessionSample> fmt::Debug for SessionBuilder<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionBuilder")
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("speakers", &self.speakers)
            .field("output", &self.output)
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
    ///
    /// It is always so in a web page without the feature `wasm-bindgen`.
    #[error(
        "the thread of the session could not be started{}",
        if cfg!(all(target_arch = "wasm32", target_os = "unknown", not(feature = "wasm-bindgen"))) {
            " (a web page needs the feature `wasm-bindgen`)"
        } else {
            ""
        }
    )]
    Thread(#[source] std::io::Error),
}
