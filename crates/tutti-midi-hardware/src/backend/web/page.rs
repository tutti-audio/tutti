//! The page thread's side of Web MIDI: the one file that names the browser's bindings.
//!
//! A `MIDIAccess` and the closures the browser calls back are JavaScript values, which are
//! neither `Send` nor `Sync`, so none sits in a type that crosses threads. They sit in a
//! [`Table`] in a `thread_local!` of the thread that asked for access (the page's), under
//! the ids the table minted, and the rest of the crate holds ids. A call that finds no
//! entry (another thread's table has none) gets `None`, never a panic. An id released
//! from any thread goes to [`ORPHANS`], and the page thread drops its entry at the next
//! request, open, send, release or access callback. A port the page opened sits in the table with the callbacks it
//! set; releasing its id clears them, closes the port and drops them.
//!
//! The `requestMIDIAccess` promise is bridged by `then` callbacks, not a spawned
//! future: the fulfilment callback stores the `MIDIAccess`, listens for `statechange` and
//! tells its owner it is [ready](Settled::ready); the rejection callback names the
//! failure. Each reports through plain functions of the owner, so what the owner holds
//! stays `Send`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use js_sys::{Reflect, Uint8Array};
use tutti_midi_device::EndpointId;
use tutti_platform::Instant;
use tutti_rt::FaultLatch;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    MidiAccess, MidiInput, MidiMessageEvent, MidiOptions, MidiOutput, MidiPort,
    MidiPortDeviceState, Navigator,
};

use crate::InputFault;
use crate::InputProducerHandle;
use crate::backend::side::Side;
use crate::backend::web_port::failure::{SendFailure, from_dom_exception};
use crate::backend::web_port::input::{Arrivals, departed};
use crate::backend::web_port::output::dom_ms;
use crate::backend::web_port::ports::{PortSnapshot, endpoint_id};
use crate::backend::web_port::table::{Orphans, Table};
use crate::error::{MidiHardwareError, NotFound};
use crate::guard::Guard;
use crate::stamp::Paired;

/// What the page thread keeps for a JavaScript value.
enum Entry {
    Access(MidiAccess),
    /// A closure the browser calls back, held for as long as the browser may.
    Callback {
        _closure: Closure<dyn FnMut(JsValue)>,
    },
    Input {
        _open: OpenInput,
    },
    Output(OpenOutput),
}

/// An input the page opened: its port, and the closures the browser calls for its
/// messages and its state.
struct OpenInput {
    port: MidiInput,
    _message: Closure<dyn FnMut(MidiMessageEvent)>,
    _state: Closure<dyn FnMut(JsValue)>,
}

impl Drop for OpenInput {
    fn drop(&mut self) {
        self.port.set_onmidimessage(None);
        self.port.set_onstatechange(None);
        let _ = self.port.close();
    }
}

/// An output the page opened.
struct OpenOutput {
    port: MidiOutput,
    _state: Closure<dyn FnMut(JsValue)>,
}

impl Drop for OpenOutput {
    fn drop(&mut self) {
        self.port.set_onstatechange(None);
        let _ = self.port.close();
    }
}

#[derive(Default)]
struct Page {
    table: Table<Entry>,
    /// The id of this thread's `MIDIAccess`, once it is granted.
    access: Option<u32>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
}

/// The ids released, for the thread of their table to sweep.
static ORPHANS: Orphans = Orphans::new();

/// Drops the entries released since the last sweep. Runs at the start of every request,
/// open and send, and of the callbacks that run once or answer the access; never inside
/// a port's callback, which its own release could drop while it runs.
fn sweep() {
    // Dropping a `Closure` or a `MIDIAccess` handle calls nothing back into Rust, so the
    // entries drop under the borrow. `try_with`: a thread that is ending has no table.
    let _ = PAGE.try_with(|page| page.borrow_mut().table.sweep(&ORPHANS));
}

