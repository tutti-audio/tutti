use super::*;
use tutti_fixtures::{RangeContract, check_range_contract};

use SmpteFrameRate::*;

/// One row per rate: the exact frames-over-seconds ratio, the labels in a
/// second, whether labels drop, the labels in a day and the day's last label.
///
/// The ratios and label counts are VST3's frame rates (ivstprocesscontext.h)
/// and VST2's (aeffectx.h) figures: 24000/1001 for 23.976,
/// 25000/1001 for 24.976, 30000/1001 for 29.97 and 60000/1001 for 59.94. A
/// drop-frame day omits two labels in each of its 1296 minutes not divisible by
/// ten: 2 592 000 - 2592 = 2 589 408.
const RATES: [(SmpteFrameRate, (u64, u64), u64, bool, u64, &str); 11] = [
    (Fps24, (24, 1), 24, false, 24 * 86_400, "23:59:59:23"),
    (
        Fps2398,
        (24_000, 1001),
        24,
        false,
        24 * 86_400,
        "23:59:59:23",
    ),
    (Fps25, (25, 1), 25, false, 25 * 86_400, "23:59:59:24"),
    (
        Fps2498,
        (25_000, 1001),
        25,
        false,
        25 * 86_400,
        "23:59:59:24",
    ),
    (
        Fps2997Df,
        (30_000, 1001),
        30,
        true,
        2_589_408,
        "23:59:59:29",
    ),
    (
        Fps2997Ndf,
        (30_000, 1001),
        30,
        false,
        2_592_000,
        "23:59:59:29",
    ),
    (Fps30, (30, 1), 30, false, 30 * 86_400, "23:59:59:29"),
    (Fps30Df, (30, 1), 30, true, 2_589_408, "23:59:59:29"),
    (Fps50, (50, 1), 50, false, 50 * 86_400, "23:59:59:49"),
    (
        Fps5994,
        (60_000, 1001),
        60,
        false,
        60 * 86_400,
        "23:59:59:59",
    ),
    (Fps60, (60, 1), 60, false, 60 * 86_400, "23:59:59:59"),
];

fn timecode(h: u8, m: u8, s: u8, f: u8, rate: SmpteFrameRate) -> Option<SmpteTimecode> {
    SmpteTimecode::new(
        TimecodeHours::of(h),
        TimecodeMinutes::of(m),
        TimecodeSeconds::of(s),
        f,
        rate,
    )
}

/// **The rate table is the spec's**: each rate's ratio, label count and drop
/// rule, in `ALL`'s order, and a frame lasts the ratio inverted.
#[test]
fn each_rate_has_the_ratio_labels_and_drop_rule_of_its_spec_figure() {
    assert_eq!(RATES.map(|row| row.0), SmpteFrameRate::ALL);
    for (rate, ratio, labels, drop, per_day, _) in RATES {
        assert_eq!(rate.frames_per_day(), per_day, "{rate:?}");
        assert_eq!(
            SmpteTimecode::from_frame_count(per_day, rate),
            SmpteTimecode::origin(rate),
            "{rate:?}: a day's frames wrap to the origin"
        );
        assert_eq!(rate.ratio(), ratio, "{rate:?}");
        assert_eq!(rate.labels_per_second(), labels, "{rate:?}");
        assert_eq!(rate.is_drop_frame(), drop, "{rate:?}");
        assert_eq!(rate.frames_at(rate.frame_period()).round(), 1, "{rate:?}");
    }
    assert_eq!(Fps24.frame_period(), Seconds::new(1.0 / 24.0));
    assert_eq!(Fps2997Df.frame_period(), Seconds::new(1001.0 / 30_000.0));
    assert_eq!(Fps30Df.frame_period(), Seconds::new(1.0 / 30.0));
    assert_eq!(Fps5994.frame_period(), Seconds::new(1001.0 / 60_000.0));
}

