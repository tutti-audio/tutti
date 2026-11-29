//! The macOS backend: CoreMIDI, native UMP.
//!
//! # Almost no raw FFI
//!
//! Enumeration is `tutti-coremidi-ffi`'s (`sources`, `destinations`, `find_source`),
//! which lists endpoints with their `UniqueId`, name and protocol read from one
//! object and takes one again by id, never by list position. Every CoreMIDI call is
//! `tutti-coremidi-ffi`'s, behind safe handles: the process's one client, the input
//! and output ports (UMP words in and out), the virtual endpoint
//! ([`virtual_endpoint`]), the run loop of the device watch ([`watch`]) and the
//! Mach clock (`host_time`); this crate forbids `unsafe`.
//!
//! # Protocol is asked, not assumed
//!
//! An input port opens in the protocol of its source (one port per opened
//! input): `Protocol::Midi1` for a source whose capability is MIDI 1.0,
//! so CoreMIDI hands it MIDI 1.0 UMP (type 2) and the input node's `Midi2Translator`
//! translates it, never the OS; `Protocol::Midi2` otherwise.
//! A MIDI 1.0 source is not a device speaking MIDI 2.0, so the capability records `kMIDIPropertyProtocolID` as
//! the OS reports it — and falls back to `Midi1` when the property is absent,
//! which is the conservative direction (see `OsEndpoint::capability`).
//!
//! # Function Blocks (macOS 15)
//!
//! Where the OS has a `MIDIUMPEndpoint` for an endpoint (read by
//! `tutti-coremidi-ffi`, which is where the Objective-C classes are bound), the
//! capability is that endpoint's: the Protocol in use and its Function Blocks,
//! which CoreMIDI has already discovered (Stream negotiation is the OS's for a
//! device it presents as UMP). Before macOS 15 the classes do not exist and the
//! capability is the property's alone, with no blocks.

use crate::InputFault;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::InputProducerHandle;
use crate::backend::by_message::{Refused, by_message};
use crate::capability::{Described, OsEndpoint, carries_midi2_only, from_os, legacy};
use crate::devices::ChangeSink;
use crate::devices::reporter::os_devices;
use crate::endpoints::{DeviceOut, InputConnection, MidiEndpoints, Watch};
use crate::error::{MidiHardwareError, NotFound, Result};
use crate::guard::Guard;
use crate::start::{Start, Started};
use crate::virtual_endpoint::VirtualSpec;
use tutti_coremidi_ffi::{
    Destination, Endpoint, EndpointKind, InputPort, OutputPort, SharedClient, Source,
    UmpEndpointInfo, UmpEndpointsError, UniqueId, ump_endpoints,
};
use tutti_midi_device::{EndpointId, OsDevice, OsEndpointIdentity};
use tutti_midi_runtime::{MidiOut, Outgoing, Taken};
use tutti_rt::FaultLatch;
use tutti_ump::{FunctionBlockInfo, Protocol};

mod host_time;
mod virtual_endpoint;
mod watch;
pub(crate) use virtual_endpoint::UmpVirtualEndpoint;

/// The process's one CoreMIDI client, which the device watch's hub made on its own
/// thread on first use. CoreMIDI sends notifications to the run loop of the thread
/// that created the process's first client, and the hub thread creates it, so the
/// endpoints and ports of this backend are all created on the client this returns.
///
/// `started` is the proof that the hub's start resolved, which the hub does only
/// after it set the client, so this never waits and never fails.
///
/// # Panics
///
/// When `started` did not come from this backend's hub (a [`Started`] of another
/// backend): the proof then says nothing about this client.
pub(crate) fn hub_client(_started: Started) -> SharedClient {
    watch::client()
        .expect("a Started of this backend: the hub sets its client before it says ready")
}

/// The wait for the hub's client to be made: see [`Start`].
pub(crate) fn start() -> Start {
    watch::begin_start()
}

