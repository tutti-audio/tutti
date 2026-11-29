//! The session follows a MIDI clock a fake device sends: Beat Clock drives the
//! tempo and the play state, a Song Position Pointer locates, and MTC drives the
//! position; the follower's lock is reported and a dropout unlocks it.
//!
//! The oracles are arithmetic: 24 Timing Clocks to a quarter note (M1 p.30), a
//! pointer of `n` is beat `n / 4` (M1 p.27), an MTC position in seconds is a
//! beat through the tempo map (2 s at 120 bpm is beat 4).

use crate::common::OpenPorts as _;
use crate::common::{Keyed, blocks};
use std::time::Duration;
use tutti_platform::Instant;

use tutti_midi_device::EndpointId;
use tutti_midi_hardware::test_support::{FakeBackend, FakeCounters, endpoint};
use tutti_midi_runtime::{BeatClockFollower, MidiClockDecoder};
use tutti_session::{
    ClockKind, ClockOffset, FollowClock, FollowKind, FollowTempo, MidiError, MidiEvent, Session,
    SessionEvent, UnfollowCause,
};
use tutti_timeline::MotionCommand;
use tutti_ump::{Message, MidiGroup, Sysex7Packets, System, U7, U14, Ump};
use tutti_units::{At, Bpm, Losses, SampleRate};

const RATE: f64 = 48_000.0;
const BLOCK: f64 = 512.0;
const KEYS: u64 = 1;
const G: MidiGroup = MidiGroup::FIRST;

fn system(message: System) -> Ump {
    Message::System(G, message).into()
}

fn rig() -> (Keyed, FakeCounters) {
    rig_hearing(G)
}

/// The rig, its input hearing the Groups from the first through `last`.
fn rig_hearing(last: MidiGroup) -> (Keyed, FakeCounters) {
    let (backend, fake) = FakeBackend::build_with(vec![endpoint(KEYS, "Keys")], vec![], usize::MAX);
    let mut s = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .midi_groups(last)
        .sample_rate(SampleRate::of(RATE))
        .build()
        .expect("builds");
    let _ = s.update();
    let keys = s.midi().devices().remove(0);
    let keys = s.open_input(keys).expect("opens");
    (Keyed::new(s, keys), fake)
}

fn follow(s: &mut Keyed, kind: ClockKind) {
    let input = s.input();
    s.midi()
        .follow_clock(FollowClock::new(input, G, kind))
        .expect("follows");
    let _ = s.update();
}

fn send(fake: &FakeCounters, ump: Ump, at: Instant) {
    assert!(fake.send_input(EndpointId::from_raw(KEYS), ump, at));
}

/// Renders one block and runs one update; the MIDI events it reported.
fn pump(s: &mut Session) -> Vec<MidiEvent> {
    blocks(s, 1);
    s.update()
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::Midi(e) => Some(e),
            _ => None,
        })
        .collect()
}

/// Pumps until `done` holds of what an update reported, at most `limit` times.
fn until(s: &mut Session, limit: usize, done: impl Fn(&[MidiEvent]) -> bool) -> Vec<MidiEvent> {
    let mut all = Vec::new();
    for _ in 0..limit {
        all.extend(pump(s));
        if done(&all) {
            return all;
        }
    }
    panic!("not done in {limit} updates: {all:?}");
}

/// Timing Clocks `count` of them, `period` apart from `start`, sent at once.
fn send_ticks(fake: &FakeCounters, start: Instant, period: Duration, count: u32) {
    for i in 0..count {
        send(fake, system(System::TimingClock), start + period * i);
    }
}

fn quarter(piece: u8, nibble: u8) -> Ump {
    system(System::TimeCode(U7::of(piece << 4 | nibble)))
}

/// A cycle at 25 fps (rate code 1) spelling `00:00:ss:ff`, from `start`.
fn send_cycle(fake: &FakeCounters, s: u8, f: u8, start: Instant) {
    let nibbles = [f & 0xF, f >> 4, s & 0xF, s >> 4, 0, 0, 0, 1 << 1];
    for (k, n) in nibbles.iter().enumerate() {
        let at = start + Duration::from_secs_f64(k as f64 / 100.0);
        send(fake, quarter(k as u8, *n), at);
    }
}

