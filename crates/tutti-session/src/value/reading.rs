//! [`Reading`], a value that is wanted and not yet applied, and the read of it:
//! [`Tracked`] with [`AppliedReading`], as [`Modulatable`](super::Modulatable)
//! has [`Effective`](super::Effective).

use std::fmt;

use super::state::Params;
use super::target::Target;

/// A value's reading: what the target holds once the audio thread has it, or
/// what is wanted beside what the audio thread has.
///
/// `Applied` is the wanted value, which the audio thread has taken. `Pending`
/// holds the wanted one and the one applied now, which a block that takes the
/// wanted one replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading<T> {
    /// The audio thread has taken the wanted value.
    Applied(T),
    /// The wanted value has not reached the audio thread.
    Pending {
        /// What the app wrote last.
        wanted: T,
        /// What the audio thread applies until a block takes `wanted`.
        applied: T,
    },
}

/// The crate-private half of [`Tracked`].
pub(crate) mod sealed {
    use super::{Params, Reading};
    use crate::value::target::sealed::Store;

    /// A target whose applied state the session tracks.
    pub trait Applies: Store {
        /// The reading now, or `None` when the target is gone.
        fn current(self, params: &Params) -> Option<Reading<Self::Value>>;
    }
}

/// A target whose applied state the session tracks, so it has a
/// [`reading`](Self::reading) beside its wanted value.
///
/// Only a `Tracked` target has `reading`:
///
/// ```
/// use tutti_session::{PluginMidiMapTarget, Tracked};
///
/// fn read(map: PluginMidiMapTarget) {
///     let _ = map.reading();
/// }
/// ```
///
/// ```compile_fail
/// use tutti_session::{Target, Tracked};
///
/// fn read<T: Target>(target: T) {
///     let _ = target.reading();
/// }
/// ```
pub trait Tracked: Target + sealed::Applies {
    /// The value's [`Reading`], for [`Session::get`](crate::Session::get).
    fn reading(self) -> AppliedReading<Self> {
        AppliedReading { target: self }
    }
}

/// `target.reading()`: the target's wanted value and whether the audio thread
/// has taken it, for [`Session::get`](crate::Session::get). It answers
/// [`Reading::Applied`] once the audio thread has the last write, else
/// [`Reading::Pending`] with the value applied until then. A value written
/// while no block runs reads pending until one does.
#[must_use = "a read is answered by `Session::get`"]
pub struct AppliedReading<T: Tracked> {
    pub(crate) target: T,
}

impl<T: Tracked> fmt::Debug for AppliedReading<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppliedReading").finish_non_exhaustive()
    }
}
