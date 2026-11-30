//! A clip player node whose event output gains a receiver sends it the clip's
//! setup (`MidiClipControls::receiver_changed`): the session raises it when the
//! commit that holds the new edge is sent, and for a sink replaced at its key.

use crate::common::{
    Seen, Tap, blocks, headed_clip, offline, play, program, tap, tap_key, taps, tick, volume,
};
use std::sync::Arc;
use tutti_graph::{ForkByClone, NodeKey};
use tutti_midi_runtime::{MidiClipConfig, MidiClipNode};
use tutti_music::MeterMap;
use tutti_session::{
    Declarations, Graph, Key, LoadedTrack, Mention, NodeDecl, Session, WireStart as _,
};
use tutti_tempo::TempoMap;
use tutti_timeline::ProjectMeter;
use tutti_ump::Ump;
use tutti_units::{Beat, Bpm, SampleRate};

/// Frames in one block of `blocks`.
const BLOCK: u64 = 512;

/// The clip node feeding tap A (and tap B, when `to_b`), declared under
/// "clip", "a" and "b" over the taps' records. `cut` swaps tap A with no fade.
fn nodes(a: &Seen, b: &Seen, to_b: bool, cut: bool) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    let a_node = NodeDecl::new("a", ForkByClone(Tap(a.clone())));
    d.extend([if cut { a_node.unfaded() } else { a_node }]);
    d.extend([NodeDecl::new("b", ForkByClone(Tap(b.clone())))]);
    d.extend([NodeDecl::new("clip", MidiClipConfig::default())]);
    d.extend([Mention::new("clip")
        .event_output(0)
        .connect(Mention::new("a").event_input(0))]);
    if to_b {
        d.extend([Mention::new("clip")
            .event_output(0)
            .connect(Mention::new("b").event_input(0))]);
    }
    d
}

/// The clip node feeding tap A, and both taps' logs.
fn rig() -> (Session, Key<MidiClipNode>, (NodeKey, Seen), (NodeKey, Seen)) {
    let mut s = offline();
    let (a_seen, b_seen) = (Seen::new(), Seen::new());
    s.patch(nodes(&a_seen, &b_seen, false, false))
        .expect("patches");
    let clip = s.key::<MidiClipConfig>(&"clip").expect("declared");
    s.set(clip.events().to(headed_clip())).expect("sets");
    let (a, b) = (tap_key(&s, "a"), tap_key(&s, "b"));
    let _ = s.update();
    // The wire's own telling lands at the next update, while stopped, where
    // it adds nothing: a later telling is then only about what a test wires.
    blocks(&mut s, 1);
    let _ = s.update();
    (s, clip, (a, a_seen), (b, b_seen))
}

/// Frame of the transport's start: the one stopped block `rig` renders.
const START: u64 = BLOCK;

/// Wires the clip to tap B as well.
fn wire(s: &mut Session, a: &Seen, b: &Seen) {
    s.patch(nodes(a, b, true, false)).expect("patches");
    let _ = s.update();
}

fn heard(seen: &Seen) -> Vec<(u64, Ump)> {
    seen.lock().unwrap().iter().copied().collect()
}

/// **A clip playing, wired to a second receiver, sends it the setup**: the
/// header in file order and then the chase to the playhead, before the clip's
/// note. The commit that wires B is applied at the start of the next block,
/// and the clip is told by the update after that, so the burst leaves on the
/// block after it. Tap A, which already had the setup, hears it again: the
/// burst leaves the node's one output, so every receiver of that output gets
/// it.
#[test]
fn a_clip_wired_to_a_second_receiver_while_playing_sends_it_the_setup() {
    let (mut s, _clip, a, b) = rig();
    play(&s);
    blocks(&mut s, 2);
    assert_eq!(
        heard(&a.1),
        vec![
            (START, program(1)),
            (START, volume()),
            (START + 24, program(5))
        ]
    );
    assert_eq!(heard(&b.1), vec![]);

    wire(&mut s, &a.1, &b.1);
    blocks(&mut s, 1);
    assert_eq!(heard(&b.1), vec![], "applied, the clip not yet told");
    let _ = s.update();
    blocks(&mut s, 1);
    let at = START + 3 * BLOCK;
    let setup = vec![(at, program(1)), (at, volume()), (at, program(5))];
    assert_eq!(heard(&b.1), setup, "the new receiver gets the setup");
    assert_eq!(
        heard(&a.1)[3..],
        setup[..],
        "the old receiver gets it again"
    );

    blocks(&mut s, 50);
    let later = heard(&b.1);
    assert_eq!(
        later.len(),
        4,
        "the setup is sent once, then the clip's note"
    );
    assert_eq!(later[3].0, START + 24_000);
}

/// **While stopped, wiring a receiver sends nothing; the next start sends the
/// header to both.**
#[test]
fn a_clip_wired_to_a_second_receiver_while_stopped_sends_nothing_until_the_start() {
    let (mut s, _clip, a, b) = rig();
    blocks(&mut s, 2);
    wire(&mut s, &a.1, &b.1);
    blocks(&mut s, 2);
    let _ = s.update();
    blocks(&mut s, 1);
    assert_eq!(heard(&a.1), vec![]);
    assert_eq!(heard(&b.1), vec![]);
    play(&s);
    blocks(&mut s, 2);
    let first = [(6 * BLOCK, program(1)), (6 * BLOCK, volume())];
    assert_eq!(heard(&a.1)[..2], first[..]);
    assert_eq!(heard(&b.1)[..2], first[..]);
    assert_eq!(heard(&b.1).iter().filter(|e| e.1 == program(1)).count(), 1);
}

