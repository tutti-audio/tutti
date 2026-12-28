//! What the session tells of its connections to MIDI ports, on the test system of `tutti-midi-os`.

use std::time::Duration;

use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_midi_connection::tutti_midi_os::testing::TestSystem;
use tutti_session::tutti_midi_connection::tutti_midi_os::{
    OsPortIdentity, PortDirection, SavedPort,
};
use tutti_session::web_time::Instant;
use tutti_session::{
    Driver, Events, FollowConfig, Key, MidiConnectionState, MidiInputConfig, MidiInputControls,
    MidiInputEvent, MidiOutputConfig, MidiOutputControls, MidiOutputEvent, MidiPorts, Session,
    midi_input, midi_output,
};

use crate::midi_support::wait_until;
use crate::support::TestId;

type Event = tutti_session::Event<TestId>;

const KEYBOARD: Key<MidiInputControls, TestId> = Key::new(TestId::Other(20));
const SYNTH: Key<MidiOutputControls, TestId> = Key::new(TestId::Other(21));

/// The port that the test system makes of a device of that name, as an app saves it.
fn saved(name: &str) -> SavedPort {
    SavedPort::new(OsPortIdentity::Other(name.to_owned()), name)
}

struct Studio {
    session: Session<TestId>,
    driver: Driver<TestId>,
    events: Events<Event>,
    system: TestSystem,
    ports: MidiPorts,
}

impl Studio {
    fn new() -> Self {
        let system = TestSystem::new();
        let ports = MidiPorts::open_with(system.builder()).unwrap();
        let builder = Session::builder().output_devices(|| [TestDevice::new("speakers")]);
        let (session, driver) = builder.build().unwrap();
        Self {
            events: session.events(),
            session,
            driver,
            system,
            ports,
        }
    }

    fn input(&self) -> MidiInputControls {
        self.session.controls(KEYBOARD).unwrap().now().clone()
    }

    fn output(&self) -> MidiOutputControls {
        self.session.controls(SYNTH).unwrap().now().clone()
    }

