//! A session in a page that nobody has clicked on, and its MIDI with stand-ins for the browser's
//! MIDI system: no test asks the user or needs a device.
#![cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "cpal",
    feature = "wasm-bindgen"
))]

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_core::Stream;
use tutti_session::tutti_buffers::AudioBuf;
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_stream::MemorySource;
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::{
    ChangeResult, ClipConfig, ClipControls, Event, Key, LoadError, Patch, Session, clip,
};
use tutti_session::{ConnectionEvent, ConnectionState};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// Nothing polls the driver, so that nothing of the session runs on after the panic.
#[wasm_bindgen_test]
#[should_panic(expected = "a web page cannot wait: use the future or the stream instead")]
fn waiting_for_a_patch_panics() {
    let (session, _driver) = Session::builder().build::<u32>().unwrap();
    let applied = session.patch(Patch::new()).unwrap().applied;
    let _ = applied.wait();
}

#[wasm_bindgen_test]
#[should_panic(expected = "a web page cannot wait: start the session")]
fn running_the_driver_panics() {
    let (_session, driver) = Session::builder().build::<u32>().unwrap();
    driver.run();
}

#[wasm_bindgen_test]
async fn a_started_session_runs_by_itself_and_waits_for_a_click() {
    let session = Session::builder().start::<u32>().unwrap();
    // It is open when `start` returns, so that a click lets it play.
    assert!(matches!(
        session.output_state(),
        Some(ConnectionState::WaitingForUser(_))
    ));
    let mut events = session.events();
    assert!(matches!(
        events.try_next(),
        Some(Event::Output(ConnectionEvent::Opened(_)))
    ));
    let next = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
    assert!(matches!(
        next,
        Some(Event::Output(ConnectionEvent::WaitingForUser(_)))
    ));

    // Nothing is heard before the click, and an app that waits for this must not wait for that. Only
    // the timer of the session finishes it.
    let applied = session.patch(Patch::new()).unwrap().applied;
    assert_eq!(applied.await.unwrap(), ChangeResult::NotHeard);

    drop(session);
    let end = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
    assert!(end.is_none());
}

/// There are no threads, so the timer of the session does it, a part at a time.
#[wasm_bindgen_test]
async fn a_page_loads_sounds() {
    let session = Session::builder().start::<u32>().unwrap();
    let load = |frames| {
        let audio = AudioBuf::from_mono(SampleRate::HZ_44100, &vec![0.0; frames]);
        session.load(MemorySource::new(audio))
    };
    let long_task = load(441_000);
    let short_task = load(1);
    assert!(!long_task.is_finished());
    let long_sound = long_task.await.unwrap();
    let rate = long_sound.sample_rate().get();
    assert_eq!(long_sound.frames(), Samples::new((10.0 * rate) as usize));
    assert!(short_task.await.is_ok());

    let late_task = load(441_000);
    drop(session);
    assert!(matches!(late_task.await, Err(LoadError::Closed)));
}

/// Nothing plays before a click, so only a failure can be seen here: it shows that the timer reads.
#[wasm_bindgen_test]
async fn a_page_reads_streamed_sounds() {
    const CLIP: Key<ClipControls> = Key::new(1);

    let session = Session::builder().start::<u32>().unwrap();
    let mut events = session.events();
    let rate = session.load(MemorySource::new(AudioBuf::from_mono(
        SampleRate::HZ_44100,
        &[0.0],
    )));
    let rate = rate.await.unwrap().sample_rate();
    let open_count = AtomicUsize::new(0);
    let open = move || {
        if open_count.fetch_add(1, Ordering::Relaxed) > 0 {
            return Err(io::Error::other("the file is gone"));
        }
        Ok(MemorySource::new(AudioBuf::from_mono(rate, &[0.0; 100])))
    };
    let sound = session.stream(open).await.unwrap();
    // The sound keeps the source it was looked at with for the first clip. One that is not heard
    // takes it, so that the next one opens the file itself.
    let (other, mut offline) = Session::builder().offline::<u32>().unwrap();
    let first = ClipConfig::new(Beat::ZERO);
    other.patch(clip(CLIP, sound.clone(), first)).unwrap();
    other.transport().play(At::NextBlock).unwrap();
    offline.render(Samples::new(64), |_| {});
    session
        .patch(clip(CLIP, sound, ClipConfig::new(Beat::ZERO)))
        .unwrap();
    loop {
        let event = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
        if let Event::NodeFailed {
            id: clip, error, ..
        } = event.unwrap()
        {
            assert_eq!(clip, Some(1));
            assert_eq!(error.to_string(), "the file is gone");
            break;
        }
    }
    let fault = session.controls(CLIP).unwrap().now().fault();
    assert!(fault.is_some());
}

