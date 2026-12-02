//! Inputs: a capture device read into the graph, and reopened by a restart
//! ([`Session::open_input`], [`InputDecl`]).
//!
//! An input is two things that belong together: a capture stream on the
//! session's audio host ([`tutti_cpal::MicIn`]) and the inlet node that copies
//! its monitor ring into the graph (an [`InletNode`]). One call opens both
//! ([`Session::open_input`], a [`Capture`]) and a patch declares the node over
//! them ([`InputDecl`]): the node is the input's name in the graph, wired by
//! its key like any node, to hear the device live through effects.
//!
//! A capture stream runs at the rate it was opened at, and an inlet does not
//! resample, so a restart onto a device of another rate leaves every input
//! playing at the wrong speed. The session therefore keeps each input's
//! [`InputConfig`] and reopens them all after a restart, at the graph's new
//! rate, swapping each new ring into the **same node**: nothing is rewired and
//! the key a host holds stays good. An input that cannot be reopened (its
//! device is gone) is reported ([`DeviceEvent::InputReopenFailed`]) and left
//! silent until the next restart tries again.

use std::any::{Any, TypeId};
use std::sync::Arc;

use tutti_buffers::{Float, SampleFormat};
use tutti_cpal::{AudioHost, DeviceSelector, MONITOR_RING, MicConfig, MicIn};
use tutti_engine::StreamLatency;
use tutti_graph::{HostValues, Initials, InletNode, InletRing, NodeKey, Shape};
use tutti_platform::Executor;
use tutti_rt::Mutex;
use tutti_units::{Amplitude, SampleRate, Samples, Seconds};

use crate::graph::{ReplaceRefused, Replacement, Split};
use crate::patch::{
    Built, Declarations, Declared, Fading, IntoPatch, KeyError, PatchFloat, Sealed,
};
use crate::value::Redeclared;
use crate::{
    AppKey, Clock, DeviceEvent, Error, Graph, Key, Result, Session, SessionEvent, SessionFloat,
    Trim,
};

/// What [`Session::open_input`] opens: the capture device, which of its inputs,
/// and how deep the ring that carries them into the graph is.
///
/// `Default` is the host's default input device, its first two inputs (a mono
/// device's one input on both sides) and a ring of about 10 ms. Build one with
/// the methods or by struct update.
///
/// ```
/// use tutti_cpal::DeviceSelector;
/// use tutti_session::InputConfig;
///
/// // Inputs 3 and 4 of a named interface.
/// let config = InputConfig::default()
///     .device(DeviceSelector::named("Interface"))
///     .channels(&[2, 3]);
/// assert_eq!(config.channels.as_deref(), Some(&[2, 3][..]));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct InputConfig {
    /// The input device, on the session's host
    /// ([`SessionBuilder::host`](crate::SessionBuilder::host)).
    pub device: DeviceSelector,
    /// The device inputs to capture, counted from 0: channel `i` of the input
    /// is the device's input `channels[i]` (`&[2, 3]` is inputs 3 and 4 of 16,
    /// chosen with [`Fold::select`](tutti_buffers::Fold::select)). `None`: the
    /// first two.
    pub channels: Option<Vec<usize>>,
    /// The sample format to open the device at, at the graph's rate
    /// ([`MicConfig::sample_format`]): `None` is `F32` when the device offers
    /// it. A format the device lacks fails the open with
    /// [`tutti_cpal::DeviceError::InputFormatUnavailable`].
    pub sample_format: Option<SampleFormat>,
    /// The depth of the ring into the graph, in time at the input's rate:
    /// shallow on purpose, so a monitored input is heard now and not late. A
    /// longer one rides out a longer stall of the graph's callback at that
    /// much latency.
    pub capacity: Seconds,
    /// The manual trim of a take's placement, for a device that misreports its
    /// latency: set once per input and kept across restarts, so it is on the
    /// config and not on the [`Input`] (a plain value naming a node). It is one
    /// of the latency a take states ([`TakeLatency::offset`](crate::TakeLatency::offset)).
    pub offset: Trim,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            device: DeviceSelector::Default,
            channels: None,
            sample_format: None,
            capacity: MONITOR_RING,
            offset: Trim::NONE,
        }
    }
}

