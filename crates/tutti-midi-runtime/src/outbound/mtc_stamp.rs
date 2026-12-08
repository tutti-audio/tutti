//! [`MtcStamp`]: the project timecode as one block's time code stamp.
//!
//! Every time code a [`SyncOut`](crate::SyncOut) states (the quarter-frames,
//! the Full Messages and an MMC Locate) is the project timecode plus the
//! transport's time, summed in whole frames. A Full Message and a Locate state
//! a position, so a sum before `00:00:00:00` or at `24:00:00:00` or later is
//! refused: no label of the day is where the transport is. The quarter-frames
//! state a clock that runs on, which rolls over midnight (MTC, M1 p.53): their
//! sum wraps on the 24-hour clock (SMPTE ST 12-1).

use tutti_midi_protocol::{MmcPosition, MtcRate, MtcTimeCode, NoMtcRate, QuarterFrameCycle};
use tutti_music::SmpteTimecode;
use tutti_units::{SampleRate, SampleSpan, Seconds};

/// Why the project has no stamp to state time code with. Nothing is sent, and
/// [`SyncOut`](crate::SyncOut) counts each message it would have sent
/// refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum NoStamp {
    /// The project has no timecode.
    #[error("the project has no timecode")]
    Unset,
    /// The project's frame rate has no MTC rate code.
    #[error(transparent)]
    NoMtcRate(#[from] NoMtcRate),
}

/// The project timecode in the form time code is stated from: the MTC rate
/// and the frames of the day its position zero is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MtcStamp {
    rate: MtcRate,
    /// The frame of the day the transport's zero is at, below the day's
    /// frames ([`SmpteTimecode::frame_count`]).
    offset: u64,
}

impl TryFrom<Option<SmpteTimecode>> for MtcStamp {
    type Error = NoStamp;

    /// The stamp of the project's timecode.
    ///
    /// # Errors
    ///
    /// [`NoStamp::Unset`] for none, [`NoStamp::NoMtcRate`] for a frame rate MTC
    /// has no code for (23.976, 24.976, 29.97 non-drop, 30 drop, 50, 59.94
    /// and 60 fps).
    fn try_from(timecode: Option<SmpteTimecode>) -> Result<Self, NoStamp> {
        let timecode = timecode.ok_or(NoStamp::Unset)?;
        Ok(Self {
            rate: MtcRate::try_from(timecode.frame_rate())?,
            offset: timecode.frame_count(),
        })
    }
}

impl MtcStamp {
    /// The whole frames `seconds` of the transport are past the transport's
    /// zero, floored, plus the offset, and the part of a frame left over.
    /// `None` for a time no frame count holds (NaN, an infinity, 2^53 frames).
    fn frames(&self, seconds: Seconds) -> Option<(i64, tutti_units::TimecodeFrames)> {
        let (whole, fraction) = self.rate.frame_rate().frames_at(seconds).split()?;
        Some((whole.saturating_add_unsigned(self.offset), fraction))
    }

    /// The frame nearest `seconds`, offset included and unwrapped: rounding,
    /// not flooring, so a time a float's width short of a frame boundary reads
    /// as that frame.
    fn nearest(&self, seconds: Seconds) -> Option<i64> {
        let (whole, fraction) = self.frames(seconds)?;
        Some(whole.saturating_add(i64::from(fraction.get() >= 0.5)))
    }

    /// The time code of the frame nearest `seconds` of transport time, for a
    /// Full Message. `None` when that frame is not in `00:00:00:00` to the
    /// day's last.
    pub(crate) fn time_code(&self, seconds: Seconds) -> Option<MtcTimeCode> {
        let count = u64::try_from(self.nearest(seconds)?).ok()?;
        (count < self.rate.frame_rate().frames_per_day())
            .then(|| MtcTimeCode::from_frame_count(count, self.rate))
    }

    /// The eight Quarter Frames of the cycle that starts at `seconds` of
    /// transport time: the label of the nearest frame on the 24-hour clock,
    /// wrapping past midnight, on an even frame (a cycle's eight pieces span
    /// two frames).
    pub(crate) fn cycle(&self, seconds: Seconds) -> Option<QuarterFrameCycle> {
        let count = self.rate.frame_rate().frame_of_day(self.nearest(seconds)?);
        Some(MtcTimeCode::from_frame_count(count & !1, self.rate).cycle())
    }

