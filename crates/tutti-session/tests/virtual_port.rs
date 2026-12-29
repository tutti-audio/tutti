//! A published port of the program, which a session uses as any port, over a MIDI system and
//! speakers that the test plays.
//!
//! Publishing needs the process's main thread, which the default test harness never runs on, so
//! this target sets `harness = false` and runs its cases on `main()`. It answers `--list` and a
//! case name as libtest does. A web page publishes no port.
//!
//! The speakers are rendered in step with the time of the program, so that a clock that arrives
//! is timed against what is heard. A wait is for an event, with a bound that only guards a hang.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod cases {
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use tutti_session::tutti_audio_device::TestDevice;
    use tutti_session::tutti_midi_connection::tutti_midi_os::testing::TestSystem;
    use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::discovery::{
        Capabilities, Endpoint, Protocols,
    };
    use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::midi1::device_inquiry::IdentityReply;
    use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::stream::{
        EndpointName, Protocol,
    };
    use tutti_session::tutti_midi_connection::tutti_midi_os::{
        OsPortIdentity, Port, PortDirection, SavedPort,
    };
    use tutti_session::tutti_nodes_midi::{ClockOut, ClockOutReadings};
    use tutti_session::tutti_sync::Following;
    use tutti_session::tutti_timeline::At;
    use tutti_session::tutti_ump::{Instant as ClientInstant, Ump};
    use tutti_session::{
        Driver, FollowConfig, Key, MainThreadMarker, MidiInputConfig, MidiInputControls,
        MidiOutputConfig, MidiOutputControls, MidiPorts, MidiVirtualPort, NotesControls, Patch,
        Session, Uncompared, midi_input, midi_output, node, notes, wire,
    };

    const FROM_OTHERS: Key<MidiInputControls> = Key::new(1);
    const SYNTH: Key<MidiOutputControls> = Key::new(2);
    const KEYS: Key<NotesControls> = Key::new(3);
    const TO_OTHERS: Key<MidiOutputControls> = Key::new(4);
    const CLOCK: Key<ClockOutReadings> = Key::new(5);

    /// A bound that only guards a hang.
    const HANG_GUARD: Duration = Duration::from_secs(30);
    const NAME: &str = "Tutti";
    /// A Timing Clock and a Start.
    const TIMING_CLOCK: u32 = 0x10F8_0000;
    const START: u32 = 0x10FA_0000;

    fn packet(word: u32) -> Ump {
        Ump::masked([word, 0, 0, 0])
    }

    fn note_on(key: u32) -> Ump {
        packet(0x2090_0064 | key << 8)
    }

    fn is_end_of(packet: Ump, key: u32) -> bool {
        let [word, ..]: [u32; 4] = packet.into();
        word >> 20 & 0xF == 0x8 && word >> 8 & 0x7F == key
    }

    fn publish(ports: &MidiPorts) -> MidiVirtualPort {
        let main = MainThreadMarker::new().expect("the cases run on the main thread");
        let endpoint = Endpoint::builder(Capabilities::new(Protocols::Both), Protocol::Midi1)
            .identity(IdentityReply::MIDI2_NON_COMMERCIAL)
            .name(EndpointName::new(NAME).expect("a name"))
            .build()
            .expect("an Endpoint");
        ports.publish(main, &endpoint).expect("a port")
    }

    /// A session on speakers of the test, with a synthesizer that is plugged in.
    struct SessionOnSpeakers {
        system: TestSystem,
        ports: MidiPorts,
        speakers: TestDevice,
        session: Option<Session>,
        driver: Option<Driver<u32>>,
        started_at: Instant,
        rendered: Duration,
        synth: Port,
    }

    impl SessionOnSpeakers {
        fn new() -> Self {
            let system = TestSystem::new();
            let ports = MidiPorts::open_with(system.builder()).expect("a client");
            let synth = system.plug_in("Synth", PortDirection::Output);
            let speakers = TestDevice::new("speakers");
            let plugged_in = speakers.clone();
            let builder = Session::builder().output_devices(move || [plugged_in.clone()]);
            let (session, driver) = builder.build::<u32>().expect("a session");
            Self {
                system,
                ports,
                speakers,
                session: Some(session),
                driver: Some(driver),
                started_at: Instant::now(),
                rendered: Duration::ZERO,
                synth,
            }
        }

        fn session(&self) -> &Session {
            self.session.as_ref().expect("the session is there")
        }

        /// Polls the driver and renders what is due by now.
        fn turn(&mut self) {
            if let Some(driver) = &mut self.driver {
                driver.poll(Instant::now());
            }
            while self.rendered < self.started_at.elapsed() {
                self.speakers.render(480);
                self.rendered += Duration::from_millis(10);
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        fn until(&mut self, what: &str, mut is_done: impl FnMut(&Self) -> bool) {
            let start = Instant::now();
            while !is_done(self) {
                assert!(start.elapsed() < HANG_GUARD, "{what}: it does not happen");
                self.turn();
            }
        }

        fn run_for(&mut self, time: Duration) {
            let start = Instant::now();
            while start.elapsed() < time {
                self.turn();
            }
        }

        /// Patches both ways through the published port that `saved` names: what others send goes
        /// to the synthesizer, and what the keys play goes to them.
        fn patch(&self, saved: &SavedPort) {
            let patch = (
                midi_input(
                    FROM_OTHERS,
                    &self.ports,
                    MidiInputConfig::port(saved.clone()),
                ),
                midi_output(SYNTH, &self.ports, MidiOutputConfig::port(&self.synth)),
                notes(KEYS),
                midi_output(
                    TO_OTHERS,
                    &self.ports,
                    MidiOutputConfig::port(saved.clone()),
                ),
                (wire(FROM_OTHERS, SYNTH), wire(KEYS, TO_OTHERS)),
            );
            self.session().patch(patch).expect("it patches");
        }

        fn is_connected(&self) -> bool {
            let Some(session) = &self.session else {
                return false;
            };
            let input = session
                .controls(FROM_OTHERS)
                .map(|controls| controls.now().clone());
            let has_input = input.is_ok_and(|input| !input.open_ports().is_empty());
            let has_outputs = [SYNTH, TO_OTHERS].into_iter().all(|key| {
                let output = session.controls(key).map(|controls| controls.now().clone());
                output.is_ok_and(|output| output.open_port().is_some())
            });
            has_input && has_outputs
        }

        fn wait_until_connected(&mut self) {
            self.until("the nodes are connected", Self::is_connected);
            // The clock of the speakers is read from what they have played.
            self.run_for(Duration::from_millis(100));
        }

        fn play_key(&self, message: Ump) {
            let keys = self.session().controls(KEYS).expect("the node");
            keys.now().send(message).expect("there is room");
        }

        /// Waits for the next packet that is sent.
        fn next(&mut self, sent: &Receiver<(ClientInstant, Ump)>, what: &str) -> Ump {
            let mut next = None;
            self.until(what, |_| {
                next = sent.try_recv().ok();
                next.is_some()
            });
            next.expect("it was sent").1
        }
    }

    /// A published port that is patched both ways, with a note held on each side.
    struct HeldNotes {
        port: MidiVirtualPort,
        to_synth: Receiver<(ClientInstant, Ump)>,
        to_others: Receiver<(ClientInstant, Ump)>,
    }

    fn hold_notes(session_on_speakers: &mut SessionOnSpeakers) -> HeldNotes {
        let port = publish(&session_on_speakers.ports);
        let seen_by_others = session_on_speakers.system.published().remove(0);
        session_on_speakers.patch(&SavedPort::from(&port));
        session_on_speakers.wait_until_connected();
        let to_synth = session_on_speakers.system.sent(&session_on_speakers.synth);
        let to_others = session_on_speakers.system.sent(&seen_by_others);
        assert!(
            session_on_speakers
                .system
                .receive(&seen_by_others, &[note_on(60)])
        );
        assert_eq!(
            session_on_speakers.next(&to_synth, "what others play"),
            note_on(60)
        );
        session_on_speakers.play_key(note_on(62));
        assert_eq!(
            session_on_speakers.next(&to_others, "what the keys play"),
            note_on(62)
        );
        HeldNotes {
            port,
            to_synth,
            to_others,
        }
    }

    fn expect_both_notes_to_end(
        session_on_speakers: &mut SessionOnSpeakers,
        to_synth: &Receiver<(ClientInstant, Ump)>,
        to_others: &Receiver<(ClientInstant, Ump)>,
    ) {
        let at_synth = session_on_speakers.next(to_synth, "the note of the synthesizer ends");
        assert!(is_end_of(at_synth, 60), "{at_synth:?}");
        let at_others = session_on_speakers.next(to_others, "the note of the others ends");
        assert!(is_end_of(at_others, 62), "{at_others:?}");
    }

    fn a_port_that_is_closed_ends_the_notes_and_is_found_again() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let held = hold_notes(&mut session_on_speakers);
        held.port.close().expect("it closes");
        expect_both_notes_to_end(&mut session_on_speakers, &held.to_synth, &held.to_others);
        // The same name again: the nodes find it.
        let _port = publish(&session_on_speakers.ports);
        session_on_speakers.wait_until_connected();
        let again = session_on_speakers.system.published().remove(0);
        assert!(session_on_speakers.system.receive(&again, &[note_on(64)]));
        assert_eq!(
            session_on_speakers.next(&held.to_synth, "after it is published again"),
            note_on(64)
        );
    }

    fn a_patch_that_removes_the_nodes_ends_the_notes() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let held = hold_notes(&mut session_on_speakers);
        session_on_speakers
            .session()
            .patch(Patch::new())
            .expect("it patches");
        expect_both_notes_to_end(&mut session_on_speakers, &held.to_synth, &held.to_others);
    }

    fn a_session_that_goes_ends_the_notes_and_leaves_the_port() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let held = hold_notes(&mut session_on_speakers);
        // What `Session::start` does once the last handle is dropped.
        session_on_speakers.session = None;
        session_on_speakers.driver = None;
        expect_both_notes_to_end(&mut session_on_speakers, &held.to_synth, &held.to_others);
        assert_eq!(session_on_speakers.system.published().len(), 1);
    }

    fn a_node_for_all_ports_leaves_the_published_one_out() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let _port = publish(&session_on_speakers.ports);
        let keyboard = session_on_speakers
            .system
            .plug_in("Keyboard", PortDirection::Input);
        let patch = midi_input(
            FROM_OTHERS,
            &session_on_speakers.ports,
            MidiInputConfig::default(),
        );
        session_on_speakers
            .session()
            .patch(patch)
            .expect("it patches");
        let controls = session_on_speakers
            .session()
            .controls(FROM_OTHERS)
            .expect("the node");
        let input = controls.now().clone();
        session_on_speakers.until("the keyboard is open", |_| !input.open_ports().is_empty());
        session_on_speakers.run_for(Duration::from_millis(100));
        let open: Vec<_> = input
            .open_ports()
            .into_iter()
            .map(|port| port.name)
            .collect();
        assert_eq!(open, [keyboard.name]);
    }

    fn a_saved_config_waits_until_the_port_is_published() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        // All that a saved song has of the port.
        let saved = SavedPort::new(OsPortIdentity::Published(NAME.to_owned()), NAME);
        session_on_speakers.patch(&saved);
        session_on_speakers.run_for(Duration::from_millis(100));
        assert!(!session_on_speakers.is_connected());
        let _port = publish(&session_on_speakers.ports);
        session_on_speakers.wait_until_connected();
    }

    fn a_transport_follows_the_clock_that_others_send() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let port = publish(&session_on_speakers.ports);
        let seen_by_others = session_on_speakers.system.published().remove(0);
        let device = session_on_speakers
            .session()
            .transport()
            .follow(&session_on_speakers.ports, FollowConfig::midi_clock(&port));
        session_on_speakers.until("the port is open", |_| device.open_port().is_some());
        session_on_speakers.run_for(Duration::from_millis(100));
        assert!(
            session_on_speakers
                .system
                .receive(&seen_by_others, &[packet(START)])
        );
        // 150 beats a minute, 24 clocks a beat.
        let period = Duration::from_nanos(16_666_667);
        let mut due_at = Instant::now();
        session_on_speakers.until("the transport rolls", |session_on_speakers| {
            if Instant::now() >= due_at {
                session_on_speakers
                    .system
                    .receive(&seen_by_others, &[packet(TIMING_CLOCK)]);
                due_at += period;
            }
            device.status().following == Following::Rolling
        });
    }

    fn others_get_the_clock_of_the_transport() {
        let mut session_on_speakers = SessionOnSpeakers::new();
        let port = publish(&session_on_speakers.ports);
        let seen_by_others = session_on_speakers.system.published().remove(0);
        let source = session_on_speakers.session().transport().source();
        let patch = (
            node(CLOCK, Uncompared(source), |source| {
                ClockOut::new(source.0.clone())
            }),
            midi_output(
                TO_OTHERS,
                &session_on_speakers.ports,
                MidiOutputConfig::port(&port),
            ),
            wire(CLOCK, TO_OTHERS),
        );
        session_on_speakers
            .session()
            .patch(patch)
            .expect("it patches");
        let controls = session_on_speakers
            .session()
            .controls(TO_OTHERS)
            .expect("the node");
        let output = controls.now().clone();
        session_on_speakers.until("the port is open", |_| output.open_port().is_some());
        session_on_speakers.run_for(Duration::from_millis(100));
        let to_others = session_on_speakers.system.sent(&seen_by_others);
        let _play = session_on_speakers
            .session()
            .transport()
            .play(At::NextBlock)
            .expect("it plays");
        let mut clocks = 0;
        let mut has_started = false;
        session_on_speakers.until("a beat of clocks arrives", |_| {
            for (_, sent) in to_others.try_iter() {
                has_started |= sent == packet(START);
                clocks += usize::from(sent == packet(TIMING_CLOCK));
            }
            has_started && clocks >= 24
        });
    }

    pub(crate) const ALL: &[(&str, fn())] = &[
        (
            "a_port_that_is_closed_ends_the_notes_and_is_found_again",
            a_port_that_is_closed_ends_the_notes_and_is_found_again,
        ),
        (
            "a_patch_that_removes_the_nodes_ends_the_notes",
            a_patch_that_removes_the_nodes_ends_the_notes,
        ),
        (
            "a_session_that_goes_ends_the_notes_and_leaves_the_port",
            a_session_that_goes_ends_the_notes_and_leaves_the_port,
        ),
        (
            "a_node_for_all_ports_leaves_the_published_one_out",
            a_node_for_all_ports_leaves_the_published_one_out,
        ),
        (
            "a_saved_config_waits_until_the_port_is_published",
            a_saved_config_waits_until_the_port_is_published,
        ),
        (
            "a_transport_follows_the_clock_that_others_send",
            a_transport_follows_the_clock_that_others_send,
        ),
        (
            "others_get_the_clock_of_the_transport",
            others_get_the_clock_of_the_transport,
        ),
    ];
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    // No case is ignored.
    if has("--ignored") {
        return;
    }
    let filters: Vec<&str> = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(String::as_str)
        .collect();
    for (name, case) in cases::ALL {
        let is_chosen = filters.is_empty()
            || filters.iter().any(|filter| {
                if has("--exact") {
                    name == filter
                } else {
                    name.contains(filter)
                }
            });
        if !is_chosen {
            continue;
        }
        if has("--list") {
            println!("{name}: test");
            continue;
        }
        case();
        println!("test {name} ... ok");
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn main() {}
