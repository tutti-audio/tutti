use super::*;
use crate::MtcRate;
use tutti_units::Seconds;

/// **The transport commands are their RP-013 codes**: STOP `01`, PLAY `02`.
#[test]
fn stop_and_play_are_their_command_codes() {
    assert_eq!(MmcCommands::stop().as_bytes(), [0x01]);
    assert_eq!(MmcCommands::play().as_bytes(), [0x02]);
}

/// **LOCATE (target) is `44 06 01` and a time code** (RP-013 p.28): 1:01:01
/// and 15 frames at 30 fps is `61 01 01 0F 00` (the rate code in the hours
/// byte, no subframes), and DEFERRED PLAY `03` follows when the device is to
/// play once it has got there.
#[test]
fn locate_is_the_target_time_code_and_then_deferred_play() {
    let rate = MtcRate::Fps30;
    let (whole, fraction) = rate
        .frame_rate()
        .frames_at(Seconds::new(3661.5))
        .split()
        .expect("a time of day");
    let target = MmcPosition::from_frames(whole, fraction, rate);
    let locate = [0x44, 0x06, 0x01, 0x61, 0x01, 0x01, 0x0F, 0x00];
    assert_eq!(MmcCommands::locate(target, false).as_bytes(), locate);
    let mut played = locate.to_vec();
    played.push(0x03);
    assert_eq!(MmcCommands::locate(target, true).as_bytes(), played);
}

/// **A message holds at most 48 data bytes of seven bits (RP-013 p.2)**: a byte
/// past the 48th is `TooLong`, a byte above 127 is `NotSevenBit`, and neither
/// changes the list.
#[test]
fn a_list_refuses_the_49th_byte_and_a_byte_above_127_by_name() {
    let mut list = MmcCommands::new();
    for _ in 0..MMC_MAX_DATA {
        list.push(&MmcCommand::Play).unwrap();
    }
    assert_eq!(list.push(&MmcCommand::Play), Err(MmcBytesRefused::TooLong));
    assert_eq!(list.as_bytes().len(), MMC_MAX_DATA);

    let mut bytes = MmcBytes::EMPTY;
    assert_eq!(
        bytes.extend(&[0x01, 0x80]),
        Err(MmcBytesRefused::NotSevenBit)
    );
    assert_eq!(bytes.len(), 0);
    assert_eq!(
        bytes.extend(&[0x7F; MMC_MAX_DATA + 1]),
        Err(MmcBytesRefused::TooLong)
    );
    assert_eq!(bytes.extend(&[0x7F; MMC_MAX_DATA]), Ok(()));
}

/// Every frame of a day is its own label at 25, 30 and 30000/1001 fps, and
/// a count a day later or earlier is the same label: the wrap is exact in
/// whole frames.
#[test]
fn from_frames_labels_every_frame_of_the_day_once() {
    use tutti_music::SmpteTimecode;
    use tutti_units::TimecodeFrames;
    for rate in [MtcRate::Fps25, MtcRate::Fps30, MtcRate::Fps2997Df] {
        let day = i64::try_from(rate.frame_rate().frames_per_day()).unwrap();
        let none = TimecodeFrames::ZERO;
        for whole in 0..day {
            let position = MmcPosition::from_frames(whole, none, rate);
            let label = position.label.time_code().timecode();
            assert_eq!(
                i64::try_from(label.frame_count()).unwrap(),
                whole,
                "{rate:?}"
            );
            assert_eq!(MmcPosition::from_frames(whole + day, none, rate), position);
            assert_eq!(MmcPosition::from_frames(whole - day, none, rate), position);
        }
        let last = MmcPosition::from_frames(-1, none, rate);
        assert_eq!(
            last.label.time_code().timecode(),
            SmpteTimecode::from_frame_count(
                rate.frame_rate().frames_per_day() - 1,
                rate.frame_rate()
            )
        );
    }
}