/// What the page tells its owner, as plain functions.
#[derive(Clone, Copy)]
pub(super) struct Settled {
    /// The `MIDIAccess` is granted and in this thread's table.
    pub ready: fn(),
    /// A `statechange` fired: a port came, went or changed.
    pub changed: fn(),
    /// The request failed.
    pub failed: fn(MidiHardwareError),
}

/// A request under way: the ids of its two callbacks. Dropping it releases them for the
/// next sweep, so a callback is never dropped while it runs.
#[derive(Debug)]
pub(super) struct Request {
    ids: [u32; 2],
}

impl Drop for Request {
    fn drop(&mut self) {
        for id in self.ids {
            ORPHANS.push(id);
        }
    }
}

/// The failure a rejected promise or a thrown call is: the DOMException's name.
fn failure_of(error: &JsValue) -> MidiHardwareError {
    from_dom_exception(&exception_name(error))
}

/// The name of a thrown DOMException.
fn exception_name(error: &JsValue) -> String {
    Reflect::get(error, &JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
        .unwrap_or_else(|| "unnamed exception".to_owned())
}

/// The page's `navigator`, when it has `requestMIDIAccess`.
fn navigator() -> Result<Navigator, MidiHardwareError> {
    let navigator = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator"))
        .ok()
        .filter(JsValue::is_object)
        .ok_or(MidiHardwareError::WebMidiUnavailable)?;
    let has_request = Reflect::get(&navigator, &JsValue::from_str("requestMIDIAccess"))
        .is_ok_and(|request| request.is_function());
    if has_request {
        Ok(navigator.unchecked_into())
    } else {
        Err(MidiHardwareError::WebMidiUnavailable)
    }
}

/// Asks the browser for MIDI access, with SysEx (every session uses it for MIDI-CI), and
/// reports the outcome through `settled` from a browser callback on this thread.
///
/// # Errors
///
/// [`MidiHardwareError::WebMidiUnavailable`] when the page has no `requestMIDIAccess`, or
/// the failure the call itself threw.
pub(super) fn request(settled: Settled) -> Result<Request, MidiHardwareError> {
    sweep();
    let navigator = navigator()?;
    let options = MidiOptions::new();
    options.set_sysex(true);
    let promise = navigator
        .request_midi_access_with_options(&options)
        .map_err(|error| failure_of(&error))?;

    let granted = Closure::once(move |access: JsValue| {
        sweep();
        grant(access.unchecked_into(), settled);
    });
    let refused = Closure::once(move |error: JsValue| {
        sweep();
        (settled.failed)(failure_of(&error));
    });
    let _ = promise.then2(&granted, &refused);
    let ids = PAGE.with(|page| {
        let mut page = page.borrow_mut();
        [
            page.table.insert(Entry::Callback { _closure: granted }),
            page.table.insert(Entry::Callback { _closure: refused }),
        ]
    });
    Ok(Request { ids })
}

/// Keeps `access` in this thread's table, listens for its `statechange`, and says it is ready.
fn grant(access: MidiAccess, settled: Settled) {
    let changed = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        sweep();
        (settled.changed)();
    });
    access.set_onstatechange(Some(changed.as_ref().unchecked_ref()));
    PAGE.with(|page| {
        let mut page = page.borrow_mut();
        let id = page.table.insert(Entry::Access(access));
        page.access = Some(id);
        page.table.insert(Entry::Callback { _closure: changed });
    });
    (settled.ready)();
}

/// This thread's `MIDIAccess`, if it holds one.
fn access() -> Option<MidiAccess> {
    PAGE.with(|page| {
        let page = page.borrow();
        match page.table.get(page.access?) {
            Some(Entry::Access(access)) => Some(access.clone()),
            _ => None,
        }
    })
}

/// Whether this thread holds the `MIDIAccess`: the page thread, once the request resolved.
pub(super) fn on_page() -> bool {
    access().is_some()
}

