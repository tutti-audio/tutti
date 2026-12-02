//! The list a list Resource's Property Data holds.

use super::super::tree::PeJson;
use super::fields::PeDataError;

/// The Property Data of a Resource that is a list of entries: ChannelList
/// (M2-105 §4.3), AllCtrlList (M2-117 §2), ChCtrlList (M2-117 §3), CtrlMapList
/// (M2-117 §4), ProgramList (M2-107 §2.2), ModeList (M2-106 §2.2) and StateList
/// (M2-111 §2.3). The entry types of this crate decode and encode their
/// element JSON for the list.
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

/// An entry of a list Resource, read from and written to one JSON element.
pub(super) trait ListEntry: Sized {
    /// The JSON element of the entry.
    fn to_json(&self) -> PeJson;

    /// The entry of the JSON element `json`.
    fn from_json(json: &PeJson) -> Result<Self, PeDataError>;

    /// Whether `entries` are a list of the Resource; every list is.
    fn check_list(_entries: &[Self]) -> Result<(), PeDataError> {
        Ok(())
    }
}

impl<T> EntryList<T> {
    pub(super) fn to_json(&self) -> PeJson
    where
        T: ListEntry,
    {
        PeJson::Array(self.entries().iter().map(T::to_json).collect())
    }

    pub(super) fn from_items(items: &[PeJson]) -> Result<Self, PeDataError>
    where
        T: ListEntry,
    {
        let entries = items
            .iter()
            .map(T::from_json)
            .collect::<Result<Vec<_>, _>>()?;
        T::check_list(&entries)?;
        Ok(Self::new(entries))
    }
}
