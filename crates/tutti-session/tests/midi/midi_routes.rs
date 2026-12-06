//! Routes in a patch: what a source's Group and channel give the nodes a patch
//! declares, read as what each target hears, and what a patch refuses.
//!
//! A `GroupSrc` stands in for an input that hears the Groups the builder asks
//! for, and a fake device's port is the real one.

use crate::common::OpenPorts as _;
use crate::common::{GroupSrc, Mail, Relay, Seen, blocks, next_block, play, tap_decls_hearing};
use tutti_graph_node::ForkByClone;
use tutti_midi_device::EndpointId;
use tutti_midi_hardware::test_support::{FakeBackend, FakeCounters, endpoint};
use tutti_midi_runtime::MidiInputPorts;
use tutti_session::{
    ConnectError, Declarations, Graph, IntoPatch, Mention, MidiInput, MidiRouteRule, MidiRoutes,
    NodeDecl, PatchError, Session, SessionEnd, WireStart as _,
};
use tutti_ump::{MidiChannel, MidiGroup};

/// The UMP of a MIDI 1.0 Note On of note 60 on `group` and `channel`.
fn note_on(group: u32, channel: u32) -> [u32; 4] {
    [0x2090_3c64 | group << 24 | channel << 16, 0, 0, 0]
}

/// A Timing Clock: it has no channel.
const CLOCK: [u32; 4] = [0x10f8_0000, 0, 0, 0];

/// The first word of every event `seen` heard but a Note Off, in order: a feed
/// cut under a held key sends the target its Note Off.
fn heard(seen: &Seen) -> Vec<u32> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|(_, ump)| ump.0[0])
        .filter(|word| (word >> 20) & 0xf != 8)
        .collect()
}

/// A session hearing Groups up to a last one, with a source node standing in
/// for the input, mailing into `mail`, and the taps "a", "b" and "c".
struct Rig {
    s: Session,
    mail: Mail,
    ports: MidiInputPorts,
    seen: [Seen; 3],
}

impl Rig {
    fn new(last: MidiGroup) -> Self {
        Self {
            s: Session::builder()
                .midi_groups(last)
                .build()
                .expect("builds"),
            mail: Mail::default(),
            ports: MidiInputPorts::through(last),
            seen: [Seen::new(), Seen::new(), Seen::new()],
        }
    }

    /// The declarations of the source and of the taps "b" and "c".
    fn others(&self) -> Declarations<&'static str, Graph> {
        let [_, b, c] = &self.seen;
        let mut d = tap_decls_hearing([("b", b), ("c", c)]);
        d.extend([NodeDecl::new(
            "src",
            ForkByClone(GroupSrc::new(self.mail.clone(), self.ports)),
        )]);
        d
    }

    /// The declarations of the source and of the taps.
    fn nodes(&self) -> Declarations<&'static str, Graph> {
        let mut d = self.others();
        d.extend([tap_decls_hearing([("a", &self.seen[0])])]);
        d
    }

    /// Patches the nodes with `routes`, and commits.
    #[allow(
        clippy::result_large_err,
        reason = "the patch's own error, read by the tests"
    )]
    fn patch(
        &mut self,
        routes: impl IntoPatch<&'static str, Graph>,
    ) -> Result<(), PatchError<&'static str>> {
        let d = self.nodes();
        self.s.patch((d, routes))?;
        let _ = self.s.update();
        Ok(())
    }

    /// Mails `packets` and renders them through.
    fn send(&mut self, packets: &[[u32; 4]]) {
        self.mail.lock().unwrap().extend_from_slice(packets);
        blocks(&mut self.s, 2);
    }

    /// What "a", "b" and "c" heard.
    fn heard(&self) -> [Vec<u32>; 3] {
        [0, 1, 2].map(|i| heard(&self.seen[i]))
    }
}

fn from_src() -> MidiRoutes<&'static str> {
    MidiRoutes::from(Mention::new("src"))
}

fn ch(n: u8) -> MidiRouteRule<&'static str> {
    MidiRouteRule::new().channel(MidiChannel::of(n))
}

/// **A channel rule gives its target that channel and the Group's channelless
/// messages, and no other channel.**
#[test]
fn a_channel_rule_feeds_its_channel_and_the_channelless_port() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(from_src().rule(ch(2).to("a"))).unwrap();
    r.send(&[note_on(0, 2), note_on(0, 3), CLOCK]);
    assert_eq!(
        r.heard(),
        [vec![note_on(0, 2)[0], CLOCK[0]], vec![], vec![]]
    );
}

/// **An any-channel rule gives its target every channel and the channelless
/// port; two rules on one target are the union of their ports.**
#[test]
fn an_any_channel_rule_feeds_all_and_two_rules_union() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(
        from_src()
            .rule(ch(2).to("a"))
            .rule(ch(5).to("a"))
            .rule(MidiRouteRule::new().to("b")),
    )
    .unwrap();
    r.send(&[note_on(0, 2), note_on(0, 3), note_on(0, 5), CLOCK]);
    let [a, b, c] = r.heard();
    assert_eq!(a, [note_on(0, 2)[0], note_on(0, 5)[0], CLOCK[0]]);
    assert_eq!(
        b,
        [
            note_on(0, 2)[0],
            note_on(0, 3)[0],
            note_on(0, 5)[0],
            CLOCK[0]
        ]
    );
    assert!(c.is_empty());
}