/// 30 fps counts 30 frames a second, so 3661.5 s is `01:01:01:15`; 25 fps
/// counts 25, so the same time is frame 12.5 of the second, which rounds up to
/// `01:01:01:13`.
#[test]
fn a_time_is_the_label_of_the_nearest_frame() {
    let at = |s, rate| {
        SmpteTimecode::from_seconds(Seconds::new(s), rate)
            .expect("a time of day")
            .to_string()
    };
    assert_eq!(at(3661.5, Fps30), "01:01:01:15");
    assert_eq!(at(3661.5, Fps25), "01:01:01:13");
    assert_eq!(at(0.5 / 24.0 + 1e-9, Fps24), "00:00:00:01");
    assert_eq!(at(0.5 / 24.0 - 1e-9, Fps24), "00:00:00:00");
}

/// A time a float's width short of a frame boundary is that frame.
#[test]
fn a_time_just_short_of_a_frame_rounds_up_to_it() {
    let at = |s: f64| SmpteTimecode::from_seconds(Seconds::new(s), Fps30);
    assert_eq!(at(1.0 - 1e-12).unwrap().to_string(), "00:00:01:00");
}

/// A time no label names has none: before zero, NaN and infinite, and past the
/// last label of the day, each rate at its own edge. Non-drop 29.97 counts 30
/// labels a second at 30 000/1001 frames a second, so its labels last
/// 2 592 000 frames, to 86 486.4 s.
#[test]
fn a_time_is_none_before_zero_for_nan_and_past_the_last_label_of_the_day() {
    for (rate, _, _, _, frames_in_day, last) in RATES {
        let at = |s: f64| SmpteTimecode::from_seconds(Seconds::new(s), rate);
        let (num, den) = rate.ratio();
        let frame = |n: u64| n as f64 * den as f64 / num as f64;
        assert_eq!(at(-5.0), None, "{rate:?}");
        assert_eq!(at(-1e-12), None, "{rate:?}");
        assert_eq!(at(f64::NAN), None, "{rate:?}");
        assert_eq!(at(f64::INFINITY), None, "{rate:?}");
        assert!(at(0.0).is_some(), "{rate:?}");
        assert_eq!(
            at(frame(frames_in_day - 1)).unwrap().to_string(),
            last,
            "{rate:?}"
        );
        assert_eq!(at(frame(frames_in_day)), None, "{rate:?}");
        assert_eq!(at(frame(frames_in_day) + 1.0), None, "{rate:?}");
    }
    // Non-drop 29.97 still names 24 hours of wall clock: its label for 86 400 s.
    assert!(SmpteTimecode::from_seconds(Seconds::new(86_400.0), Fps2997Ndf).is_some());
    assert_eq!(
        SmpteTimecode::from_seconds(Seconds::new(86_486.4), Fps2997Ndf),
        None
    );
}

/// MIDI Time Code's hours count 0 to 23 and start again (M1 p.53): the
/// wrapping form carries a time past a day, and still refuses what is no time.
#[test]
fn a_wrapping_time_carries_hours_past_24_and_refuses_before_zero_and_nan() {
    let at = |s: f64| SmpteTimecode::from_seconds_wrapping(Seconds::new(s), Fps30);
    assert_eq!(at(86_400.0 + 1.0).unwrap().to_string(), "00:00:01:00");
    assert_eq!(at(86_400.0 - 1e-9).unwrap().to_string(), "00:00:00:00");
    assert_eq!(at(-1.0), None);
    assert_eq!(at(f64::NAN), None);
    assert_eq!(at(f64::INFINITY), None);
    // The wrapping form agrees with `from_seconds` on every time `from_seconds`
    // names, at the day's last label of non-drop 29.97 included.
    for s in [0.0, 3_661.5, 86_399.0, 86_400.0, 86_486.3] {
        assert_eq!(
            SmpteTimecode::from_seconds_wrapping(Seconds::new(s), Fps2997Ndf),
            SmpteTimecode::from_seconds(Seconds::new(s), Fps2997Ndf),
            "{s}"
        );
    }
    let past = SmpteTimecode::from_seconds_wrapping(Seconds::new(86_486.4), Fps2997Ndf);
    assert_eq!(past.unwrap().to_string(), "00:00:00:00");
}

