//! What an app needs is at the root of the crate.

#[allow(unused_imports)]
use tutti::{
    ConnectionConfig, ConnectionEvent, ConnectionState, Event, Events, InputControls, ListedDevice,
    Offline, Recording, input,
};
#[cfg(feature = "export")]
#[allow(unused_imports)]
use tutti::{ExportConfig, ExportTail};

#[cfg(feature = "midi")]
#[allow(unused_imports)]
use tutti::{
    AppTransport, FollowerLosses, MachineControl, MainThreadMarker, MidiConnectionState,
    MidiInputEvent, MidiOutputEvent, MidiVirtualPort,
};

#[test]
fn an_input_is_patched_with_the_names_of_the_root() {
    let (session, _offline): (tutti::Session<u32>, Offline<u32>) =
        tutti::Session::builder().offline().unwrap();
    let microphone: tutti::Key<InputControls> = tutti::Key::new(1);
    session
        .patch(input(microphone, ConnectionConfig::new()))
        .unwrap();
    let state: Option<ConnectionState> = session.controls(microphone).unwrap().now().state();
    assert_eq!(state, None);
}