/// Pumps until the playhead's rolling state is `rolling`, at most `limit` times.
fn until_rolling(s: &mut Session, rolling: bool, limit: usize) {
    for _ in 0..limit {
        pump(s);
        if s.playhead().playing() == rolling {
            return;
        }
    }
    panic!("the transport never became rolling = {rolling}");
}

/// **Start plays and Stop stops**: a Start from the followed input rolls the
/// transport from beat 0, and the Stop after it stops it where it stands.
#[test]
fn start_plays_from_zero_and_stop_stops() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    assert!(!s.playhead().playing());
    send(&fake, system(System::Start), Instant::now());
    until_rolling(&mut s, true, 50);
    assert!(s.playhead().beat().get() < 0.5, "{:?}", s.playhead().beat());
    send(&fake, system(System::Stop), Instant::now());
    until_rolling(&mut s, false, 50);
}

/// **The clock followed is the one of the Group chosen.** System Real Time
/// messages go to any Group (M2-104 section 7.6.1), and a receiver takes its
/// Timing Clock from the Group it selects, whichever others carry one: with the
/// second Group followed, a Start on the first Group changes nothing, and a
/// Start on the second rolls the transport. With nothing followed the transport
/// answers to its own clock alone (`without_a_follow_a_start_changes_nothing`).
/// Spec: m2-104/7.6.1#1, m2-104/7.6.1#2
#[test]
fn the_clock_of_the_chosen_group_is_followed_and_no_other() {
    let second = MidiGroup::of(1);
    let (mut s, fake) = rig_hearing(second);
    let input = s.input();
    s.midi()
        .follow_clock(FollowClock::new(input, second, ClockKind::BeatClock))
        .expect("follows");
    let _ = s.update();
    send(&fake, system(System::Start), Instant::now());
    for _ in 0..40 {
        pump(&mut s);
        assert!(
            !s.playhead().playing(),
            "the first Group's Start is not ours"
        );
    }
    send(
        &fake,
        Message::System(second, System::Start).into(),
        Instant::now(),
    );
    until_rolling(&mut s, true, 50);
}

/// **Off by default**: without a follow a Start changes nothing.
#[test]
fn without_a_follow_a_start_changes_nothing() {
    let (mut s, fake) = rig();
    send(&fake, system(System::Start), Instant::now());
    for _ in 0..40 {
        pump(&mut s);
        assert!(!s.playhead().playing());
    }
}

/// **A Song Position Pointer locates a stopped transport to its sixteenths**:
/// a pointer of 20 sixteenths is beat 5, and the transport stays stopped.
#[test]
fn a_song_position_pointer_locates_to_its_sixteenths() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    send(
        &fake,
        system(System::SongPosition(U14::of(20))),
        Instant::now(),
    );
    for _ in 0..40 {
        pump(&mut s);
        if (s.playhead().beat().get() - 5.0).abs() < 1e-6 {
            assert!(!s.playhead().playing());
            return;
        }
    }
    panic!("beat {:?}, not 5", s.playhead().beat());
}

/// **A steady clock locks and sets the tempo; a silent one unlocks**: ticks at
/// 90 bpm spacing lock the follower, publish 90 bpm into the tempo map (reported
/// as `TempoFollowed`), and half a second of graph time without one unlocks it.
#[test]
fn a_steady_clock_locks_and_sets_the_tempo_and_a_dropout_unlocks() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    let period = Duration::from_secs_f64(60.0 / (90.0 * 24.0));
    // The engine's block clock must have a reading to place arrivals on frames.
    for _ in 0..8 {
        pump(&mut s);
    }
    send_ticks(&fake, Instant::now(), period, 60);
    let events = until(&mut s, 400, |e| {
        e.iter().any(|e| matches!(e, MidiEvent::ClockLocked { .. }))
            && e.iter()
                .any(|e| matches!(e, MidiEvent::TempoFollowed { .. }))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        MidiEvent::ClockLocked {
            kind: ClockKind::BeatClock
        }
    )));
    let tempo = events
        .iter()
        .find_map(|e| match e {
            MidiEvent::TempoFollowed { tempo, .. } => Some(*tempo),
            _ => None,
        })
        .unwrap();
    assert!(
        !tempo.differs_from(Bpm::of(90.0), Bpm::of(0.5)),
        "{tempo:?} for ticks at 90 bpm"
    );
    // The ticks end; a dropout's worth of blocks later the follower unlocks.
    let blocks_in_dropout = (MidiClockDecoder::DROPOUT.get() * RATE / BLOCK).ceil() as usize;
    let mut events = Vec::new();
    for _ in 0..(2 * blocks_in_dropout + 200) {
        events.extend(pump(&mut s));
    }
    assert!(
        events.iter().any(|e| matches!(
            e,
            MidiEvent::ClockUnlocked {
                kind: ClockKind::BeatClock
            }
        )),
        "{events:?}"
    );
}

