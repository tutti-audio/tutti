//! A virtual MIDI input (feature `midi-hardware`): [`Session::open_midi_virtual`]
//! begins opening an endpoint the app owns, and [`Session::apply`] returns the
//! session's receive end of it, a [`VirtualMidiInput`], with the
//! [`OpenVirtualEndpoint`] the app runs on its main thread.
//!
//! The end needs no device: it is an input node fed by the endpoint's producer,
//! a [`FollowedInput`](crate::FollowedInput) like an input port, and it lives
//! while a clone of the handle does. The endpoint is the app's, a
//! `!Send` [`VirtualEndpoint`] the app polls and drops; the session never holds
//! one, so a handle's drop never touches it. The last clone's drop retires the
//! end as an input port retires: its inlet leaves, the node releases the notes it
//! held and is taken out once the graph has rendered past the drop, and the
//! port leaves the hardware list. An endpoint that outlives its end delivers
//! into a port nothing reads.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tutti_graph_node::{NodeConfig, NodeKey};
use tutti_midi_hardware::{
    InputProducerHandle, MidiSession, OpeningVirtualEndpoint, Start, Started, VirtualEndpoint,
    VirtualSpec,
};
use tutti_midi_runtime::{InputId, InputWriters, MidiInputControls};
use tutti_platform::{MainThreadMarker, WeakExecutor};
use tutti_rt::{Counter, Tally};
use tutti_ump::{MidiChannel, MidiGroup};
use tutti_units::Losses;

use crate::apply::{Cut, Sealed};
use crate::midi::{Claim, Departure, Held, Retiring, Sweepable, sweep_dropped};
use crate::midi_follow::sealed;
use crate::midi_policy::NoHardware;
use crate::midi_port::{MidiOpenError, MidiPortError, poll_start};
use crate::wire_ends::midi::heard;
use crate::{EventInputPort, EventOutputPort, EventWire, OutputEnd, Session, SessionEnd};

/// A virtual input's identity in one session: unique among the ones the session
/// has opened, and never reused. A [`SessionEnd::MidiVirtual`] names the input by
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, tutti_rt::Id)]
pub struct VirtualInputId(std::num::NonZeroU64);

// --- The handle ---

/// The session's receive end of a virtual endpoint: [`Session::open_midi_virtual`].
///
/// `Clone` and `Send`. Clones share the end, and it retires when the last clone
/// is dropped, at the session's next [`update`](Session::update) or open. The
/// endpoint is the app's and stays until the app drops it; dropping it first
/// leaves the end open and silent, and its handles still wire.
///
/// The producer the session minted is moved into the endpoint when the work
/// runs. What the endpoint's peers send is heard through
/// [`channel`](Self::channel) and [`channelless`](Self::channelless), and
/// followed as an input port's is: [`FollowTempo::new`](crate::FollowTempo::new) and
/// [`MidiRoutes::from`](crate::MidiRoutes::from) take it by reference. A follower
/// or route set on it ends with [`UnfollowCause::InputGone`](crate::UnfollowCause::InputGone)
/// when the last clone drops.
///
/// To send from the endpoint, the app writes a [`MidiOut`](tutti_midi_runtime::MidiOut) that forwards to
/// [`VirtualEndpoint::sender`] and opens it with [`Session::open_midi_sink`]; a
/// wire into the sink then reaches the peers.
///
/// ```no_run
/// use std::sync::Arc;
/// use tutti_midi_hardware::VirtualSender;
/// use tutti_midi_runtime::{MidiOut, Outgoing, Taken};
/// use tutti_session::Session;
///
/// struct ToPeers(VirtualSender);
///
/// impl MidiOut for ToPeers {
///     fn queue_timed(&self, events: &[Outgoing]) -> Taken {
///         // Stops at the first packet the endpoint refuses: a prefix is taken.
///         let sent = events.iter().take_while(|e| self.0.send(e.ump).is_ok()).count();
///         Taken::within(events, sent)
///     }
/// }
///
/// # fn open(session: &mut Session, sender: VirtualSender) {
/// let sink = session.open_midi_sink(Arc::new(ToPeers(sender))).open();
/// # drop(sink);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct VirtualMidiInput {
    claim: Arc<Claim<VirtualShared>>,
}