/// **The fallback takes the ports no armed rule covers**: a channel no rule
/// names, and not the channelless port the rule covers.
#[test]
fn the_fallback_takes_the_ports_no_rule_covers() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(from_src().rule(ch(2).to("a")).fallback(&"b"))
        .unwrap();
    r.send(&[note_on(0, 2), note_on(0, 3), CLOCK]);
    assert_eq!(
        r.heard(),
        [
            vec![note_on(0, 2)[0], CLOCK[0]],
            vec![note_on(0, 3)[0]],
            vec![]
        ]
    );
}

/// **A rule names a Group, and the input hears the Groups the builder asks
/// for** (M2-104 Appendix B.1): channel 2 of Group 2 reaches its own listener
/// and not Group 1's channel 2, and a rule for a Group the input does not hear
/// routes nothing.
#[test]
fn a_rule_names_a_group() {
    let mut r = Rig::new(MidiGroup::of(1));
    r.patch(
        from_src()
            .rule(ch(2).in_group(MidiGroup::of(1)).to("a"))
            .rule(ch(2).to("b"))
            .rule(ch(2).in_group(MidiGroup::of(2)).to("c")),
    )
    .unwrap();
    r.send(&[note_on(1, 2), note_on(0, 2), note_on(0, 3)]);
    assert_eq!(
        r.heard(),
        [vec![note_on(1, 2)[0]], vec![note_on(0, 2)[0]], vec![]]
    );
}

/// **A disabled rule routes nothing until a patch arms it.**
#[test]
fn a_disabled_rule_routes_nothing_until_it_is_armed() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(from_src().rule(ch(0).to("a").disabled())).unwrap();
    r.send(&[note_on(0, 0)]);
    assert!(r.heard()[0].is_empty(), "disabled");
    r.patch(from_src().rule(ch(0).to("a"))).unwrap();
    r.send(&[note_on(0, 0)]);
    assert_eq!(r.heard()[0], [note_on(0, 0)[0]], "armed");
}

/// **A patch replaces the route set, and one that declares none leaves no
/// routes.**
#[test]
fn a_patch_replaces_the_route_set_and_one_without_leaves_none() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(from_src().rule(MidiRouteRule::new().to("a")))
        .unwrap();
    r.send(&[note_on(0, 0)]);
    r.patch(from_src().rule(MidiRouteRule::new().to("b")))
        .unwrap();
    r.send(&[note_on(0, 1)]);
    r.patch(None::<MidiRoutes<&'static str>>).unwrap();
    r.send(&[note_on(0, 2)]);
    assert_eq!(
        r.heard(),
        [vec![note_on(0, 0)[0]], vec![note_on(0, 1)[0]], vec![]]
    );
}

/// **Several `MidiRoutes` of one source are one, their rules the union**, and a
/// second fallback for the source fails the patch, naming it, with nothing
/// changed.
#[test]
fn routes_of_one_source_union_and_a_second_fallback_is_refused() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch((
        from_src().rule(ch(2).to("a")),
        from_src().rule(ch(3).to("a")),
    ))
    .unwrap();
    r.send(&[note_on(0, 2), note_on(0, 3), note_on(0, 4)]);
    assert_eq!(r.heard()[0], [note_on(0, 2)[0], note_on(0, 3)[0]]);

    let refused = r.patch((from_src().fallback(&"a"), from_src().fallback(&"b")));
    assert!(
        matches!(refused, Err(PatchError::TwoFallbacks("b"))),
        "{refused:?}"
    );
    r.send(&[note_on(0, 2)]);
    assert_eq!(
        r.heard()[0],
        [note_on(0, 2)[0], note_on(0, 3)[0], note_on(0, 2)[0]],
        "the refused patch left the routes in force"
    );
}

/// **A target that is undeclared fails the patch, and one that takes no MIDI
/// fails it as a wire to its event input, as does a source with no event
/// output; nothing changes.**
#[test]
fn a_target_that_takes_no_midi_or_is_undeclared_is_refused() {
    let mut r = Rig::new(MidiGroup::FIRST);
    r.patch(from_src().rule(MidiRouteRule::new().to("a")))
        .unwrap();

    let refused = r.patch(from_src().rule(MidiRouteRule::new().to("nobody")));
    assert!(
        matches!(refused, Err(PatchError::Undeclared("nobody"))),
        "{refused:?}"
    );

    // "src" has no event input.
    let refused = r.patch(from_src().rule(MidiRouteRule::new().to("b").to("src")));
    assert!(
        matches!(
            refused,
            Err(PatchError::Wire {
                cause: ConnectError::NoSuchEventIn(_),
                ..
            })
        ),
        "{refused:?}"
    );
    // A source with no event output is no input.
    let refused = r.patch(MidiRoutes::from(Mention::new("a")).rule(MidiRouteRule::new().to("b")));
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
    r.send(&[note_on(0, 0)]);
    assert_eq!(
        r.heard(),
        [vec![note_on(0, 0)[0]], vec![], vec![]],
        "the first routes stand"
    );
}