/// **A Full Message locates**: `00:00:02:00` is 2 s, which is beat 4 at the
/// project's 120 bpm; the transport is stopped and stays so.
#[test]
fn an_mtc_full_message_locates() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::Mtc);
    for ump in Sysex7Packets::from_payload(G, &[0x7F, 0x7F, 0x01, 0x01, 1 << 5, 0, 2, 0])
        .expect("a 7-bit payload")
    {
        send(&fake, ump, Instant::now());
    }
    for _ in 0..40 {
        pump(&mut s);
        if (s.playhead().beat().get() - 4.0).abs() < 1e-6 {
            assert!(!s.playhead().playing());
            return;
        }
    }
    panic!("beat {:?}, not 4", s.playhead().beat());
}

/// **Quarter Frames lock and drive the playhead**: three consistent cycles at
/// 25 fps lock the follower and start the transport near the position they
/// spell (`00:00:10:00` plus the cycles' own 2 s ... 10 s is beat 20 at 120 bpm).
#[test]
fn mtc_quarter_frames_lock_and_play_from_their_position() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::Mtc);
    let start = Instant::now();
    for c in 0..4u8 {
        send_cycle(
            &fake,
            10,
            2 * c,
            start + Duration::from_millis(80 * u64::from(c)),
        );
    }
    let events = until(&mut s, 400, |e| {
        e.iter().any(|e| matches!(e, MidiEvent::ClockLocked { .. }))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        MidiEvent::ClockLocked {
            kind: ClockKind::Mtc
        }
    )));
    until_rolling(&mut s, true, 50);
    let beat = s.playhead().beat().get();
    assert!((beat - 20.0).abs() < 2.0, "near 10 s = beat 20, at {beat}");
}

/// **A Beat Clock follower is the tempo source; MTC is not**: while it follows,
/// `follow_tempo` is refused, and an MTC follow refuses it. A tempo set lands
/// in the base either way.
#[test]
fn a_beat_clock_follower_is_the_tempo_source_and_mtc_is_not() {
    let (mut s, _fake) = rig();
    follow(&mut s, ClockKind::Mtc);
    assert!(crate::tempo::set_tempo(&mut s, Bpm::of(100.0)).is_ok());
    let node = s.input();
    s.midi()
        .follow_tempo(FollowTempo::new(node, G))
        .expect("MTC takes no tempo");
    s.midi().unfollow_tempo().unwrap();

    follow(&mut s, ClockKind::BeatClock);
    assert!(crate::tempo::set_tempo(&mut s, Bpm::of(100.0)).is_ok());
    let taken = s.midi().follow_tempo(FollowTempo::new(node, G));
    assert!(matches!(taken, Err(MidiError::TempoSourceTaken)));

    s.midi().unfollow_clock().expect("was following");
    assert!(matches!(
        s.midi().unfollow_clock(),
        Err(MidiError::NotFollowingClock)
    ));
    let events = s.update();
    assert!(events.iter().any(|e| matches!(
        e,
        SessionEvent::Midi(MidiEvent::Unfollowed {
            follower: FollowKind::Clock(_),
            cause: UnfollowCause::Requested
        })
    )));
    assert!(crate::tempo::set_tempo(&mut s, Bpm::of(100.0)).is_ok());
}

