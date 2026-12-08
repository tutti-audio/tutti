//! **A transport request the plugin's editor makes reaches the host.** A
//! served plugin's editor is a second instance in the host's process
//! (`OutOfProcess::Editor`): the plugin's own buttons call `request_start` and
//! the rest on the host of that instance, not on the server's. The request
//! must come out where the server's own come out, the plugin's transport facet.
//!
//! Needs `cargo build -p tutti-plugin-server` first.

#![cfg(feature = "clap")]

use crate::clap_probe::{SAMPLE_RATE, load_probe};
use tutti_fixtures::{StandInWindow, machine_lock, main_thread};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use tutti_clap_test_plugin::{
    ClapProbe, GuiMode, HOSTEXT_CMD_START, HOSTEXT_CMD_START_BURST, HOSTEXT_CMD_STOP,
    HOSTEXT_CMD_TEMPO, HOSTEXT_CMD_TIME_SIGNATURE,
};
use tutti_music::TimeSignature;
use tutti_platform::Executor;
use tutti_plugin_host::{ClapTransportControl, Facet, PluginHandle};
use tutti_plugin_types::{ContentScale, TransportRequest};
use tutti_rt::Bells;
use tutti_units::{Bpm, Losses};

/// A waker that says it was woken.
#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

/// The facet of `handle`'s transport requests, over bells that outlive the call
/// (and the executor that rings them).
fn take_facet(handle: &PluginHandle) -> ((Executor, Bells), Facet<ClapTransportControl>) {
    let executor = Executor::new();
    let bells = Bells::new(&executor).expect("the bells start");
    let facet = handle
        .facet::<ClapTransportControl>(&bells.handle())
        .expect("a CLAP instance gives its transport facet");
    ((executor, bells), facet)
}

/// What the facet holds now, oldest first.
fn taken(facet: &mut Facet<ClapTransportControl>) -> Vec<TransportRequest> {
    std::iter::from_fn(|| facet.next()).collect()
}

/// **A request made in the served plugin's editor instance reaches the facet,
/// each one, in order.** The plugin asks for its
/// `on_main_thread` and calls the host from it; the editor's idle serves the
/// callback and then takes what it raised.
/// Spec: clap.ext.transport_control.host.request_start, clap.ext.transport_control.host.request_stop, clap.ext.transport_control.host.request_tempo, clap.ext.transport_control.host.request_time_signature, tutti.ext-clap-transport-control.model#2, tutti.ext-clap-transport-control.deliver#3, tutti.ext-clap-transport-control.deliver#4
#[test]
fn served_a_request_the_editor_instance_makes_reaches_the_facet_in_order() {
    let _lock = machine_lock();
    let probe = ClapProbe::open(
        &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
        tutti_fixtures::clap_probe(),
    );
    probe.set_gui_mode(GuiMode::Embeddable);
    let loaded = load_probe(SAMPLE_RATE);
    let main = main_thread();
    let (_bells, mut facet) = take_facet(&loaded.handle);
    let opened = loaded
        .handle
        .open_editor(main, StandInWindow.handle(), ContentScale::IDENTITY)
        .expect("the editor instance opens");
    assert!(
        opened.mirrored.is_ok(),
        "the editor instance took the state ({:?})",
        opened.mirrored
    );

    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    {
        let mut waiting = std::pin::pin!(facet.changed());
        assert_eq!(
            waiting.as_mut().poll(&mut cx),
            Poll::Pending,
            "no request waits yet"
        );
        let tempo = 140.0_f64.to_bits() as i64;
        for (cmd, a, b) in [
            (HOSTEXT_CMD_START, 0, 0),
            (HOSTEXT_CMD_STOP, 0, 0),
            (HOSTEXT_CMD_TEMPO, tempo, 0),
            (HOSTEXT_CMD_TIME_SIGNATURE, 7, 8),
        ] {
            probe.hostext_command_via_callback(cmd, a, b);
            // The first idle serves the callback, the second takes what it raised.
            loaded.handle.editor_idle(main);
            loaded.handle.editor_idle(main);
        }
        tutti_fixtures::wait_until(
            "the editor's report to wake the waiting future",
            tutti_fixtures::HANG_GUARD,
            || woken.0.load(Ordering::Acquire),
        );
        assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Ready(()));
    }
    assert_eq!(
        taken(&mut facet),
        [
            TransportRequest::Start,
            TransportRequest::Stop,
            TransportRequest::Tempo(Bpm::of(140.0)),
            TransportRequest::TimeSignature(TimeSignature::of(7, 8)),
        ]
    );
}