/// The Function Blocks `spec` declares, as the Function Block Info and name
/// `tutti-coremidi-ffi` creates them from.
fn block_infos(spec: &VirtualSpec) -> Vec<(FunctionBlockInfo, Option<&str>)> {
    spec.function_blocks()
        .iter()
        .map(|block| (block.info(), block.name().map(|name| name.as_str())))
        .collect()
}

/// A failure to create an endpoint with Function Blocks as this crate reports it:
/// the OS having no such endpoint (before macOS 15) is
/// [`MidiHardwareError::VirtualBlocksUnsupported`], anything else CoreMIDI's own.
fn open_error(error: tutti_coremidi_ffi::Error) -> MidiHardwareError {
    match error {
        tutti_coremidi_ffi::Error::UmpEndpointUnsupported => {
            MidiHardwareError::VirtualBlocksUnsupported
        }
        other => MidiHardwareError::Os(other),
    }
}

/// An endpoint's name: the display name Audio MIDI Setup shows, else its bare name,
/// else a label from its unique id (never its list position, which shifts).
fn endpoint_name<K: EndpointKind>(endpoint: &Endpoint<K>) -> String {
    endpoint
        .name()
        .unwrap_or_else(|| format!("MIDI Endpoint {}", endpoint.id()))
}

/// What the OS says this endpoint carries.
///
/// The UMP Endpoint the OS keeps for it (`ump`, which has the endpoint's
/// `unique_id` as its source or destination), when there is one: its Protocol in
/// use and its blocks. Otherwise the endpoint's property. An absent or unreadable `kMIDIPropertyProtocolID` means "the OS did not say",
/// which resolves to MIDI 1.0 — claiming MIDI 2.0 on no evidence would feed
/// per-note messages to an endpoint that cannot carry them.
fn endpoint_capability<K: EndpointKind>(
    endpoint: &Endpoint<K>,
    ump: Option<&UmpEndpointInfo>,
) -> Described {
    if let Some(ump) = ump {
        return ump_capability(ump);
    }
    match endpoint.protocol() {
        // A reserved protocol reads as MIDI 1.0.
        Some(protocol) => from_os(protocol, None, []),
        None => Described {
            endpoint: legacy(),
            blocks_left_out: 0,
        },
    }
}

/// The protocol an input port on `source` is created with, as ALSA chooses
/// its client's version: MIDI 1.0 for a source that cannot
/// speak the MIDI 2.0 Protocol, so CoreMIDI hands it MIDI 1.0 UMP (type 2)
/// and the input node's `Midi2Translator` translates it, never the OS. A UMP Endpoint
/// that supports MIDI 2.0 opens as MIDI 2.0 even while it is in MIDI 1.0:
/// the session asks every Endpoint for MIDI 2.0, and a MIDI 1.0 port would
/// have CoreMIDI translate what it then sends natively. A source with no UMP
/// Endpoint record (a MIDI 1.0 device, or macOS before 15) follows
/// `kMIDIPropertyProtocolID`.
fn input_protocol(source: &Endpoint<Source>, ump: Option<&UmpEndpointInfo>) -> Protocol {
    let midi2 = match ump {
        Some(ump) => ump.offered.midi2,
        None => carries_midi2_only(&endpoint_capability(source, None).endpoint),
    };
    if midi2 {
        Protocol::Midi2
    } else {
        Protocol::Midi1
    }
}

/// A UMP Endpoint as the Endpoint it describes: the Protocol it has in use
/// (having blocks is not having the MIDI 2.0 Protocol), the protocols it offers
/// and the blocks the spec can hold.
fn ump_capability(ump: &UmpEndpointInfo) -> Described {
    from_os(
        ump.protocol,
        Some(&ump.offered),
        ump.blocks
            .iter()
            .map(|block| (block.info, block.name.as_deref())),
    )
}