/// What the handles of one virtual input share.
#[derive(Debug)]
struct VirtualShared {
    id: VirtualInputId,
    /// What the inlet refused or evicted.
    inlet: Tally<Losses>,
    /// What the endpoint's peers sent that the input did not take.
    driver_lost: Counter<Losses>,
    /// What the input node's mailbox had no room for.
    input: MidiInputControls,
}

impl VirtualMidiInput {
    /// The input's identity: the one a [`SessionEnd::MidiVirtual`] in a
    /// [`PatchError::NoSuchEnd`](crate::PatchError::NoSuchEnd) or
    /// [`TapEndError::NoSuchEnd`](crate::TapEndError::NoSuchEnd) names once the
    /// input is closed.
    #[must_use]
    pub fn id(&self) -> VirtualInputId {
        self.claim.shared.id
    }

    /// What the input lost, cumulative: [`lost`](Losses::lost) and
    /// [`evicted`](Losses::evicted) are events its inlet had no room for (a
    /// stalled audio callback with a busy endpoint),
    /// [`late`](Losses::late) are events the inlet emitted at the first frame of
    /// the block that found them (they sound, late), and
    /// [`refused`](Losses::refused) are translated events its input node's
    /// mailbox had no room for in one block, and the UMP Stream messages the
    /// endpoint's peers send, which a virtual input does not take. A
    /// [`lost`](Losses::lost) also counts events the endpoint's driver
    /// delivered that could not be read.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.claim.shared.input.losses()
            + self.claim.shared.inlet.get()
            + self.claim.shared.driver_lost.get()
    }

    /// The start of the events of `channel` in `group` the endpoint's peers send.
    /// A Group the session's input layout
    /// ([`SessionBuilder::midi_groups`](crate::SessionBuilder::midi_groups)) does
    /// not hear is refused by the patch that wires it.
    #[must_use]
    pub fn channel<K>(&self, group: MidiGroup, channel: MidiChannel) -> OutputEnd<K, EventWire> {
        heard(sealed::FollowedInput::end(self), group, Some(channel))
    }

    /// The start of the messages of `group` the endpoint's peers send that have
    /// no channel (System, SysEx, Flex).
    #[must_use]
    pub fn channelless<K>(&self, group: MidiGroup) -> OutputEnd<K, EventWire> {
        heard(sealed::FollowedInput::end(self), group, None)
    }
}

impl sealed::FollowedInput for VirtualMidiInput {
    fn end(&self) -> SessionEnd {
        SessionEnd::MidiVirtual(self.id())
    }
}

// --- The open ---

impl<K: crate::AppKey, C: crate::Clock> Session<K, C> {
    /// Begins opening a virtual MIDI input for the endpoint `spec` describes: the
    /// wait for the OS MIDI layer, which resolves to an [`OpenedVirtualMidiInput`]
    /// that [`apply`](Self::apply) turns into the session's receive end and the
    /// [`OpenVirtualEndpoint`] the app runs.
    ///
    /// ```no_run
    /// # use tutti_midi_hardware::VirtualSpec;
    /// # use tutti_platform::MainThreadMarker;
    /// # use tutti_session::Session;
    /// # async fn open(session: &mut Session, spec: VirtualSpec, main: MainThreadMarker)
    /// #     -> Result<(), Box<dyn std::error::Error>> {
    /// let opened = session.open_midi_virtual(spec)?.await?;
    /// let (input, work) = session.apply(opened)?;
    /// let opening = work.run(main)?;
    /// // Poll `opening` with `main` and the time until it yields the endpoint.
    /// # drop((input, opening));
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// This call: [`MidiPortError::NoHardware`] without
    /// [`midi_hardware`](crate::SessionBuilder::midi_hardware).
    ///
    /// The apply: [`MidiPortError::Stale`] for another session's open.
    pub fn open_midi_virtual(
        &self,
        spec: VirtualSpec,
    ) -> Result<OpeningVirtualMidiInput, MidiPortError> {
        let io = self
            .midi
            .hardware
            .locked()
            .ok_or(MidiPortError::from(NoHardware))?;
        Ok(OpeningVirtualMidiInput {
            cut: Cut::of(self),
            spec,
            start: io.start(),
        })
    }
}

