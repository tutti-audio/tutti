//! SMPTE timecode: the frame rate and the `HH:MM:SS:FF` position it counts.
//!
//! The rate outlives any decoder: a project holds a frame rate whether or not
//! any timecode is arriving, and MIDI Time Code, LTC and a plugin host's
//! transport all read it rather than owning it.

use tutti_units::{Ranged, Seconds, TimecodeFrames};

/// The hours of a timecode: `0` to `23`, the hour of a day (M1 p.53 gives it
/// five bits, of which a clock reads 24 values).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ranged)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
#[ranged(error = NotTimecodeHours, what = "an hour of the day (0 to 23)", valid = |raw| raw < 24)]
pub struct TimecodeHours(u8);

/// The minutes of a timecode: `0` to `59`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ranged)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
#[ranged(error = NotTimecodeMinutes, what = "a minute of the hour (0 to 59)", valid = |raw| raw < 60)]
pub struct TimecodeMinutes(u8);

/// The seconds of a timecode: `0` to `59`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ranged)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
#[ranged(error = NotTimecodeSeconds, what = "a second of the minute (0 to 59)", valid = |raw| raw < 60)]
pub struct TimecodeSeconds(u8);

/// A SMPTE frame rate: the speed of the frames and how the labels count them.
///
/// Every rate a VST3 or VST2 frame-rate field names has a variant
/// except the two film rates (16 mm and 35 mm), whose header gives no figure.
/// The names are the spec's own.
///
/// # Two rates are 29.97, and the difference is counting, not speed
///
/// [`Fps2997Df`](Self::Fps2997Df) and [`Fps2997Ndf`](Self::Fps2997Ndf) run at the
/// identical rate: [`ratio`](Self::ratio) returns the same fraction for both. They
/// differ in whether the *labels* skip: drop-frame omits two frame numbers a
/// minute (except every tenth) so the timecode stays aligned with wall-clock
/// time, non-drop counts every frame and drifts about 3.6 seconds an hour.
/// Treating one as the other keeps playing at the right speed and reports the
/// wrong position.
///
/// # Two readings of a drop rate
///
/// [`Fps30Df`](Self::Fps30Df) is the two-labels-a-minute rule at an exact 30/1
/// frames a second (VST3 "30 drop"); it differs from `Fps2997Df` only in the
/// speed of its frames. VST2's "24.976" is [`Fps2498`](Self::Fps2498), 25000/1001.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SmpteFrameRate {
    /// 24 fps (film)
    Fps24,
    /// 23.976 fps: 24000/1001
    Fps2398,
    /// 25 fps (PAL video)
    Fps25,
    /// 24.976 fps: 25000/1001
    Fps2498,
    /// 29.97 fps drop-frame (NTSC video)
    Fps2997Df,
    /// 29.97 fps non-drop (rare)
    Fps2997Ndf,
    /// 30 fps (audio/music)
    Fps30,
    /// 30 fps with the drop-frame label rule
    Fps30Df,
    /// 50 fps
    Fps50,
    /// 59.94 fps: 60000/1001
    Fps5994,
    /// 60 fps
    Fps60,
}

impl SmpteFrameRate {
    /// Every rate, in discriminant order.
    pub const ALL: [Self; 11] = [
        Self::Fps24,
        Self::Fps2398,
        Self::Fps25,
        Self::Fps2498,
        Self::Fps2997Df,
        Self::Fps2997Ndf,
        Self::Fps30,
        Self::Fps30Df,
        Self::Fps50,
        Self::Fps5994,
        Self::Fps60,
    ];

