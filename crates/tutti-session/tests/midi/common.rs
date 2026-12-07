//! What the MIDI tests share: an offline session, and a [`Tap`] that stands in for a
//! synth, logging every MIDI event its event input receives with its absolute frame.

use std::sync::Arc;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_fixtures::midi;
use tutti_graph_node::{
    Cx, Event, EventKind, ForkByClone, Io, Node, NodeKey, Offset, Prepare, Shape, Status, UmpAt,
};
use tutti_midi_device::MidiIdentity;
use tutti_midi_runtime::{ClipEvents, MidiOut, Outgoing, Taken, TimedMidiEvent};
use tutti_rt::Mutex;
use tutti_session::MidiPolicy;
use tutti_session::{Declarations, Graph, NodeDecl, Offline, Session};
use tutti_ump::{
    Address, CCNumber, DeviceIdentity, EndpointName, ManufacturerId, MidiGroup, SoftwareRevision,
    U7,
};
use tutti_ump::{Message, MidiChannel, NoteNumber, NoteVelocity, Ump, Voice2};
use tutti_units::{Beat, BeatDuration};

/// The mezzo-forte default: MIDI 2.0's center velocity.
pub(crate) const MF: u16 = 0x8000;

/// An arrival time a device input takes for the next block: ten seconds before
/// now, before the session's first frame. A test that renders a fixed number of
/// blocks after a device sends stamps the event with this, not with the wall
/// clock, because blocks render faster than real time and a thread that waits
/// before rendering would put a wall-clock stamp past those blocks.
#[cfg(feature = "midi-hardware")]
pub(crate) fn next_block() -> tutti_platform::Instant {
    tutti_platform::Instant::now() - std::time::Duration::from_secs(10)
}

/// A Device Identity of the non-commercial manufacturer, whose model is `model`.
pub(crate) fn device_identity(model: u8) -> DeviceIdentity {
    DeviceIdentity {
        manufacturer: ManufacturerId::NON_COMMERCIAL,
        family: [U7::of(1); 2],
        model: [U7::of(model); 2],
        revision: SoftwareRevision::from([U7::of(3); 4]),
    }
}

/// A policy that presents [`device_identity`]`(model)` as `name`, and serves nothing.
pub(crate) fn policy_of(model: u8, name: &str) -> MidiPolicy {
    MidiPolicy {
        identity: Some(MidiIdentity {
            device: device_identity(model),
            name: EndpointName::new(name).unwrap(),
            instance: None,
        }),
        ..MidiPolicy::default()
    }
}

/// `(absolute frame, event)` of every MIDI event a [`Tap`] received.
pub(crate) type Seen = tutti_fixtures::Record<(u64, Ump)>;

/// A stand-in synth: one MIDI event input, logged with each event's absolute frame.
/// Two taps are equal when they log into one record. As a `ForkByClone` node,
/// a bounce's fork shares the live record, so a test that bounces a session
/// with a tap reads both runs in one record.
#[derive(Clone)]
pub(crate) struct Tap(pub Seen);

