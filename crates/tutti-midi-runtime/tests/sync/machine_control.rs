//! `MachineControlFollower` and `MachineControlSender`: the commands that
//! control a transport, and the commands a transport's motion makes.
//!
//! The oracles are RP-013's: the device ID addressing of p.5, the groups of
//! p.39, the time code of pp.8 and 10 (a drop-frame minute skips two labels)
//! and the commands of pp.20 to 28.

use tutti_midi_protocol::{
    MmcCommands, MmcSegmentCount, MmcSegmentError, Recipient, SysexDeviceId,
};
use tutti_midi_runtime::{
    MachineControlEvent, MachineControlFollower, MachineControlSender, MtcStamp, NoStamp,
    NoTimeCode, SegmentFault,
};
use tutti_music::{SmpteFrameRate, SmpteTimecode, TimecodeHours, TimecodeMinutes, TimecodeSeconds};
use tutti_ump::{MidiGroup, Sysex7Packets, Sysex7Payload};
use tutti_units::{Frame, SampleRate, Seconds};

const OURS: SysexDeviceId = SysexDeviceId::of(5);

fn feed(
    follower: &mut MachineControlFollower,
    device: u8,
    commands: &[u8],
) -> Vec<MachineControlEvent> {
    let mut payload = vec![0x7F, device, 0x06];
    payload.extend_from_slice(commands);
    let mut heard = Vec::new();
    for ump in Sysex7Packets::from_payload(
        MidiGroup::FIRST,
        Sysex7Payload::try_from(&payload[..]).expect("a 7-bit payload"),
    ) {
        follower.step(ump, &mut |e| heard.push(e));
    }
    heard
}

fn seconds(event: &MachineControlEvent) -> f64 {
    match event {
        MachineControlEvent::Locate(s) => s.get(),
        other => panic!("{other:?}"),
    }
}

/// **Addressing (RP-013 p.5)**: own ID and all-call are heard, another ID is not.
#[test]
fn own_id_and_all_call_are_heard_and_another_is_not() {
    let mut f = MachineControlFollower::new(OURS);
    assert_eq!(feed(&mut f, 5, &[0x02]), [MachineControlEvent::Play]);
    assert_eq!(feed(&mut f, 0x7F, &[0x01]), [MachineControlEvent::Stop]);
    assert!(feed(&mut f, 6, &[0x02]).is_empty());
}

/// **Groups (RP-013 p.39)**: ASSIGN joins only a listed device, DIS-ASSIGN of one
/// group leaves the others, MMC RESET (p.25) leaves all.
#[test]
fn groups_are_joined_left_and_reset() {
    let mut f = MachineControlFollower::new(OURS);
    feed(&mut f, 0x7F, &[0x52, 0x03, 0x00, 0x21, 0x06]);
    assert!(!f.in_group(SysexDeviceId::of(0x21)), "not in the list");
    feed(&mut f, 0x7F, &[0x52, 0x03, 0x00, 0x21, 0x05]);
    feed(&mut f, 0x7F, &[0x52, 0x03, 0x00, 0x22, 0x05]);
    assert!(f.in_group(SysexDeviceId::of(0x21)) && f.in_group(SysexDeviceId::of(0x22)));
    feed(&mut f, 0x7F, &[0x52, 0x03, 0x01, 0x21, 0x05]);
    assert!(!f.in_group(SysexDeviceId::of(0x21)) && f.in_group(SysexDeviceId::of(0x22)));
    assert_eq!(feed(&mut f, 0x22, &[0x02]), [MachineControlEvent::Play]);
    feed(&mut f, 0x7F, &[0x0D]);
    assert!(!f.in_group(SysexDeviceId::of(0x22)));
}

