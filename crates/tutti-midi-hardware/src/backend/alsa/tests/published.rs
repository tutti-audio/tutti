//! Endpoints that publish a UMP Endpoint record: needs alsa-lib 1.2.13
//! (`cfg(alsa_ump_create)`) to record one.

use super::*;
use tutti_alsa_ffi::Event;
use tutti_midi_device::Endpoint;
use tutti_ump::{
    BlockDirection, Field, FirstGroup, FunctionBlockId, FunctionBlockInfo, GroupSpan, Midi1Port,
    Sysex8StreamCount, UiHint,
};

/// An Endpoint that offers the MIDI 2.0 Protocol is a MIDI 2.0 client: its own
/// type 4 packet arrives as sent, not translated.
#[test]
fn a_midi2_endpoint_arrives_as_midi2_ump() {
    let mut pumped = Pumped::over(plug_ump(&unique("two-in"), Protocol::Midi2), Duration::ZERO);
    // Note On, group 0, channel 0, note 60, velocity 0xC000, no attribute.
    let note_on = [0x4090_3C00, 0xC000_0000];
    pumped
        .device
        .0
        .send_to_subscribers(
            PortId::of(0),
            &tutti_ump::Ump([note_on[0], note_on[1], 0, 0]),
        )
        .unwrap();
    let got = arrive(&mut pumped, 1);
    assert_eq!(got[0].words(), note_on, "{got:?}");
}

/// A device named `name` that publishes a UMP Endpoint in `protocol` with a
/// block of two Groups, as a kernel UMP client does for a USB device.
fn plug_ump(name: &str, protocol: Protocol) -> Virtual {
    let device = plug(name);
    device
        .0
        .publish_ump_endpoint(&tutti_alsa_ffi::UmpEndpoint {
            protocol,
            offered: offered(true, true),
            name: Some("Endpoint".into()),
            device: None,
            instance: None,
            blocks: vec![tutti_alsa_ffi::UmpBlock {
                info: FunctionBlockInfo {
                    active: true,
                    id: Field::Value(FunctionBlockId::of(0)),
                    direction: BlockDirection::Bidirectional,
                    ui_hint: UiHint::Both,
                    midi1: Midi1Port::No,
                    first_group: Field::Value(FirstGroup::of(2)),
                    groups_spanned: Field::Value(GroupSpan::of(2)),
                    midi_ci_version: None,
                    max_sysex8_streams: Sysex8StreamCount::new(0),
                },
                name: Some("Keys".into()),
            }],
        })
        .expect("the sequencer to take a UMP endpoint (kernel 6.5+)");
    device
}

/// The capability of the device named `name`, once it is listed.
fn capability_of(devices: &Watched, name: &str) -> Endpoint {
    let want = format!("{name}: port");
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(d) = devices.list().into_iter().find(|d| d.name == want) {
            return devices.capability(&d.id).unwrap().expect("a capability");
        }
        assert!(Instant::now() < deadline, "{name} never listed");
        devices.wait(deadline.saturating_duration_since(Instant::now()));
    }
}

/// A client's protocol is the one its UMP Endpoint record has in use, not
/// "has a block, so MIDI 2.0": the same Endpoint, with the same block, is
/// MIDI 2.0 in one record and MIDI 1.0 in another. Its blocks are the ones
/// the record lists, with their Groups, direction and name; a client with no
/// record is MIDI 1.0 with none.
#[test]
fn a_clients_protocol_and_blocks_are_read_from_its_ump_endpoint() {
    let devices = Watched::open();
    let (two, one, legacy) = (unique("two"), unique("one"), unique("legacy"));
    let _two = plug_ump(&two, Protocol::Midi2);
    let _one = plug_ump(&one, Protocol::Midi1);
    let _legacy = plug(&legacy);

    let cap = capability_of(&devices, &two);
    assert_eq!(cap.active().protocol, Protocol::Midi2);
    let blocks: Vec<_> = cap.function_blocks().collect();
    let [block] = blocks[..] else {
        panic!("blocks: {blocks:?}");
    };
    assert_eq!(block.first_group().get(), 2);
    assert_eq!(block.groups().get(), 2);
    assert_eq!(block.direction(), tutti_ump::BlockDirection::Bidirectional);
    assert_eq!(block.name().map(|n| n.as_str()), Some("Keys"));

    let cap = capability_of(&devices, &one);
    assert_eq!(cap.active().protocol, Protocol::Midi1);
    assert_eq!(cap.function_blocks().count(), 1);

    let cap = capability_of(&devices, &legacy);
    assert_eq!(cap.active().protocol, Protocol::Midi1);
    assert_eq!(cap.function_blocks().count(), 0);
}

