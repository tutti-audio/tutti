//! The session's own MIDI nodes as the ends of a patch's wires: the sync node, an
//! input or output port, a sink, named by a value and not by a node. A wire that
//! names an end that is closed or retired fails the patch with the end, and an
//! old wire into a retired end leaves with the patch that drops it.

use std::sync::Arc;

use crate::committed::committed;
use crate::common::{Mail, Relay, Seen, Src, Wire, blocks, offline, play, tap_decls};
use tutti_graph::{EventCapacity, EventTapOptions, TapAlign};
use tutti_graph_node::ForkByClone;
use tutti_session::{
    Declarations, Graph, Mention, MidiSink, MidiSync, NodeDecl, PatchError, Session, SessionEnd,
    WireStart,
};
use tutti_ump::{Message, MidiGroup, System, Ump};
use tutti_units::Frame;

fn start() -> Ump {
    Message::System(MidiGroup::FIRST, System::Start).into()
}

/// The declarations of a source node, `"src"`, which sends what `mail` is given, and the
/// taps `names`.
fn rig<const N: usize>(
    mail: &Mail,
    names: [&'static str; N],
) -> (Declarations<&'static str, Graph>, [Seen; N]) {
    let (mut d, seen) = tap_decls(names);
    d.extend([NodeDecl::new("src", ForkByClone(Src(mail.clone())))]);
    (d, seen)
}

/// A session at 48 kHz that sends its MIDI clock.
fn clocked() -> Session {
    let mut s = offline();
    s.midi()
        .sync_controls()
        .messages()
        .store(tutti_midi_runtime::SyncMessages {
            clock: true,
            ..tutti_midi_runtime::SyncMessages::OFF
        });
    s
}

/// The frames of the Timing Clock ticks a tap heard.
fn tick_frames(seen: &Seen) -> Vec<u64> {
    let tick: Ump = Message::System(MidiGroup::FIRST, System::TimingClock).into();
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(_, ump)| *ump == tick)
        .map(|(frame, _)| *frame)
        .collect()
}

/// The end `s` refuses the patch of `wire` with, and that nothing changed: the refused patch
/// stored no plan.
fn refused_with(
    s: &mut Session,
    mail: &Mail,
    wire: impl tutti_session::IntoPatch<&'static str, Graph>,
) -> SessionEnd {
    let _ = s.update();
    let (d, _) = rig(mail, []);
    let Err(PatchError::NoSuchEnd(end)) = s.patch((d, wire)) else {
        panic!("the wire names an end that is gone");
    };
    assert_eq!(committed(&s.update()), 0, "nothing changed");
    end
}

/// **The sync node's end carries its clock, a tick every 1/48 s.** At 120 BPM a 24-PPQN
/// tick is 1 000 frames at 48 kHz, whatever way the end is read: wired into a node, or
/// tapped.
#[test]
fn the_sync_end_carries_the_clock_a_tick_every_thousand_frames() {
    let mut s = clocked();
    let (d, [seen]) = tap_decls(["tap"]);
    s.patch((
        d,
        MidiSync
            .event_output()
            .connect(Mention::new("tap").event_input(0)),
    ))
    .expect("patches");
    let mut tapped = s
        .open_event_tap(
            MidiSync.event_output(),
            EventTapOptions::new(EventCapacity::of(256)).align(TapAlign::Raw),
        )
        .expect("the sync node is in the graph");
    let _ = s.update();
    play(&s);
    blocks(&mut s, 50);
    let wired = tick_frames(&seen);
    assert!(wired.len() >= 24, "half a second of ticks: {wired:?}");
    assert!(wired.windows(2).all(|w| w[1] - w[0] == 1_000), "{wired:?}");
    let mut buf = [tutti_graph::TapEvent {
        at: tutti_units::Moment::new(Frame::ZERO, tutti_units::SampleRate::SR_48K),
        ump: Ump([0; 4]),
    }; 256];
    let n = tapped.pop_into(&mut buf);
    let tick: Ump = Message::System(MidiGroup::FIRST, System::TimingClock).into();
    let tapped: Vec<u64> = buf[..n]
        .iter()
        .filter(|e| e.ump == tick)
        .map(|e| e.at.frame().get())
        .collect();
    assert!(tapped.len() >= 24, "the tap heard the ticks: {tapped:?}");
    assert!(
        tapped.windows(2).all(|w| w[1] - w[0] == 1_000),
        "{tapped:?}: the tap reads the same ticks"
    );
}

/// A session with a sink on `wire`, and its handle.
fn sinking(wire: &Wire) -> (Session, MidiSink) {
    let mut s = offline();
    let sink = s.open_midi_sink(Arc::new(wire.clone())).open();
    let _ = s.update();
    (s, sink)
}