/// **A time code is read from 00:00:00:00 (RP-013 pp.8 and 10)**:
/// `01:02:08:20` at 30 frames is (3600 + 120 + 8) x 30 + 20 frames; drop-frame
/// `00:01:00:02` is frame 1800.
#[test]
fn a_locate_time_is_counted_in_frames() {
    let mut f = MachineControlFollower::new(OURS);
    let heard = feed(&mut f, 5, &[0x44, 0x06, 0x01, 0x61, 0x02, 0x08, 0x14, 0x00]);
    assert!((seconds(&heard[0]) - 111_860.0 / 30.0).abs() < 1e-3);
    let heard = feed(&mut f, 5, &[0x44, 0x06, 0x01, 0x40, 0x01, 0x00, 0x02, 0x00]);
    assert!((seconds(&heard[0]) - 1800.0 * 1001.0 / 30000.0).abs() < 1e-3);
}

/// **MOVE between registers copies the time (RP-013 p.32)**; an empty register
/// cannot be located to (the spec's "blank time code").
#[test]
fn a_register_holds_what_was_written_or_moved() {
    let mut f = MachineControlFollower::new(OURS);
    assert!(matches!(
        feed(&mut f, 5, &[0x44, 0x02, 0x00, 0x09])[..],
        [MachineControlEvent::Ignored(_)]
    ));
    feed(&mut f, 5, &[0x40, 0x06, 0x08, 0x60, 0x00, 0x03, 0x00, 0x00]);
    feed(&mut f, 5, &[0x4C, 0x02, 0x09, 0x08]);
    let heard = feed(&mut f, 5, &[0x44, 0x02, 0x00, 0x09]);
    assert!((seconds(&heard[0]) - 3.0).abs() < 1e-6);
}

/// **A speed other than play speed is not play**: VARIABLE PLAY at 1x plays; at
/// 2x it is ignored and said so.
#[test]
fn only_play_speed_is_play() {
    let mut f = MachineControlFollower::new(OURS);
    assert_eq!(
        feed(&mut f, 5, &[0x45, 0x03, 0x01, 0x00, 0x00]),
        [MachineControlEvent::Play]
    );
    assert!(matches!(
        feed(&mut f, 5, &[0x45, 0x03, 0x02, 0x00, 0x00])[..],
        [MachineControlEvent::Ignored(_)]
    ));
}

/// The message `53 <count> <id> bytes` of one COMMAND SEGMENT.
fn segment(id: u8, bytes: &[u8]) -> Vec<u8> {
    let mut message = vec![0x53, u8::try_from(bytes.len() + 1).unwrap(), id];
    message.extend_from_slice(bytes);
    message
}

/// **Segments are executed as if they arrived in one sysex (RP-013 p.40)**: the
/// LOCATE of the spec's example (`44 06 01 61 02 08 14 00`) cut across two
/// segments (`41` first with one to come, then `00`) locates once, to
/// `01:02:08:20` at 30 frames, on the last.
#[test]
fn a_segmented_locate_acts_when_its_last_segment_arrives() {
    let mut f = MachineControlFollower::new(OURS);
    assert!(feed(&mut f, 5, &segment(0x41, &[0x44, 0x06, 0x01, 0x61])).is_empty());
    let heard = feed(&mut f, 5, &segment(0x00, &[0x02, 0x08, 0x14, 0x00]));
    assert_eq!(heard.len(), 1);
    assert!((seconds(&heard[0]) - 111_860.0 / 30.0).abs() < 1e-3);
}

/// **A missing or out-of-order segment is a Segmentation Error and cancels the
/// string (RP-013 p.40 c and d)**: a later segment with no first, a segment
/// that skips one, and a first inside a string.
#[test]
fn a_segment_that_does_not_belong_is_reported_and_cancels() {
    let mut f = MachineControlFollower::new(OURS);
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x02])),
        [MachineControlEvent::Segmentation(SegmentFault::String(
            MmcSegmentError::MissingFirst
        ))]
    );
    feed(&mut f, 5, &segment(0x42, &[0x02]));
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x02])),
        [MachineControlEvent::Segmentation(SegmentFault::String(
            MmcSegmentError::OutOfOrder {
                expected: MmcSegmentCount::of(1),
                got: MmcSegmentCount::of(0)
            }
        ))]
    );
    // A first inside a string is reported, and then starts its own string,
    // which here is whole (a STOP) at once.
    feed(&mut f, 5, &segment(0x41, &[0x02]));
    assert_eq!(
        feed(&mut f, 5, &segment(0x40, &[0x01])),
        [
            MachineControlEvent::Segmentation(SegmentFault::String(
                MmcSegmentError::FirstInsideString
            )),
            MachineControlEvent::Stop
        ]
    );
    // A command ahead of the segment: it is not "first" (p.40 a).
    let mut both = vec![0x02];
    both.extend(segment(0x40, &[0x02]));
    assert_eq!(
        feed(&mut f, 5, &both),
        [MachineControlEvent::Segmentation(SegmentFault::NotFirst)]
    );
    // A command after it: its count is not the bytes remaining (p.40 b).
    let mut more = segment(0x40, &[0x02]);
    more.push(0x02);
    assert_eq!(
        feed(&mut f, 5, &more),
        [MachineControlEvent::Segmentation(
            SegmentFault::CountMismatch
        )]
    );
}

