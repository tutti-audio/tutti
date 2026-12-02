//! The list a list Resource's Property Data holds.

/// The Property Data of a Resource that is a list of entries: ChannelList
/// (M2-105 §4.3), AllCtrlList (M2-117 §2), ChCtrlList (M2-117 §3), CtrlMapList
/// (M2-117 §4), ProgramList (M2-107 §2.2), ModeList (M2-106 §2.2) and StateList
/// (M2-111 §2.3). Each entry type has its own list JSON, which the
/// Resource's module gives its `EntryList`.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryList<T>(Vec<T>);

impl<T> Default for EntryList<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> EntryList<T> {
    /// A list of `entries`.
    #[must_use]
    pub fn new(entries: Vec<T>) -> Self {
        Self(entries)
    }

    /// The entries, in order.
    #[must_use]
    pub fn entries(&self) -> &[T] {
        &self.0
    }

    /// Takes the entries.
    #[must_use]
    pub fn into_entries(self) -> Vec<T> {
        self.0
    }
}