impl InputConfig {
    /// This config on `device`.
    #[must_use]
    pub fn device(mut self, device: impl Into<DeviceSelector>) -> Self {
        self.device = device.into();
        self
    }

    /// This config capturing the device inputs `channels` (counted from 0).
    #[must_use]
    pub fn channels(mut self, channels: &[usize]) -> Self {
        self.channels = Some(channels.to_vec());
        self
    }

    /// This config opening the device at `format`.
    #[must_use]
    pub fn sample_format(mut self, format: SampleFormat) -> Self {
        self.sample_format = Some(format);
        self
    }

    /// This config with a ring `capacity` deep.
    #[must_use]
    pub fn capacity(mut self, capacity: Seconds) -> Self {
        self.capacity = capacity;
        self
    }

    /// This config with a manual placement trim ([`InputConfig::offset`]).
    #[must_use]
    pub fn offset(mut self, offset: Trim) -> Self {
        self.offset = offset;
        self
    }
}

/// An input a patch declared ([`Session::input`]): the name of its inlet node.
///
/// `F` is the session's float. It is a plain value. The input lives as long as
/// its key is declared: the session owns the capture stream and reopens it
/// after a restart, and a patch without the key ends it.
pub struct Input<F: Float = f32> {
    node: Key<InletNode<F>>,
}

impl<F: Float> Clone for Input<F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<F: Float> Copy for Input<F> {}

impl<F: Float> std::fmt::Debug for Input<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input").field("node", &self.node).finish()
    }
}

impl<F: Float> PartialEq for Input<F> {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node
    }
}

impl<F: Float> Eq for Input<F> {}

impl<F: Float> Input<F> {
    /// The inlet node the input feeds the graph through: wire it like any
    /// node, to monitor the device through effects. It is the same node across
    /// restarts.
    #[must_use]
    pub fn node(&self) -> Key<InletNode<F>> {
        self.node
    }
}

/// What an [`InputOpener`] opened: the ring into the graph, and the capture
/// stream's owner, dropped to close it.
pub struct OpenedInput<F: Float = f32> {
    /// The ring the capture callback fills, with the rate it fills it at.
    pub ring: InletRing<F>,
    /// Whatever keeps the capture stream running; dropping it stops capture.
    pub keep: Box<dyn Any + Send>,
    /// The fixed lead of the ring, in frames at the ring's rate: how long a
    /// frame sits in it before the graph can pop it, by construction (a ring
    /// the producer prefills). A ring that is not prefilled has none: `0` is
    /// that statement, not a missing figure; the capture's own delay is
    /// [`Device::latency`](crate::Device::latency)'s `input`. A take states it
    /// as [`TakeLatency::lead`](crate::TakeLatency::lead).
    pub lead: Samples,
}

impl<F: Float> std::fmt::Debug for OpenedInput<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedInput")
            .field("ring", &self.ring)
            .finish_non_exhaustive()
    }
}

/// Where a session's inputs come from: the sound card's capture streams
/// ([`MicIn`]), or, behind `testing`, a test's own.
pub trait InputOpener<F: Float = f32>: std::fmt::Debug + Send {
    /// Opens an input as `config` describes it, at the graph's `rate`.
    ///
    /// # Errors
    ///
    /// Whatever the capture device refuses.
    fn open(&mut self, config: &MicConfig, rate: SampleRate) -> tutti_cpal::Result<OpenedInput<F>>;
}

/// An opener that serves both session floats, which is what the builder holds
/// so that its options do not depend on the float.
pub trait Openers: InputOpener<f32> + InputOpener<f64> {}

impl<O: InputOpener<f32> + InputOpener<f64>> Openers for O {}

/// The sound card's capture streams.
#[derive(Debug)]
struct Card {
    /// The executor whose dedicated threads own the capture streams.
    executor: Executor,
}

impl<F: Float> InputOpener<F> for Card {
    fn open(&mut self, config: &MicConfig, rate: SampleRate) -> tutti_cpal::Result<OpenedInput<F>> {
        let (stream, ring) = MicIn::<F>::open_with_monitor(&self.executor, config, rate)?;
        Ok(OpenedInput {
            ring,
            keep: Box::new(stream),
            // The monitor ring starts empty.
            lead: Samples::ZERO,
        })
    }
}

