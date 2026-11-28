//! The web backend: Web MIDI (W3C Web MIDI API), the MIDI 1.0 API a browser gives a page.
//!
//! This is the one module that names the browser's bindings (`web-sys`, `js-sys`,
//! `wasm-bindgen`); what the backend decides is [`web_port`](super::web_port), which runs on
//! every platform.
//!
//! - **Start** is the permission request: `navigator.requestMIDIAccess({ sysex: true })`
//!   (SysEx is always requested, as every session uses it for MIDI-CI and the Identity
//!   Request). A denial, a browser with no Web MIDI and any other failure resolve the
//!   [`Start`] with a named [`MidiHardwareError`]. One request serves the page: the first
//!   [`Start`] makes it, and a [`Start`] after a failed one asks again.
//! - **The list** is the `MIDIAccess`'s input and output maps, each connected port a MIDI
//!   1.0 endpoint named by `MIDIPort.id`. Before the access is granted the list is empty,
//!   and the watch is seeded when it is.
//! - **The watch** looks at the maps again on each `statechange` of the `MIDIAccess` and
//!   reports the difference.
//! - **An input** opens the `MIDIInput` the id names, sets its `onmidimessage` and
//!   delivers each message as MIDI 1.0 UMP through the same byte path a Windows
//!   Multimedia input uses, on the instant the event's `timeStamp` (`performance.now()`)
//!   gives. A port that goes `disconnected` or will not open faults the input.
//! - **An output** opens the `MIDIOutput` and sends each UMP as MIDI 1.0 bytes with
//!   `send(data, timestamp)`, the timestamp being the instant the event is due on the
//!   page's clock: the browser holds it. A `send` that throws, or a call off the page's
//!   thread, is counted in the output's losses.
//! - **Threads.** The `MIDIAccess` and the callbacks the browser calls back live in the
//!   thread-local table of the thread that asked for access ([`page`]); a call on another
//!   thread finds none, and [`MidiHardwareError::WebMidiOffPage`] says so.

mod page;
mod ports;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use tutti_midi_device::{EndpointId, OsDevice};
use tutti_rt::Mutex;

use self::ports::{WebInput, WebOutput};
use super::hub::{Registry, StartGate};
use super::side::Side;
use super::web_port::ports::{devices, endpoints};
use crate::InputFault;
use crate::InputProducerHandle;
use crate::capability::OsEndpoint;
use crate::devices::ChangeSink;
use crate::endpoints::{DeviceOut, InputConnection, MidiEndpoints, Watch};
use crate::error::{MidiHardwareError, Result};
use crate::start::{Start, Started};
use tutti_rt::FaultLatch;

/// What the page shares: where the request stands, and the watches registered with it.
/// One per page, as the `MIDIAccess` is.
struct Hub {
    gate: Arc<StartGate>,
    registry: Arc<Registry>,
    /// The generation last requested, and the request under way, which keeps its callbacks.
    asked: Mutex<(Option<u64>, Option<page::Request>)>,
}

fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(|| Hub {
        gate: Arc::new(StartGate::new()),
        registry: Arc::new(Registry::new()),
        asked: Mutex::new((None, None)),
    })
}

/// The page's callbacks into the hub.
const SETTLED: page::Settled = page::Settled {
    ready,
    changed,
    failed,
};

/// The access is granted: the gate reads ready first, so a watch registered while the
/// list is seeded seeds itself; the waiting `Start`s wake once every watch is seeded.
fn ready() {
    let hub = hub();
    let wakers = hub.gate.publish_ready();
    hub.registry.look_all();
    wakers.wake();
}

fn changed() {
    hub().registry.look_all();
}

fn failed(error: MidiHardwareError) {
    hub().gate.publish_failed(Arc::new(error), None).wake();
}

impl Hub {
    /// Makes the request the gate wants and has not had made.
    fn ensure_requested(&self) {
        let mut asked = self.asked.lock();
        let Some((generation, _)) = self.gate.wanted(asked.0) else {
            return;
        };
        asked.0 = Some(generation);
        match page::request(SETTLED) {
            Ok(request) => asked.1 = Some(request),
            Err(error) => {
                drop(asked);
                failed(error);
            }
        }
    }
}

/// The page's devices now: empty on a thread with no `MIDIAccess`.
fn snapshot() -> Vec<OsDevice> {
    page::list()
        .map(|(inputs, outputs)| devices(&inputs, &outputs))
        .unwrap_or_default()
}

/// The `side` endpoints now. Empty until the access is granted; where it is granted and this
/// thread does not hold it, [`MidiHardwareError::WebMidiOffPage`].
fn listing(side: Side) -> Result<Vec<OsEndpoint>> {
    match page::list() {
        Some((inputs, outputs)) => Ok(endpoints(
            side,
            match side {
                Side::Input => &inputs,
                Side::Output => &outputs,
            },
        )),
        None if hub().gate.is_ready() => Err(MidiHardwareError::WebMidiOffPage),
        None => Ok(Vec::new()),
    }
}

/// The Web MIDI [`MidiEndpoints`] implementation: a handle to the page's one hub.
#[derive(Debug)]
pub(super) struct WebEndpoints;

impl MidiEndpoints for WebEndpoints {
    fn start(&self) -> Start {
        let hub = hub();
        let (round, wakers) = hub.gate.begin(false);
        wakers.wake();
        hub.ensure_requested();
        hub.gate.start(round)
    }

    fn watch(&self, sink: ChangeSink) -> Result<Box<dyn Watch>> {
        let hub = hub();
        if hub.gate.is_ready() && !page::on_page() {
            return Err(MidiHardwareError::WebMidiOffPage);
        }
        Ok(hub
            .registry
            .register(sink, snapshot, || hub.gate.is_ready()))
    }

    fn inputs(&self) -> Result<Vec<OsEndpoint>> {
        listing(Side::Input)
    }

    fn outputs(&self) -> Result<Vec<OsEndpoint>> {
        listing(Side::Output)
    }

    fn open_input(
        &self,
        _started: Started,
        id: EndpointId,
        producer: InputProducerHandle,
    ) -> Result<Box<dyn InputConnection>> {
        let died = Arc::new(FaultLatch::<InputFault>::new());
        let entry = page::open_input(id, producer, &died)?;
        Ok(Box::new(WebInput::new(entry, died)))
    }

    fn open_output(&self, _started: Started, id: EndpointId) -> Result<Box<dyn DeviceOut>> {
        let gone = Arc::new(AtomicBool::new(false));
        let entry = page::open_output(id, {
            let gone = Arc::clone(&gone);
            move || gone.store(true, Ordering::Release)
        })?;
        Ok(Box::new(WebOutput::new(entry, gone)))
    }
}
