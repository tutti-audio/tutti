//! A session with an input port and an output port renders a block without
//! allocating, events flowing: a device's notes through its input node to a
//! routed synth, and the session's clock through the output port's node.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::common::OpenPorts as _;
use crate::common::{MF, next_block, play};
use crate::declared::node_key;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_fixtures::midi;
use tutti_graph::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_midi_device::EndpointId;
use tutti_midi_hardware::test_support::{FakeBackend, persistent_endpoint};
use tutti_session::{MidiRouteRule, NodeDecl, Offline, Session};
use tutti_ump::MidiChannel;

/// A stand-in synth that counts the events it takes and keeps none (the common
/// `Tap` logs them, which allocates).
#[derive(Clone)]
struct Sink(Arc<AtomicUsize>);

impl PartialEq for Sink {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Sink {
    const SHAPE: Shape = Shape::EMPTY.events(1, 0);
    const IN: tutti_graph::InEvents = Self::SHAPE
        .event_input(0)
        .expect("one event input is declared");
}

impl Node for Sink {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, io: Io<'_>) -> Status {
        self.0
            .fetch_add(io.events(Self::IN).len(), Ordering::Relaxed);
        Status::Modified
    }
    fn reset(&mut self) {}
}

#[test]
fn an_input_and_an_output_port_render_without_allocating() {
    let (backend, fake) = FakeBackend::build_with(
        vec![persistent_endpoint(1, "Keys")],
        vec![persistent_endpoint(10, "Synth")],
        usize::MAX,
    );
    let mut s = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .build()
        .expect("builds");
    let _ = s.update();
    let heard = Arc::new(AtomicUsize::new(0));
    s.patch(NodeDecl::new(
        "synth",
        ForkByClone(Sink(Arc::clone(&heard))),
    ))
    .expect("patches");
    let synth = node_key::<Offline, Sink>(&s, "synth");
    s.midi()
        .route(MidiRouteRule::new().to(synth))
        .expect("routes");
    let list = s.midi().devices();
    let input = s.open_input(list[0].clone()).expect("opens");
    let output = s.open_output(list[1].clone()).expect("opens");
    let _ = s.update();
    s.midi_nodes()
        .unwrap()
        .sync_controls
        .messages()
        .store(tutti_midi_runtime::SyncMessages {
            clock: true,
            ..tutti_midi_runtime::SyncMessages::OFF
        });
    play(&s);
    let mut buf = vec![0.0f32; 512 * 2];
    let mut block = |s: &mut Session| {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    };
    // Warm up outside the gate: the first blocks publish the clock the devices'
    // threads place arrivals by.
    for _ in 0..4 {
        block(&mut s);
        let _ = s.update();
    }

    // The device's thread pushes outside the gate (the fake's own locking is its
    // own); the blocks that read the events are the gate's.
    for n in 0..200u8 {
        let note = midi::note_on(MidiChannel::of(n % 4), 40 + n % 40, MF);
        assert!(fake.send_input(EndpointId::from_raw(1), note, next_block()));
    }
    for _ in 0..200 {
        block(&mut s);
    }
    let _ = s.update();
    assert!(
        heard.load(Ordering::Relaxed) >= 200,
        "the device's notes reached the routed synth through the input node: {}",
        heard.load(Ordering::Relaxed)
    );
    assert!(
        !fake.take_sent(EndpointId::from_raw(10)).is_empty(),
        "the output node forwarded the clock to the device"
    );
    assert!(input.node() != output.node());
}