    /// The rate as an exact fraction of frames over seconds, `(num, den)`:
    /// `24/1`, `24000/1001`, `30000/1001` for both 29.97 rates, and so on. The
    /// 1001 rates are not a binary float, so arithmetic over a long timeline and
    /// integer frame arithmetic at a position in samples use this fraction.
    #[must_use]
    pub const fn ratio(self) -> (u64, u64) {
        match self {
            Self::Fps24 => (24, 1),
            Self::Fps2398 => (24_000, 1001),
            Self::Fps25 => (25, 1),
            Self::Fps2498 => (25_000, 1001),
            Self::Fps2997Df | Self::Fps2997Ndf => (30_000, 1001),
            Self::Fps30 | Self::Fps30Df => (30, 1),
            Self::Fps50 => (50, 1),
            Self::Fps5994 => (60_000, 1001),
            Self::Fps60 => (60, 1),
        }
    }

    /// The frames elapsed at `seconds` at this rate: `seconds * num / den`
    /// over the exact [`ratio`](Self::ratio), unrounded, so the fraction of a
    /// frame is kept. The one place a time becomes a frame count; each caller
    /// rounds it as its message needs: [`SmpteTimecode::from_seconds`] to the
    /// nearest frame ([`TimecodeFrames::round`]), `MmcPosition::from_seconds`
    /// down ([`TimecodeFrames::floor`]) with the fraction as its subframes.
    #[must_use]
    pub fn frames_at(self, seconds: Seconds) -> TimecodeFrames {
        let (num, den) = self.ratio();
        TimecodeFrames::new(seconds.get() * num as f64 / den as f64)
    }

    /// The frames in a day of labels, `24:00:00:00` itself excluded: where the
    /// hours field wraps ([`SmpteTimecode::from_frame_count`]). A drop-frame
    /// day is 144 ten-minute spans of 17 982 frames, so it is shorter than 30
    /// labels a second for 24 hours.
    #[must_use]
    pub const fn frames_per_day(self) -> u64 {
        if self.is_drop_frame() {
            144 * DROP_FRAMES_PER_TEN_MINUTES
        } else {
            86_400 * self.labels_per_second()
        }
    }

    /// Frame number `frames` of the day, wrapping: the count of the frame that
    /// many frames after `00:00:00:00` on a 24-hour clock (SMPTE ST 12-1),
    /// before it for a negative count. In `0..`[`frames_per_day`](Self::frames_per_day).
    #[must_use]
    pub const fn frame_of_day(self, frames: i64) -> u64 {
        let day = self.frames_per_day();
        let rem = frames.unsigned_abs() % day;
        if frames < 0 && rem != 0 {
            day - rem
        } else {
            rem
        }
    }

    /// The time one frame lasts: `den / num` over the exact
    /// [`ratio`](Self::ratio); [`frames_at`](Self::frames_at) is its inverse.
    #[must_use]
    pub fn frame_period(self) -> Seconds {
        let (num, den) = self.ratio();
        Seconds::new(den as f64 / num as f64)
    }

    /// Frame labels per second: the count the `FF` field wraps at, the rate
    /// rounded up (30 for the 29.97 rates, 60 for 59.94).
    #[must_use]
    pub const fn labels_per_second(self) -> u64 {
        let (num, den) = self.ratio();
        num.div_ceil(den)
    }

    /// Reports whether frame *numbers* are skipped to track wall-clock time.
    ///
    /// True for [`Fps2997Df`](Self::Fps2997Df) and [`Fps30Df`](Self::Fps30Df). A
    /// renderer that ignores this produces timecode that is correct
    /// frame-by-frame and wrong by seconds an hour in.
    #[must_use]
    pub const fn is_drop_frame(self) -> bool {
        matches!(self, Self::Fps2997Df | Self::Fps30Df)
    }
}

/// The frames in ten minutes of drop-frame labels: the first minute keeps all
/// 1800 labels and the other nine drop two.
const DROP_FRAMES_PER_TEN_MINUTES: u64 = 17_982;