    /// Waits for an event of MIDI that `is_it` takes, and returns it.
    #[track_caller]
    fn event(&mut self, is_it: impl Fn(&Event) -> bool) -> Event {
        let start = std::time::Instant::now();
        loop {
            match self.events.try_next() {
                Some(event) if is_it(&event) => return event,
                // Data is for the nodes alone.
                Some(Event::MidiInput { event, .. } | Event::FollowedDevice(event)) => {
                    assert!(
                        !matches!(event, MidiInputEvent::Received { .. }),
                        "{event:?}"
                    );
                }
                Some(_) => {}
                None => {
                    assert!(start.elapsed() < Duration::from_secs(30), "no such event");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
}

/// The saved port is missing, and then there.
#[test]
fn a_midi_input_says_what_happens_to_it() {
    let mut studio = Studio::new();
    let config = MidiInputConfig::port(saved("Keys"));
    let patch = midi_input(KEYBOARD, &studio.ports, config.clone());
    studio.session.patch(patch).unwrap();
    let controls = studio.input();
    assert_eq!(controls.config(), config);
    let missing = studio.event(|event| matches!(event, Event::MidiInput { .. }));
    let Event::MidiInput { id, event, .. } = missing else {
        panic!("{missing:?}");
    };
    assert_eq!(id, KEYBOARD.id().clone());
    assert!(matches!(event, MidiInputEvent::Missing), "{event:?}");
    assert!(matches!(
        controls.state(),
        Some(MidiConnectionState::Lost(None))
    ));

    let port = studio.system.plug_in("Keys", PortDirection::Input);
    studio.event(|event| {
        matches!(
            event,
            Event::MidiInput {
                event: MidiInputEvent::Opened(_),
                ..
            }
        )
    });
    assert!(matches!(
        controls.state(),
        Some(MidiConnectionState::Running)
    ));
    let note = tutti_session::tutti_ump::Ump::masked([0x2090_3C64, 0, 0, 0]);
    assert!(studio.system.receive(&port, &[note]));
    studio.system.unplug(&port);
    // Looks at what comes before, too: no data.
    studio.event(|event| {
        matches!(
            event,
            Event::MidiInput {
                event: MidiInputEvent::Closed { .. },
                ..
            }
        )
    });

    studio.session.patch(tutti_session::Patch::new()).unwrap();
    assert_eq!(controls.state().map(|_| ()), None, "the node is gone");
}

/// The node stays for another config, and a patch with an equal one opens nothing.
#[test]
fn another_midi_config_goes_to_the_connection() {
    let mut studio = Studio::new();
    let first = studio.system.plug_in("first", PortDirection::Output);
    let second = studio.system.plug_in("second", PortDirection::Output);
    let patch = |studio: &Studio, name: &str| {
        let config = MidiOutputConfig::port(saved(name));
        let patch = midi_output(SYNTH, &studio.ports, config);
        studio.session.patch(patch).unwrap();
    };
    patch(&studio, "first");
    let controls = studio.output();
    let opened = studio.event(|event| {
        matches!(
            event,
            Event::MidiOutput {
                event: MidiOutputEvent::Opened(_),
                ..
            }
        )
    });
    assert!(matches!(&opened, Event::MidiOutput { id, .. } if id == SYNTH.id()));
    patch(&studio, "first");
    patch(&studio, "second");
    studio.event(|event| {
        matches!(
            event,
            Event::MidiOutput {
                event: MidiOutputEvent::Opened(port),
                ..
            } if port.name == "second"
        )
    });
    assert_eq!(controls.config(), MidiOutputConfig::port(saved("second")));
    assert_eq!(
        controls.open_port().map(|port| port.name),
        Some("second".to_owned())
    );
    assert_eq!(studio.system.open_count(&first), 1);
    assert_eq!(studio.system.open_count(&second), 1);

    drop(studio.driver);
    assert!(controls.state().is_none(), "the session is closed");
}

#[test]
fn an_input_takes_another_config_and_stays() {
    let mut studio = Studio::new();
    let first = studio.system.plug_in("first", PortDirection::Input);
    studio.system.plug_in("second", PortDirection::Input);
    let patch = |studio: &Studio, name: &str| {
        let config = MidiInputConfig::port(saved(name));
        let patch = midi_input(KEYBOARD, &studio.ports, config);
        studio.session.patch(patch).unwrap();
    };
    patch(&studio, "first");
    let controls = studio.input();
    wait_until(|| !controls.open_ports().is_empty());
    patch(&studio, "first");
    patch(&studio, "second");
    wait_until(|| {
        let ports = controls.open_ports();
        ports.iter().any(|port| port.name == "second")
    });
    assert_eq!(studio.system.open_count(&first), 1);
    wait_until(|| studio.system.open_input_count(&first) == 0);
    studio.driver.poll(Instant::now()).unwrap();
}

/// No device is opened offline.
#[test]
fn there_is_no_midi_state_offline() {
    let system = TestSystem::new();
    let ports = MidiPorts::open_with(system.builder()).unwrap();
    let (session, _offline) = Session::builder().offline::<TestId>().unwrap();
    let synth = midi_output(SYNTH, &ports, MidiOutputConfig::port(saved("Synth")));
    let keys = midi_input(KEYBOARD, &ports, MidiInputConfig::default());
    session.patch((synth, keys)).unwrap();
    assert!(session.controls(SYNTH).unwrap().now().state().is_none());
    assert!(session.controls(KEYBOARD).unwrap().now().state().is_none());
}

#[test]
fn a_followed_device_says_what_happens_to_it() {
    let mut studio = Studio::new();
    let config = FollowConfig::midi_clock(saved("Clock"));
    let device = studio.session.transport().follow(&studio.ports, config);
    studio.event(|event| matches!(event, Event::FollowedDevice(MidiInputEvent::Missing)));
    assert!(matches!(
        device.state(),
        Some(MidiConnectionState::Lost(None))
    ));
    let port = studio.system.plug_in("Clock", PortDirection::Input);
    studio.event(|event| matches!(event, Event::FollowedDevice(MidiInputEvent::Opened(_))));
    assert!(matches!(device.state(), Some(MidiConnectionState::Running)));
    assert_eq!(device.losses().total(), 0);
    let tick = tutti_session::tutti_ump::Ump::masked([0x10F8_0000, 0, 0, 0]);
    assert!(studio.system.receive(&port, &[tick]));
    studio.system.unplug(&port);
    studio.event(|event| matches!(event, Event::FollowedDevice(MidiInputEvent::Closed { .. })));
    drop(studio.driver);
    assert!(device.state().is_none(), "the session is closed");
}

/// The saved port has another identity now.
#[test]
fn a_followed_device_is_found_by_its_name_if_asked() {
    let mut studio = Studio::new();
    studio.system.plug_in("Clock", PortDirection::Input);
    let moved = SavedPort::new(OsPortIdentity::Other("elsewhere".to_owned()), "Clock");
    let mut config = FollowConfig::midi_clock(moved);
    let device = studio
        .session
        .transport()
        .follow(&studio.ports, config.clone());
    studio.event(|event| matches!(event, Event::FollowedDevice(MidiInputEvent::Missing)));
    drop(device);
    config.accepts_same_name = true;
    let device = studio.session.transport().follow(&studio.ports, config);
    studio.event(|event| matches!(event, Event::FollowedDevice(MidiInputEvent::Opened(_))));
    assert!(matches!(device.state(), Some(MidiConnectionState::Running)));
}