/// **A rule follows its target key through a patch**: "a" declared as another
/// node type takes the rule's events, which that node passes on to "b".
#[test]
fn a_rule_survives_its_target_declared_as_another_node_type() {
    let mut r = Rig::new(MidiGroup::FIRST);
    let routes = || from_src().rule(MidiRouteRule::new().to("a"));
    r.patch(routes()).unwrap();
    r.send(&[note_on(0, 0)]);
    assert_eq!(r.heard()[0], [note_on(0, 0)[0]]);

    let mut d = r.others();
    d.extend([NodeDecl::new("a", ForkByClone(Relay))]);
    let onward = Mention::new("a")
        .event_output(0)
        .connect(Mention::new("b").event_input(0));
    r.s.patch((d, routes(), onward)).expect("patches");
    let _ = r.s.update();
    r.send(&[note_on(0, 1)]);
    assert_eq!(
        r.heard()[1],
        [note_on(0, 1)[0]],
        "the relay took the rule's events and passed them on"
    );
}

/// A session over a fake OS with the device `Keys` (raw id 1) listed.
fn with_device() -> (Session, FakeCounters) {
    let (backend, fake) = FakeBackend::build_with(vec![endpoint(1, "Keys")], vec![], usize::MAX);
    let s = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .build()
        .expect("builds");
    (s, fake)
}

/// Opens `Keys` as an input port.
fn open_keys(s: &mut Session) -> MidiInput {
    let _ = s.update();
    let keys = s.midi().devices().remove(0);
    let port = s.open_input(keys).expect("opens");
    let _ = s.update();
    port
}

/// Declares the tap "tap" over `seen`, with `routes`, and commits.
#[allow(
    clippy::result_large_err,
    reason = "the patch's own error, read by the tests"
)]
fn patch_tap(
    s: &mut Session,
    seen: &Seen,
    routes: impl IntoPatch<&'static str, Graph>,
) -> Result<(), PatchError<&'static str>> {
    let d = tap_decls_hearing([("tap", seen)]);
    s.patch((d, routes))?;
    let _ = s.update();
    Ok(())
}

/// Sends the device's note and renders until the tap has heard it, or the guard
/// against a hang runs out.
fn play_device(s: &mut Session, fake: &FakeCounters, seen: &Seen) {
    play(s);
    assert!(fake.send_input(
        EndpointId::from_raw(1),
        tutti_fixtures::midi::note_on(MidiChannel::FIRST, 60, 0x8000),
        next_block()
    ));
    for _ in 0..1_000 {
        if !heard(seen).is_empty() {
            break;
        }
        blocks(s, 1);
    }
    blocks(s, 8);
}

/// **`every_input` follows hot-plug**: a port opened after the patch is routed
/// without a new patch.
#[test]
fn every_input_routes_a_port_opened_after_the_patch() {
    let (mut s, fake) = with_device();
    let seen = Seen::new();
    patch_tap(
        &mut s,
        &seen,
        MidiRoutes::every_input().rule(MidiRouteRule::new().to("tap")),
    )
    .unwrap();
    let _port = open_keys(&mut s);
    play_device(&mut s, &fake, &seen);
    assert_eq!(
        heard(&seen).len(),
        1,
        "the device's note reached the tap once"
    );
}

/// **A route from a port is that port's events**, and a port that is closed
/// fails the patch naming the end.
#[test]
fn a_route_from_a_port_is_its_events_and_a_closed_port_fails_the_patch() {
    let (mut s, fake) = with_device();
    let seen = Seen::new();
    let port = open_keys(&mut s);
    let routes = MidiRoutes::from(&port).rule(MidiRouteRule::new().to("tap"));
    patch_tap(&mut s, &seen, routes).unwrap();
    play_device(&mut s, &fake, &seen);
    assert_eq!(heard(&seen).len(), 1);

    let stale = MidiRoutes::from(&port).rule(MidiRouteRule::new().to("tap"));
    drop(port);
    let _ = s.update();
    let refused = patch_tap(&mut s, &seen, stale);
    assert!(
        matches!(refused, Err(PatchError::NoSuchEnd(SessionEnd::MidiPort(_)))),
        "{refused:?}"
    );
}

/// **`every_input` and a `from` of one input are a union**: a port both name
/// delivers its event to the target once.
#[test]
fn every_input_and_a_from_of_one_input_deliver_once() {
    let (mut s, fake) = with_device();
    let seen = Seen::new();
    let port = open_keys(&mut s);
    let routes = (
        MidiRoutes::every_input().rule(MidiRouteRule::new().to("tap")),
        MidiRoutes::from(&port).rule(MidiRouteRule::new().to("tap")),
    );
    patch_tap(&mut s, &seen, routes).unwrap();
    play_device(&mut s, &fake, &seen);
    assert_eq!(heard(&seen).len(), 1, "one note, delivered once");
}