/// A UMP Stream conversation over the real sequencer, both ways: a device
/// that answers as `Endpoint::reply` does, on its own thread, is asked by the
/// session's `poll` through the ALSA input pump and output, and the stream
/// settles on what it answered. Proves the Stream messages cross the
/// sequencer in both directions and that the pump routes them to the stream
/// ring, not the graph.
#[test]
fn a_device_on_the_sequencer_is_negotiated_through_the_pump_and_the_output() {
    use tutti_alsa_ffi::{Read, Wait};
    use tutti_midi_device::{Capabilities, Endpoint, Supports};
    use tutti_ump::{Message, Protocol};

    let name = unique("negotiated");
    let device = plug_ump(&name, Protocol::Midi1);
    // Closing `stop` ends the device's wait, as production stops its pump.
    let (stop, stop_rx) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut poller = device.0.into_poller(stop_rx.into()).expect("descriptors");
    let inlets =
        tutti_midi_runtime::InputInlets::new(tutti_graph::EventCapacity::of(64), Duration::ZERO);
    let executor = tutti_platform::Executor::new();
    let bells = tutti_rt::Bells::new(&executor).unwrap();
    let (bell, mut listener) = bells.bell();
    let mut session = crate::MidiSession::open(
        &executor,
        crate::HardwareMidiInputs::new(inlets).ringing(bell),
        crate::MidiHardwareConfig::new(),
    )
    .unwrap();
    let want = format!("{name}: port");
    // Subscribed before the first look, so a change between the look and the
    // wait is queued.
    let mut changes = session.devices().subscribe();
    let deadline = Instant::now() + PATIENCE;
    let id = loop {
        if let Some(d) = session.inputs().into_iter().find(|d| d.name == want) {
            break d.id;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        tutti_fixtures::block_on_within(futures_lite::StreamExt::next(&mut changes), left)
            .expect("the device to be listed");
    };
    let thread = std::thread::spawn(move || {
        // The device: in MIDI 1.0, offering MIDI 2.0.
        let mut endpoint = Endpoint::new(Supports::of(Capabilities {
            midi1: true,
            midi2: true,
            ..Capabilities::default()
        }));
        loop {
            // The guard is held for the read only, never across the wait.
            let read = poller.client().read_event();
            match read {
                Ok(Read::Event(Event::Ump { ump, .. })) => {
                    let Ok(message @ Message::Stream(_)) = ump.decode() else {
                        continue;
                    };
                    let mut answers: Vec<tutti_ump::Ump> = Vec::new();
                    let _ = endpoint.reply(message, &mut answers);
                    for answer in answers {
                        poller
                            .client()
                            .send_to_subscribers(PortId::of(0), &answer)
                            .unwrap();
                    }
                }
                // Any other event is consumed; only an empty read waits.
                Ok(Read::Event(_)) => {}
                _ => match poller.wait().expect("a wait") {
                    Wait::Stopped => break,
                    Wait::Broken => panic!("the device's sequencer descriptor failed"),
                    _ => {}
                },
            }
        }
    });
    let _ = session
        .connect_input(crate::testing::started(), &id)
        .unwrap();
    let deadline = Instant::now() + PATIENCE;
    let stream = loop {
        session.poll(Instant::now());
        if let Some(found) = session.stream(&id) {
            break found;
        }
        // The session rings its bell when the device's reply reaches the stream
        // ring, and the negotiation's own steps are due at its deadline.
        let left = deadline.saturating_duration_since(Instant::now());
        let step = session.deadline().map_or(left, |at| {
            at.saturating_duration_since(Instant::now()).min(left)
        });
        assert!(!left.is_zero(), "the negotiation never settled");
        let _ = tutti_fixtures::block_on_within(listener.rung(), step);
    };
    drop(stop);
    thread.join().unwrap();
    assert_eq!(stream.basis(), crate::Basis::Negotiated);
    assert_eq!(stream.config().protocol, Protocol::Midi2);
    assert!(!stream.config().rx_jr && !stream.config().tx_jr);
}