/// **A COMMAND SEGMENT inside a reassembled string is a Segmentation Error, not
/// an ignored command (RP-013 p.40)**: the commands around it still run.
#[test]
fn a_segment_inside_a_segmented_string_is_reported() {
    let mut f = MachineControlFollower::new(OURS);
    let mut string = vec![0x02];
    string.extend(segment(0x40, &[0x01]));
    assert_eq!(
        feed(&mut f, 5, &segment(0x40, &string)),
        [
            MachineControlEvent::Play,
            MachineControlEvent::Segmentation(SegmentFault::Nested)
        ]
    );
}

/// **A segment whose count passes the end of its message is a Segmentation
/// Error that cancels the string (RP-013 p.40 b)**: first (two to come), then a
/// segment 2 cut short, then segment 3, which has no string to join, so
/// `CountMismatch` and then `MissingFirst`, not `OutOfOrder`.
#[test]
fn a_truncated_segment_cancels_the_string() {
    let mut f = MachineControlFollower::new(OURS);
    assert!(feed(&mut f, 5, &segment(0x42, &[0x02])).is_empty());
    assert_eq!(
        feed(&mut f, 5, &[0x53, 0x09, 0x01, 0x02]),
        [MachineControlEvent::Segmentation(
            SegmentFault::CountMismatch
        )]
    );
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x02])),
        [MachineControlEvent::Segmentation(SegmentFault::String(
            MmcSegmentError::MissingFirst
        ))]
    );
}

/// **A message that is not a segment cancels the string, but WAIT and RESUME
/// do not (RP-013 p.40)**; the cancelled string never acts.
#[test]
fn a_plain_message_cancels_a_string_and_wait_does_not() {
    let mut f = MachineControlFollower::new(OURS);
    feed(&mut f, 5, &segment(0x41, &[0x02]));
    assert!(feed(&mut f, 5, &[0x7C]).is_empty(), "WAIT");
    assert!(feed(&mut f, 5, &[0x7F]).is_empty(), "RESUME");
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x01])),
        [MachineControlEvent::Play, MachineControlEvent::Stop],
        "the string is whole after them"
    );
    feed(&mut f, 5, &segment(0x41, &[0x02]));
    assert_eq!(feed(&mut f, 5, &[0x01]), [MachineControlEvent::Stop]);
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x01])),
        [MachineControlEvent::Segmentation(SegmentFault::String(
            MmcSegmentError::MissingFirst
        ))]
    );
}

/// **A string that ends inside a command is refused when it completes.**
#[test]
fn a_segmented_string_that_is_not_whole_commands_is_refused() {
    let mut f = MachineControlFollower::new(OURS);
    feed(&mut f, 5, &segment(0x41, &[0x44, 0x06]));
    assert_eq!(
        feed(&mut f, 5, &segment(0x00, &[0x01])),
        [MachineControlEvent::Segmentation(SegmentFault::String(
            MmcSegmentError::Malformed
        ))]
    );
}

