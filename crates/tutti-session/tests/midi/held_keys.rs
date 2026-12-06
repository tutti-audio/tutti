//! A held key and a rewire through the session: `Midi::retarget` and a patch's
//! `MidiRoutes` change a sink's feed in a commit, and the sink that loses the feed hears the note end. The one that
//! gains it hears the later off of a note it never started, which ends nothing.

use crate::common::{GroupSrc, Mail, Seen, Src, blocks, offline, tap_decls_hearing, taps};
use tutti_graph_node::ForkByClone;
use tutti_midi_runtime::TimedMidiEvent;
use tutti_session::{Graph, Mention, MidiRouteRule, MidiRoutes, NodeDecl, Session};
use tutti_ump::{Message, MidiChannel, MidiGroup, NoteNumber, NoteVelocity, Ump, Voice2};
use tutti_units::{Beat, BeatDuration};

const MF: u16 = 0x8000;
fn is_off(w: &[u32; 4]) -> bool {
    Ump(*w).is_note_off()
}
fn ons(seen: &Seen) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(_, Ump(w))| !is_off(w) && matches!(w[0] >> 28, 2 | 4) && (w[0] >> 20) & 0xf == 9)
        .count()
}
fn offs(seen: &Seen) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(_, Ump(w))| is_off(w))
        .count()
}

/// A clip holds note 60 for a long time; mid-note the host re-aims it.
#[test]
fn retarget_with_a_held_clip_note() {
    let mut s = offline();
    let [(a, a_seen), (b, b_seen)] = taps(&mut s, ["a", "b"]);
    s.midi()
        .play_clip(
            &a,
            Beat::new(0.0),
            [
                TimedMidiEvent::new(
                    Beat::new(1.0 / 3.0),
                    Message::midi2(
                        MidiChannel::FIRST,
                        Voice2::note_on(NoteNumber::of(60), NoteVelocity::new(MF)),
                    ),
                )
                .unwrap(),
                TimedMidiEvent::new(
                    Beat::new(1.0 / 3.0) + BeatDuration::new(8.0),
                    Message::midi2(
                        MidiChannel::FIRST,
                        Voice2::note_off(NoteNumber::of(60), NoteVelocity::MIN),
                    ),
                )
                .unwrap(),
            ],
        )
        .unwrap();
    let _ = s.update();
    s.play().unwrap();
    blocks(&mut s, 20); // the note starts at about frame 2,400
    assert_eq!(ons(&a_seen), 1, "A heard the note start");
    s.midi().retarget(&a, &b).unwrap();
    let _ = s.update();
    blocks(&mut s, 20);
    assert_eq!(offs(&a_seen), 1, "A is told the note ended");
    // The clip's own off comes at beat 8.1 (about 194,000 frames): render on.
    blocks(&mut s, 400);
    assert_eq!(offs(&a_seen), 1, "A is told once");
    assert_eq!(ons(&b_seen), 0, "B never started it");
    assert_eq!(
        offs(&b_seen),
        1,
        "B hears the clip's off for a note it never saw"
    );
}

/// Declares the taps "a" and "b" over what they heard, and "src" mailing `mail`,
/// with `routes`: a patch declares the whole graph.
fn declare(
    s: &mut Session,
    src: impl tutti_session::IntoPatch<&'static str, Graph>,
    [a, b]: [&Seen; 2],
    routes: impl tutti_session::IntoPatch<&'static str, Graph>,
) {
    let d = tap_decls_hearing([("a", a), ("b", b)]);
    s.patch((d, src, routes)).expect("patches");
}