/// SMPTE 12M: drop-frame labels skip `;00` and `;01` at a minute not divisible
/// by ten, 17 982 frames to ten minutes, at both drop rates; the labels are the
/// rule's, whatever the speed.
#[test]
fn drop_frame_labels_skip_00_and_01_except_every_tenth_minute() {
    for rate in [Fps2997Df, Fps30Df] {
        let at = |n| SmpteTimecode::from_frame_count(n, rate).to_string();
        assert_eq!(at(1799), "00:00:59:29", "{rate:?}");
        assert_eq!(at(1800), "00:01:00:02", "{rate:?}");
        assert_eq!(at(3597), "00:01:59:29", "{rate:?}");
        assert_eq!(at(3598), "00:02:00:02", "{rate:?}");
        assert_eq!(at(17_981), "00:09:59:29", "{rate:?}");
        // The tenth minute keeps frames 00 and 01.
        assert_eq!(at(17_982), "00:10:00:00", "{rate:?}");
        assert_eq!(at(17_983), "00:10:00:01", "{rate:?}");
        assert_eq!(at(17_982 * 6), "01:00:00:00", "{rate:?}");
    }
    // Non-drop labels count every frame, at every rate.
    for rate in SmpteFrameRate::ALL
        .into_iter()
        .filter(|r| !r.is_drop_frame())
    {
        let labels = rate.labels_per_second();
        let at = SmpteTimecode::from_frame_count(60 * labels, rate);
        assert_eq!(at.to_string(), "00:01:00:00", "{rate:?}");
    }
}

#[test]
fn invalid_drop_frame_labels_count_as_the_next_valid_one() {
    for rate in [Fps2997Df, Fps30Df] {
        let at = |m, s, f| timecode(0, m, s, f, rate).unwrap();
        assert_eq!(at(1, 0, 0).frame_count(), 1800);
        assert_eq!(at(1, 0, 1).frame_count(), 1800);
        assert_eq!(at(1, 0, 2).frame_count(), 1800);
        // The tenth minute has them; later seconds in a minute do too.
        assert_eq!(at(10, 0, 0).frame_count(), 17_982);
        assert_eq!(at(1, 1, 0).frame_count(), 1830 - 2);
    }
}

/// A frame count and its label are each other's inverse at every rate, and a
/// label reads as the seconds its frames last (SMPTE 12M: 17 982 drop-frame
/// frames at 30000/1001 are ten minutes to a frame's width).
#[test]
fn frame_count_inverts_from_frame_count_and_to_seconds_follows_it() {
    for rate in SmpteFrameRate::ALL {
        for n in [0, 1, 1799, 1800, 17_981, 17_982, 107_892, 2_000_000] {
            let tc = SmpteTimecode::from_frame_count(n, rate);
            assert_eq!(tc.frame_count(), n, "{rate:?} {n}");
        }
    }
    let tc = SmpteTimecode::from_frame_count(17_982, Fps2997Df);
    assert!(
        (tc.to_seconds().get() - 600.0).abs() < 0.001,
        "{}",
        tc.to_seconds().get()
    );
    assert!((timecode(1, 0, 0, 0, Fps30).unwrap().to_seconds().get() - 3600.0).abs() < 0.001);
}

