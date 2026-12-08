//! [`MtcStamp`]: the project timecode as one block's time code stamp.
//!
//! Every time code a [`SyncOut`](crate::SyncOut) states (the quarter-frames,
//! the Full Messages and an MMC Locate) is the project timecode plus the
//! transport's time, summed in whole frames and read on a 24-hour clock (SMPTE
//! ST 12-1): a sum past `24:00:00:00` wraps, and one before `00:00:00:00`
//! counts back from it. One stamp states all three, so they cannot disagree.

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

    /// The frame of the day nearest `seconds`: rounding, not flooring, so a
    /// time a float's width short of a frame boundary reads as that frame.
    fn nearest(&self, seconds: Seconds) -> Option<u64> {
        let (whole, fraction) = self.frames(seconds)?;
        let rounded = whole.saturating_add(i64::from(fraction.get() >= 0.5));
        Some(self.rate.frame_rate().frame_of_day(rounded))
    }

    /// The time code of the frame nearest `seconds` of transport time, for a
    /// Full Message.
    pub(crate) fn time_code(&self, seconds: Seconds) -> Option<MtcTimeCode> {
        Some(MtcTimeCode::from_frame_count(
            self.nearest(seconds)?,
            self.rate,
        ))
    }

    /// The eight Quarter Frames of the cycle that starts at `seconds` of
    /// transport time: the label of the nearest frame, on an even one (a
    /// cycle's eight pieces span two frames).
    pub(crate) fn cycle(&self, seconds: Seconds) -> Option<QuarterFrameCycle> {
        Some(MtcTimeCode::from_frame_count(self.nearest(seconds)? & !1, self.rate).cycle())
    }

    /// The target of a Locate to `seconds` of transport time: the label of the
    /// frame it falls in and the hundredths of the way through it.
    pub(crate) fn position(&self, seconds: Seconds) -> Option<MmcPosition> {
        let (whole, fraction) = self.frames(seconds)?;
        Some(MmcPosition::from_frames(whole, fraction, self.rate))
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

    /// **A Locate carries the offset plus the position's whole frames, modulo the
    /// day, exactly**: at every frame of a day at 25, 30 and 30000/1001 fps
    /// (drop-frame) and an offset near the day's end, the label of a time half
    /// a frame into frame `n` is the label of frame `(offset + n) mod day`,
    /// and its subframes are 50 (to a float's width). A frame count a day on, or before zero, wraps
    /// the same way.
    #[test]
    fn a_position_is_the_offset_plus_the_whole_frames_modulo_the_day() {
        for rate in [
            SmpteFrameRate::Fps25,
            SmpteFrameRate::Fps30,
            SmpteFrameRate::Fps2997Df,
        ] {
            let day = rate.frames_per_day();
            let offset = day - 3_001;
            let stamp = at_frame(offset, rate);
            let day_signed = i64::try_from(day).unwrap();
            let seconds_into = |n: i64| Seconds::new((n as f64 + 0.5) * rate.frame_period().get());
            let edges = [-1, 0, 1, day_signed - 1, day_signed, day_signed + 1];
            for n in (-day_signed..2 * day_signed).step_by(7).chain(edges) {
                let position = stamp.position(seconds_into(n)).expect("a frame count");
                let expected = (i64::try_from(offset).unwrap() + n).rem_euclid(day_signed);
                assert_eq!(
                    i64::try_from(position.label.time_code().timecode().frame_count()).unwrap(),
                    expected,
                    "{rate:?} frame {n}"
                );
                // Half a frame in, to within the float's width.
                assert!(
                    (49..=50).contains(&position.subframes.get()),
                    "{rate:?} frame {n}"
                );
            }
        }
    }

    /// Every frame of one day is a label of its own at each rate: the sweep
    /// of whole frames the Locate states, none repeated or skipped.
    #[test]
    fn every_frame_of_a_day_is_stated_once() {
        for rate in [
            SmpteFrameRate::Fps25,
            SmpteFrameRate::Fps30,
            SmpteFrameRate::Fps2997Df,
        ] {
            let day = rate.frames_per_day();
            let stamp = at_frame(day / 2 + 1, rate);
            let mut next = day / 2 + 1;
            for n in 0..day {
                let seconds = Seconds::new((n as f64 + 0.25) * rate.frame_period().get());
                let label = stamp
                    .position(seconds)
                    .unwrap()
                    .label
                    .time_code()
                    .timecode();
                assert_eq!(label.frame_count(), next, "{rate:?} frame {n}");
                next = (next + 1) % day;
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