/// One input the session holds: what to reopen, and the stream while it runs.
pub(crate) struct Held<F: Float> {
    pub(crate) node: Key<InletNode<F>>,
    pub(crate) config: InputConfig,
    /// The lead of the ring the opener gave last.
    pub(crate) lead: Samples,
    keep: Option<Box<dyn Any + Send>>,
}

/// The session's inputs, and what opens them.
pub(crate) struct Inputs<F: SessionFloat> {
    host: AudioHost,
    /// Where every input's capture callback reports its delay, which the
    /// [`Device`](crate::Device) reads.
    latency: Arc<StreamLatency>,
    opener: Box<dyn InputOpener<F>>,
    held: Vec<Held<F>>,
    /// Where the output stream's callback reports its delay, once the session
    /// has a device ([`Device::latency`](crate::Device::latency)'s `output`).
    output_latency: Option<Arc<StreamLatency>>,
}

impl<F: SessionFloat> std::fmt::Debug for Inputs<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inputs")
            .field("host", &self.host)
            .field("open", &self.held.len())
            .finish_non_exhaustive()
    }
}

impl<F: SessionFloat> Inputs<F> {
    /// The inputs of a session built with `options`: on its host, opened by
    /// the builder's opener if it set one.
    pub(crate) fn from_options(options: &mut crate::builder::Options, executor: &Executor) -> Self {
        Self::new(options.host, options.input_opener.take(), executor)
    }

    pub(crate) fn new(
        host: AudioHost,
        opener: Option<Box<dyn Openers>>,
        executor: &Executor,
    ) -> Self {
        Self {
            host,
            latency: Arc::new(StreamLatency::new()),
            opener: opener.map_or_else(
                || {
                    Box::new(Card {
                        executor: executor.clone(),
                    }) as Box<dyn InputOpener<F>>
                },
                <F as crate::format::Sealed>::upcast_opener,
            ),
            held: Vec::new(),
            output_latency: None,
        }
    }

    /// The cell the output stream reports into, for a take's placement.
    pub(crate) fn set_output_latency(&mut self, latency: Arc<StreamLatency>) {
        self.output_latency = Some(latency);
    }

    /// Holds `capture`'s stream and config as the input of `node`, which now
    /// reads its ring; an input held there before closes.
    pub(crate) fn hold(&mut self, node: NodeKey, capture: &Capture<F>) {
        let (keep, lead) = capture.shared.slot.lock().take_stream();
        self.forget(node);
        self.held.push(Held {
            node: Key::new(node),
            config: capture.shared.config.clone(),
            lead,
            keep: Some(keep),
        });
    }

    /// The input whose inlet node is `node`.
    pub(crate) fn held(&self, node: Key<InletNode<F>>) -> Option<&Held<F>> {
        self.held.iter().find(|h| h.node == node)
    }

    /// Closes and forgets the input whose inlet node is `node`, if it is one:
    /// its capture stream drops, and no restart reopens it.
    pub(crate) fn forget(&mut self, node: tutti_graph::NodeKey) {
        self.held
            .retain(|h| tutti_graph::NodeKey::from(h.node) != node);
    }

    /// Closes every input: the capture streams drop and no restart reopens
    /// them. The inputs closed, in the order they were added.
    pub(crate) fn close_all(&mut self) -> Vec<Input<F>> {
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|held| Input { node: held.node })
            .collect()
    }

    /// What a take reads the device's delay through.
    pub(crate) fn latency_probe(&self) -> crate::take::LatencyProbe {
        crate::take::LatencyProbe::new(Arc::clone(&self.latency), self.output_latency.clone())
    }

    /// The cell the capture callbacks report into.
    pub(crate) fn latency(&self) -> Arc<StreamLatency> {
        Arc::clone(&self.latency)
    }

    fn mic(&self, config: &InputConfig) -> MicConfig {
        MicConfig {
            host: self.host,
            device: config.device.clone(),
            inputs: config.channels.clone(),
            sample_format: config.sample_format,
            latency: Some(Arc::clone(&self.latency)),
            monitor_depth: config.capacity,
        }
    }
}