/// The wait for the OS MIDI layer before a virtual input opens, from
/// [`Session::open_midi_virtual`]: as [`OpeningMidiInput`](crate::OpeningMidiInput),
/// a `Send` [`Future`] that resolves to the [`OpenedVirtualMidiInput`] that
/// [`Session::apply`] installs. It holds nothing of the session.
#[derive(Debug)]
#[must_use = "an input opens only once the wait resolves and the session applies it"]
pub struct OpeningVirtualMidiInput {
    cut: Cut,
    spec: VirtualSpec,
    start: Start,
}

impl Future for OpeningVirtualMidiInput {
    type Output = Result<OpenedVirtualMidiInput, MidiOpenError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        poll_start(&mut this.start, cx).map(|outcome| {
            outcome.map(|started| OpenedVirtualMidiInput {
                cut: this.cut,
                spec: this.spec.clone(),
                started,
            })
        })
    }
}

/// A virtual input ready to open: what [`OpeningVirtualMidiInput`] resolves to,
/// which [`Session::apply`] installs as a [`VirtualMidiInput`] and the
/// [`OpenVirtualEndpoint`] to run. It is cut from one session; another session
/// refuses it as [`MidiPortError::Stale`].
#[derive(Debug)]
#[must_use = "an input opens only once the session applies it"]
pub struct OpenedVirtualMidiInput {
    cut: Cut,
    spec: VirtualSpec,
    started: Started,
}

impl<F: crate::SessionFloat> Sealed<F> for OpenedVirtualMidiInput {
    type Applied = (VirtualMidiInput, OpenVirtualEndpoint);
    type Error = MidiPortError;

    fn cut(&self) -> &Cut {
        &self.cut
    }

    fn stale() -> MidiPortError {
        MidiPortError::Stale
    }

    fn apply_to<K: crate::AppKey, C: crate::Clock<Float = F>>(
        self,
        session: &mut Session<K, C>,
    ) -> Result<Self::Applied, MidiPortError> {
        session.midi().open_virtual_input(self.spec, self.started)
    }
}

/// The endpoint of a virtual input, not yet published: what [`Session::apply`]
/// returns beside the [`VirtualMidiInput`]. It is `Send`, and
/// [`run`](Self::run) publishes the endpoint on the main thread the app proves.
///
/// It holds no strong handle to the session's executor. Dropping it unrun
/// publishes nothing, and the input stays fed by nothing until its handles drop.
#[derive(Debug)]
#[must_use = "an endpoint is published only once the work runs"]
pub struct OpenVirtualEndpoint {
    spec: VirtualSpec,
    started: Started,
    executor: WeakExecutor,
    producer: InputProducerHandle,
}

impl OpenVirtualEndpoint {
    /// Begins publishing the endpoint on the main thread `main` proves, delivering
    /// what its peers write into the input. The app polls the
    /// [`OpeningVirtualEndpoint`] to the [`VirtualEndpoint`] and owns it.
    ///
    /// # Errors
    ///
    /// [`MidiPortError::ShutDown`] when the session is gone;
    /// [`MidiPortError::Hardware`] when the platform refuses the spec before any
    /// OS call.
    pub fn run(self, main: MainThreadMarker) -> Result<OpeningVirtualEndpoint, MidiPortError> {
        let executor = self.executor.upgrade().ok_or(MidiPortError::ShutDown)?;
        VirtualEndpoint::open(&executor, &self.spec, self.producer, self.started, main)
            .map_err(|e| MidiPortError::Hardware(Arc::new(e)))
    }
}