/// The UMP Endpoint whose source (`input`) or destination has unique id `id`.
fn ump_of(all: &[UmpEndpointInfo], id: UniqueId, input: bool) -> Option<&UmpEndpointInfo> {
    all.iter().find(|e| {
        let own = if input {
            e.source_unique_id
        } else {
            e.destination_unique_id
        };
        own == Some(id)
    })
}

/// The [`EndpointId`] of an endpoint with unique id `id`.
///
/// `kMIDIPropertyUniqueID` survives a device list refresh; the enumeration index
/// does not, and an [`EndpointId`] promises the same endpoint across a refresh.
/// An endpoint without a unique id is therefore left out of the list rather than
/// handed an index that would name a different device after a hot-plug.
fn endpoint_id(id: UniqueId) -> EndpointId {
    EndpointId::from_raw(u64::from(id.get().cast_unsigned()))
}

/// The unique id an [`EndpointId`] was made from (`endpoint_id`'s inverse), `None`
/// for a handle this backend never minted.
fn unique_id_of(id: EndpointId) -> Option<UniqueId> {
    let raw = u32::try_from(id.raw()).ok()?;
    Some(UniqueId::new(raw.cast_signed()))
}

/// The macOS [`MidiEndpoints`] implementation.
#[derive(Debug)]
pub(super) struct CoreMidiEndpoints;

impl Default for CoreMidiEndpoints {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreMidiEndpoints {
    /// Creates the backend, and starts the hub thread that makes the process's one
    /// CoreMIDI client. Returns at once: the client is made on that thread, and
    /// [`start`](MidiEndpoints::start) resolves when it is.
    ///
    /// A client CoreMIDI refuses is not kept: the [`Start`] resolves to the error,
    /// enumeration lists what it can, and the next `start` asks the hub for a new
    /// client. Devices opened before and during a failed start stay registered and
    /// are seeded when a later start makes the client.
    ///
    /// While the MIDI server restarts (CoreMIDI refuses clients for about five
    /// seconds) the hub thread retries for up to 10 s once per process window;
    /// starts asked within 10 s of a failed window make one attempt.
    pub(super) fn new() -> Self {
        let _ = watch::hub();
        Self
    }

    /// The source `id` names, as the endpoint the OS lists and as the object a port
    /// connects to. The id is resolved by `kMIDIPropertyUniqueID`, and the object
    /// taken is checked to read it, so a list that shifted since the listing fails.
    /// A `FindError` is `NotFound::Endpoint` to the caller, so a list shift and a
    /// removal look alike.
    fn find_source(id: EndpointId) -> Option<Endpoint<Source>> {
        tutti_coremidi_ffi::find_source(unique_id_of(id)?)
            .inspect_err(|error| tracing::debug!(%error, "CoreMIDI source not taken"))
            .ok()
    }

