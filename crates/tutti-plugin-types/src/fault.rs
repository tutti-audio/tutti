//! What went wrong on a plugin's audio path, as a block reports it.
//!
//! A format host or the IPC processor says [`Faults::push`] where it counts a
//! refusal; the plugin node turns what a block collected into the node's log.

use arrayvec::ArrayVec;
use tutti_graph::RtLevel;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// The most distinct faults one block reports.
pub const MAX_FAULTS: usize = 4;

/// One way a plugin's audio path refused or lost something. The level and the
/// text are facts of the variant, so the log never reads a table indexed by
/// the variant's number.
///
/// Variant order is wire-significant (`AudioReply::AudioProcessed` carries it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(u8)]
pub enum PluginFault {
    /// The plugin refused a parameter write.
    ParamRefused,
    /// The host refused an input message the plugin was to get.
    InputRefused,
    /// The plugin refused an audio entry: that piece of the block rendered silence.
    EntryRefused,
    /// A plugin thread held the output parameter list when the host came to read it.
    OutputListBusy,
    /// A chunk's chord or scale list was full.
    HarmonyOverflow,
    /// An offline fork's server did not publish a block in time.
    OfflineGaveUp,
}

impl PluginFault {
    /// How loud the fault's record is.
    #[must_use]
    pub const fn level(self) -> RtLevel {
        RtLevel::Warn
    }

    /// The fault's record text.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::ParamRefused => "the plugin refused a parameter write",
            Self::InputRefused => "the host refused an input message",
            Self::EntryRefused => "the plugin refused an audio entry",
            Self::OutputListBusy => "output list busy",
            Self::HarmonyOverflow => "chord or scale past the chunk's room",
            Self::OfflineGaveUp => {
                "offline fork: block not published in time, silence from here on"
            }
        }
    }
}

/// The faults one block collected: at most [`MAX_FAULTS`] distinct ones with
/// how many times each happened, and a flag for one more that found no room.
/// Fixed size, so pushing never allocates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "WireFaults", into = "WireFaults"))]
pub struct Faults {
    causes: ArrayVec<(PluginFault, u32), MAX_FAULTS>,
    overflow: bool,
}

/// [`Faults`] on the wire: its causes and its overflow flag, which arrive
/// unchecked.
#[cfg(feature = "serde")]
type WireFaults = (ArrayVec<(PluginFault, u32), MAX_FAULTS>, bool);

#[cfg(feature = "serde")]
impl From<Faults> for WireFaults {
    fn from(faults: Faults) -> Self {
        (faults.causes, faults.overflow)
    }
}

/// Refuses a list that holds a fault twice or with no count, which
/// [`Faults::push`] never builds.
#[cfg(feature = "serde")]
impl TryFrom<WireFaults> for Faults {
    type Error = &'static str;

    fn try_from((causes, overflow): WireFaults) -> Result<Self, Self::Error> {
        let distinct = causes
            .iter()
            .enumerate()
            .all(|(i, (f, n))| *n > 0 && causes[..i].iter().all(|(g, _)| g != f));
        if distinct {
            Ok(Self { causes, overflow })
        } else {
            Err("a fault held twice or with no count")
        }
    }
}

impl Faults {
    /// Adds `n` occurrences of `fault`; `n == 0` adds nothing. A fault the list
    /// already holds adds to its count (saturating), a new one takes a slot, and
    /// a new one with no slot left sets [`overflowed`](Self::overflowed).
    pub fn push(&mut self, fault: PluginFault, n: usize) {
        if n == 0 {
            return;
        }
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        if let Some((_, count)) = self.causes.iter_mut().find(|(f, _)| *f == fault) {
            *count = count.saturating_add(n);
        } else if self.causes.try_push((fault, n)).is_err() {
            self.overflow = true;
        }
    }

    /// Adds everything `other` holds.
    pub fn merge(&mut self, other: &Self) {
        for &(fault, n) in &other.causes {
            self.push(fault, usize::try_from(n).unwrap_or(usize::MAX));
        }
        self.overflow |= other.overflow;
    }

    /// The faults and their counts, in the order they first happened.
    pub fn iter(&self) -> impl Iterator<Item = (PluginFault, u32)> + '_ {
        self.causes.iter().copied()
    }

    /// Whether a fault found no room.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    /// Empties the list.
    pub(crate) fn clear(&mut self) {
        self.causes.clear();
        self.overflow = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A fault pushed again adds to its count, a fifth distinct one sets the
    /// overflow flag instead of a slot, and zero pushes nothing.**
    #[test]
    fn faults_count_per_cause_and_overflow_past_four() {
        let mut faults = Faults::default();
        faults.push(PluginFault::ParamRefused, 0);
        assert!(faults.iter().next().is_none() && !faults.overflowed());
        faults.push(PluginFault::ParamRefused, 2);
        faults.push(PluginFault::ParamRefused, 3);
        faults.push(PluginFault::InputRefused, 1);
        faults.push(PluginFault::EntryRefused, 1);
        faults.push(PluginFault::OutputListBusy, 1);
        assert!(!faults.overflowed());
        faults.push(PluginFault::HarmonyOverflow, 1);
        assert!(faults.overflowed());
        let held: Vec<_> = faults.iter().collect();
        assert_eq!(held[0], (PluginFault::ParamRefused, 5));
        assert_eq!(held.len(), MAX_FAULTS);
        faults.clear();
        assert!(faults.iter().next().is_none() && !faults.overflowed());
    }

    /// **A merge adds the counts of equal faults and keeps the overflow flag.**
    #[test]
    fn merge_adds_counts_and_keeps_overflow() {
        let mut a = Faults::default();
        a.push(PluginFault::ParamRefused, 1);
        let mut b = Faults::default();
        b.push(PluginFault::ParamRefused, 2);
        b.push(PluginFault::InputRefused, 1);
        b.overflow = true;
        a.merge(&b);
        assert_eq!(
            a.iter().collect::<Vec<_>>(),
            [
                (PluginFault::ParamRefused, 3),
                (PluginFault::InputRefused, 1)
            ]
        );
        assert!(a.overflowed());
    }
}