impl<K: crate::AppKey, F: crate::SessionFloat> Session<K, crate::DeviceClock<F>> {
    /// Opens a capture input on the session's host: the capture stream
    /// ([`tutti_cpal::MicIn`]) and the ring that carries it into the graph,
    /// as a [`Capture`] a patch declares with [`InputDecl`]. Wire the key to
    /// monitor it. To record it, arm a take ([`Session::record`](crate::Session::record))
    /// on [`Session::input`].
    ///
    /// The session keeps the input's config once a patch declares it, and
    /// **reopens it after every restart** ([`Session::restart`](crate::Session::restart)),
    /// at the graph's new rate, into the same node: nothing to rewire. The
    /// capture delay it reports reads back as
    /// [`Device::latency`](crate::Device::latency)'s `input`. A capture no patch
    /// declares closes when its last handle drops.
    ///
    /// # Errors
    ///
    /// [`Error::Device`] when the host or the device cannot be opened, cannot
    /// run at the graph's rate, or has not the inputs asked for;
    /// [`Error::Inlet`] when the stream's rate is not the graph's.
    pub fn open_input(&mut self, config: InputConfig) -> Result<Capture<F>> {
        let rate = self.graph.prepared().sample_rate();
        let opened = self.inputs.opener.open(&self.inputs.mic(&config), rate)?;
        let split = Split::of(self.graph.inlet_node(opened.ring)?);
        let shape = split.shape();
        Ok(Capture {
            shared: Arc::new(Shared {
                config,
                rate,
                shape,
                slot: Mutex::new(Slot {
                    split: Some(split),
                    keep: Some(opened.keep),
                    lead: opened.lead,
                }),
            }),
        })
    }

    /// Reopens every input at the graph's rate, after a restart: the old stream
    /// first (a device may not be opened twice), then a new ring swapped into
    /// the same node. What cannot be reopened is reported and left silent.
    pub(crate) fn reopen_inputs(&mut self) {
        let rate = self.graph.prepared().sample_rate();
        // The new streams have reported nothing yet.
        self.inputs.latency.reset();
        let mut held = std::mem::take(&mut self.inputs.held);
        held.retain_mut(|input| match self.reopen(input, rate) {
            Ok(()) => true,
            // The host removed the node: there is no input to keep.
            Err(Error::Replace(ReplaceRefused::NoSuchNode(_))) => false,
            Err(error) => {
                self.running
                    .events
                    .push(SessionEvent::Device(DeviceEvent::InputReopenFailed {
                        input: input.node.erase(),
                        error,
                    }));
                true
            }
        });
        self.inputs.held = held;
    }

    fn reopen(&mut self, input: &mut Held<F>, rate: SampleRate) -> Result<()> {
        input.keep = None;
        let opened = self
            .inputs
            .opener
            .open(&self.inputs.mic(&input.config), rate)?;
        let node = self.graph.inlet_node(opened.ring)?;
        self.graph
            // The old ring is silent by now (its stream was dropped first), so
            // the fade only smooths the step.
            .replace(input.node, Replacement::new(node))?;
        input.keep = Some(opened.keep);
        input.lead = opened.lead;
        Ok(())
    }
}

/// An opened capture input ([`Session::open_input`]): the stream and the ring
/// it fills, as a handle a patch declares ([`InputDecl`]).
///
/// The capture is the input node's identity, as a
/// [`LoadedPlugin`](crate::LoadedPlugin) is a plugin node's: a clone is the same
/// capture, and a patch that declares the key again with it keeps the node. The
/// first patch that adds it takes the ring into a node; a patch that would
/// take it a second time is refused
/// ([`PatchError::SpentCapture`](crate::PatchError::SpentCapture)). A capture
/// is opened at the graph's rate, and a restart reopens only the declared
/// ones: one no patch declared before a restart onto another rate is refused
/// ([`PatchError::CaptureRate`](crate::PatchError::CaptureRate)) and opened
/// again.
pub struct Capture<F: PatchFloat = f32> {
    shared: Arc<Shared<F>>,
}

impl<F: PatchFloat> Clone for Capture<F> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<F: PatchFloat> std::fmt::Debug for Capture<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("config", &self.shared.config)
            .field("spent", &self.is_spent())
            .finish_non_exhaustive()
    }
}

impl<F: PatchFloat> Capture<F> {
    /// Whether a node took the ring already.
    pub(crate) fn is_spent(&self) -> bool {
        self.shared.slot.lock().split.is_none()
    }