    /// The target of a Locate to `seconds` of transport time: the label of the
    /// frame it falls in and the hundredths of the way through it. `None` when
    /// that frame is not in the day ([`MmcPosition::from_frames`]).
    pub(crate) fn position(&self, seconds: Seconds) -> Option<MmcPosition> {
        let (whole, fraction) = self.frames(seconds)?;
        MmcPosition::from_frames(whole, fraction, self.rate)
    }

    /// The frames one MTC frame lasts at `rate`: the exact frame period, kept
    /// fractional.
    pub(crate) fn frame_span(&self, rate: SampleRate) -> SampleSpan {
        SampleSpan::from_seconds(self.rate.frame_rate().frame_period(), rate)
            .expect("a frame period and a sample rate are positive")
    }

    /// The frames from `position` samples (of transport time) to the first
    /// point at or after it where the stamped label is an even frame, which
    /// is where a cycle's piece 0 starts. The offset's parity shifts the grid
    /// of even frames, which a day's even length keeps across the wrap.
    pub(crate) fn lead_to_even(&self, position: f64, rate: SampleRate) -> f64 {
        let span = self.frame_span(rate).get();
        let period = 2.0 * span;
        let shift = if self.offset % 2 == 1 { span } else { 0.0 };
        let cycles = (position - shift) / period;
        let k = if (cycles - cycles.round()).abs() < 1e-6 {
            cycles.round()
        } else {
            cycles.ceil()
        };
        (k * period + shift - position).max(0.0)
    }

