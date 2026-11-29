//! The Web MIDI backend over a `navigator.requestMIDIAccess` that a test installs: the
//! three answers a page can get (no Web MIDI, a denial, a grant), a connected input and
//! output through the grant, and a `statechange` that takes a listed port away. The mock is
//! a plain JavaScript object with the shape the W3C Web MIDI API gives `MIDIAccess`
//! (`inputs`, `outputs`, `onstatechange`) and its ports (`id`, `name`, `state`, `open`,
//! `close`, `onmidimessage`, `send`).
//!
//! The backend is one per page, so the whole session runs in one test: a second grant would
//! find the first's.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use js_sys::wasm_bindgen::{JsCast, JsValue};
use js_sys::{Array, Function, Object, Reflect};
use tutti_buffers::MaxBlock;
use tutti_graph::{
    Cx, Editor, EventCapacity, EventEdge, EventInputPort, EventKind, EventOutputPort, ForkByClone,
    InEvents, Io, Node, NodeKey, Offset, Prepare, Shape, Status, TransportPosition,
};
use tutti_midi_device::DeviceEvent;
use tutti_midi_hardware::{
    Connected, Devices, HardwareMidiInputs, InputFault, MidiHardwareConfig, MidiHardwareError,
    MidiSession,
};
use tutti_midi_runtime::{InputInlets, Outgoing, SendAt};
use tutti_platform::Instant;
use tutti_ump::Ump;
use tutti_units::{Frame, Losses, Moment, SampleRate, Samples};
use wasm_bindgen_test::wasm_bindgen_test;

/// Replaces the global `navigator` with the object `source` returns.
fn install_navigator(source: &str) -> JsValue {
    let body = format!(
        "const navigator = (function () {{ {source} }})();\n\
         Object.defineProperty(globalThis, 'navigator', {{ value: navigator, configurable: true, writable: true }});\n\
         return navigator;"
    );
    Function::new_no_args(&body)
        .call0(&JsValue::NULL)
        .expect("the mock installs")
}

fn get(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(key)).expect("the mock has the key")
}

/// The error a [`Devices::start`] failed with.
async fn start_error(devices: &Devices) -> MidiHardwareError {
    match devices.start().await {
        Ok(_) => panic!("the start resolved"),
        Err(failed) => match failed.cause() {
            MidiHardwareError::WebMidiDenied => MidiHardwareError::WebMidiDenied,
            MidiHardwareError::WebMidiUnavailable => MidiHardwareError::WebMidiUnavailable,
            other => panic!("unexpected cause {other:?}"),
        },
    }
}

fn call(object: &JsValue, method: &str, args: &[JsValue]) -> JsValue {
    let function: Function = get(object, method).unchecked_into();
    function
        .apply(object, &Array::from_iter(args))
        .expect("the mock method runs")
}

/// What a connected input's inlet emits, on the frame of each.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<(u64, Ump)>>>);

#[derive(Clone)]
struct Hear(Heard, Vec<InEvents>);

impl Node for Hear {
    fn shape(&self) -> Shape {
        Shape::EMPTY.events(1, 0)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, cx: &Cx<'_>, io: Io<'_>) -> Status {
        for &input in &self.1 {
            for event in io.events(input) {
                if let EventKind::Midi(ump) = event.kind {
                    (self.0)
                        .0
                        .lock()
                        .unwrap()
                        .push((cx.env.frame.get() + u64::from(event.offset.get()), ump));
                }
            }
        }
        Status::Silent
    }

    fn reset(&mut self) {}
}

