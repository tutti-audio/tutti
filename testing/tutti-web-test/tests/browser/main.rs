//! tutti's Web MIDI code in a real headless Chrome (`cargo xtask test-web-browser`), with no mock:
//! what `navigator.requestMIDIAccess` does, the ports the system lists, and the backend over the
//! same `navigator`. The node suite (`tests/web`) drives a mock; this one checks the browser's own
//! answers and that the `web-sys` bindings the backend calls match them.
//!
//! It runs on macOS, where `examples/virtual_loopback.rs` publishes a CoreMIDI virtual source and
//! destination under one name before the suite starts. Chrome lists that name as an input and as
//! an output, and a message sent to the output comes back from the input.
#![cfg(target_arch = "wasm32")]

use std::sync::Arc;
use std::time::Duration;

use js_sys::wasm_bindgen::{JsCast, JsValue};
use js_sys::{Array, Function, Object, Promise, Reflect};
use tutti_buffers::MaxBlock;
use tutti_graph::{Editor, EventCapacity, EventEdge, EventInputPort, EventOutputPort};
use tutti_graph_node::{ForkByClone, NodeKey, Offset, Prepare, Shape, TransportPosition};
use tutti_midi_device::PortDirection;
use tutti_midi_hardware::{Connected, HardwareMidiInputs, MidiHardwareConfig, MidiSession};
use tutti_midi_runtime::{InputInlets, Outgoing, SendAt};
use tutti_ump::Ump;
use tutti_units::{SampleRate, Samples};
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

#[path = "../common/hear.rs"]
mod hear;

use hear::{Hear, Heard};

wasm_bindgen_test_configure!(run_in_browser);

/// The name `examples/virtual_loopback.rs` gives its virtual endpoints, listed as an input and as
/// an output.
const LOOPBACK: &str = "tutti web test loopback";

fn get(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(key)).unwrap_or_else(|_| panic!("`{key}` is readable"))
}

fn call(object: &JsValue, method: &str, args: &[JsValue]) -> JsValue {
    let function: Function = get(object, method).unchecked_into();
    function
        .apply(object, &Array::from_iter(args))
        .unwrap_or_else(|e| panic!("`{method}` threw {e:?}"))
}

fn error_name(error: &JsValue) -> String {
    get(error, "name").as_string().unwrap_or_default()
}

/// What `navigator.requestMIDIAccess(options)` returns to the page.
fn request(options: &[(&str, bool)]) -> JsValue {
    let navigator = get(&js_sys::global(), "navigator");
    let object = Object::new();
    for &(key, value) in options {
        Reflect::set(&object, &key.into(), &value.into()).unwrap();
    }
    call(&navigator, "requestMIDIAccess", &[object.into()])
}

async fn access(options: &[(&str, bool)]) -> JsValue {
    JsFuture::from(request(options).unchecked_into::<Promise>())
        .await
        .unwrap_or_else(|e| panic!("the request rejected with {}", error_name(&e)))
}

/// The ports of one of the access's maps (`inputs`, `outputs`), each with the key it is listed by.
fn ports(access: &JsValue, map: &str) -> Vec<(String, JsValue)> {
    let map = get(access, map);
    Array::from(&call(&map, "entries", &[]))
        .iter()
        .map(|entry| {
            let pair = Array::from(&entry);
            (pair.get(0).as_string().expect("a string key"), pair.get(1))
        })
        .collect()
}

/// **`requestMIDIAccess` returns a Promise at once, resolves with a new `MIDIAccess` on each call
/// and reports whether SysEx was asked for.** The page is granted by the profile
/// (`webdriver.json`), so the request is approved without a prompt.
///
/// Spec: webmidi/4.3/requestMIDIAccess#1, webmidi/4.3/requestMIDIAccess#4, webmidi/4.3/requestMIDIAccess#11, webmidi/4.3/requestMIDIAccess#18, webmidi/4.3/requestMIDIAccess#20, webmidi/5.3/sysexEnabled#1, webmidi/5.3/onstatechange#2
#[wasm_bindgen_test]
async fn a_request_resolves_with_a_new_access_each_time() {
    let pending = request(&[("sysex", true)]);
    assert!(
        pending.is_instance_of::<Promise>(),
        "the call returns a Promise"
    );
    let first = JsFuture::from(pending.unchecked_into::<Promise>())
        .await
        .expect("the grant resolves");
    let constructor_name = |access: &JsValue| get(&get(access, "constructor"), "name").as_string();
    assert_eq!(
        constructor_name(&first).as_deref(),
        Some("MIDIAccess"),
        "it resolves with a MIDIAccess"
    );
    assert_eq!(get(&first, "sysexEnabled"), JsValue::TRUE);

    let second = access(&[]).await;
    assert_eq!(constructor_name(&second).as_deref(), Some("MIDIAccess"));
    assert!(
        !Object::is(&first, &second),
        "a second call makes a new MIDIAccess"
    );
    assert_eq!(
        get(&second, "sysexEnabled"),
        JsValue::FALSE,
        "SysEx is off when not asked for"
    );

    assert!(
        get(&first, "onstatechange").is_null(),
        "the handler is supported, unset"
    );
    let handler = Function::new_no_args("");
    Reflect::set(&first, &"onstatechange".into(), &handler).unwrap();
    assert!(Object::is(&get(&first, "onstatechange"), &handler));
}