/// **The motion and record commands are read and not applied**: each is
/// `Ignored` with the command it was, FAST FORWARD (`04`), REWIND (`05`),
/// RECORD STROBE (`06`), RECORD EXIT (`07`), RECORD PAUSE (`08`), EJECT (`0A`),
/// CHASE (`0B`), COMMAND ERROR RESET (`0C`), SEARCH, SHUTTLE and STEP (RP-013
/// pp.15 and 20 to 43).
#[test]
fn the_commands_a_one_speed_transport_cannot_do_are_ignored_by_name() {
    let mut f = MachineControlFollower::new(OURS);
    for code in [0x04, 0x05, 0x06, 0x07, 0x08, 0x0A, 0x0B, 0x0C] {
        let heard = feed(&mut f, 5, &[code]);
        assert!(
            matches!(heard[..], [MachineControlEvent::Ignored(_)]),
            "{code:02X}: {heard:?}"
        );
    }
    // SEARCH, SHUTTLE at play speed forward, STEP forward by 3.
    for data in [
        &[0x46, 0x03, 0x01, 0x00, 0x00][..],
        &[0x47, 0x03, 0x01, 0x00, 0x00],
        &[0x48, 0x01, 0x03],
    ] {
        let heard = feed(&mut f, 5, data);
        assert!(
            matches!(heard[..], [MachineControlEvent::Ignored(_)]),
            "{data:02X?}: {heard:?}"
        );
    }
    // PAUSE stops (RP-013 p.15: it is "stop as soon as possible").
    assert_eq!(feed(&mut f, 5, &[0x09]), [MachineControlEvent::Stop]);
}

const RATE: SampleRate = SampleRate::SR_48K;

/// The stamp of `00:00:00:00` at `rate`.
fn origin(rate: SmpteFrameRate) -> Result<MtcStamp, NoStamp> {
    MtcStamp::try_from(Some(SmpteTimecode::origin(rate)))
}

fn look(
    sender: &mut MachineControlSender,
    stamp: Result<MtcStamp, NoStamp>,
    playing: bool,
    seconds: f64,
    frame: u64,
) -> Option<Vec<u8>> {
    let look = sender.observe(
        stamp,
        playing,
        Seconds::new(seconds),
        Frame::new(frame),
        RATE,
    );
    assert_eq!(
        look.refused, None,
        "every look in these tests names a time code"
    );
    look.payload.map(|payload| payload.to_vec())
}

/// **The sender's commands are the changes**: nothing at the first look; PLAY at
/// a start; nothing while rolling on at the pace of the frames; STOP at a stop.
#[test]
fn the_sender_sends_changes_and_nothing_else() {
    let mut s = MachineControlSender::new(Recipient::AllCall);
    let stamp = origin(SmpteFrameRate::Fps30);
    assert_eq!(look(&mut s, stamp, false, 0.0, 0), None);
    assert_eq!(look(&mut s, stamp, false, 0.0, 480), None);
    assert_eq!(
        look(&mut s, stamp, true, 0.0, 960),
        Some(vec![0x7F, 0x7F, 0x06, 0x02])
    );
    // A second of frames later, a second further: rolling on.
    assert_eq!(look(&mut s, stamp, true, 1.0, 960 + 48_000), None);
    assert_eq!(
        look(&mut s, stamp, false, 1.5, 960 + 72_000),
        Some(vec![0x7F, 0x7F, 0x06, 0x01])
    );
}

/// **A position that is not where motion left it is a locate (RP-013 p.28)**:
/// stated as the time code of the position at the sender's rate with
/// subframes, with DEFERRED PLAY when rolling.
#[test]
fn a_jump_is_a_locate_with_the_positions_time_code() {
    let mut s = MachineControlSender::new(Recipient::Device(SysexDeviceId::of(2)));
    let stamp = origin(SmpteFrameRate::Fps25);
    look(&mut s, stamp, false, 0.0, 0);
    // 1.5 s is frame 37.5 at 25 frames: 00:00:01:12 and 50 hundredths; a stopped
    // transport is not deferred.
    assert_eq!(
        look(&mut s, stamp, false, 1.5, 480),
        Some(vec![
            0x7F, 0x02, 0x06, 0x44, 0x06, 0x01, 0x20, 0x00, 0x01, 0x0C, 0x32
        ])
    );
    look(&mut s, stamp, true, 1.5, 960);
    // Rolling, it jumps back.
    assert_eq!(
        look(&mut s, stamp, true, 0.0, 1440),
        Some(vec![
            0x7F, 0x02, 0x06, 0x44, 0x06, 0x01, 0x20, 0x00, 0x00, 0x00, 0x00, 0x03
        ])
    );
}