/// The ports of a `MIDIInputMap` or `MIDIOutputMap`, as the page reads them.
fn snapshots(values: &js_sys::Iterator) -> Vec<PortSnapshot> {
    let Ok(Some(ports)) = js_sys::try_iter(values) else {
        return Vec::new();
    };
    ports
        .filter_map(Result::ok)
        .map(|port| snapshot(&port.unchecked_into()))
        .collect()
}

/// What the page reads of `port` now.
fn snapshot(port: &MidiPort) -> PortSnapshot {
    PortSnapshot {
        id: port.id(),
        name: port.name(),
        connected: port.state() == MidiPortDeviceState::Connected,
    }
}

/// The input and output ports the page lists now; `None` on a thread with no `MIDIAccess`.
pub(super) fn list() -> Option<(Vec<PortSnapshot>, Vec<PortSnapshot>)> {
    let access = access()?;
    Some((
        snapshots(&access.inputs().values()),
        snapshots(&access.outputs().values()),
    ))
}

/// The page's clock read together with `Instant::now()`, for the instants and the
/// DOMHighResTimeStamp of one batch or one open. `None` where the page has no
/// `performance.now()` to read.
///
/// `tutti_platform::Instant` on the web is `performance.now()` itself (`web-time`), so on
/// the page thread the two clocks share their zero and the pairing is exact; with wasm
/// threads `web-time` adds the thread's time origin, which the page's does not, and the
/// pairing is what keeps the two together.
pub(super) fn pairing() -> Option<Paired> {
    let before = Instant::now();
    let performance = Reflect::get(&js_sys::global(), &JsValue::from_str("performance")).ok()?;
    let now: js_sys::Function = Reflect::get(&performance, &JsValue::from_str("now"))
        .ok()?
        .dyn_into()
        .ok()?;
    let reading = now.call0(&performance).ok()?.as_f64()?;
    let after = Instant::now();
    Some(Paired::midpoint(
        before,
        after,
        Duration::try_from_secs_f64(reading / 1000.0).ok()?,
    ))
}

/// Opens `port` and runs `failed` if the browser rejects it.
///
/// The promise's two handlers sit in the table, and each releases both once it has run, so
/// neither is dropped while the promise is pending (whether or not the port is released
/// meanwhile) and neither outlives it.
fn open(port: &MidiPort, failed: impl FnOnce() + 'static) {
    let ids = Rc::new(Cell::new([0; 2]));
    let release = |ids: &Rc<Cell<[u32; 2]>>| {
        let ids = Rc::clone(ids);
        move || ids.get().into_iter().for_each(|id| ORPHANS.push(id))
    };
    let (opened_release, refused_release) = (release(&ids), release(&ids));
    let opened = Closure::once(move |_: JsValue| opened_release());
    let refused = Closure::once(move |_: JsValue| {
        failed();
        refused_release();
    });
    let _ = port.open().then2(&opened, &refused);
    ids.set(PAGE.with(|page| {
        let mut page = page.borrow_mut();
        [
            page.table.insert(Entry::Callback { _closure: opened }),
            page.table.insert(Entry::Callback { _closure: refused }),
        ]
    }));
}

/// The `side` port that `id` names on this thread's `MIDIAccess`, connected.
fn find(side: Side, id: EndpointId) -> Result<MidiPort, MidiHardwareError> {
    let access = access().ok_or(MidiHardwareError::WebMidiOffPage)?;
    let ports = match side {
        Side::Input => access.inputs().values(),
        Side::Output => access.outputs().values(),
    };
    let ports = js_sys::try_iter(&ports).ok().flatten();
    ports
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|port| port.unchecked_into::<MidiPort>())
        .find(|port| snapshot(port).connected && endpoint_id(side, &port.id()) == id)
        .ok_or_else(|| NotFound::Endpoint(id).into())
}

