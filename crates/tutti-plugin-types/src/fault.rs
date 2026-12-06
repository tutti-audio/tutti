//! What went wrong on a plugin's audio path with no count of its own, as a
//! block reports it.
//!
//! A refusal the block counts ([`ProcessOutput`](crate::ProcessOutput)'s
//! `count_*`) is not here: the node derives its cause from the count. A fault
//! with none is pushed where it happens ([`Faults::push`]).

use arrayvec::ArrayVec;
use tutti_graph_node::RtLevel;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// The most distinct faults one block reports: one for each [`PluginFault`].
pub const MAX_FAULTS: usize = 3;

/// One way a plugin's audio path refused or lost something that no count of
/// the block holds. The level and the text are facts of the variant, so the
/// log never reads a table indexed by the variant's number.
///
/// Variant order is wire-significant (`AudioReply::AudioProcessed` carries it),
/// and [`MAX_FAULTS`] is the variant count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(u8)]
pub enum PluginFault {
    /// A plugin thread held the output parameter list when the host came to read it.
    OutputListBusy,
    /// An offline fork's server did not publish a block in time.
    OfflineGaveUp,
    /// The plugin reported an edit of a parameter its activation did not declare.
    UndeclaredParam,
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
            Self::OutputListBusy => "output list busy",
            Self::OfflineGaveUp => {
                "offline fork: block not published in time, silence from here on"
            }
            Self::UndeclaredParam => "edit of an undeclared parameter refused",
        }
    }
}

/// The faults one block collected, each [`PluginFault`] once with how many
/// times it happened. Fixed size, so pushing never allocates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "WireFaults", into = "WireFaults"))]
pub struct Faults {
    causes: ArrayVec<(PluginFault, u32), MAX_FAULTS>,
}

/// [`Faults`] on the wire: its causes, which arrive unchecked.
#[cfg(feature = "serde")]
type WireFaults = ArrayVec<(PluginFault, u32), MAX_FAULTS>;

#[cfg(feature = "serde")]
impl From<Faults> for WireFaults {
    fn from(faults: Faults) -> Self {
        faults.causes
    }
}

/// Refuses a list that holds a fault twice or with no count, which
/// [`Faults::push`] never builds.
#[cfg(feature = "serde")]
impl TryFrom<WireFaults> for Faults {
    type Error = &'static str;

    fn try_from(causes: WireFaults) -> Result<Self, Self::Error> {
        let distinct = causes
            .iter()
            .enumerate()
            .all(|(i, (f, n))| *n > 0 && causes[..i].iter().all(|(g, _)| g != f));
        if distinct {
            Ok(Self { causes })
        } else {
            Err("a fault held twice or with no count")
        }
    }
}

impl Faults {
    /// Adds `n` occurrences of `fault`; `n == 0` adds nothing. A fault the list
    /// already holds adds to its count (saturating).
    pub fn push(&mut self, fault: PluginFault, n: usize) {
        if n == 0 {
            return;
        }
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        if let Some((_, count)) = self.causes.iter_mut().find(|(f, _)| *f == fault) {
            *count = count.saturating_add(n);
        } else {
            // One slot for each variant: a new fault always has room.
            let pushed = self.causes.try_push((fault, n));
            debug_assert!(pushed.is_ok(), "MAX_FAULTS is below the variant count");
        }
    }

    /// Adds everything `other` holds.
    pub fn merge(&mut self, other: &Self) {
        for &(fault, n) in &other.causes {
            self.push(fault, usize::try_from(n).unwrap_or(usize::MAX));
        }
    }

    /// The faults and their counts, in the order they first happened.
    pub fn iter(&self) -> impl Iterator<Item = (PluginFault, u32)> + '_ {
        self.causes.iter().copied()
    }

    /// Empties the list.
    pub(crate) fn clear(&mut self) {
        self.causes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A fault pushed again adds to its count, and zero pushes nothing.**
    #[test]
    fn a_fault_pushed_again_adds_to_its_count() {
        let mut faults = Faults::default();
        faults.push(PluginFault::OutputListBusy, 0);
        assert!(faults.iter().next().is_none());
        faults.push(PluginFault::OutputListBusy, 2);
        faults.push(PluginFault::OfflineGaveUp, 1);
        faults.push(PluginFault::UndeclaredParam, 4);
        faults.push(PluginFault::OutputListBusy, 3);
        assert_eq!(
            faults.iter().collect::<Vec<_>>(),
            [
                (PluginFault::OutputListBusy, 5),
                (PluginFault::OfflineGaveUp, 1),
                (PluginFault::UndeclaredParam, 4)
            ]
        );
        faults.clear();
        assert!(faults.iter().next().is_none());
    }

    /// **A merge adds the counts of equal faults.**
    #[test]
    fn merge_adds_counts() {
        let mut a = Faults::default();
        a.push(PluginFault::OutputListBusy, 1);
        let mut b = Faults::default();
        b.push(PluginFault::OutputListBusy, 2);
        b.push(PluginFault::OfflineGaveUp, 1);
        a.merge(&b);
        assert_eq!(
            a.iter().collect::<Vec<_>>(),
            [
                (PluginFault::OutputListBusy, 3),
                (PluginFault::OfflineGaveUp, 1)
            ]
        );
    }
}