/// An assembled SMPTE position: `HH:MM:SS:FF` plus the rate that gives the frame
/// count meaning, at any [`SmpteFrameRate`].
///
/// The fields are the timecode's own *labels*, not a duration: under a
/// drop-frame rate some frame numbers never occur, so arithmetic on
/// these fields directly is wrong. Convert with [`to_seconds`](Self::to_seconds)
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(try_from = "SmpteTimecodeRaw", into = "SmpteTimecodeRaw")
)]
pub struct SmpteTimecode {
    hours: TimecodeHours,
    minutes: TimecodeMinutes,
    seconds: TimecodeSeconds,
    frames: u8,
    frame_rate: SmpteFrameRate,
}

/// The persisted shape of a [`SmpteTimecode`]: its labels as written, the frames
/// checked against the rate by `TryFrom` on the way back in.
#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
struct SmpteTimecodeRaw {
    hours: TimecodeHours,
    minutes: TimecodeMinutes,
    seconds: TimecodeSeconds,
    frames: u8,
    frame_rate: SmpteFrameRate,
}

/// A persisted position with a frame label out of range for its rate.
#[cfg(feature = "serde")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a timecode frame label is out of range for its frame rate")]
pub struct InvalidSmpteTimecode;

#[cfg(feature = "serde")]
impl From<SmpteTimecode> for SmpteTimecodeRaw {
    fn from(t: SmpteTimecode) -> Self {
        Self {
            hours: t.hours,
            minutes: t.minutes,
            seconds: t.seconds,
            frames: t.frames,
            frame_rate: t.frame_rate,
        }
    }
}

#[cfg(feature = "serde")]
impl TryFrom<SmpteTimecodeRaw> for SmpteTimecode {
    type Error = InvalidSmpteTimecode;

    fn try_from(raw: SmpteTimecodeRaw) -> Result<Self, Self::Error> {
        Self::new(
            raw.hours,
            raw.minutes,
            raw.seconds,
            raw.frames,
            raw.frame_rate,
        )
        .ok_or(InvalidSmpteTimecode)
    }
}

impl SmpteTimecode {
    /// `00:00:00:00` at `frame_rate`.
    #[must_use]
    pub const fn origin(frame_rate: SmpteFrameRate) -> Self {
        Self {
            hours: TimecodeHours::of(0),
            minutes: TimecodeMinutes::of(0),
            seconds: TimecodeSeconds::of(0),
            frames: 0,
            frame_rate,
        }
    }

    /// The position `hours:minutes:seconds:frames` counted at `frame_rate`, or
    /// `None` when `frames` is not below the rate's label count
    /// ([`SmpteFrameRate::labels_per_second`]). The other fields are in range by
    /// their types.
    ///
    /// The labels a drop-frame minute omits (`;00` and `;01`) are accepted:
    /// they are in range, and [`frame_count`](Self::frame_count) reads each as
    /// the next label that occurs.
    #[must_use]
    pub const fn new(
        hours: TimecodeHours,
        minutes: TimecodeMinutes,
        seconds: TimecodeSeconds,
        frames: u8,
        frame_rate: SmpteFrameRate,
    ) -> Option<Self> {
        if (frames as u64) < frame_rate.labels_per_second() {
            Some(Self {
                hours,
                minutes,
                seconds,
                frames,
                frame_rate,
            })
        } else {
            None
        }
    }

    /// Hours, 0..=23.
    #[must_use]
    pub const fn hours(self) -> TimecodeHours {
        self.hours
    }

    /// Minutes, 0..=59.
    #[must_use]
    pub const fn minutes(self) -> TimecodeMinutes {
        self.minutes
    }

    /// Seconds, 0..=59.
    #[must_use]
    pub const fn seconds(self) -> TimecodeSeconds {
        self.seconds
    }

    /// Frames within the second, below [`frame_rate`](Self::frame_rate)'s label
    /// count.
    #[must_use]
    pub const fn frames(self) -> u8 {
        self.frames
    }

    /// The rate this position is counted at.
    #[must_use]
    pub const fn frame_rate(self) -> SmpteFrameRate {
        self.frame_rate
    }
}

