use super::*;
use crate::TapEndError;
use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::{EventCapacity, EventTapOptions, EventTapReader};
use tutti_midi_hardware::test_support::FakeBackend;
use tutti_ump::MidiChannel;
use tutti_ump::{Address, EndpointName, NoteKeyEvent};

fn render(s: &mut Session, blocks: usize) {
    let mut buf = vec![0.0f32; 512 * 2];
    for _ in 0..blocks {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    }
}

/// A session over a fake OS hearing Groups 0 and 1, with a virtual input applied.
fn rig() -> (Session, VirtualMidiInput, OpenVirtualEndpoint) {
    let (backend, _) = FakeBackend::build_with(vec![], vec![], usize::MAX);
    let mut s = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .midi_groups(MidiGroup::of(1))
        .build()
        .expect("builds");
    let spec = VirtualSpec::new(
        EndpointName::new("tutti-virtual-test").unwrap(),
        tutti_fixtures::midi::device_identity(),
        None,
    );
    let wait = s.open_midi_virtual(spec).expect("begins");
    let opened = match std::pin::pin!(wait).poll(&mut Context::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(outcome) => outcome.expect("a fake backend starts at once"),
        Poll::Pending => panic!("a fake backend's start is ready on the first poll"),
    };
    let (input, work) = s.apply(opened).expect("opens");
    let _ = s.update();
    (s, input, work)
}

fn tap(s: &mut Session, end: OutputEnd<&'static str, EventWire>) -> EventTapReader {
    let reader = s
        .open_event_tap(end, EventTapOptions::new(EventCapacity::of(64)))
        .expect("the end is open");
    let _ = s.update();
    reader
}

/// The note numbers of the Note Ons and Note Offs a tap read, in order, as `(on, number)`.
fn notes(tap: &mut EventTapReader) -> Vec<(bool, u8)> {
    tap.drain()
        .filter_map(|event| event.ump.note_key_event())
        .map(|event| match event {
            NoteKeyEvent::On(key) => (true, key.note().get()),
            NoteKeyEvent::Off(key) => (false, key.note().get()),
            other => panic!("only notes were sent: {other:?}"),
        })
        .collect()
}

fn push(work: &mut OpenVirtualEndpoint, address: Address, key: u8) {
    let at = tutti_platform::Instant::now() - std::time::Duration::from_secs(10);
    let note = tutti_fixtures::midi::note_on(address, key, 0x8000);
    work.producer.push(note, at).expect("room");
}

fn ch(n: u8) -> Address {
    Address::first(MidiChannel::of(n))
}

/// **What the producer is pushed reaches only the end wired for its Group and channel, in
/// order**: Group 0's channel 3 hears 60 and 62, not channel 4's 61 nor Group 1's 63.
#[test]
fn a_virtual_input_hears_only_the_wired_group_and_channel_in_order() {
    let (mut s, input, mut work) = rig();
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    push(&mut work, ch(4), 61);
    push(&mut work, ch(3), 62);
    push(
        &mut work,
        Address::new(MidiGroup::of(1), MidiChannel::of(3)),
        63,
    );
    s.play().expect("room");
    let mut got = Vec::new();
    for _ in 0..64 {
        render(&mut s, 1);
        got.extend(notes(&mut heard));
        if got.len() >= 2 {
            break;
        }
    }
    render(&mut s, 8);
    got.extend(notes(&mut heard));
    assert_eq!(got, vec![(true, 60), (true, 62)]);
}

/// Whether the input has left everything the session held for it: the table, the retiring
/// list, the graph and the hardware list.
fn left(s: &mut Session, node: NodeKey) -> bool {
    let io = s.midi.hardware.locked().expect("the OS layer");
    let listed = io.ports().list_input_ports().len();
    drop(io);
    let ports = &s.midi.state.ports;
    listed == 0 && ports.virtuals.ports.is_empty() && !s.graph.contains(node)
}

/// Drops `input` and renders until the graph has rendered past the drop and the session
/// took the node out.
fn retire(s: &mut Session, input: VirtualMidiInput) {
    drop(input);
    let _ = s.update();
    render(s, 4);
    let _ = s.update();
}

/// **A note held at the last handle's drop is released at the wired node, and then the end,
/// its node, its inlet and its port in the hardware list are gone**; a tap on the closed end
/// names it.
#[test]
fn the_last_drop_releases_held_notes_then_retires_the_end() {
    let (mut s, input, mut work) = rig();
    let node = s.midi.state.ports.virtuals.ports[0].node;
    let end = input.end();
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    s.play().expect("room");
    render(&mut s, 8);
    assert_eq!(notes(&mut heard), vec![(true, 60)]);
    let clone = input.clone();
    drop(input);
    let _ = s.update();
    assert!(s.midi.state.end_node(&end).is_some(), "a clone holds it");
    retire(&mut s, clone);
    assert_eq!(notes(&mut heard), vec![(false, 60)], "released at the drop");
    assert!(left(&mut s, node));
    assert_eq!(s.midi.state.end_node(&end), None);
    let closed = s.open_event_tap(heard_end(&end), EventTapOptions::new(EventCapacity::of(8)));
    assert_eq!(closed.err(), Some(TapEndError::NoSuchEnd(end)));
}

/// **A handle dropped before the work ever ran retires the same way**: nothing is left in the
/// graph or the hardware list, and the work still held is harmless.
#[test]
fn a_handle_dropped_before_the_work_ran_leaks_nothing() {
    let (mut s, input, work) = rig();
    let node = s.midi.state.ports.virtuals.ports[0].node;
    retire(&mut s, input);
    assert!(left(&mut s, node));
    drop(work);
}

/// The start a tap names `end` by.
fn heard_end(end: &SessionEnd) -> OutputEnd<&'static str, EventWire> {
    crate::wire_ends::midi::heard(end.clone(), MidiGroup::FIRST, None)
}