/// Opens the input `id` names and delivers its messages into `producer`; a port that
/// disconnects or will not open raises `died`. Returns the table id of the open port.
///
/// # Errors
///
/// [`MidiHardwareError::WebMidiOffPage`] off the page's thread,
/// [`NotFound::Endpoint`] for a port that is not a connected input.
pub(super) fn open_input(
    id: EndpointId,
    mut producer: InputProducerHandle,
    died: &Arc<FaultLatch<InputFault>>,
) -> Result<u32, MidiHardwareError> {
    sweep();
    let port: MidiInput = find(Side::Input, id)?.unchecked_into();
    let guard = Guard::new(Arc::clone(died));
    let mut arrivals = Arrivals::new();
    let message = Closure::<dyn FnMut(MidiMessageEvent)>::new(move |event: MidiMessageEvent| {
        guard.run(|| {
            let seen = Instant::now();
            if let Ok(data) = event.data() {
                arrivals.deliver(&data, event.time_stamp(), seen, pairing(), |ump, at| {
                    // A full inlet counts the loss itself.
                    let _ = producer.push(ump, at);
                });
            }
        });
    });
    let watched: MidiPort = port.clone().unchecked_into();
    let state = {
        let died = Arc::clone(died);
        Closure::<dyn FnMut(JsValue)>::new(move |_| {
            if let Some(fault) = departed(&snapshot(&watched)) {
                died.raise(fault);
            }
        })
    };
    port.set_onmidimessage(Some(message.as_ref().unchecked_ref()));
    port.set_onstatechange(Some(state.as_ref().unchecked_ref()));
    let unopened = Arc::clone(died);
    open(&port, move || unopened.raise(InputFault::DriverClosed));
    Ok(PAGE.with(|page| {
        page.borrow_mut().table.insert(Entry::Input {
            _open: OpenInput {
                port,
                _message: message,
                _state: state,
            },
        })
    }))
}

/// Opens the output `id` names; `gone` is set if the browser rejects it or reports the port
/// disconnected. Returns the table id of the open port.
///
/// # Errors
///
/// As [`open_input`].
pub(super) fn open_output(
    id: EndpointId,
    gone: &Arc<AtomicBool>,
) -> Result<u32, MidiHardwareError> {
    sweep();
    let port = find(Side::Output, id)?;
    let state = {
        let (gone, watched) = (Arc::clone(gone), port.clone());
        Closure::<dyn FnMut(JsValue)>::new(move |_| {
            if departed(&snapshot(&watched)).is_some() {
                gone.store(true, Ordering::Release);
            }
        })
    };
    port.set_onstatechange(Some(state.as_ref().unchecked_ref()));
    let unopened = Arc::clone(gone);
    open(&port, move || unopened.store(true, Ordering::Release));
    Ok(PAGE.with(|page| {
        page.borrow_mut().table.insert(Entry::Output(OpenOutput {
            port: port.unchecked_into(),
            _state: state,
        }))
    }))
}

/// Sends `data`, one complete message, through the output in table slot `entry`, at the
/// page clock's reading `at` (at once for `None`).
///
/// # Errors
///
/// What `send` threw ([`SendFailure`]); [`SendFailure::Other`] where this thread's table
/// has no such output.
pub(super) fn send(entry: u32, data: &[u8], at: Option<Duration>) -> Result<(), SendFailure> {
    sweep();
    let port = PAGE.with(|page| match page.borrow().table.get(entry) {
        Some(Entry::Output(open)) => Some(open.port.clone()),
        _ => None,
    });
    let port = port.ok_or(SendFailure::Other)?;
    let data = JsValue::from(Uint8Array::from(data));
    match at {
        Some(time) => port.send_with_timestamp(&data, dom_ms(time)),
        None => port.send(&data),
    }
    .map_err(|error| SendFailure::from_dom_exception(&exception_name(&error)))
}

/// Releases the table slot `entry`: this thread drops it now; another thread's table
/// drops it at its next sweep.
pub(super) fn release(entry: u32) {
    ORPHANS.push(entry);
    sweep();
}
