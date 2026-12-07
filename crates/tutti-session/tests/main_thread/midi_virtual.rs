//! A virtual MIDI input's work: `OpenVirtualEndpoint::run` takes the main thread's proof, and a
//! session that is gone leaves it nothing to publish on. The session's own receive end needs no
//! device, so these run over the fake OS layer.

use std::future::Future as _;

use tutti_fixtures::midi::device_identity;
use tutti_midi_hardware::VirtualSpec;
use tutti_midi_hardware::test_support::FakeBackend;
use tutti_platform::MainThreadMarker;
use tutti_session::{MidiPortError, Session};
use tutti_ump::EndpointName;

fn session() -> Session {
    let (backend, _) = FakeBackend::build_with(vec![], vec![], usize::MAX);
    Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .build()
        .expect("builds")
}

fn spec() -> VirtualSpec {
    VirtualSpec::new(
        EndpointName::new("tutti-session-virtual").unwrap(),
        device_identity(),
        None,
    )
}

/// What the wait resolved to on its first poll: a fake backend has nothing to start.
fn opened(s: &Session) -> tutti_session::OpenedVirtualMidiInput {
    let wait = s.open_midi_virtual(spec()).expect("begins");
    match std::pin::pin!(wait).poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
        std::task::Poll::Ready(outcome) => outcome.expect("a fake backend starts at once"),
        std::task::Poll::Pending => panic!("a fake backend's start is ready on the first poll"),
    }
}

/// **The work run on a session that is gone fails with `ShutDown`**: the executor it holds
/// weakly is dropped with the session, so nothing is published.
fn run_on_a_dropped_session_is_shut_down() {
    let main = MainThreadMarker::new().expect("the target's main is the main thread");
    let mut s = session();
    let opened = opened(&s);
    let (_input, work) = s.apply(opened).expect("opens");
    drop(s);
    assert!(matches!(work.run(main), Err(MidiPortError::ShutDown)));
}

/// **An open applied to another session is `Stale`**, and changes neither session.
fn an_open_applied_to_another_session_is_stale() {
    let first = session();
    let mut other = session();
    let opened = opened(&first);
    assert!(matches!(other.apply(opened), Err(MidiPortError::Stale)));
}

/// The cases of this module, run by `main`.
pub(crate) const CASES: &[(&str, fn())] = tutti_fixtures::cases!["midi_virtual";
run_on_a_dropped_session_is_shut_down,
an_open_applied_to_another_session_is_stale,
];