/// A position survives its word at every rate and at the edges of each field
/// (the last label of the day, a drop-frame minute's `;02`), and a word no
/// position encodes reads as none: a rate past the table, an hour of 24, a
/// frame label at the rate's count.
#[test]
fn a_timecode_round_trips_its_bits_and_a_word_no_position_writes_reads_none() {
    for (rate, _, labels, _, per_day, _) in RATES {
        let last = u8::try_from(labels).unwrap() - 1;
        let edges = [
            SmpteTimecode::origin(rate),
            timecode(23, 59, 59, last, rate).unwrap(),
            timecode(0, 1, 0, 2, rate).unwrap(),
            SmpteTimecode::from_frame_count(per_day - 1, rate),
        ];
        for tc in edges {
            assert_eq!(
                SmpteTimecode::from_bits(tc.to_bits()),
                Some(tc),
                "{tc} {rate:?}"
            );
        }
    }
    let origin = SmpteTimecode::origin(Fps24).to_bits();
    let past_rates = u32::try_from(SmpteFrameRate::ALL.len()).unwrap() << 25;
    assert_eq!(SmpteTimecode::from_bits(origin | past_rates), None);
    assert_eq!(SmpteTimecode::from_bits(origin | 24), None, "hour 24");
    assert_eq!(
        SmpteTimecode::from_bits(origin | 60 << 5),
        None,
        "minute 60"
    );
    assert_eq!(
        SmpteTimecode::from_bits(origin | 24 << 17),
        None,
        "frame 24 at 24 fps"
    );
    assert_eq!(SmpteTimecode::from_bits(u32::MAX), None);
}

/// `new` refuses a frame label at or past the rate's count and accepts the last
/// in-range one; the other fields are in range by type.
#[test]
fn new_refuses_a_frame_label_out_of_range() {
    for (rate, _, labels, ..) in RATES {
        let last = u8::try_from(labels).unwrap() - 1;
        assert!(timecode(23, 59, 59, last, rate).is_some(), "{rate:?}");
        assert!(timecode(23, 59, 59, last + 1, rate).is_none(), "{rate:?}");
    }
}

/// The hours of a timecode are `0..=23`, so a clock's 24th hour is unwritable.
#[test]
fn timecode_hours_keep_the_range_contract() {
    check_range_contract(&RangeContract {
        new: TimecodeHours::new,
        get: TimecodeHours::get,
        of: Some(TimecodeHours::of),
        valid: &[0, 1, 22, 23],
        invalid: &[24, 31, 255],
    });
}

/// The minutes of a timecode are `0..=59`.
#[test]
fn timecode_minutes_keep_the_range_contract() {
    check_range_contract(&RangeContract {
        new: TimecodeMinutes::new,
        get: TimecodeMinutes::get,
        of: Some(TimecodeMinutes::of),
        valid: &[0, 1, 58, 59],
        invalid: &[60, 63, 255],
    });
}

/// The seconds of a timecode are `0..=59`.
#[test]
fn timecode_seconds_keep_the_range_contract() {
    check_range_contract(&RangeContract {
        new: TimecodeSeconds::new,
        get: TimecodeSeconds::get,
        of: Some(TimecodeSeconds::of),
        valid: &[0, 1, 58, 59],
        invalid: &[60, 63, 255],
    });
}

#[cfg(feature = "serde")]
mod persisted {
    use super::*;

    /// **A timecode reads back through the label ranges of its rate**: a frame
    /// label below the rate's count and an hour below 24 read back as written;
    /// a label at the count, or an hour of 24, is refused.
    #[test]
    fn a_timecode_reads_back_only_when_its_labels_are_in_range_for_its_rate() {
        for rate in SmpteFrameRate::ALL {
            let last = u8::try_from(rate.labels_per_second()).unwrap() - 1;
            let at = timecode(23, 59, 58, last, rate).unwrap();
            let json = serde_json::to_value(at).unwrap();
            assert_eq!(serde_json::from_value::<SmpteTimecode>(json).unwrap(), at);

            let mut json = serde_json::to_value(SmpteTimecode::origin(rate)).unwrap();
            json["frames"] = (last + 1).into();
            let refused = serde_json::from_value::<SmpteTimecode>(json).unwrap_err();
            assert!(refused.to_string().contains("out of range"), "{refused}");
        }
        let mut json = serde_json::to_value(SmpteTimecode::origin(Fps30)).unwrap();
        json["hours"] = 24.into();
        assert!(serde_json::from_value::<SmpteTimecode>(json).is_err());
    }
}