impl core::fmt::Display for SmpteTimecode {
    /// Canonical `HH:MM:SS:FF` SMPTE form (colon-separated, zero-padded).
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{:02}:{:02}:{:02}:{:02}",
            self.hours.get(),
            self.minutes.get(),
            self.seconds.get(),
            self.frames
        )
    }
}

impl SmpteTimecode {
    /// Elapsed time from `00:00:00:00`, in seconds.
    ///
    /// Counts through [`frame_count`](Self::frame_count), so drop-frame labels
    /// are mapped to the frames that elapsed. Non-drop 29.97 labels are counted
    /// at face value, at 30000/1001 frames per second.
    #[must_use]
    pub fn to_seconds(self) -> Seconds {
        let (num, den) = self.frame_rate.ratio();
        Seconds::new(self.frame_count() as f64 * den as f64 / num as f64)
    }

    /// Frames elapsed since `00:00:00:00`.
    ///
    /// Under a drop-frame rate this skips the labels `;00` and
    /// `;01` that each minute not divisible by ten omits (SMPTE 12M). Labels
    /// that cannot occur in drop-frame are counted as the next label that does.
    pub fn frame_count(self) -> u64 {
        let per_sec = self.frame_rate.labels_per_second();
        let minutes = u64::from(self.hours.get()) * 60 + u64::from(self.minutes.get());
        let mut frames = u64::from(self.frames);
        // `;00` and `;01` do not exist in a minute not divisible by ten: they
        // count as `;02`, the next label that does.
        let dropped_label =
            self.frame_rate.is_drop_frame() && self.seconds.get() == 0 && minutes % 10 != 0;
        if dropped_label {
            frames = frames.max(2);
        }
        let labelled = (minutes * 60 + u64::from(self.seconds.get())) * per_sec + frames;
        if self.frame_rate.is_drop_frame() {
            labelled.saturating_sub(2 * (minutes - minutes / 10))
        } else {
            labelled
        }
    }

    /// The label of the frame nearest `seconds` at `frame_rate`: rounding, not
    /// flooring, so a time a float's width short of a frame boundary reads as
    /// that frame. `None` for a time no label names: before zero, NaN or
    /// infinite, or past the last label of the day, whose hours field ends at
    /// 23 (a time that rounds up to the 24th hour included). That last label
    /// is the last of the rate's day of labels at every rate; non-drop 29.97
    /// counts its labels at face value, 30 a second, so its labels run on to
    /// 86 486.4 s.
    ///
    /// ```
    /// use tutti_music::{SmpteFrameRate, SmpteTimecode};
    /// use tutti_units::Seconds;
    ///
    /// let rate = SmpteFrameRate::Fps30;
    /// let at = |s| SmpteTimecode::from_seconds(Seconds::new(s), rate);
    /// assert_eq!(at(3661.5).unwrap().to_string(), "01:01:01:15");
    /// assert_eq!(at(-1.0), None);
    /// assert_eq!(at(86_400.0), None);
    /// ```
    #[must_use]
    pub fn from_seconds(seconds: Seconds, frame_rate: SmpteFrameRate) -> Option<Self> {
        let count = nearest_frame(seconds, frame_rate)?;
        let label = Self::from_frame_count(count, frame_rate);
        // A time that rounds up to the 24th hour wrapped its hours: its label
        // does not count back to it.
        (label.frame_count() == count).then_some(label)
    }

    /// The label of the frame nearest `seconds` at `frame_rate`, the hours
    /// wrapping at 24: for a generator whose clock runs on past a day, whose
    /// hours field counts 0 to 23 and starts again (MIDI Time Code, M1 p.53).
    /// `None` before zero, for NaN and for a time no frame count holds.
    #[must_use]
    pub fn from_seconds_wrapping(seconds: Seconds, frame_rate: SmpteFrameRate) -> Option<Self> {
        let count = nearest_frame(seconds, frame_rate)?;
        Some(Self::from_frame_count(count, frame_rate))
    }