/// **The access lists the system's ports in two maps keyed by port id, each port with its
/// direction's `type`, a unique id and the `connected` state.**
///
/// Spec: webmidi/5.1#1, webmidi/5.2#1, webmidi/5.3/inputs#1, webmidi/5.3/outputs#1, webmidi/5.4/id#3, webmidi/5.4/type#2, webmidi/5.4/type#3, webmidi/5.4.3/input#1, webmidi/5.4.3/output#1, webmidi/5.4.4/connected#1, webmidi/5.4.1/onmidimessage#1, webmidi/5.4/onstatechange#2
#[wasm_bindgen_test]
async fn the_maps_list_connected_ports_by_id() {
    let access = access(&[]).await;
    let inputs = ports(&access, "inputs");
    let outputs = ports(&access, "outputs");
    for (map, list) in [("inputs", &inputs), ("outputs", &outputs)] {
        assert!(
            list.iter()
                .any(|(_, port)| get(port, "name").as_string().as_deref() == Some(LOOPBACK)),
            "the loopback is listed in {map}"
        );
    }
    let mut ids = Vec::new();
    for (kind, list) in [("input", &inputs), ("output", &outputs)] {
        for (key, port) in list {
            assert_eq!(
                &get(port, "id").as_string().unwrap(),
                key,
                "keyed by its id"
            );
            assert_eq!(get(port, "type").as_string().as_deref(), Some(kind));
            assert_eq!(get(port, "state").as_string().as_deref(), Some("connected"));
            assert!(
                Reflect::has(port, &"onstatechange".into()).unwrap(),
                "a port supports statechange"
            );
            ids.push(key.clone());
        }
    }
    for (_, port) in &inputs {
        assert!(
            Reflect::has(port, &"onmidimessage".into()).unwrap(),
            "an input supports midimessage"
        );
    }
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "every port id is its own");
}

/// **An explicit `open` resolves with the port, leaves it open and queues a `statechange` for the
/// port and the access; `close` does the same and leaves it closed; a closed port stays closed
/// until something opens it. `send` takes a plain array and refuses data that holds no whole
/// message.**
///
/// Spec: webmidi/5.4/open#5, webmidi/5.4/open#6, webmidi/5.4/open#18, webmidi/5.4/close#5, webmidi/5.4/close#6, webmidi/5.4/close#16, webmidi/5.4.5/open#1, webmidi/5.4.5/closed#1, webmidi/5.4.5/closed#2, webmidi/5.4.2/send#3, webmidi/5.4.2/send#6
#[wasm_bindgen_test]
async fn a_port_opens_and_closes_with_events_and_send_checks_its_data() {
    let access = access(&[]).await;
    let (_, port) = ports(&access, "outputs")
        .into_iter()
        .find(|(_, port)| get(port, "name").as_string().as_deref() == Some(LOOPBACK))
        .expect("the loopback is listed as an output");
    let id = get(&port, "id").as_string().unwrap();
    let connection = |port: &JsValue| get(port, "connection").as_string();
    // What each `statechange` carried: the event's port id and connection.
    let log = Function::new_with_args(
        "port, access",
        "const log = { port: [], access: [] };\n\
         const note = e => e.port.id + ':' + e.port.connection;\n\
         port.onstatechange = e => log.port.push(note(e));\n\
         access.onstatechange = e => log.access.push(note(e));\n\
         return log;",
    )
    .call2(&JsValue::NULL, &port, &access)
    .expect("the handlers install");
    let seen = |side: &str| -> Vec<String> {
        Array::from(&get(&log, side))
            .iter()
            .filter_map(|entry| entry.as_string())
            .collect()
    };
    // An event is a task of its own, after the promise settles; the bound only guards a hang.
    async fn until(mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            gloo_timers::future::TimeoutFuture::new(25).await;
        }
        panic!("the event never arrived");
    }

    assert_eq!(
        connection(&port).as_deref(),
        Some("closed"),
        "closed until opened"
    );
    let opening: Promise = call(&port, "open", &[]).unchecked_into();
    let opened = JsFuture::from(opening)
        .await
        .expect("a connected port opens");
    assert!(Object::is(&opened, &port), "open resolves with the port");
    assert_eq!(connection(&port).as_deref(), Some("open"));
    until(|| !seen("port").is_empty() && !seen("access").is_empty()).await;
    let open_event = format!("{id}:open");
    assert_eq!(seen("port"), [open_event.as_str()]);
    assert_eq!(seen("access"), [open_event.as_str()]);

    call(
        &port,
        "send",
        &[Array::of3(&0x90.into(), &60.into(), &100.into()).into()],
    );
    // A lone data byte (running status) and a Note On cut short by a status byte hold no valid message.
    for bad in [
        Array::of1(&60.into()),
        Array::of3(&0x90.into(), &60.into(), &0x90.into()),
    ] {
        let send: Function = get(&port, "send").unchecked_into();
        let thrown = send.call1(&port, &bad).expect_err(&format!(
            "{:?} holds no valid message and is refused",
            bad.to_vec()
        ));
        assert_eq!(error_name(&thrown), "TypeError");
    }

    let closing: Promise = call(&port, "close", &[]).unchecked_into();
    let closed = JsFuture::from(closing).await.expect("close resolves");
    assert!(Object::is(&closed, &port));
    assert_eq!(connection(&port).as_deref(), Some("closed"));
    until(|| seen("port").len() == 2 && seen("access").len() == 2).await;
    assert_eq!(seen("port")[1], format!("{id}:closed"));
    assert_eq!(seen("access")[1], format!("{id}:closed"));
}