impl PartialEq for Tap {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Tap {
    const SHAPE: Shape = Shape::EMPTY.events(1, 0);
    const IN: tutti_graph_node::InEvents = Self::SHAPE
        .event_input(0)
        .expect("one event input is declared");
}

impl Node for Tap {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, io: Io<'_>) -> Status {
        let mut seen = self.0.lock().unwrap();
        for e in io.events(Self::IN) {
            if let EventKind::Midi(ump) = e.kind {
                seen.push((cx.env.frame.get() + u64::from(e.offset.get()), ump));
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Sends what it is mailed on event output 0: stands in for a source of MIDI.
/// Two are equal when they share one mailbox.
#[derive(Clone)]
pub(crate) struct Src(pub Mail);

/// What a [`Src`] and a group source are mailed: UMP words.
pub(crate) type Mail = tutti_fixtures::Shared<Vec<[u32; 4]>>;

impl PartialEq for Src {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Src {
    const SHAPE: Shape = Shape::EMPTY.events(0, 1);
    const OUT: tutti_graph_node::OutEvents = Self::SHAPE
        .event_output(0)
        .expect("one event output is declared");
}

impl Node for Src {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for w in self.0.lock().unwrap().drain(..) {
            let _ = io
                .event_out(Self::OUT)
                .push(Event::midi(Offset::ZERO, Ump(w)));
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Stands in for an input that hears the Groups `ports` lays out: sends each
/// packet it is mailed out of the port its address names, as an input node's
/// ports are.
#[derive(Clone)]
pub(crate) struct GroupSrc(Mail, tutti_midi_runtime::MidiInputPorts);

impl PartialEq for GroupSrc {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0) && self.1 == other.1
    }
}

impl GroupSrc {
    pub(crate) fn new(mail: Mail, ports: tutti_midi_runtime::MidiInputPorts) -> Self {
        Self(mail, ports)
    }

    fn declared(ports: tutti_midi_runtime::MidiInputPorts) -> Shape {
        Shape::EMPTY.events(0, ports.count())
    }
}

impl Node for GroupSrc {
    fn shape(&self) -> Shape {
        Self::declared(self.1)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for w in self.0.lock().unwrap().drain(..) {
            let ump = Ump(w);
            let port = self
                .1
                .output_of(&Self::declared(self.1), &ump)
                .expect("a Group the node hears");
            let _ = io.event_out(port).push(Event::midi(Offset::ZERO, ump));
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// An offline session at 48 kHz, stereo: the builder's MIDI nodes in.
pub(crate) fn offline() -> Session {
    Session::builder().build().expect("builds")
}

/// A [`MidiOut`] that keeps every batch it is handed, in order.
#[derive(Clone, Default)]
pub(crate) struct Wire(Arc<Mutex<Vec<Vec<UmpAt>>>>);

impl MidiOut for Wire {
    fn queue_timed(&self, batch: &[Outgoing]) -> Taken {
        self.0
            .lock()
            .push(batch.iter().map(|e| (e.at, e.ump)).collect());
        Taken::within(batch, batch.len())
    }
}

impl Wire {
    /// The batches handed since the last call.
    pub(crate) fn batches(&self) -> Vec<Vec<UmpAt>> {
        std::mem::take(&mut *self.0.lock())
    }

    /// Every event handed so far, in order: it keeps them.
    pub(crate) fn events(&self) -> Vec<UmpAt> {
        self.0.lock().iter().flatten().copied().collect()
    }
}

/// The declarations of the taps `names`, and what each hears: a patch that
/// declares more nodes extends them, since a patch declares the whole graph.
pub(crate) fn tap_decls<const N: usize>(
    names: [&'static str; N],
) -> (Declarations<&'static str, Graph>, [Seen; N]) {
    let seen = names.map(|_| Seen::new());
    (tap_decls_hearing(names.iter().copied().zip(&seen)), seen)
}

/// The declarations of the taps `taps`, each hearing into the `Seen` it is paired with:
/// a later patch declares the same taps again over what they already heard.
pub(crate) fn tap_decls_hearing<'a>(
    taps: impl IntoIterator<Item = (&'static str, &'a Seen)>,
) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend(
        taps.into_iter()
            .map(|(name, seen)| NodeDecl::new(name, ForkByClone(Tap(seen.clone())))),
    );
    d
}

/// The node key of the tap declared under `name`.
pub(crate) fn tap_key(s: &Session, name: &'static str) -> NodeKey {
    crate::declared::node_key::<Offline, Tap>(s, name)
}

/// The taps `names` declared in `s` in one patch, each one's key and what it hears.
pub(crate) fn taps<const N: usize>(
    s: &mut Session,
    names: [&'static str; N],
) -> [(&'static str, Seen); N] {
    let (d, seen) = tap_decls(names);
    s.patch(d).expect("patches");
    std::array::from_fn(|i| (names[i], seen[i].clone()))
}

/// A tap in `s` that every input routes to, and what it hears.
#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
pub(crate) fn routed_tap(s: &mut Session) -> Seen {
    use tutti_session::{MidiRouteRule, MidiRoutes};
    let (mut d, [seen]) = tap_decls(["tap"]);
    d.extend([MidiRoutes::every_input().rule(MidiRouteRule::new().to("tap"))]);
    s.patch(d).expect("patches");
    seen
}

/// A tap in `s`, and what it hears.
pub(crate) fn tap(s: &mut Session) -> (&'static str, Seen) {
    let [one] = taps(s, ["tap"]);
    one
}

/// Passes the MIDI at its event input on to its event output.
#[derive(Clone, PartialEq)]
pub(crate) struct Relay;

impl Relay {
    const SHAPE: Shape = Shape::EMPTY.events(1, 1);
    const IN: tutti_graph_node::InEvents = Self::SHAPE
        .event_input(0)
        .expect("one event input is declared");
    const OUT: tutti_graph_node::OutEvents = Self::SHAPE
        .event_output(0)
        .expect("one event output is declared");
}

impl Node for Relay {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        // A bounded stack copy: the node allocates nothing.
        let mut heard = [(Offset::ZERO, Ump([0; 4])); 64];
        let mut n = 0;
        for e in io.events(Self::IN) {
            if let EventKind::Midi(ump) = e.kind
                && n < heard.len()
            {
                heard[n] = (e.offset, ump);
                n += 1;
            }
        }
        for &(offset, ump) in &heard[..n] {
            let _ = io.event_out(Self::OUT).push(Event::midi(offset, ump));
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// The event output of the [`Relay`] [`keys_into`] declares, as a start of wires.
pub(crate) fn relay_out() -> tutti_session::OutputEnd<&'static str, tutti_session::EventWire> {
    tutti_session::Mention::new("relay").event_output(0)
}

/// A [`Relay`] declared under "relay" with `wire` out of it (into a port's or a
/// sink's end), and the keys that play it: the way a test plays into a node the
/// session owns. A patch after it declares what it likes.
pub(crate) fn keys_into(
    s: &mut Session,
    wire: impl tutti_session::IntoPatch<&'static str, Graph>,
) -> tutti_midi_runtime::MidiKeys {
    let mut d = Declarations::<&'static str, Graph>::default();
    d.extend([NodeDecl::new("relay", ForkByClone(Relay))]);
    s.patch((d, wire)).expect("patches");
    s.midi().input(&"relay").expect("the relay takes events")
}

/// The event output of the clip [`clip_into`] declares, as a start of wires.
pub(crate) fn clip_out() -> tutti_session::OutputEnd<&'static str, tutti_session::EventWire> {
    tutti_session::Mention::new("clip").event_output(0)
}

/// A clip node declared under "clip" with `config` and `wire` out of it, and its
/// key. A patch after it declares what it likes.
pub(crate) fn clip_into(
    s: &mut Session,
    config: tutti_midi_runtime::MidiClipConfig,
    wire: impl tutti_session::IntoPatch<&'static str, Graph>,
) -> tutti_session::Key<tutti_midi_runtime::MidiClipNode> {
    let mut d = Declarations::<&'static str, Graph>::default();
    d.extend([NodeDecl::new("clip", config)]);
    s.patch((d, wire)).expect("patches");
    s.key::<tutti_midi_runtime::MidiClipConfig>(&"clip")
        .expect("declared")
}

/// Options of an event tap that reads every event as the port wrote it.
#[cfg(feature = "midi-hardware")]
pub(crate) fn raw_tap() -> tutti_graph::EventTapOptions {
    tutti_graph::EventTapOptions::new(tutti_graph::EventCapacity::of(256))
        .align(tutti_graph::TapAlign::Raw)
}

/// Renders `n` 512-frame blocks.
pub(crate) fn blocks(s: &mut Session, n: usize) {
    let mut buf = vec![0.0f32; 512 * 2];
    for _ in 0..n {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    }
}

/// A Note On at `velocity` on `start` and its Note Off `duration` later, as timed events.
pub(crate) fn note(
    number: u8,
    velocity: u16,
    start: Beat,
    duration: BeatDuration,
) -> [TimedMidiEvent; 2] {
    [
        TimedMidiEvent::new(
            start,
            Message::midi2(
                MidiChannel::FIRST,
                Voice2::note_on(NoteNumber::of(number), NoteVelocity::new(velocity)),
            ),
        )
        .unwrap(),
        TimedMidiEvent::new(
            start + duration,
            Message::midi2(
                MidiChannel::FIRST,
                Voice2::note_off(NoteNumber::of(number), NoteVelocity::MIN),
            ),
        )
        .unwrap(),
    ]
}

/// Starts the transport.
pub(crate) fn play(s: &Session) {
    s.play().expect("room");
}

/// A session and the handle of its one input port, which keeps the port open
/// for as long as the session is used.
#[cfg(feature = "midi-hardware")]
pub(crate) struct Keyed {
    session: Session,
    keys: tutti_session::MidiInput,
}

#[cfg(feature = "midi-hardware")]
impl Keyed {
    /// A session over `session` whose input port is `keys`.
    pub(crate) fn new(session: Session, keys: tutti_session::MidiInput) -> Self {
        Self { session, keys }
    }

    /// Closes the input port: the session without it.
    pub(crate) fn close_port(self) -> Session {
        self.session
    }

    /// The input port: what a follower or a wire reads.
    pub(crate) fn port(&self) -> &tutti_session::MidiInput {
        &self.keys
    }
}

#[cfg(feature = "midi-hardware")]
impl std::ops::Deref for Keyed {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

#[cfg(feature = "midi-hardware")]
impl std::ops::DerefMut for Keyed {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

/// Opening a port the way an app does, over a fake OS whose start is ready at
/// once: begin the open, poll its wait, apply what it resolved to.
#[cfg(feature = "midi-hardware")]
pub(crate) trait OpenPorts {
    /// The input port of `saved`.
    fn open_input(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
    ) -> Result<tutti_session::MidiInput, tutti_session::MidiPortError>;

    /// The output port of `saved`.
    fn open_output(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
    ) -> Result<tutti_session::MidiOutput, tutti_session::MidiPortError>;

    /// The output port of `saved`, sending Active Sensing when `on`.
    fn open_sensing_output(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
        on: bool,
    ) -> Result<tutti_session::MidiOutput, tutti_session::MidiPortError>;
}

/// What `future` resolved to when polled once, or `None` while it is pending.
#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
pub(crate) fn polled<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
    use std::task::{Context, Poll, Waker};
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(out) => Some(out),
        Poll::Pending => None,
    }
}

/// What `wait` resolved to on its first poll: a fake backend has nothing to
/// start.
#[cfg(feature = "midi-hardware")]
pub(crate) fn ready<T, E: std::fmt::Debug>(
    wait: impl std::future::Future<Output = Result<T, E>>,
) -> T {
    polled(wait)
        .expect("a fake backend's start is ready on the first poll")
        .expect("a fake backend starts at once")
}

#[cfg(feature = "midi-hardware")]
impl OpenPorts for Session {
    fn open_input(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
    ) -> Result<tutti_session::MidiInput, tutti_session::MidiPortError> {
        let opened = ready(self.open_midi_input(saved)?);
        self.apply(opened)
    }

    fn open_output(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
    ) -> Result<tutti_session::MidiOutput, tutti_session::MidiPortError> {
        self.open_sensing_output(saved, false)
    }

    fn open_sensing_output(
        &mut self,
        saved: tutti_midi_device::DeviceInfo,
        on: bool,
    ) -> Result<tutti_session::MidiOutput, tutti_session::MidiPortError> {
        let opened = ready(self.open_midi_output(saved)?.active_sensing(on));
        self.apply(opened)
    }
}

pub(crate) fn program(n: u8) -> Ump {
    midi::program_change(Address::new(MidiGroup::FIRST, MidiChannel::FIRST), n, None)
}

pub(crate) fn volume() -> Ump {
    midi::cc(
        Address::new(MidiGroup::FIRST, MidiChannel::FIRST),
        CCNumber::VOLUME,
        1 << 30,
    )
}

/// A clip with the header `[program 1, volume]`, a Program Change 5 at beat 0.001 (24 frames)
/// beat 0 and a note at beat 1 (24 000 frames at 120 BPM and 48 kHz).
pub(crate) fn headed_clip() -> ClipEvents {
    let events =
        std::iter::once(TimedMidiEvent::new(Beat::new(0.001), program(5)).expect("finite"))
            .chain(note(60, MF, Beat::new(1.0), BeatDuration::new(0.5)));
    let events: ClipEvents = events.collect();
    events.header(
        [program(1), volume()].map(|u| TimedMidiEvent::new(Beat::new(0.0), u).expect("finite")),
    )
}

/// One frame of the session, rendered: on a transport rolling (a beat is
/// 24 000 frames at 120 BPM and 48 kHz) from beat 0.01, past the clip's
/// Program Change 5 at beat 0.001: the `n`th frame after a locate to 0.01
/// and a play is at beat `0.01 + n / 24_000`.
pub(crate) fn tick(s: &mut Session) {
    let mut out = [0.0f32; 2];
    s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
}

/// The session's sync node wired back to the input a fake device feeds: what
/// the node sent on frame `f` arrives on frame `f` plus the wire's latency, as
/// an instant that places it there from where the playhead is now.
#[cfg(feature = "midi-hardware")]
pub(crate) struct SyncLoop {
    tap: tutti_graph::EventTapReader,
    latency: f64,
}

#[cfg(feature = "midi-hardware")]
impl SyncLoop {
    /// A wire of `latency` seconds on the session's sync node. The tap is
    /// committed by the next update.
    pub(crate) fn new(s: &mut Session, latency: f64) -> Self {
        let tap = s
            .open_event_tap(
                tutti_session::MidiSync.event_output(),
                tutti_graph::EventTapOptions::new(tutti_graph::EventCapacity::of(8_192))
                    .align(tutti_graph::TapAlign::Raw),
            )
            .expect("the sync node is in the graph");
        Self { tap, latency }
    }

    /// Carries what the node sent since the last call into the device `keys`;
    /// what it carried.
    pub(crate) fn carry(
        &mut self,
        s: &Session,
        fake: &tutti_midi_hardware::test_support::FakeCounters,
        keys: u64,
    ) -> Vec<Ump> {
        let graph_rate = s.playhead().rate();
        let rate = graph_rate.get();
        let (now, here) = (
            tutti_platform::Instant::now(),
            s.playhead().frame().get() as f64,
        );
        let mut chunk = [tutti_graph::TapEvent {
            at: tutti_units::Moment::new(tutti_units::Frame::ZERO, tutti_units::SampleRate::SR_48K),
            ump: Ump([0; 4]),
        }; 256];
        let mut carried = Vec::new();
        loop {
            let n = self.tap.pop_into(&mut chunk);
            for e in &chunk[..n] {
                let frame = e.at.frame().rescaled(e.at.rate(), graph_rate);
                let ahead = (frame.get() as f64 + self.latency * rate - here) / rate;
                let at = if ahead >= 0.0 {
                    now + std::time::Duration::from_secs_f64(ahead)
                } else {
                    now.checked_sub(std::time::Duration::from_secs_f64(-ahead))
                        .expect("an instant a block back")
                };
                assert!(fake.send_input(tutti_midi_device::EndpointId::from_raw(keys), e.ump, at));
                carried.push(e.ump);
            }
            if n < chunk.len() {
                return carried;
            }
        }
    }
}