    /// Whether `other` counts frames at the same rate: only the offset may
    /// differ.
    pub(crate) fn same_rate(&self, other: &Self) -> bool {
        self.rate == other.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_music::SmpteFrameRate;

    /// The stamp of the label of frame `count` of the day at `rate`.
    fn at_frame(count: u64, rate: SmpteFrameRate) -> MtcStamp {
        MtcStamp::try_from(Some(SmpteTimecode::from_frame_count(count, rate))).expect("an MTC rate")
    }

    /// The seconds a quarter of a frame into frame `n` of the transport.
    fn quarter_into(rate: SmpteFrameRate, n: i64) -> Seconds {
        Seconds::new((n as f64 + 0.25) * rate.frame_period().get())
    }

    /// **A Locate and a Full Message state the offset plus the whole frames
    /// when that is a frame of the day, and are refused otherwise**: at 25, 30
    /// and 30000/1001 fps (drop-frame) and three offsets, a time a quarter
    /// into frame `n` is the label of frame `offset + n` for `0 <= offset + n
    /// < day`. Exactly `-offset` is `00:00:00:00`, one frame below is refused,
    /// the day's last frame is stated and one frame on, a day, is refused.
    #[test]
    fn a_position_is_the_offset_plus_the_whole_frames_inside_the_day() {
        for rate in [
            SmpteFrameRate::Fps25,
            SmpteFrameRate::Fps30,
            SmpteFrameRate::Fps2997Df,
        ] {
            let day = i64::try_from(rate.frames_per_day()).unwrap();
            for offset in [0, day / 2, day - 3_001] {
                let stamp = at_frame(u64::try_from(offset).unwrap(), rate);
                let edges = [
                    -offset - 1,
                    -offset,
                    -offset + 1,
                    day - offset - 2,
                    day - offset - 1,
                    day - offset,
                    day - offset + 1,
                ];
                for n in edges {
                    let seconds = quarter_into(rate, n);
                    let position = stamp.position(seconds);
                    let time_code = stamp.time_code(seconds);
                    if (0..day).contains(&(offset + n)) {
                        let position = position.expect("a frame of the day");
                        let label = position.label.time_code().timecode().frame_count();
                        assert_eq!(i64::try_from(label).unwrap(), offset + n, "{rate:?} {n}");
                        // A quarter in, to within the float's width.
                        assert!(
                            (24..=25).contains(&position.subframes.get()),
                            "{rate:?} {n}"
                        );
                        let label = time_code.expect("a frame of the day").timecode();
                        assert_eq!(i64::try_from(label.frame_count()).unwrap(), offset + n);
                    } else {
                        assert_eq!(position, None, "{rate:?} offset {offset} frame {n}");
                        assert_eq!(time_code, None, "{rate:?} offset {offset} frame {n}");
                    }
                }
            }
        }
    }

    /// A pre-roll before the transport's zero is refused when the offset is
    /// smaller than it, and counts back from the offset otherwise: half a
    /// second before zero at offset `00:00:00:00` and 25 fps is no position
    /// (not `23:59:59:12`), and one second before zero at offset `01:00:00:00`
    /// is `00:59:59:00`.
    #[test]
    fn a_pre_roll_counts_back_from_the_offset_and_not_past_zero() {
        let rate = SmpteFrameRate::Fps25;
        let origin = at_frame(0, rate);
        assert_eq!(origin.position(Seconds::new(-0.5)), None);
        assert_eq!(origin.time_code(Seconds::new(-0.5)), None);
        let hour = at_frame(3_600 * 25, rate);
        let label = hour
            .position(Seconds::new(-1.0))
            .expect("inside the day")
            .label
            .time_code()
            .timecode();
        assert_eq!(label.to_string(), "00:59:59:00");
    }

    /// A time that rounds up to the day's end is refused by the Full Message
    /// though its floor is the day's last frame: a hair under `24:00:00:00` is
    /// no label of the day, and the Locate (which floors) states the last
    /// frame.
    #[test]
    fn a_full_message_rounds_before_it_checks_the_day() {
        let rate = SmpteFrameRate::Fps25;
        let stamp = at_frame(rate.frames_per_day() - 1, rate);
        let seconds = Seconds::new(0.99 * rate.frame_period().get());
        assert_eq!(stamp.time_code(seconds), None);
        let last = stamp.position(seconds).expect("the last frame");
        assert_eq!(
            last.label.time_code().timecode().frame_count(),
            rate.frames_per_day() - 1
        );
    }

    /// Every frame of one day is a label of its own at each rate: the sweep
    /// of whole frames the Locate states from the offset to the day's end,
    /// none repeated or skipped, and none past it.
    #[test]
    fn every_frame_up_to_the_days_end_is_stated_once() {
        for rate in [
            SmpteFrameRate::Fps25,
            SmpteFrameRate::Fps30,
            SmpteFrameRate::Fps2997Df,
        ] {
            let day = rate.frames_per_day();
            let first = day / 2 + 1;
            let stamp = at_frame(first, rate);
            for n in 0..day {
                let seconds = Seconds::new((n as f64 + 0.25) * rate.frame_period().get());
                let position = stamp.position(seconds);
                if first + n < day {
                    let label = position.unwrap().label.time_code().timecode();
                    assert_eq!(label.frame_count(), first + n, "{rate:?} frame {n}");
                } else {
                    assert_eq!(position, None, "{rate:?} frame {n}");
                }
            }
        }
    }

    /// The offset of a stamp is the project timecode's own frame count, and
    /// the cycle starts on an even frame of the day: an odd label rounds
    /// down, and a day's even length keeps the parity across the wrap.
    #[test]
    fn a_cycle_starts_on_an_even_frame_across_the_wrap() {
        let rate = SmpteFrameRate::Fps25;
        let stamp = at_frame(rate.frames_per_day() - 1, rate);
        // One frame (0.04 s) in is frame 0 of the next day, even.
        let cycle = stamp.cycle(Seconds::new(0.04)).expect("a time");
        let wrapped = MtcTimeCode::from_frame_count(0, MtcRate::Fps25).cycle();
        assert_eq!(cycle, wrapped);
        // Zero seconds is the last frame of the day, odd: its cycle is the one
        // starting a frame earlier.
        let cycle = stamp.cycle(Seconds::new(0.0)).expect("a time");
        let before = MtcTimeCode::from_frame_count(rate.frames_per_day() - 2, MtcRate::Fps25);
        assert_eq!(cycle, before.cycle());
    }

    /// A time no frame count holds has no position, whatever the stamp.
    #[test]
    fn a_time_no_frame_count_holds_has_no_position() {
        let stamp = at_frame(0, SmpteFrameRate::Fps30);
        for seconds in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300] {
            assert_eq!(stamp.position(Seconds::new(seconds)), None, "{seconds}");
            assert_eq!(stamp.time_code(Seconds::new(seconds)), None);
            assert_eq!(stamp.cycle(Seconds::new(seconds)), None);
        }
    }

    /// A frame rate with no MTC code is named by the stamp's error, and an
    /// absent timecode is `Unset`.
    #[test]
    fn a_stamp_refuses_no_timecode_and_a_rate_without_a_code_by_name() {
        assert_eq!(MtcStamp::try_from(None), Err(NoStamp::Unset));
        for rate in SmpteFrameRate::ALL {
            let stamp = MtcStamp::try_from(Some(SmpteTimecode::origin(rate)));
            match MtcRate::try_from(rate) {
                Ok(_) => assert!(stamp.is_ok(), "{rate:?}"),
                Err(cause) => assert_eq!(stamp, Err(NoStamp::NoMtcRate(cause)), "{rate:?}"),
            }
        }
    }
}
