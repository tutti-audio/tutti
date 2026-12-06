//! The Windows backend: Windows MIDI Services, native UMP.
//!
//! Every call into the service is `tutti-winmidi2-ffi`'s, behind safe handles; this crate
//! forbids `unsafe`. The service carries UMP words as they are in both directions, so
//! nothing here translates a message, and it has no thread of ours behind it.
//!
//! - **Enumeration** is the service's list of endpoints. An endpoint is one object that
//!   sends and receives, so each is listed once as a duplex device, named by its device
//!   interface path, which survives a replug. An [`EndpointId`] is a 64-bit FNV-1a digest
//!   of that path, never a list position, and a listing is read afresh to resolve one:
//!   opening an endpoint that has left fails with
//!   [`NotFound::Endpoint`](crate::NotFound::Endpoint). Each endpoint is described by what the
//!   service declares of it: its Endpoint Info, its Function Blocks and the protocol the
//!   service and the endpoint agreed on (`described`). The protocol in use is the agreed one,
//!   MIDI 1.0 while none is agreed, whatever the endpoint supports; an endpoint whose
//!   properties the service could not read is described as MIDI 1.0 with no blocks.
//! - **Input** is a message-received callback on the service's own thread, behind a
//!   [`Guard`](crate::guard::Guard). A message the service delivered that cannot be read is
//!   counted in the port's losses.
//! - **Output** sends each packet through a connection that registers no handler, each at
//!   its time: the service holds a message with a time ahead of its clock until then. It
//!   refuses a time more than 20 s ahead, which the session's output plan never sends (it
//!   schedules at most [`MAX_OUTPUT_AHEAD`](tutti_midi_runtime::MAX_OUTPUT_AHEAD) ahead), so
//!   a refusal is a clock fault: the packet is refused and counted in the port's losses,
//!   never offered again.
//! - **The device watch** is the service's endpoint watcher: an endpoint added, removed or
//!   updated reaches the list from the notification, with no re-list. A watcher that
//!   stops, or a change it cannot read, ends the watch with the cause.
//! - **Virtual endpoints** are the service's virtual devices: one UMP Endpoint with the
//!   declared Function Blocks, published on a session of its own and removed when the
//!   endpoint is dropped (`virtual_endpoint`).
//! - **Availability.** One session with the service is made on first use and shared by the
//!   connections. A PC without the API, or with the service stopped, fails at open
//!   ([`MidiHardwareError::MidiServicesApiMissing`],
//!   [`MidiHardwareError::MidiServicesNotRunning`]), never with a fallback to another
//!   backend.

mod input;
mod output;
pub(super) mod virtual_endpoint;
mod watch;

use std::sync::Arc;

use crate::InputProducerHandle;
use crate::capability::{Described, OsEndpoint, from_os, legacy};
use crate::devices::ChangeSink;
use crate::devices::reporter::os_devices;
use crate::endpoints::{DeviceOut, InputConnection, MidiEndpoints, Watch};
use crate::error::{MidiHardwareError, NotFound, Result};
use crate::start::Started;
use tutti_midi_device::{EndpointId, OsDevice, OsEndpointIdentity};
use tutti_rt::Mutex;
use tutti_ump::read_protocol;
use tutti_winmidi2_ffi::{Declared, Endpoint, Error, Session, endpoints, ensure_service_available};

/// The name of the engine's session with the service.
const SESSION: &str = "tutti";

/// `error` as this crate reports it: the API or the service not being there is the named
/// cause, anything else the platform's own.
fn os(error: Error) -> MidiHardwareError {
    match error {
        Error::ApiMissing { code } => MidiHardwareError::MidiServicesApiMissing { code },
        Error::ServiceUnavailable => MidiHardwareError::MidiServicesNotRunning,
        other => MidiHardwareError::Os(other),
    }
}

/// A new session with the service, which is started if it is stopped.
///
/// # Errors
///
/// The named cause of the API or the service not being there, or the platform's own error
/// from making the session.
fn new_session() -> Result<Session> {
    ensure_service_available().map_err(os)?;
    Session::create(SESSION).map_err(os)
}

/// The [`EndpointId`] of the endpoint with device id `id`: a 64-bit FNV-1a digest of the
/// id read without regard to case (device interface paths compare so), the same in every
/// listing. A collision would name one endpoint as another, at odds of 2^-64 a pair.
fn endpoint_id(id: &str) -> EndpointId {
    EndpointId::from_raw(super::fnv1a::fnv1a(
        id.bytes().map(|b| b.to_ascii_lowercase()),
    ))
}