/// **A command the transport refuses is counted, and reported**: with the
/// transport's list of timed commands full when a followed Start is placed, the
/// update says how many followed commands were refused (a Start is one command,
/// a locate that then plays).
#[test]
fn a_clock_command_the_transport_refuses_is_counted() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    send(&fake, system(System::Start), Instant::now());
    let mut refused = Losses::NONE;
    for _ in 0..50 {
        blocks(&mut s, 1);
        // The list is full again before the update that places what the tap held.
        while s.schedule(At::NextBlock, MotionCommand::stop()).is_ok() {}
        for event in s.update() {
            if let SessionEvent::Midi(MidiEvent::ClockCommandsRefused(n)) = event {
                refused += n;
            }
        }
        if refused != Losses::NONE {
            break;
        }
    }
    assert_eq!(
        refused,
        Losses::refused(1),
        "the Start, placed as one locate-and-play"
    );
}

/// **The beat error reads only where one can be read**: none before a clock is
/// followed, none for a Beat Clock follower that is not locked and rolling, and
/// none for MTC, which has no tempo to trim.
#[test]
fn the_clock_error_is_none_until_a_locked_rolling_beat_clock_gives_one() {
    let (mut s, _fake) = rig();
    assert_eq!(s.midi().clock_error(), None);
    follow(&mut s, ClockKind::BeatClock);
    for _ in 0..8 {
        pump(&mut s);
    }
    assert_eq!(s.midi().clock_error(), None);
    follow(&mut s, ClockKind::Mtc);
    for _ in 0..8 {
        pump(&mut s);
    }
    assert_eq!(s.midi().clock_error(), None);
}

/// **A locked, rolling Beat Clock follower reads an error**: a Start and 120
/// Timing Clocks at 120 bpm, each at `base + k * period` from one captured
/// instant, roll the transport, and once the follower has locked and the
/// transport has taken the Start, `clock_error` is a reading under `SLIP`.
#[test]
fn a_locked_rolling_beat_clock_reads_an_error_under_slip() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    for _ in 0..8 {
        pump(&mut s);
    }
    let base = Instant::now();
    let period = Duration::from_secs_f64(60.0 / (120.0 * 24.0));
    send(&fake, system(System::Start), base);
    send_ticks(&fake, base, period, 120);
    let mut error = None;
    for _ in 0..1500 {
        pump(&mut s);
        error = s.midi().clock_error();
        if error.is_some() {
            break;
        }
    }
    let error = error.expect("a locked, rolling follower reads an error");
    let ClockOffset::Beat(error) = error else {
        panic!("a Beat Clock follower reads beats: {error:?}");
    };
    assert!(error.get().abs() < BeatClockFollower::SLIP.get());
}

/// **MTC running backward is reported and stops the transport.** Four forward
/// cycles lock and roll it (as above); Quarter Frames then arrive in descending
/// piece order (`7` down to `0`, M1 MTC, Quarter Frame Message Implementation).
/// The transport has no negative rate, so the session reports
/// [`MidiEvent::ClockReversed`] once and the transport stops.
#[test]
fn mtc_running_backward_is_reported_and_stops_the_transport() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::Mtc);
    let start = Instant::now();
    for c in 0..4u8 {
        send_cycle(
            &fake,
            10,
            2 * c,
            start + Duration::from_millis(80 * u64::from(c)),
        );
    }
    until_rolling(&mut s, true, 400);
    // Descending from frame 8 (`00:00:10:08`), 40 ms a quarter-frame-pair on.
    let back = start + Duration::from_millis(400);
    for cycle in 0..2u64 {
        let nibbles = [8u8 - 2 * cycle as u8, 0, 10, 0, 0, 0, 0, 1 << 1];
        for (i, piece) in (0..8u8).rev().enumerate() {
            let at = back + Duration::from_millis(80 * cycle + 10 * i as u64);
            send(&fake, quarter(piece, nibbles[piece as usize]), at);
        }
    }
    let events = until(&mut s, 400, |e| {
        e.iter()
            .any(|e| matches!(e, MidiEvent::ClockReversed { .. }))
    });
    let reversed = events
        .iter()
        .filter(|e| matches!(e, MidiEvent::ClockReversed { .. }))
        .count();
    assert_eq!(reversed, 1, "{events:?}");
    until_rolling(&mut s, false, 100);
}