impl<K: crate::AppKey, F: crate::patch::PatchFloat> crate::Midi<'_, K, F> {
    /// Opens the receive end of `spec`'s endpoint: a producer from the hardware
    /// list, and an input node fed by its inlet. The handle and the work that
    /// publishes the endpoint.
    pub(crate) fn open_virtual_input(
        &mut self,
        spec: VirtualSpec,
        started: Started,
    ) -> Result<(VirtualMidiInput, OpenVirtualEndpoint), MidiPortError> {
        self.close_dropped();
        let io = self.io.as_deref().ok_or(MidiPortError::from(NoHardware))?;
        let (writers, readers) = InputWriters::new();
        let (device, _) = writers.split();
        let (producer, inlet) = io
            .ports()
            .open_virtual_input_port_with(spec.name().as_str(), device);
        let (departure, generation) = Departure::new();
        let config = tutti_midi_runtime::MidiInputConfig::new()
            .hearing(self.state.input_ports)
            .following(&generation);
        let key = self
            .graph
            .add(NodeConfig::<F>::build(&config, self.state.host_values()));
        let input = self
            .graph
            .controls(&key)
            .cloned()
            .expect("the input node was added a moment ago");
        let node = key.erase();
        let inlet = self.graph.add(inlet).erase();
        // The input node has the one event input, and the inlet was just added.
        let _ = self.graph.set_event_sources_of(
            EventInputPort::new(node, 0),
            &[EventOutputPort::new(inlet, 0)],
        );
        let id = VirtualInputId::mint(&self.state.minted);
        let shared = Arc::new(VirtualShared {
            id,
            inlet: readers.inlet,
            driver_lost: readers.driver_lost,
            input,
        });
        let (claim, held) = Held::new(shared, node);
        self.state.ports.add_virtual(VirtualPort {
            id,
            claim: held,
            node,
            inlet,
            input: producer.port(),
            departure,
        });
        self.compile_session_routes();
        let work = OpenVirtualEndpoint {
            spec,
            started,
            executor: self.executor.clone(),
            producer,
        };
        Ok((VirtualMidiInput { claim }, work))
    }
}

// --- The session's table of virtual inputs ---

/// One virtual input as the session keeps it.
pub(crate) struct VirtualPort {
    id: VirtualInputId,
    /// Upgrades while a handle of the input lives.
    claim: Held<VirtualShared>,
    node: NodeKey,
    /// The inlet the producer's pushes arrive at, feeding `node`.
    inlet: NodeKey,
    /// The port in the hardware list.
    input: InputId,
    /// Moves the node's generation on when the last handle drops.
    departure: Departure,
}

impl Sweepable for VirtualPort {
    fn is_held(&self) -> bool {
        self.claim.is_held()
    }

    fn node(&self) -> NodeKey {
        self.node
    }

    fn depart(&mut self) -> tutti_midi_runtime::DeviceGeneration {
        self.departure.depart()
    }
}

/// A virtual input leaves nothing while its node goes: the node is releasing the
/// notes its endpoint held.
impl From<VirtualPort> for () {
    fn from(_: VirtualPort) -> Self {}
}

/// The virtual inputs of the session.
#[derive(Default)]
pub(crate) struct VirtualInputs {
    ports: Vec<VirtualPort>,
}

impl VirtualInputs {
    /// Adds the open input `port`.
    pub(crate) fn add(&mut self, port: VirtualPort) {
        self.ports.push(port);
    }

    /// The input node of the open input `id`: `None` once its handles were all
    /// dropped.
    pub(crate) fn node_of(&self, id: VirtualInputId) -> Option<NodeKey> {
        self.ports
            .iter()
            .find(|port| port.id == id && port.claim.is_held())
            .map(|port| port.node)
    }

    /// The input nodes of the open inputs.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = NodeKey> {
        self.ports.iter().map(|port| port.node)
    }

    /// Moves the inputs whose handles were all dropped to `retiring`, each with
    /// its inlet out of the graph and its port out of the hardware list. Whether
    /// any moved.
    pub(crate) fn retire<F: tutti_buffers::Float>(
        &mut self,
        retiring: &mut Vec<Retiring<()>>,
        io: &MidiSession,
        graph: &mut crate::graph::Graph<F>,
    ) -> bool {
        sweep_dropped(&mut self.ports, retiring, |port| {
            // A host that removed the inlet itself leaves nothing to take.
            let _ = graph.remove(port.inlet);
            let removed = io.ports().remove_input_port(port.input);
            debug_assert!(removed, "a virtual input's port is removed once");
        })
    }
}

#[cfg(test)]
mod tests;