/// **A wire into a sink's end delivers what the node sends to the sink's `MidiOut`.**
#[test]
fn a_wire_into_a_sink_reaches_its_out() {
    let wire = Wire::default();
    let (mut s, sink) = sinking(&wire);
    let mail = Mail::default();
    let (d, _) = rig(&mail, []);
    s.patch((d, Mention::new("src").event_output(0).connect(&sink)))
        .expect("patches");
    let _ = s.update();
    mail.lock().unwrap().push(start().0);
    play(&s);
    blocks(&mut s, 2);
    let _ = s.update();
    let sent: Vec<Ump> = wire.events().into_iter().map(|(_, ump)| ump).collect();
    assert_eq!(sent, [start()]);
}

/// **A wire into a sink that closed fails the patch with the sink's end, and nothing
/// changes.** The wire value holds the sink's id and not its handle, so it outlives the
/// sink.
#[test]
fn a_wire_into_a_closed_sink_names_the_end() {
    let wire = Wire::default();
    let (mut s, sink) = sinking(&wire);
    let mail = Mail::default();
    let into = Mention::new("src").event_output(0).connect(&sink);
    drop(sink);
    let _ = s.update();
    blocks(&mut s, 3);
    let _ = s.update();
    let end = refused_with(&mut s, &mail, into.clone());
    assert!(matches!(end, SessionEnd::MidiSink(_)), "{end:?}");
    assert_eq!(refused_with(&mut s, &mail, into), end, "the same sink");
}

/// **A wire into an end that retired leaves with the patch that drops it.** Declared into a
/// sink, then the sink closes: the next patch that does not mention the sink applies, a
/// cycle in it is still found across the old wire, and the patch that declares the wire again is
/// refused.
#[test]
fn an_old_wire_into_a_retired_sink_leaves_without_a_panic() {
    let wire = Wire::default();
    let (mut s, sink) = sinking(&wire);
    let mail = Mail::default();
    let into = Mention::new("src").event_output(0).connect(&sink);
    let (d, _) = rig(&mail, []);
    s.patch((d, into.clone())).expect("patches");
    drop(sink);
    let _ = s.update();
    blocks(&mut s, 3);
    let _ = s.update();

    // The leaving old wire is read by the checks of a patch that closes a cycle.
    let (mut d, _) = rig(&mail, []);
    d.extend([
        NodeDecl::new("a", ForkByClone(Relay)),
        NodeDecl::new("b", ForkByClone(Relay)),
    ]);
    let around = Mention::new("a")
        .event_output(0)
        .connect(Mention::new("b").event_input(0));
    let back = Mention::new("b")
        .event_output(0)
        .connect(Mention::new("a").event_input(0));
    assert!(matches!(
        s.patch((d, around, back)),
        Err(PatchError::Cycle { .. })
    ));

    let (d, _) = rig(&mail, []);
    s.patch(d).expect("the patch that drops the wire applies");
    let end = refused_with(&mut s, &mail, into);
    assert!(matches!(end, SessionEnd::MidiSink(_)));
}

#[cfg(feature = "midi-hardware")]
mod ports {
    use super::*;
    use crate::common::next_block;
    use crate::midi_ports::{device, input, key, output, plug, roll_until_heard, session};
    use tutti_midi_device::{EndpointId, PortDirection};
    use tutti_session::{ConnectError, Resource, TapEndError};
    use tutti_ump::{MidiChannel, NoteKeyEvent};

    /// **A wire into an output port's end reaches its device.**
    #[test]
    fn a_wire_into_an_output_port_reaches_its_device() {
        let (mut s, fake) = session();
        plug(&fake, 10, "Synth", PortDirection::Output);
        let _ = s.update();
        let synth = device(&mut s, "Synth");
        let out = output(&mut s, &synth);
        let mail = Mail::default();
        let (d, _) = rig(&mail, []);
        s.patch((d, Mention::new("src").event_output(0).connect(&out)))
            .expect("patches");
        let _ = s.update();
        let _ = fake.take_sent(EndpointId::from_raw(10));
        mail.lock().unwrap().push(key(0, 60).0);
        play(&s);
        blocks(&mut s, 2);
        let _ = s.update();
        let sent = fake.take_sent(EndpointId::from_raw(10));
        assert!(
            sent.iter().any(|u| matches!(
                u.note_key_event(),
                Some(NoteKeyEvent::On(k)) if k.note().get() == 60
            )),
            "the device received the note: {sent:?}"
        );
    }

