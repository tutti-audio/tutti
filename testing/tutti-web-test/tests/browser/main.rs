//! tutti's Web MIDI code in a real headless Chrome (`cargo xtask test-web-browser`), with no mock:
//! what `navigator.requestMIDIAccess` does, the ports the system lists, and the backend over the
//! same `navigator`. The node suite (`tests/web`) drives a mock; this one checks the browser's own
//! answers and that the `web-sys` bindings the backend calls match them.
//!
//! It runs on Windows, where Chrome grants access with no kernel module and lists the GS
//! Wavetable Synth, an output with no input beside it: the suite needs that one output.
#![cfg(target_arch = "wasm32")]

use std::time::Duration;

use js_sys::wasm_bindgen::{JsCast, JsValue};
use js_sys::{Array, Function, Object, Promise, Reflect};
use tutti_midi_device::PortDirection;
use tutti_midi_hardware::{HardwareMidiInputs, MidiHardwareConfig, MidiSession};
use tutti_midi_runtime::{InputInlets, Outgoing, SendAt};
use tutti_ump::Ump;
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// The OS's name for the synth.
const SYNTH: &str = "Microsoft GS Wavetable Synth";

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

/// The ports of the access's `outputs` map, each with the key it is listed by.
fn outputs(access: &JsValue) -> Vec<(String, JsValue)> {
    let map = get(access, "outputs");
    Array::from(&call(&map, "entries", &[]))
        .iter()
        .map(|entry| {
            let pair = Array::from(&entry);
            (pair.get(0).as_string().expect("a string key"), pair.get(1))
        })
        .collect()
}

/// The names of the access's output ports, for a failure to show what Chrome listed.
fn output_names(access: &JsValue) -> Vec<String> {
    outputs(access)
        .iter()
        .filter_map(|(_, port)| get(port, "name").as_string())
        .collect()
}

/// The synth's output port of a fresh access.
async fn synth() -> (JsValue, JsValue) {
    let access = access(&[]).await;
    let (_, port) = outputs(&access)
        .into_iter()
        .find(|(_, port)| get(port, "name").as_string().as_deref() == Some(SYNTH))
        .unwrap_or_else(|| {
            panic!(
                "the access lists an output named {SYNTH}, not {:?}",
                output_names(&access)
            )
        });
    (access, port)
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

/// **The access lists the synth in `outputs`, a map keyed by port id, as an `output` port in the
/// `connected` state with an id of its own.**
///
/// Spec: webmidi/5.2#1, webmidi/5.3/outputs#1, webmidi/5.4/id#3, webmidi/5.4/type#2, webmidi/5.4.3/output#1, webmidi/5.4.4/connected#1, webmidi/5.4/onstatechange#2
#[wasm_bindgen_test]
async fn the_outputs_map_lists_the_synth_by_id() {
    let access = access(&[]).await;
    let outputs = outputs(&access);
    let mut ids = Vec::new();
    for (key, port) in &outputs {
        assert_eq!(
            &get(port, "id").as_string().unwrap(),
            key,
            "keyed by its id"
        );
        assert_eq!(get(port, "type").as_string().as_deref(), Some("output"));
        assert_eq!(get(port, "state").as_string().as_deref(), Some("connected"));
        assert!(
            Reflect::has(port, &"onstatechange".into()).unwrap(),
            "a port supports statechange"
        );
        ids.push(key.clone());
    }
    assert!(
        outputs
            .iter()
            .any(|(_, port)| get(port, "name").as_string().as_deref() == Some(SYNTH)),
        "the synth is listed among {:?}",
        output_names(&access)
    );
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
async fn the_synth_opens_and_closes_with_events_and_send_checks_its_data() {
    let (access, port) = synth().await;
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
    assert_eq!(seen("port"), [open_event.clone()]);
    assert_eq!(seen("access"), [open_event]);

    call(
        &port,
        "send",
        &[Array::of3(&0x90.into(), &60.into(), &100.into()).into()],
    );
    for bad in [Array::new(), Array::of2(&0x90.into(), &60.into())] {
        let send: Function = get(&port, "send").unchecked_into();
        let thrown = send
            .call1(&port, &bad)
            .expect_err("no whole message is refused");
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

/// **The backend lists the outputs the page lists and opens the synth's output over the real
/// `navigator`, and a Note On sent to it is accepted.** The backend is one per page, so the
/// whole session runs in one test.
#[wasm_bindgen_test]
async fn the_backend_lists_the_pages_outputs_and_opens_the_synth() {
    let executor = tutti_platform::Executor::new();
    let inlets = InputInlets::new(tutti_graph::EventCapacity::of(64), Duration::ZERO);
    let session = MidiSession::open(
        &executor,
        HardwareMidiInputs::new(inlets),
        MidiHardwareConfig::new(),
    )
    .expect("the session opens");
    let devices = session.devices().clone();
    let started = session.start().await.expect("Chrome grants the start");

    let page = access(&[]).await;
    let mut page_names: Vec<String> = outputs(&page)
        .into_iter()
        .map(|(_, port)| get(&port, "name").as_string().expect("a name"))
        .collect();
    page_names.sort();
    let listed = devices.list();
    let mut names: Vec<String> = listed
        .iter()
        .filter(|d| d.direction == PortDirection::Output)
        .map(|d| d.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, page_names, "the backend lists what the page lists");

    let synth = listed
        .iter()
        .find(|d| d.name == SYNTH)
        .unwrap_or_else(|| panic!("the backend lists {SYNTH}, not {listed:?}"));
    let mut sink = session
        .connect_output(started, &synth.id)
        .expect("the output opens");
    assert!(sink.is_alive());
    let note_on = Ump([0x2090_3C64, 0, 0, 0]);
    let batch = [Outgoing::new(
        tutti_graph::Offset::ZERO,
        SendAt::Now,
        note_on,
    )];
    assert_eq!(sink.queue_timed(&batch).packets(), 1);
    assert!(
        sink.is_alive(),
        "a send the browser accepted keeps it alive"
    );
}