/// **Wiring an edge that exists sends nothing**: the receiver has the setup
/// from the start, and the second `connect` is not a new receiver.
#[test]
fn re_adding_an_existing_edge_sends_no_setup() {
    let (mut s, _clip, a, b) = rig();
    wire(&mut s, &a.1, &b.1);
    blocks(&mut s, 1);
    let _ = s.update();
    play(&s);
    blocks(&mut s, 2);
    let before = heard(&b.1);
    assert_eq!(before.iter().filter(|e| e.1 == program(1)).count(), 1);
    wire(&mut s, &a.1, &b.1);
    blocks(&mut s, 1);
    let _ = s.update();
    blocks(&mut s, 2);
    assert_eq!(heard(&b.1), before);
}

/// **A sink replaced at its key is a new receiver**: the new node never heard
/// the setup, and gets it on the block after the update that collects the swap.
#[test]
fn a_sink_replaced_at_its_key_while_the_clip_plays_gets_the_setup() {
    let (mut s, _clip, _a, b) = rig();
    play(&s);
    blocks(&mut s, 2);
    let fresh = Seen::new();
    s.patch(nodes(&fresh, &b.1, false, true)).expect("patches");
    let _ = s.update();
    blocks(&mut s, 1);
    let _ = s.update();
    blocks(&mut s, 1);
    let at = START + 3 * BLOCK;
    assert_eq!(
        heard(&fresh),
        [(at, program(1)), (at, volume()), (at, program(5))]
    );
}

/// **The clip is told once the executor has applied the commit, not when it
/// is sent**: the commit that wires B is sent by `update` and lands at the
/// next block, and B hears nothing in that block; the update that collects it raises the flag, and B gets the header
/// then the chase on the block after. Raised at the send, B would have heard
/// the setup in the first tick. (A block already running when a commit is
/// sent cannot be held back by this rig: it applies at the top of each block.)
#[test]
fn the_setup_is_sent_after_the_executor_applied_the_wiring() {
    let mut s = Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds");
    let (heard_a, heard_b) = (Seen::new(), Seen::new());
    s.patch(nodes(&heard_a, &heard_b, false, false))
        .expect("patches");
    let clip = s.key::<MidiClipConfig>(&"clip").expect("declared");
    s.set(clip.events().to(headed_clip())).expect("sets");
    let _ = s.update();
    s.locate(Beat::new(0.01)).expect("room");
    play(&s);
    tick(&mut s);
    // The update that collects the first commit tells the clip of tap A, and
    // the next block sends A its setup, so the wiring below is the only edit
    // the clip is yet to be told of.
    let _ = s.update();
    tick(&mut s);
    s.patch(nodes(&heard_a, &heard_b, true, false))
        .expect("patches");
    let _ = s.update();
    tick(&mut s);
    assert_eq!(
        heard(&heard_b),
        vec![],
        "applied, and the clip not yet told"
    );
    let _ = s.update();
    tick(&mut s);
    let got: Vec<Ump> = heard(&heard_b).into_iter().map(|e| e.1).collect();
    assert_eq!(got, vec![program(1), volume(), program(5)]);
}

/// A track of `headed_clip` on a 120 BPM map, as `play_track` takes it.
fn track() -> LoadedTrack {
    LoadedTrack {
        events: Arc::new(headed_clip()),
        tempo: Arc::new(TempoMap::constant(Bpm::of(120.0)).expect("a tempo")),
        meter: Arc::new(ProjectMeter::new(MeterMap::default())),
    }
}

/// **The session's own clip path tells the clip too**: `play_track` puts the
/// clip's transform between the clip and its target, so a target swapped at its
/// key (a new unit at the key) is the transform's new receiver, and the clip
/// upstream sends the new unit the setup, header then chase.
#[test]
fn a_played_tracks_target_replaced_at_its_key_gets_the_setup() {
    let mut s = offline();
    let (target, seen) = tap(&mut s);
    s.midi().play_track(target, &track()).expect("plays");
    let _ = s.update();
    blocks(&mut s, 1);
    let _ = s.update();
    play(&s);
    blocks(&mut s, 2);
    let heard_before = heard(&seen).len();
    assert_eq!(heard_before, 3, "header, header, chase at the start");
    let fresh = Seen::new();
    s.patch(NodeDecl::new("tap", ForkByClone(Tap(fresh.clone()))).unfaded())
        .expect("patches");
    let _ = s.update();
    blocks(&mut s, 1);
    let _ = s.update();
    blocks(&mut s, 1);
    let at = START + 3 * BLOCK;
    assert_eq!(
        heard(&fresh),
        [(at, program(1)), (at, volume()), (at, program(5))]
    );
}

/// **A playing clip moved to another target sends it the setup**:
/// `retarget` re-feeds the clip's transform into the new target, which has
/// not heard the clip.
#[test]
fn a_played_clip_retargeted_while_playing_sends_the_new_target_the_setup() {
    let mut s = offline();
    let [(first, first_seen), (second, second_seen)] = taps(&mut s, ["a", "b"]);
    s.midi().play_track(first, &track()).expect("plays");
    let _ = s.update();
    blocks(&mut s, 1);
    let _ = s.update();
    play(&s);
    blocks(&mut s, 2);
    let clip = s.midi().clip(first).expect("the track's clip").erase();
    s.midi().retarget(clip, second).expect("a target");
    let _ = s.update();
    blocks(&mut s, 1);
    assert_eq!(
        heard(&second_seen),
        vec![],
        "applied, the clip not yet told"
    );
    let _ = s.update();
    blocks(&mut s, 1);
    let at = START + 3 * BLOCK;
    assert_eq!(
        heard(&second_seen),
        [(at, program(1)), (at, volume()), (at, program(5))]
    );
    assert_eq!(heard(&first_seen).len(), 3, "the old target hears no more");
}