/// The routes of the node "src": every rule of `to` goes to the target it names.
fn from_src(to: &'static str) -> MidiRoutes<&'static str> {
    MidiRoutes::from(Mention::new("src")).rule(MidiRouteRule::new().to(to))
}

/// A patch's routes move a held key from one sink to another, then to none.
#[test]
fn a_patch_that_moves_the_routes_moves_a_held_key() {
    let mut s = offline();
    let mail = Mail::default();
    let src = || NodeDecl::new("src", ForkByClone(Src(mail.clone())));
    let (a_seen, b_seen) = (Seen::new(), Seen::new());
    declare(&mut s, src(), [&a_seen, &b_seen], from_src("a"));
    let _ = s.update();
    mail.lock().unwrap().push([0x2090_3c64, 0, 0, 0]);
    blocks(&mut s, 2);
    assert_eq!(ons(&a_seen), 1);

    declare(&mut s, src(), [&a_seen, &b_seen], from_src("b"));
    let _ = s.update();
    blocks(&mut s, 2);
    assert_eq!(offs(&a_seen), 1, "A is told the note ended");

    mail.lock().unwrap().push([0x2080_3c00, 0, 0, 0]);
    blocks(&mut s, 2);
    assert_eq!(offs(&b_seen), 1, "B hears the orphan off");

    // And a key held across the unrouting.
    mail.lock().unwrap().push([0x2090_3d64, 0, 0, 0]);
    blocks(&mut s, 2);
    assert_eq!(ons(&b_seen), 1);
    declare(&mut s, src(), [&a_seen, &b_seen], None::<MidiRoutes<_>>);
    let _ = s.update();
    blocks(&mut s, 2);
    assert_eq!(offs(&b_seen), 2, "B is told when the routes go");
}

/// **A route by Group, cut with two notes held across it, hears one Note Off for
/// each at offset 0 of the next block, and then nothing.** Group 2's channel 0
/// reaches `A`; Group 1's reaches nobody (a note of Group 1 is not heard).
/// Two keys go down on Group 2, the routes are cleared and committed, and `A`
/// is told both ended on the first frame of the block the commit lands on
/// (frame 1,024 after two 512-frame blocks), and hears no more however long
/// the keys stay held and whatever Group 1 sends.
#[test]
fn a_group_route_cut_with_keys_held_ends_them_at_the_next_block_then_nothing() {
    let mut s = Session::builder()
        .midi_groups(MidiGroup::of(1))
        .build()
        .expect("builds");
    let ports = tutti_midi_runtime::MidiInputPorts::through(MidiGroup::of(1));
    let mail = Mail::default();
    let src = || NodeDecl::new("src", ForkByClone(GroupSrc::new(mail.clone(), ports)));
    let (a_seen, b_seen) = (Seen::new(), Seen::new());
    let by_group_2 = MidiRoutes::from(Mention::new("src"))
        .rule(MidiRouteRule::new().in_group(MidiGroup::of(1)).to("a"));
    declare(&mut s, src(), [&a_seen, &b_seen], by_group_2);
    let _ = s.update();
    {
        let mut mail = mail.lock().unwrap();
        mail.push([0x2190_3c64, 0, 0, 0]); // Group 2, channel 0, note 60 on
        mail.push([0x2190_3e64, 0, 0, 0]); // note 62 on
        mail.push([0x2090_4064, 0, 0, 0]); // Group 1: not routed
    }
    blocks(&mut s, 2);
    assert_eq!(
        ons(&a_seen),
        2,
        "Group 2's two keys went down, Group 1's did not"
    );

    declare(&mut s, src(), [&a_seen, &b_seen], None::<MidiRoutes<_>>);
    let _ = s.update();
    blocks(&mut s, 4);
    let offs_seen: Vec<u64> = a_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, Ump(w))| is_off(w))
        .map(|(frame, _)| *frame)
        .collect();
    assert_eq!(
        offs_seen,
        [1_024, 1_024],
        "one off per held key, each on the first frame of the block after the commit"
    );
    mail.lock().unwrap().push([0x2180_3c00, 0, 0, 0]); // the key comes up later
    mail.lock().unwrap().push([0x2090_4264, 0, 0, 0]); // and Group 1 plays on
    blocks(&mut s, 4);
    assert_eq!(offs(&a_seen), 2, "and nothing after");
    assert_eq!(ons(&a_seen), 2);
}