/// **Drop-frame labels (RP-013 p.10)**: 60.07 s at 30 drop is frame 1800 and a
/// third, `00:01:00:02`.
#[test]
fn a_drop_frame_locate_skips_the_dropped_labels() {
    let mut s = MachineControlSender::new(Recipient::AllCall);
    let stamp = origin(SmpteFrameRate::Fps2997Df);
    look(&mut s, stamp, false, 0.0, 0);
    let sent = look(&mut s, stamp, false, 60.07, 480).expect("a locate");
    assert_eq!(&sent[3..9], [0x44, 0x06, 0x01, 0x40, 0x01, 0x00]);
    assert_eq!(sent[9], 0x02, "frame 2 of the minute");
}

/// **A stop that also moved sends STOP alone.**
#[test]
fn a_stop_that_moved_is_only_a_stop() {
    let mut s = MachineControlSender::new(Recipient::AllCall);
    let stamp = origin(SmpteFrameRate::Fps30);
    look(&mut s, stamp, true, 5.0, 0);
    assert_eq!(
        look(&mut s, stamp, false, 0.0, 480),
        Some(vec![0x7F, 0x7F, 0x06, 0x01])
    );
}

/// **A Locate states the project timecode plus the position, in whole frames,
/// inside the day (SMPTE ST 12-1)**: at offset `01:00:00:01` and 25 fps, 1.5 s
/// (frame 37.5) is `01:00:01:13` and 50 hundredths; 1 s before zero at offset
/// `01:00:00:00` is `00:59:59:00`; 1 s before zero at offset 0 and a day and a
/// second past zero are refused as `Position`, not wrapped.
#[test]
fn a_locate_is_the_offset_plus_the_position_inside_the_day() {
    let at = |h, m, sec, f| {
        SmpteTimecode::new(
            TimecodeHours::of(h),
            TimecodeMinutes::of(m),
            TimecodeSeconds::of(sec),
            f,
            SmpteFrameRate::Fps25,
        )
    };
    let locate = |offset: Option<SmpteTimecode>, seconds: f64| {
        let mut s = MachineControlSender::new(Recipient::AllCall);
        let stamp = MtcStamp::try_from(offset);
        look(&mut s, stamp, false, 0.0, 0);
        look(&mut s, stamp, false, seconds, 480).expect("a locate")[6..].to_vec()
    };
    // Hours byte 0x20: the 25 fps code over the hours.
    assert_eq!(
        locate(at(1, 0, 0, 1), 1.5),
        [0x21, 0x00, 0x01, 0x0D, 0x32],
        "01:00:01:13 and 50 hundredths"
    );
    assert_eq!(locate(at(1, 0, 0, 0), -1.0), [0x20, 59, 59, 0, 0]);
    for (offset, seconds) in [(at(0, 0, 0, 0), -1.0), (at(0, 0, 0, 0), 86_401.0)] {
        let mut s = MachineControlSender::new(Recipient::AllCall);
        let stamp = MtcStamp::try_from(offset);
        look(&mut s, stamp, false, 0.0, 0);
        let refused = s.observe(stamp, false, Seconds::new(seconds), Frame::new(480), RATE);
        assert_eq!(refused.payload, None, "{seconds}");
        assert_eq!(
            refused.refused,
            Some(NoTimeCode::Position(Seconds::new(seconds)))
        );
    }
}