#[cfg(feature = "midi")]
mod midi {
    use std::time::Duration;

    use js_sys::{Function, Promise};
    use tutti_session::tutti_audio_device::TestDevice;
    use tutti_session::tutti_midi_connection::tutti_midi_os::{
        Error, OsPortIdentity, PortDirection, SavedPort,
    };
    use tutti_session::tutti_sync_midi::tutti_universal_sysex::Recipient;
    use tutti_session::tutti_sync_midi::tutti_universal_sysex::mtc::Rate;
    use tutti_session::tutti_ump::{Group, Ump};
    use tutti_session::{
        FollowConfig, MachineControl, MidiConnectionState, MidiInputConfig, MidiInputEvent,
        MidiOutputConfig, MidiOutputControls, MidiPorts, NotesControls, midi_input, midi_output,
        notes, wire,
    };
    use wasm_bindgen_futures::JsFuture;

    use super::*;

    const KEYS: Key<NotesControls> = Key::new(1);
    const SYNTH: Key<MidiOutputControls> = Key::new(2);

    /// A MIDI system with one input and one output of a drum machine, as `standIn`. The output
    /// keeps the bytes that it is sent.
    const GRANT_ACCESS: &str = "
        const port = (kind) => class extends EventTarget {
            constructor() {
                super();
                Object.assign(this, { id: kind, name: 'Drums', manufacturer: '' });
                Object.assign(this, { state: 'connected', sent: [] });
            }
            open() { return Promise.resolve(this); }
            close() { return Promise.resolve(this); }
            send(data) { this.sent.push(Array.from(data)); }
            clear() {}
        };
        globalThis.MIDIInput = port('input');
        globalThis.MIDIOutput = port('output');
        globalThis.MIDIAccess = class extends EventTarget {
            constructor(input, output) {
                super();
                this.inputs = new Map([['input', input]]);
                this.outputs = new Map([['output', output]]);
                this.sysexEnabled = true;
                this.onstatechange = null;
            }
        };
        const input = new globalThis.MIDIInput();
        const output = new globalThis.MIDIOutput();
        const access = new globalThis.MIDIAccess(input, output);
        globalThis.standIn = { input, output };
        navigator.requestMIDIAccess = () => Promise.resolve(access);
    ";

    fn run(script: &str) -> bool {
        let function = Function::new_no_args(script);
        function.call0(&Default::default()).unwrap().is_truthy()
    }

    async fn sleep(time: Duration) {
        let script = format!(
            "return new Promise((resolve) => setTimeout(resolve, {}));",
            time.as_millis()
        );
        let function = Function::new_no_args(&script);
        let promise = function.call0(&Default::default()).unwrap();
        JsFuture::from(Promise::from(promise)).await.unwrap();
    }

    /// Lets `speakers` play until `script` returns true.
    async fn play_until(speakers: &TestDevice, what: &str, mut is_done: impl FnMut() -> bool) {
        for _ in 0..500 {
            if is_done() {
                return;
            }
            sleep(Duration::from_millis(10)).await;
            speakers.render(480);
        }
        panic!("it takes long until {what}");
    }

    /// A session that plays on speakers of the test, kept running by the timers of the page.
    fn start() -> (Session<u32>, TestDevice) {
        let speakers = TestDevice::new("speakers");
        let plugged_in = speakers.clone();
        let builder = Session::builder().output_devices(move || [plugged_in.clone()]);
        (builder.start().unwrap(), speakers)
    }