/// **A page's three answers reach `Start`; a granted page's input delivers MIDI 1.0 UMP and
/// its output sends bytes with their time; a `statechange` that disconnects a port faults its
/// input and is a departure.** A navigator with no `requestMIDIAccess` is
/// `WebMidiUnavailable`; one that rejects with a NotAllowedError is `WebMidiDenied`; one that
/// grants was asked for SysEx and lists its connected ports.
///
/// The input fires `90 3C 64` (Note On, channel 1, note 60, velocity 100), which the graph's
/// inlet emits as the type 2 UMP `0x2090_3C64` (M2-104 section 7.3). The output is queued
/// that Note On at once (`send(data)` with no timestamp) and again due 20 ms from now, which
/// `send` gets as the page clock's reading of that instant. A `send` that throws
/// InvalidStateError is counted lost and ends the output. A port that becomes
/// `"disconnected"` faults its input and, at the `MIDIAccess`'s `statechange`, leaves the
/// list as `Removed`. A port whose `open()` rejects faults its input with `DriverClosed` and
/// leaves its output dead, and an output whose own `statechange` reports it disconnected is
/// dead before any send; a dead output counts each packet lost and calls `send` for none.
/// Dropping the connections clears the input's callback and closes the ports.
/// Spec: webmidi/4.3.1/sysex#1, webmidi/5.4.2/send#11
#[wasm_bindgen_test]
async fn a_page_grants_delivers_sends_and_disconnects() {
    const RATE: f64 = 48_000.0;
    let executor = tutti_platform::Executor::new();
    let inlets = InputInlets::new(EventCapacity::of(64), Duration::ZERO);
    let origin = Instant::now();
    inlets.set_clock(Some(Arc::new(move || {
        Some((origin, Moment::new(Frame::new(0), SampleRate::of(RATE))))
    })));
    let mut session = MidiSession::open(
        &executor,
        HardwareMidiInputs::new(Arc::clone(&inlets)),
        MidiHardwareConfig::new(),
    )
    .expect("the session opens");
    let devices = session.devices().clone();
    let events = devices.subscribe();
    assert!(devices.list().is_empty(), "nothing is listed before access");

    install_navigator("return {};");
    assert!(matches!(
        start_error(&devices).await,
        MidiHardwareError::WebMidiUnavailable
    ));

    install_navigator(
        "return { requestMIDIAccess() { return Promise.reject({ name: 'NotAllowedError' }); } };",
    );
    assert!(matches!(
        start_error(&devices).await,
        MidiHardwareError::WebMidiDenied
    ));

    let navigator = install_navigator(
        "const port = (type, id, name, rejects) => ({ id, name, manufacturer: '', state: 'connected', \
                         connection: 'closed', type, onstatechange: null, closed: 0, sent: [], \
                         sendThrows: null, onmidimessage: null, \
                         open() { return rejects ? Promise.reject({ name: 'InvalidStateError' }) \
                                                 : Promise.resolve(this); }, \
                         close() { this.closed++; return Promise.resolve(this); }, \
                         fire(data, timeStamp) { \
                             this.onmidimessage({ type: 'midimessage', data: new Uint8Array(data), timeStamp }); }, \
                         send(data, timestamp) { \
                             if (this.sendThrows) { throw { name: this.sendThrows }; } \
                             this.sent.push({ data: Array.from(data), timestamp }); } });\n\
         const input = port('input', 'in-1', 'Mock Keys', false);\n\
         const output = port('output', 'out-1', 'Mock Pads', false);\n\
         const inputs = [input, port('input', 'in-2', 'Mock Broken In', true)];\n\
         const outputs = [output, port('output', 'out-2', 'Mock Broken Out', true), \
                          port('output', 'out-3', 'Mock Unplugged', false)];\n\
         const access = { inputs: new Map(inputs.map(p => [p.id, p])), \
                          outputs: new Map(outputs.map(p => [p.id, p])), \
                          sysexEnabled: true, onstatechange: null, \
                          fire() { this.onstatechange({ type: 'statechange', port: input }); } };\n\
         return { requests: [], access, input, output, inputs, outputs, \
                  requestMIDIAccess(options) { this.requests.push(options); \
                                               return Promise.resolve(this.access); } };",
    );
    let started = session.start().await.expect("the grant resolves the start");
    let asked = Array::from(&get(&navigator, "requests"));
    assert_eq!(asked.length(), 1);
    assert_eq!(
        get(&asked.get(0), "sysex"),
        JsValue::TRUE,
        "SysEx is requested"
    );
    let mut names: Vec<_> = devices.list().into_iter().map(|d| d.name).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Mock Broken In",
            "Mock Broken Out",
            "Mock Keys",
            "Mock Pads",
            "Mock Unplugged"
        ]
    );
    let id_of = |name: &str| {
        devices
            .list()
            .into_iter()
            .find(|device| device.name == name)
            .expect("the device is listed")
            .id
    };

    let input = get(&navigator, "input");
    let output = get(&navigator, "output");
    let keys = id_of("Mock Keys");
    let Connected::Opened(inlet) = session.connect_input(started, &keys).expect("connects") else {
        panic!("a new input opens");
    };
    let (mut editor, mut graph) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(48_000)),
    ));
    let heard = Heard::default();
    let listener = NodeKey(1);
    editor.insert(
        listener,
        "hear",
        ForkByClone(Hear(
            heard.clone(),
            Shape::EMPTY.events(1, 0).event_inputs().collect(),
        )),
    );
    editor.insert(NodeKey(2), "inlet", inlet);
    editor
        .connect_events(
            EventInputPort::new(listener, 0),
            EventEdge::Direct(EventOutputPort::new(NodeKey(2), 0)),
        )
        .unwrap();
    editor.commit().expect("commits");

    call(
        &input,
        "fire",
        &[
            Array::of3(&0x90.into(), &60.into(), &100.into()).into(),
            (now_ms() - 5.0).into(),
        ],
    );
    graph.process(48_000, &TransportPosition::default(), &[], &mut []);
    let notes: Vec<_> = heard
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|&(_, ump)| ump)
        .collect();
    assert_eq!(notes, [Ump([0x2090_3C64, 0, 0, 0])]);

    let pads = id_of("Mock Pads");
    let mut sink = session
        .connect_output(started, &pads)
        .expect("the output opens");
    let note_on = Ump([0x2090_3C64, 0, 0, 0]);
    let due = Instant::now() + Duration::from_millis(20);
    let page_due = now_ms() + 20.0;
    let batch = [
        Outgoing::new(Offset::ZERO, SendAt::Now, note_on),
        Outgoing::new(Offset::ZERO, SendAt::At(due), note_on),
    ];
    assert_eq!(sink.queue_timed(&batch).packets(), 2);
    let sent = Array::from(&get(&output, "sent"));
    assert_eq!(sent.length(), 2);
    let bytes = |call: u32| -> Vec<f64> {
        Array::from(&get(&sent.get(call), "data"))
            .iter()
            .filter_map(|byte| byte.as_f64())
            .collect()
    };
    assert_eq!(bytes(0), [144.0, 60.0, 100.0]);
    assert_eq!(bytes(1), bytes(0));
    assert!(
        get(&sent.get(0), "timestamp").is_undefined(),
        "at once: no timestamp"
    );
    let timestamp = get(&sent.get(1), "timestamp")
        .as_f64()
        .expect("a timestamp");
    assert!(
        (timestamp - page_due).abs() < 1.0,
        "{timestamp} is the page clock at the instant due ({page_due})"
    );

    Reflect::set(&output, &"sendThrows".into(), &"InvalidStateError".into()).unwrap();
    assert!(sink.is_alive());
    assert_eq!(sink.queue_timed(&batch[..1]).packets(), 1);
    assert_eq!(sink.losses(), Losses::lost(1));
    assert!(!sink.is_alive(), "a disconnected port ends the output");

    assert_eq!(session.input_fault(&keys), None);
    Reflect::set(&input, &"state".into(), &"disconnected".into()).unwrap();
    call(&input, "onstatechange", &[Object::new().into()]);
    assert_eq!(session.input_fault(&keys), Some(InputFault::DriverClosed));
    let _ = events.pending().count();
    call(&get(&navigator, "access"), "fire", &[]);
    let seen: Vec<_> = events.pending().collect();
    assert!(
        matches!(&seen[..], [DeviceEvent::Removed(info)] if info.name == "Mock Keys"),
        "{seen:?}"
    );

    // A port the browser rejects when opened is a fault on an input, and a dead output that
    // counts what it is given and sends nothing.
    let broken_in = id_of("Mock Broken In");
    let _ = session
        .connect_input(started, &broken_in)
        .expect("connects");
    let broken_out = session
        .connect_output(started, &id_of("Mock Broken Out"))
        .expect("the output opens");
    // The promise's reaction runs as a microtask: one timer turn is after it.
    gloo_timers::future::TimeoutFuture::new(0).await;
    assert_eq!(
        session.input_fault(&broken_in),
        Some(InputFault::DriverClosed)
    );
    let unplugged = session
        .connect_output(started, &id_of("Mock Unplugged"))
        .expect("the output opens");
    let outputs = Array::from(&get(&navigator, "outputs"));
    for (index, mut sink) in [(1, broken_out), (2, unplugged)] {
        let port = outputs.get(index);
        if index == 2 {
            assert!(sink.is_alive());
            Reflect::set(&port, &"state".into(), &"disconnected".into()).unwrap();
            call(&port, "onstatechange", &[Object::new().into()]);
        }
        assert!(!sink.is_alive(), "output {index} is gone before any send");
        assert_eq!(sink.queue_timed(&batch[..1]).packets(), 1);
        assert_eq!(sink.losses(), Losses::lost(1));
        assert_eq!(
            Array::from(&get(&port, "sent")).length(),
            0,
            "nothing is sent"
        );
    }

    drop(sink);
    session.disconnect_all_inputs();
    assert!(
        get(&input, "onmidimessage").is_falsy(),
        "the callback is cleared"
    );
    assert_eq!(get(&input, "closed").as_f64(), Some(1.0));
    assert_eq!(get(&output, "closed").as_f64(), Some(1.0));
}

fn now_ms() -> f64 {
    let performance = get(&js_sys::global(), "performance");
    call(&performance, "now", &[]).as_f64().unwrap()
}