/// **The backend lists the ports the page lists, and a Note On sent to the loopback port comes
/// back through the input's inlet as the type 2 UMP of that note.** The backend is one per page,
/// so the whole session runs in one test. The input's callback reads the browser's
/// `MIDIMessageEvent`, whose `data` is a `Uint8Array` of one message.
///
/// Spec: webmidi/5.4.2/send#1, webmidi/5.5#1, webmidi/5.5/data#1
#[wasm_bindgen_test]
async fn the_backend_lists_the_pages_ports_and_loops_a_note_back() {
    const RATE: f64 = 48_000.0;
    let executor = tutti_platform::Executor::new();
    let inlets = InputInlets::new(EventCapacity::of(64), Duration::ZERO);
    let mut session = MidiSession::open(
        &executor,
        HardwareMidiInputs::new(Arc::clone(&inlets)),
        MidiHardwareConfig::new(),
    )
    .expect("the session opens");
    let devices = session.devices().clone();
    let started = session.start().await.expect("Chrome grants the start");

    let page = access(&[]).await;
    let mut page_names: Vec<String> = ["inputs", "outputs"]
        .into_iter()
        .flat_map(|map| ports(&page, map))
        .map(|(_, port)| get(&port, "name").as_string().expect("a name"))
        .collect();
    page_names.sort();
    let mut listed = devices.list();
    let mut names: Vec<String> = listed.iter().map(|d| d.name.clone()).collect();
    names.sort();
    assert_eq!(names, page_names, "the backend lists what the page lists");

    listed.retain(|d| d.name.contains(LOOPBACK));
    let id_of = |direction| {
        listed
            .iter()
            .find(|d| d.direction == direction)
            .expect("the loopback is listed both ways")
            .id
            .clone()
    };
    let Connected::Opened(inlet) = session
        .connect_input(started, &id_of(PortDirection::Input))
        .expect("the input connects")
    else {
        panic!("a new input opens");
    };
    let mut sink = session
        .connect_output(started, &id_of(PortDirection::Output))
        .expect("the output opens");

    let (mut editor, mut graph) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(512)),
    ));
    let heard = Heard::default();
    editor.insert(
        NodeKey(1),
        "hear",
        ForkByClone(Hear(
            heard.clone(),
            Shape::EMPTY.events(1, 0).event_inputs().collect(),
        )),
    );
    editor.insert(NodeKey(2), "inlet", inlet);
    editor
        .connect_events(
            EventInputPort::new(NodeKey(1), 0),
            EventEdge::Direct(EventOutputPort::new(NodeKey(2), 0)),
        )
        .unwrap();
    editor.commit().expect("commits");

    let note_on = Ump([0x2090_3C64, 0, 0, 0]);
    let batch = [Outgoing::new(Offset::ZERO, SendAt::Now, note_on)];
    assert_eq!(sink.queue_timed(&batch).packets(), 1);
    // The note arrives as a browser task: render a block per turn of the event loop until it is
    // heard. The bound only guards a hang.
    for _ in 0..400 {
        graph.process(512, &TransportPosition::default(), &[], &mut []);
        if !heard.0.lock().unwrap().is_empty() {
            break;
        }
        gloo_timers::future::TimeoutFuture::new(25).await;
    }
    let notes: Vec<_> = heard
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|&(_, ump)| ump)
        .collect();
    assert_eq!(notes, [note_on]);
}