    #[wasm_bindgen_test]
    async fn a_refusal_of_the_user_ends_the_connections_of_midi_nodes() {
        run("navigator.requestMIDIAccess =
                 () => Promise.reject(new DOMException('refused', 'NotAllowedError'));");
        let ports = MidiPorts::open().unwrap();
        let (session, _speakers) = start();
        let mut events = session.events();
        let input = midi_input(Key::new(3), &ports, MidiInputConfig::default());
        let port = SavedPort::new(OsPortIdentity::Other("synth".to_owned()), "synth");
        let output = midi_output(SYNTH, &ports, MidiOutputConfig::port(port));
        session.patch((input, output)).unwrap();
        assert!(matches!(ports.ready().await, Err(Error::PermissionDenied)));
        let mut ended = [false; 2];
        while ended != [true; 2] {
            let event = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
            match event.unwrap() {
                Event::MidiInput {
                    event: MidiInputEvent::Ended(Error::PermissionDenied),
                    ..
                } => ended[0] = true,
                Event::MidiOutput {
                    event: tutti_session::MidiOutputEvent::Ended(Error::PermissionDenied),
                    ..
                } => ended[1] = true,
                _ => {}
            }
        }
        let controls = session.controls(SYNTH).unwrap().now().clone();
        assert!(matches!(
            controls.state(),
            Some(MidiConnectionState::Ended(Error::PermissionDenied))
        ));
        drop(session);
        run("delete navigator.requestMIDIAccess;");
    }

    /// There is no thread that sends: the driver does, on the timers of the page.
    #[wasm_bindgen_test]
    async fn what_is_played_and_asked_of_a_device_is_sent_in_a_page() {
        run(GRANT_ACCESS);
        let ports = MidiPorts::open().unwrap();
        ports.ready().await.unwrap();
        let (session, speakers) = start();
        let find = |direction| {
            let mut list = ports.list().into_iter();
            list.find(|port| port.direction == direction).unwrap()
        };
        let output = MidiOutputConfig::port(&find(PortDirection::Output));
        let synth = midi_output(SYNTH, &ports, output);
        session
            .patch((notes(KEYS), synth, wire(KEYS, SYNTH)))
            .unwrap();
        let controls = session.controls(SYNTH).unwrap().now().clone();
        play_until(&speakers, "the port opens", || {
            controls.open_port().is_some()
        })
        .await;
        let clock = Ump::masked([0x10F8_0000, 0, 0, 0]);
        session.controls(KEYS).unwrap().now().send(clock).unwrap();
        play_until(&speakers, "the clock is sent", || {
            run("return standIn.output.sent.some((bytes) => bytes[0] === 0xF8);")
        })
        .await;

        // A device that is followed, which is asked to play by MIDI Machine Control.
        let mut config = FollowConfig::midi_clock(&find(PortDirection::Input));
        config.follow.control = Some(MachineControl::new(
            Recipient::AllCall,
            Group::MIN,
            Rate::Fps25,
        ));
        let device = session.transport().follow(&ports, config);
        play_until(&speakers, "the port for commands opens", || {
            device.open_control_port().is_some()
        })
        .await;
        session.transport().play(At::NextBlock).unwrap();
        play_until(&speakers, "the play is asked for", || {
            run("return standIn.output.sent.some((bytes) =>
                     bytes.join() === [0xF0, 0x7F, 0x7F, 0x06, 0x03, 0xF7].join());")
        })
        .await;

        drop(device);
        // A note that is down ends with the session, as the driver goes.
        let note_on = Ump::masked([0x2090_3C64, 0, 0, 0]);
        session.controls(KEYS).unwrap().now().send(note_on).unwrap();
        play_until(&speakers, "the note is sent", || {
            run("return standIn.output.sent.some((bytes) => bytes[0] === 0x90);")
        })
        .await;
        drop(session);
        play_until(&speakers, "the note ends", || {
            run("return standIn.output.sent.some((bytes) => bytes[0] === 0x80 && bytes[1] === 60);")
        })
        .await;
        run("delete navigator.requestMIDIAccess;");
    }
}