    /// The rate its ring is filled at, which a restart onto another rate
    /// leaves behind until the capture is declared and reopened.
    pub(crate) fn rate(&self) -> SampleRate {
        self.shared.rate
    }

    /// Whether `other` is this capture.
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

struct Shared<F: PatchFloat> {
    config: InputConfig,
    /// The rate the ring is filled at: the graph's when it was opened.
    rate: SampleRate,
    /// The shape of the node over the ring, known before it is placed.
    shape: Shape,
    slot: Mutex<Slot<F>>,
}

/// What the ring's node and the stream are, until a patch takes them.
struct Slot<F: PatchFloat> {
    split: Option<Split<InletNode<F>, F>>,
    keep: Option<Box<dyn Any + Send>>,
    lead: Samples,
}

impl<F: PatchFloat> Slot<F> {
    fn take_stream(&mut self) -> (Box<dyn Any + Send>, Samples) {
        (
            self.keep.take().expect("the stream goes with the ring"),
            self.lead,
        )
    }
}

/// A capture declared as a node is the node of its ring, taken once.
impl<F: PatchFloat> Declared<Graph<F>> for Capture<F> {
    fn config_type(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn node_type(&self) -> TypeId {
        TypeId::of::<InletNode<F>>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn same_structure(&self, other: &dyn Declared<Graph<F>>) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.is(other))
    }

    fn initials(&self) -> Initials {
        Initials::default()
    }

    fn played(&self) -> Option<Amplitude> {
        None
    }

    fn build(&self, _: &HostValues, _: SampleRate) -> Built {
        Built {
            node: Box::new(()),
            shape: self.shared.shape,
            main: None,
            lend: None,
        }
    }

    fn add(&self, target: &mut Graph<F>, id: NodeKey, _: Built) {
        let split = self
            .shared
            .slot
            .lock()
            .split
            .take()
            .expect("a patch refuses a spent capture");
        target.add_split(id, split);
    }

    fn replace(
        &self,
        target: &mut Graph<F>,
        _: Built,
        node: NodeKey,
        fading: Fading,
        redeclared: &Redeclared,
    ) -> std::result::Result<(), ReplaceRefused> {
        let split = self
            .shared
            .slot
            .lock()
            .split
            .take()
            .expect("a patch refuses a spent capture");
        target
            .replace_split(node, split, fading.fade(), redeclared)
            .map(drop)
    }
}

/// One input node of a patch: the app's key for it and the [`Capture`] it
/// reads.
///
/// The node has no inputs and an output a channel of the capture; wire it by
/// its key like any node. A patch that declares the key again with the same
/// capture keeps the node; with another it swaps the node over the graph's
/// declick (the old capture closes), and without the key removes it and ends
/// the capture. [`Session::input`] gives the [`Input`] a take records. An
/// export of a graph that holds it is refused, naming the node: it is
/// unforkable.
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
#[derive(Debug)]
pub struct InputDecl<K, F: PatchFloat = f32> {
    key: K,
    capture: Capture<F>,
}

impl<K, F: PatchFloat> InputDecl<K, F> {
    /// The input node over `capture` under `key`.
    pub fn new(key: K, capture: Capture<F>) -> Self {
        Self { key, capture }
    }
}

impl<K, F: PatchFloat> IntoPatch<K, Graph<F>> for InputDecl<K, F> {
    fn add_to(self, patch: &mut Declarations<K, Graph<F>>, _: Sealed) {
        patch.nodes.push((
            self.key,
            crate::patch::Declaration {
                body: crate::patch::Body::Node(Box::new(self.capture)),
                fading: Fading::default(),
            },
        ));
    }
}

impl<K: AppKey, C: Clock> Session<K, C> {
    /// The [`Input`] declared under `key` by an [`InputDecl`], for a take to
    /// record.
    ///
    /// # Errors
    ///
    /// [`KeyError`]: `Undeclared`, `OtherKind` (declared as another kind of
    /// node) or `Gone` (its node was removed by hand).
    pub fn input(&self, key: &K) -> std::result::Result<Input<C::Float>, KeyError<K>> {
        let node = self.declared_node::<Capture<C::Float>>(key)?;
        Ok(Input {
            node: Key::new(node),
        })
    }
}