    /// The destination `id` names, as `find_source` takes a source.
    fn find_destination(id: EndpointId) -> Option<Endpoint<Destination>> {
        tutti_coremidi_ffi::find_destination(unique_id_of(id)?)
            .inspect_err(|error| tracing::debug!(%error, "CoreMIDI destination not taken"))
            .ok()
    }
}

impl CoreMidiEndpoints {
    /// Every device now. Run by the hub thread and by a watch registered after the
    /// client exists.
    fn devices() -> Vec<OsDevice> {
        os_devices(&list_inputs(), &list_outputs())
    }
}

/// The UMP Endpoints the OS reports; none where the classes are absent (before
/// macOS 15) or CoreMIDI raised (no reachable MIDI server), which leaves each
/// endpoint's MIDI 1.0 view. The first exception is logged at `debug`.
///
/// Runs on the hub or a control thread, never the audio thread: it logs and
/// allocates.
fn os_umps() -> Vec<UmpEndpointInfo> {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    match ump_endpoints() {
        Ok(umps) => umps,
        Err(UmpEndpointsError::Unsupported) => Vec::new(),
        Err(UmpEndpointsError::Exception(exception)) => {
            if !LOGGED.swap(true, Ordering::Relaxed) {
                tracing::debug!(%exception, "CoreMIDI raised while listing UMP Endpoints");
            }
            Vec::new()
        }
    }
}

/// An endpoint the OS lists, as the endpoint it describes.
fn os_endpoint<K: EndpointKind>(
    endpoint: &Endpoint<K>,
    ump: Option<&UmpEndpointInfo>,
) -> OsEndpoint {
    let described = endpoint_capability(endpoint, ump);
    OsEndpoint {
        id: endpoint_id(endpoint.id()),
        identity: OsEndpointIdentity::CoreMidi(endpoint.id().get()),
        name: endpoint_name(endpoint),
        capability: described.endpoint,
        blocks_left_out: described.blocks_left_out,
    }
}

/// The sources now, as endpoints.
fn list_inputs() -> Vec<OsEndpoint> {
    let umps = os_umps();
    tutti_coremidi_ffi::sources()
        .iter()
        .map(|source| os_endpoint(source, ump_of(&umps, source.id(), true)))
        .collect()
}

fn list_outputs() -> Vec<OsEndpoint> {
    let umps = os_umps();
    tutti_coremidi_ffi::destinations()
        .iter()
        .map(|destination| os_endpoint(destination, ump_of(&umps, destination.id(), false)))
        .collect()
}

impl MidiEndpoints for CoreMidiEndpoints {
    fn start(&self) -> Start {
        start()
    }

    fn watch(&self, sink: ChangeSink) -> Result<Box<dyn Watch>> {
        watch::start(sink, Self::devices)
    }

    // CoreMIDI's list is read through the process client's own calls, which
    // have no failure of their own: an object that left while the list was read
    // is not in it.
    fn inputs(&self) -> Result<Vec<OsEndpoint>> {
        Ok(list_inputs())
    }

    fn outputs(&self) -> Result<Vec<OsEndpoint>> {
        Ok(list_outputs())
    }

    fn open_input(
        &self,
        started: Started,
        id: EndpointId,
        mut producer: InputProducerHandle,
    ) -> Result<Box<dyn InputConnection>> {
        let client = hub_client(started);
        let endpoint = Self::find_source(id).ok_or(NotFound::Endpoint(id))?;

        // The port speaks the source's protocol: a MIDI 1.0 source is delivered
        // as MIDI 1.0 UMP (type 2), which the input node's `Midi2Translator`
        // translates; CoreMIDI up-converts nothing. A MIDI 2.0 source is delivered
        // as MIDI 2.0 UMP.
        //
        // No byte parser on this path, deliberately: CoreMIDI delivers UMP
        // words either way, and a MIDI-1.0 device's SysEx arrives already
        // fragmented into UMP SysEx7 packets, which `tutti_ump::SysexAssembler`
        // (one layer up) rejoins. `tutti_ump::Midi1Parser` is for a transport
        // that delivers raw `F0 … F7` bytes.
        let endpoints = os_umps();
        let protocol = input_protocol(&endpoint, ump_of(&endpoints, endpoint.id(), true));
        // CoreMIDI calls this closure from its own thread through a block, and a
        // panic out of it aborts the process there: the guard catches it and ends
        // the input (`fault`).
        let died = Arc::new(FaultLatch::<InputFault>::new());
        let guard = Arc::new(Guard::new(Arc::clone(&died)));
        let list_guard = Arc::clone(&guard);
        let port = InputPort::connect(
            client,
            "tutti-in",
            protocol,
            &endpoint,
            // The clocks are read once per delivered list, so messages with equal
            // stamps get equal instants. A dead input reads none: its messages
            // are dropped.
            move || list_guard.run(host_time::Pairing::now),
            move |pairing, time, event| {
                // The packet's own host time, as an `Instant`: when the event
                // reached CoreMIDI, not when this callback ran. A full inlet counts
                // the drop itself; a log line would run on CoreMIDI's thread.
                guard.run(|| {
                    if let Some(pairing) = pairing {
                        let _ = producer.push(event, pairing.instant_of_stamp(time));
                    }
                });
            },
        )?;
        Ok(Box::new(CoreMidiInput { died, _port: port }))
    }