/// The frames of every Timing Clock the sync node sent, and of every other
/// System message, drained from `tap` in order.
fn drain_sync(
    tap: &mut tutti_graph::EventTapReader,
    ticks: &mut Vec<u64>,
    others: &mut Vec<System>,
) {
    let mut chunk = [tutti_graph::TapEvent {
        frame: tutti_units::Frame::ZERO,
        ump: Ump([0; 4]),
    }; 256];
    loop {
        let n = tap.pop_into(&mut chunk);
        for e in &chunk[..n] {
            match e.ump.decode() {
                Ok(Message::System(_, System::TimingClock)) => ticks.push(e.frame.get()),
                Ok(Message::System(_, other)) => others.push(other),
                _ => {}
            }
        }
        if n < chunk.len() {
            break;
        }
    }
}

/// **A followed tempo reaches the output ticks on the played map.** The master
/// plays at the base 120 bpm (a tick every 1/48 s, 1 000 frames at 48 kHz)
/// while a Beat Clock at 150 bpm is followed. The step is placed at the beat
/// `TempoFollowed` reports; a tick is due every `60 / (24 T)` s = `120 000 / T`
/// frames after it, `T` the tempo reported, and every 1 000 before it. The step
/// is no locate: the one Start of the play edge is the only transport message
/// the output carries.
#[test]
fn a_followed_tempo_is_the_one_the_master_sends() {
    let (mut s, fake) = rig();
    follow(&mut s, ClockKind::BeatClock);
    let sync = s.midi_nodes().expect("the engine's MIDI nodes").sync;
    s.midi_nodes()
        .expect("the engine's MIDI nodes")
        .sync_controls
        .messages()
        .store(tutti_midi_runtime::SyncMessages {
            clock: true,
            ..tutti_midi_runtime::SyncMessages::OFF
        });
    let mut tap = s
        .graph()
        .taps()
        .open_event(
            tutti_session::EventOutputPort::new(sync, 0),
            tutti_graph::EventTapOptions::new(tutti_graph::EventCapacity::of(8_192))
                .align(tutti_graph::TapAlign::Raw),
        )
        .expect("the sync node is in the graph");
    let _ = s.update();
    s.play().expect("room");
    let (mut ticks, mut others) = (Vec::new(), Vec::new());
    for _ in 0..8 {
        pump(&mut s);
    }
    send_ticks(
        &fake,
        Instant::now(),
        Duration::from_secs_f64(60.0 / (150.0 * 24.0)),
        96,
    );
    let mut followed = None;
    for _ in 0..600 {
        for e in pump(&mut s) {
            if let MidiEvent::TempoFollowed { tempo, beat } = e {
                followed.get_or_insert((tempo, beat));
            }
        }
        drain_sync(&mut tap, &mut ticks, &mut others);
        if followed.is_some() && ticks.len() > 24 * 12 {
            break;
        }
    }
    let (tempo, beat) = followed.expect("the clock was followed");
    assert_eq!(tap.take_lost(), 0, "the tap held every event");
    assert_eq!(others, [System::Start], "a step is no locate");

    let after = 120_000.0 / tempo.get();
    let first = (beat.get() * 24.0).ceil() as usize;
    assert!(
        first > 2 && first + 24 < ticks.len(),
        "{first} of {}",
        ticks.len()
    );
    for k in 0..ticks.len() - 1 {
        let gap = (ticks[k + 1] - ticks[k]) as f64;
        if (k + 1) as f64 / 24.0 < beat.get() {
            assert_eq!(gap, 1_000.0, "tick {k} is before the step at beat {beat:?}");
        } else if k >= first {
            assert!(
                (gap - after).abs() <= 1.0,
                "tick {k}: {gap} frames, {after} at {tempo:?}"
            );
        }
    }
}

/// Everything the sync node sends, drained from `tap` with the frame it was
/// sent on.
fn drain_all(tap: &mut tutti_graph::EventTapReader) -> Vec<(Ump, u64)> {
    let mut chunk = [tutti_graph::TapEvent {
        frame: tutti_units::Frame::ZERO,
        ump: Ump([0; 4]),
    }; 256];
    let mut all = Vec::new();
    loop {
        let n = tap.pop_into(&mut chunk);
        all.extend(chunk[..n].iter().map(|e| (e.ump, e.frame.get())));
        if n < chunk.len() {
            return all;
        }
    }
}