    /// The label of frame number `count` since `00:00:00:00` at `frame_rate`;
    /// the inverse of [`frame_count`](Self::frame_count). Hours wrap at 24.
    #[must_use]
    pub fn from_frame_count(count: u64, frame_rate: SmpteFrameRate) -> Self {
        let per_sec = frame_rate.labels_per_second();
        let labelled = if frame_rate.is_drop_frame() {
            let (tens, rem) = (
                count / DROP_FRAMES_PER_TEN_MINUTES,
                count % DROP_FRAMES_PER_TEN_MINUTES,
            );
            let dropped = if rem < 2 { 0 } else { 2 * ((rem - 2) / 1798) };
            count + 18 * tens + dropped
        } else {
            count
        };
        let secs = labelled / per_sec;
        Self {
            // Each is reduced below its bound, so the casts are exact.
            hours: TimecodeHours::of(((secs / 3600) % 24) as u8),
            minutes: TimecodeMinutes::of(((secs / 60) % 60) as u8),
            seconds: TimecodeSeconds::of((secs % 60) as u8),
            frames: (labelled % per_sec) as u8,
            frame_rate,
        }
    }
}

const HOURS_BITS: u32 = 5;
const MINUTES_BITS: u32 = 6;
const SECONDS_BITS: u32 = 6;
const FRAMES_BITS: u32 = 8;

impl SmpteTimecode {
    /// The position as one word: hours in the low five bits, then minutes (6),
    /// seconds (6), frames (8) and the rate's discriminant (4). A word an
    /// atomic cell can hold; [`from_bits`](Self::from_bits) is its inverse.
    #[must_use]
    pub const fn to_bits(self) -> u32 {
        let minutes = (self.minutes.get() as u32) << HOURS_BITS;
        let seconds = (self.seconds.get() as u32) << (HOURS_BITS + MINUTES_BITS);
        let frames = (self.frames as u32) << (HOURS_BITS + MINUTES_BITS + SECONDS_BITS);
        let rate =
            (self.frame_rate as u32) << (HOURS_BITS + MINUTES_BITS + SECONDS_BITS + FRAMES_BITS);
        self.hours.get() as u32 | minutes | seconds | frames | rate
    }

    /// The position `bits` encodes, or `None` for a word
    /// [`to_bits`](Self::to_bits) never wrote: a field out of range, a frame
    /// label past the rate's, an unknown rate or a bit above the rate's.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        const fn field(bits: u32, shift: u32, width: u32) -> u8 {
            ((bits >> shift) & ((1 << width) - 1)) as u8
        }
        let rate = bits >> (HOURS_BITS + MINUTES_BITS + SECONDS_BITS + FRAMES_BITS);
        if rate as usize >= SmpteFrameRate::ALL.len() {
            return None;
        }
        let (Some(hours), Some(minutes), Some(seconds)) = (
            TimecodeHours::new(field(bits, 0, HOURS_BITS)),
            TimecodeMinutes::new(field(bits, HOURS_BITS, MINUTES_BITS)),
            TimecodeSeconds::new(field(bits, HOURS_BITS + MINUTES_BITS, SECONDS_BITS)),
        ) else {
            return None;
        };
        let frames = field(bits, HOURS_BITS + MINUTES_BITS + SECONDS_BITS, FRAMES_BITS);
        Self::new(
            hours,
            minutes,
            seconds,
            frames,
            SmpteFrameRate::ALL[rate as usize],
        )
    }
}

/// The frame count of the frame nearest `seconds`: `None` before zero, for NaN
/// and the infinities, and past 2^53 frames (where a count is no longer exact).
fn nearest_frame(seconds: Seconds, frame_rate: SmpteFrameRate) -> Option<u64> {
    if !seconds.get().is_finite() || seconds.get() < 0.0 {
        return None;
    }
    let frames = frame_rate.frames_at(seconds).round();
    (frames < 1 << 53).then_some(frames)
}

#[cfg(test)]
mod tests;