    fn open_output(&self, started: Started, id: EndpointId) -> Result<Box<dyn DeviceOut>> {
        let client = hub_client(started);
        let destination = Self::find_destination(id).ok_or(NotFound::Endpoint(id))?;
        let port = OutputPort::new(client, "tutti-out")?;
        Ok(Box::new(CoreMidiOutput {
            port,
            destination,
            // `OpenOutput` says which, before anything is queued (`follow`).
            midi2: AtomicBool::new(false),
        }))
    }
}

/// An open CoreMIDI input. Dropping it closes the port.
struct CoreMidiInput {
    /// Raised when the callback panics.
    died: Arc<FaultLatch<InputFault>>,
    /// Held for its `Drop`, which disconnects it.
    _port: InputPort,
}

impl InputConnection for CoreMidiInput {
    fn fault(&self) -> Option<InputFault> {
        self.died.cause()
    }
}

/// An open CoreMIDI output, as a [`MidiOut`].
///
/// No interior mutability: `OutputPort::send` takes `&self` and each call builds
/// its own event list, so `MidiOut::queue(&self, ..)` needs no lock.
///
/// The per-call buffers allocate. That is acceptable *here* and would not be on
/// the audio thread: this is the control-thread send path, reached from the
/// output drain, not from `process()`.
struct CoreMidiOutput {
    port: OutputPort,
    destination: Endpoint<Destination>,
    /// Whether the event lists go out tagged MIDI 2.0: the Protocol the output
    /// is in now ([`DeviceOut::follow`]), which a negotiation can change after
    /// the OS reported its own at open.
    midi2: AtomicBool,
}

impl CoreMidiOutput {
    /// Sends one message as one event list, so the OS takes all its packets or
    /// none: each packet is stamped with the host time of its `SendAt`, which
    /// CoreMIDI holds it until (0 is now). `pairing` is the batch's reading of
    /// the host clock against `Instant`, taken at its first scheduled packet:
    /// read afresh for each batch, so it neither drifts nor spans a sleep
    /// (`Instant` and `mach_absolute_time` differ there).
    fn send(
        &self,
        message: &[Outgoing],
        pairing: &mut Option<host_time::Pairing>,
    ) -> std::result::Result<(), tutti_coremidi_ffi::Error> {
        let protocol = if self.midi2.load(Ordering::Relaxed) {
            Protocol::Midi2
        } else {
            Protocol::Midi1
        };
        let packets: Vec<_> = message
            .iter()
            .map(|event| (host_time::stamp_of(event.send, pairing), event.ump))
            .collect();
        self.port.send(&self.destination, protocol, &packets)
    }
}

impl DeviceOut for CoreMidiOutput {
    fn follow(&self, protocol: Protocol) {
        // A reserved protocol value is one nobody can speak: unknown means
        // MIDI 1.0, the conservative direction (see `OsEndpoint::capability`).
        self.midi2
            .store(protocol == Protocol::Midi2, Ordering::Relaxed);
    }
}

impl MidiOut for CoreMidiOutput {
    /// Each message goes to CoreMIDI as one event list, its packets stamped
    /// with the host time of their `SendAt`; CoreMIDI schedules them, and
    /// takes a message whole or not at all ([`by_message`]).
    fn queue_timed(&self, events: &[Outgoing]) -> Taken {
        let mut pairing = None;
        by_message(events, "CoreMIDI", |message| {
            self.send(message.packets(), &mut pairing)
                .map_err(|error| Refused { error, sent: 0 })
        })
        .taken
    }
}

#[cfg(test)]
mod tests;