/// What the service declares of an endpoint, as the endpoint it describes: the protocols it
/// supports, the protocol the service and the endpoint agreed on, and the Function Blocks it
/// declares. The protocol in use is the agreed one, and MIDI 1.0 while none is agreed: what an
/// endpoint supports does not choose it. An endpoint the service could not describe (`None`) is
/// a legacy MIDI 1.0 endpoint.
fn described(declared: Option<&Declared>) -> Described {
    let Some(declared) = declared else {
        return Described {
            endpoint: legacy(),
            blocks_left_out: 0,
        };
    };
    from_os(
        // None agreed is a reserved protocol: MIDI 1.0 in use, and no support claimed by it.
        declared.protocol.unwrap_or(read_protocol(0)),
        Some(&declared.info),
        declared
            .blocks
            .iter()
            .map(|block| (block.info, block.name.as_deref())),
    )
}

/// An endpoint the service lists, as the endpoint it describes.
fn os_endpoint(endpoint: &Endpoint) -> OsEndpoint {
    let described = described(endpoint.declared.as_ref());
    OsEndpoint {
        id: endpoint_id(&endpoint.id),
        identity: OsEndpointIdentity::MidiServices(endpoint.id.clone()),
        name: endpoint.name.clone(),
        capability: described.endpoint,
        blocks_left_out: described.blocks_left_out,
    }
}

/// The endpoints the service lists now.
fn list() -> Result<Vec<OsEndpoint>> {
    Ok(endpoints().map_err(os)?.iter().map(os_endpoint).collect())
}

/// Every device now: each endpoint sends and receives, so each is one duplex device.
fn devices() -> Result<Vec<OsDevice>> {
    let listed = list()?;
    Ok(os_devices(&listed, &listed))
}

/// The endpoint `id` names now; [`NotFound::Endpoint`] when the service lists none.
fn resolve(id: EndpointId) -> Result<Endpoint> {
    endpoints()
        .map_err(os)?
        .into_iter()
        .find(|endpoint| endpoint_id(&endpoint.id) == id)
        .ok_or_else(|| NotFound::Endpoint(id).into())
}

/// The Windows [`MidiEndpoints`] implementation. Holds the one session with the service,
/// made on first use.
pub(super) struct MidiServicesEndpoints {
    session: Mutex<Option<Arc<Session>>>,
}

impl core::fmt::Debug for MidiServicesEndpoints {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MidiServicesEndpoints")
            .finish_non_exhaustive()
    }
}

impl MidiServicesEndpoints {
    /// The backend. No call is made into the service until one is needed.
    pub(super) fn new() -> Self {
        Self {
            session: Mutex::new(None),
        }
    }

    /// The session with the service, made if there is none. A connection keeps its clone,
    /// so it outlives the backend that opened it.
    ///
    /// # Errors
    ///
    /// The named cause of the API or the service not being there, or the platform's own
    /// error from making the session.
    fn session(&self) -> Result<Arc<Session>> {
        let mut held = self.session.lock();
        if let Some(session) = &*held {
            return Ok(Arc::clone(session));
        }
        let session = Arc::new(new_session()?);
        *held = Some(Arc::clone(&session));
        Ok(session)
    }
}

impl MidiEndpoints for MidiServicesEndpoints {
    fn watch(&self, sink: ChangeSink) -> Result<Box<dyn Watch>> {
        watch::start(sink)
    }

    fn inputs(&self) -> Result<Vec<OsEndpoint>> {
        list()
    }

    fn outputs(&self) -> Result<Vec<OsEndpoint>> {
        list()
    }

    fn open_input(
        &self,
        _started: Started,
        id: EndpointId,
        producer: InputProducerHandle,
    ) -> Result<Box<dyn InputConnection>> {
        let input = self.connect(id, |session, endpoint| {
            input::open(session, endpoint, producer)
        })?;
        Ok(Box::new(input))
    }

    fn open_output(&self, _started: Started, id: EndpointId) -> Result<Box<dyn DeviceOut>> {
        let output = self.connect(id, output::open)?;
        Ok(Box::new(output))
    }
}

impl MidiServicesEndpoints {
    /// Opens a connection to the endpoint `id` names with `open`, given the session and the
    /// endpoint's device id. A failed open drops the cached session, so the next open makes
    /// a new one (the service may have restarted), and is
    /// [`NotFound::Endpoint`] when the endpoint left since it was resolved.
    fn connect<T>(
        &self,
        id: EndpointId,
        open: impl FnOnce(Arc<Session>, &str) -> Result<T>,
    ) -> Result<T> {
        let endpoint = resolve(id)?;
        open(self.session()?, &endpoint.id).map_err(|error| {
            *self.session.lock() = None;
            match resolve(id) {
                Err(gone @ MidiHardwareError::NotFound(_)) => gone,
                _ => error,
            }
        })
    }
}

#[cfg(test)]
mod tests;