    /// **An input port's end carries what its device sends**, by Group and channel.
    #[test]
    fn an_input_ports_channel_end_carries_its_devices_events() {
        let (mut s, fake) = session();
        plug(&fake, 1, "Keys", PortDirection::Input);
        let _ = s.update();
        let keys = device(&mut s, "Keys");
        let port = input(&mut s, &keys);
        let (d, [seen]) = tap_decls(["tap"]);
        s.patch((
            d,
            port.channel(MidiGroup::FIRST, MidiChannel::FIRST)
                .connect(Mention::new("tap").event_input(0)),
        ))
        .expect("patches");
        let _ = s.update();
        assert!(fake.send_input(EndpointId::from_raw(1), key(0, 60), next_block()));
        roll_until_heard(&mut s, &seen, &[60], "the tap heard the device's note");
        // The same end, read as a tap.
        assert!(
            s.open_event_tap(
                port.channelless(MidiGroup::FIRST),
                EventTapOptions::new(EventCapacity::of(64)),
            )
            .is_ok()
        );
    }

    /// **A Group the input does not hear is a port it does not have**: the patch names the
    /// wire, with the event output the node lacks.
    #[test]
    fn a_group_the_input_does_not_hear_fails_the_patch() {
        let (mut s, fake) = session();
        plug(&fake, 1, "Keys", PortDirection::Input);
        let _ = s.update();
        let keys = device(&mut s, "Keys");
        let port = input(&mut s, &keys);
        let (d, _) = tap_decls(["tap"]);
        let far = port.channelless(MidiGroup::of(3));
        let refused = s.patch((d, far.connect(Mention::new("tap").event_input(0))));
        assert!(
            matches!(
                refused,
                Err(PatchError::Wire {
                    cause: ConnectError::NoSuchEventOut(_),
                    ..
                })
            ),
            "{refused:?}"
        );
    }

    /// **A wire into a port that retired fails the patch with the port's id, and a tap on
    /// one of its ends fails with it too.** The old wire into it left the graph with the port.
    #[test]
    fn a_closed_port_names_its_end_and_its_old_wire_leaves() {
        let (mut s, fake) = session();
        plug(&fake, 10, "Synth", PortDirection::Output);
        plug(&fake, 1, "Keys", PortDirection::Input);
        let _ = s.update();
        let (synth, keys) = (device(&mut s, "Synth"), device(&mut s, "Keys"));
        let (out, port) = (output(&mut s, &synth), input(&mut s, &keys));
        let (out_id, port_id) = (out.id(), port.id());
        let mail = Mail::default();
        let into = Mention::new("src").event_output(0).connect(&out);
        let (d, _) = rig(&mail, []);
        s.patch((d, into.clone())).expect("patches");
        let from = port.channelless::<&str>(MidiGroup::FIRST);
        drop((out, port));
        let _ = s.update();
        blocks(&mut s, 3);
        let _ = s.update();
        assert!(
            fake.connected_outputs().is_empty() && fake.connected_inputs().is_empty(),
            "both ports closed"
        );

        let (d, _) = rig(&mail, []);
        s.patch(d)
            .expect("the patch that drops the old wire applies");
        assert_eq!(
            refused_with(&mut s, &mail, into),
            SessionEnd::MidiPort(out_id)
        );
        let tapped = s.open_event_tap(from, EventTapOptions::new(EventCapacity::of(64)));
        assert_eq!(
            tapped.err(),
            Some(TapEndError::NoSuchEnd(SessionEnd::MidiPort(port_id)))
        );
    }

    /// **A wire from a virtual input's end patches while it is open, and fails the patch with
    /// the end once it retired**; the old wire left with the patch that dropped it.
    #[test]
    fn a_wire_from_a_retired_virtual_input_names_its_end() {
        let (mut s, _fake) = session();
        let spec = tutti_midi_hardware::VirtualSpec::new(
            tutti_ump::EndpointName::new("tutti-ends-virtual").unwrap(),
            tutti_fixtures::midi::device_identity(),
            None,
        );
        let opened = crate::common::ready(s.open_midi_virtual(spec).expect("begins"));
        let (input, _work) = s.apply(opened).expect("opens");
        let id = input.id();
        let from = input.channelless::<&str>(MidiGroup::FIRST);
        let (d, _) = tap_decls(["tap"]);
        let wire = from.connect(Mention::new("tap").event_input(0));
        s.patch((d, wire.clone())).expect("patches while open");
        drop(input);
        let _ = s.update();
        blocks(&mut s, 3);
        let _ = s.update();
        let (d, _) = tap_decls(["tap"]);
        s.patch(d)
            .expect("the patch that drops the old wire applies");
        let (d, _) = tap_decls(["tap"]);
        let Err(PatchError::NoSuchEnd(end)) = s.patch((d, wire)) else {
            panic!("the wire names an end that is gone");
        };
        assert_eq!(end, SessionEnd::MidiVirtual(id));
    }
}