/// A session whose clock output (`messages`) is wired back to the input it
/// follows as a `kind` of clock: the follower ends with `UnfollowCause::Loop`,
/// the tempo in force is the base's, and the echo does not locate the
/// transport (an unguarded echo makes a locate each, forever, and trims the
/// tempo down by the wire's lag each beat). The wire sends what a block sent
/// as the next block starts, with a latency of 5 ms.
fn a_wired_back_clock_ends_the_follower(
    kind: ClockKind,
    messages: tutti_midi_runtime::SyncMessages,
) {
    let (mut s, fake) = rig();
    follow(&mut s, kind);
    let nodes = s.midi_nodes().expect("the engine's MIDI nodes");
    nodes.sync_controls.messages().store(messages);
    let sync = nodes.sync;
    let mut wire = s
        .graph()
        .taps()
        .open_event(
            tutti_session::EventOutputPort::new(sync, 0),
            tutti_graph::EventTapOptions::new(tutti_graph::EventCapacity::of(8_192))
                .align(tutti_graph::TapAlign::Raw),
        )
        .expect("the sync node is in the graph");
    let _ = s.update();
    s.play().expect("room");
    let mut events = Vec::new();
    // An event sent on frame `f` arrives on frame `f` plus 5 ms, as an instant
    // that places it there from where the playhead is now.
    let latency = 0.005 * RATE;
    let mut locates = 0;
    for _ in 0..400 {
        events.extend(pump(&mut s));
        let (now, here) = (Instant::now(), s.playhead().frame().get() as f64);
        for (ump, frame) in drain_all(&mut wire) {
            if matches!(
                ump.decode(),
                Ok(Message::System(
                    _,
                    System::Start | System::Continue | System::SongPosition(_)
                ))
            ) {
                locates += 1;
            }
            let ahead = (frame as f64 + latency - here) / RATE;
            let at = if ahead >= 0.0 {
                now + Duration::from_secs_f64(ahead)
            } else {
                now.checked_sub(Duration::from_secs_f64(-ahead))
                    .expect("an instant a block back")
            };
            send(&fake, ump, at);
        }
        if events
            .iter()
            .any(|e| matches!(e, MidiEvent::Unfollowed { .. }))
        {
            break;
        }
    }
    assert!(
        events.iter().any(|e| matches!(
            e,
            MidiEvent::Unfollowed {
                follower: FollowKind::Clock(k),
                cause: UnfollowCause::Loop
            } if *k == kind
        )),
        "the loop was not found after {locates} Starts, Continues and Song Positions \
         sent (a master that is not echoed sends one Start): {events:?}"
    );
    assert!(
        locates <= 2,
        "the echo located the transport {locates} times"
    );
    assert_eq!(s.playhead().tempo(), Bpm::of(120.0), "the base tempo");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            MidiEvent::TempoFollowed { .. } | MidiEvent::ClockSlipped { .. }
        )),
        "the echo moved the tempo or the position: {events:?}"
    );
}

/// **Beat Clock output wired back to the followed Beat Clock input ends the
/// follower.** The Start the session sends comes back.
#[test]
fn a_beat_clock_output_wired_back_to_the_followed_input_ends_the_follower() {
    a_wired_back_clock_ends_the_follower(
        ClockKind::BeatClock,
        tutti_midi_runtime::SyncMessages {
            clock: true,
            ..tutti_midi_runtime::SyncMessages::OFF
        },
    );
}

/// **MTC output wired back to the followed MTC input ends the follower.** The
/// Full Message the session sends when it starts comes back.
#[test]
fn an_mtc_output_wired_back_to_the_followed_input_ends_the_follower() {
    a_wired_back_clock_ends_the_follower(
        ClockKind::Mtc,
        tutti_midi_runtime::SyncMessages {
            mtc: true,
            ..tutti_midi_runtime::SyncMessages::OFF
        },
    );
}