/// **In process, a request the plugin makes reaches the facet too**: the
/// instance that renders is the one that shows the editor, and its host callback
/// queues the request where the facet takes it.
/// Spec: clap.ext.transport_control.host.request_start, clap.ext.transport_control.host.request_tempo, clap.ext.transport_control.host.request_time_signature, tutti.ext-clap-transport-control.model#2, tutti.ext-clap-transport-control.deliver#3
#[test]
fn in_process_a_request_the_plugin_makes_reaches_the_facet() {
    use tutti_clap_host::ClapLoaded;
    use tutti_units::SampleRate;

    let _lock = machine_lock();
    let probe = ClapProbe::open(
        &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
        tutti_fixtures::clap_probe(),
    );
    let main = main_thread();
    let (_client, handle) = tutti_plugin_host::load_client::<ClapLoaded, f32>(
        main,
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::clap_probe()),
        SampleRate::of(SAMPLE_RATE),
    )
    .expect("the reference plugin loads in process");
    let (_bells, mut facet) = take_facet(&handle);

    for (cmd, a, b) in [
        (HOSTEXT_CMD_START, 0, 0),
        (HOSTEXT_CMD_TEMPO, 140.0_f64.to_bits() as i64, 0),
        (HOSTEXT_CMD_TIME_SIGNATURE, 7, 8),
    ] {
        probe.hostext_command_via_callback(cmd, a, b);
        // The first pass serves the callback, the second takes what it raised.
        handle.editor_idle(main);
        handle.editor_idle(main);
    }

    assert_eq!(
        taken(&mut facet),
        [
            TransportRequest::Start,
            TransportRequest::Tempo(Bpm::of(140.0)),
            TransportRequest::TimeSignature(TimeSignature::of(7, 8)),
        ]
    );
}

/// A hundred requests made at once, taken from the facet: how many it holds and
/// what it counts as refused.
fn flood(
    probe: &ClapProbe,
    handle: &PluginHandle,
    facet: &mut Facet<ClapTransportControl>,
) -> (usize, Losses) {
    let main = main_thread();
    probe.hostext_command_via_callback(HOSTEXT_CMD_START_BURST, 100, 0);
    // The first idle serves the callback, the second takes what it raised.
    handle.editor_idle(main);
    handle.editor_idle(main);
    (facet.by_ref().count(), facet.overflow())
}

/// **In process, the queue holds 64 requests and refuses the newest past them,
/// counted in `overflow`.** The served server's own queue and the bridge's are
/// held to the same capacity and count by the server's and the bridge's unit
/// tests (a served plugin's instance is in the server's process, out of this
/// test's reach).
/// Spec: tutti.ext-clap-transport-control.deliver#2, tutti.ext-clap-transport-control.counter#1
#[test]
fn in_process_a_flood_is_bounded_and_counted() {
    use tutti_clap_host::ClapLoaded;
    use tutti_units::SampleRate;

    let _lock = machine_lock();
    let probe = ClapProbe::open(
        &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
        tutti_fixtures::clap_probe(),
    );
    let (_client, handle) = tutti_plugin_host::load_client::<ClapLoaded, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::clap_probe()),
        SampleRate::of(SAMPLE_RATE),
    )
    .expect("the reference plugin loads in process");
    let (_bells, mut facet) = take_facet(&handle);

    let capacity = tutti_plugin_types::TransportCells::CAPACITY;
    assert_eq!(
        flood(&probe, &handle, &mut facet),
        (capacity, Losses::refused(100 - capacity as u64))
    );
}