/// **A Locate without a stamp is refused by name, and PLAY and STOP still go**:
/// no project timecode is `Stamp(Unset)`, a frame rate MTC has no code for
/// (50 fps) is `Stamp(NoMtcRate)`, and a transport time no frame count holds
/// is `Position` (a NaN position is never a move). The refused look is taken, so the next one compares against
/// it.
#[test]
fn a_locate_without_a_stamp_is_a_typed_refusal_and_play_and_stop_still_go() {
    let mut s = MachineControlSender::new(Recipient::AllCall);
    let stamp = MtcStamp::try_from(None);
    look(&mut s, stamp, false, 0.0, 0);
    let refused = s.observe(stamp, false, Seconds::new(5.0), Frame::new(480), RATE);
    assert_eq!(refused.refused, Some(NoTimeCode::Stamp(NoStamp::Unset)));
    assert_eq!(refused.payload, None);
    // Standing where it was left, the next look is no change.
    let standing = s.observe(stamp, false, Seconds::new(5.0), Frame::new(960), RATE);
    assert_eq!((standing.payload, standing.refused), (None, None));
    assert_eq!(
        look(&mut s, stamp, true, 5.0, 1440),
        Some(vec![0x7F, 0x7F, 0x06, 0x02]),
        "PLAY needs no stamp"
    );
    assert_eq!(
        look(&mut s, stamp, false, 5.0, 1920),
        Some(vec![0x7F, 0x7F, 0x06, 0x01]),
        "STOP needs no stamp"
    );

    let mut s = MachineControlSender::new(Recipient::AllCall);
    let stamp = origin(SmpteFrameRate::Fps50);
    look(&mut s, stamp, false, 0.0, 0);
    assert!(matches!(
        s.observe(stamp, false, Seconds::new(5.0), Frame::new(480), RATE).refused,
        Some(NoTimeCode::Stamp(NoStamp::NoMtcRate(refused))) if refused.0 == SmpteFrameRate::Fps50
    ));

    for seconds in [f64::INFINITY, f64::NEG_INFINITY, 1e300] {
        let mut s = MachineControlSender::new(Recipient::AllCall);
        let stamp = origin(SmpteFrameRate::Fps30);
        look(&mut s, stamp, false, 0.0, 0);
        let refused = s.observe(stamp, false, Seconds::new(seconds), Frame::new(480), RATE);
        assert_eq!(
            refused.refused,
            Some(NoTimeCode::Position(Seconds::new(seconds)))
        );
        assert_eq!(refused.payload, None);
    }
}

/// **A start whose Locate is refused still sends PLAY (RP-013 p.20)**: the
/// Locate carried the deferred PLAY, and PLAY needs no time code. With no
/// stamp, and with a stamp and a position no frame count holds, a stopped
/// transport at 0 s that is playing at 10 s sends PLAY and refuses the Locate
/// by name; a relocate while already rolling sends nothing and refuses.
#[test]
fn a_start_that_moved_sends_play_when_its_locate_is_refused() {
    let to = Recipient::AllCall;
    let play = MmcCommands::play().payload(to);
    let mut s = MachineControlSender::new(to);
    let stamp = MtcStamp::try_from(None);
    look(&mut s, stamp, false, 0.0, 0);
    let started = s.observe(stamp, true, Seconds::new(10.0), Frame::new(480), RATE);
    assert_eq!(started.payload, Some(play));
    assert!(matches!(
        started.refused,
        Some(NoTimeCode::Stamp(NoStamp::Unset))
    ));

    let mut s = MachineControlSender::new(to);
    let stamp = origin(SmpteFrameRate::Fps30);
    look(&mut s, stamp, false, 0.0, 0);
    let started = s.observe(stamp, true, Seconds::new(1e300), Frame::new(480), RATE);
    assert_eq!(started.payload, Some(play));
    assert_eq!(
        started.refused,
        Some(NoTimeCode::Position(Seconds::new(1e300)))
    );

    // Already rolling: a refused relocate has no PLAY to carry.
    let mut s = MachineControlSender::new(to);
    let stamp = MtcStamp::try_from(None);
    look(&mut s, stamp, true, 0.0, 0);
    let moved = s.observe(stamp, true, Seconds::new(10.0), Frame::new(480), RATE);
    assert_eq!(moved.payload, None);
    assert!(moved.refused.is_some());
}
