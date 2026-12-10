//! [`DiskTarget`]: where a file lands, written beside its path or at it.

use std::path::{Path, PathBuf};
use tutti_platform::Staged;

/// Where a file's bytes go: beside a path and put in place when whole ([`Staged`]), or at the
/// path from the start ([`DiskTarget::InPlace`]).
///
/// The two behave differently after a failure (a staged file is removed, an in-place file is
/// left), so they are two types and this is the closed pair a file is written to. Both replace
/// an existing file by default and refuse one under [`create_new`](Self::create_new). A path
/// ([`&Path`](Path), [`PathBuf`], [`&str`](str)) is the staged default.
///
/// ```
/// use tutti_codec::DiskTarget;
///
/// let staged = DiskTarget::from("out.wav");
/// let take = DiskTarget::from("take.wav").create_new().in_place();
/// assert_ne!(staged, take);
/// assert_eq!(take.path(), std::path::Path::new("take.wav"));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum DiskTarget {
    /// Written beside the path and put in place when whole.
    Staged(Staged),
    /// Written at the path from the start.
    InPlace {
        /// The path the file is opened at.
        path: PathBuf,
        /// Whether an existing file at the path is refused instead of truncated.
        create_new: bool,
    },
}

impl DiskTarget {
    /// Refuses an existing path instead of replacing it.
    #[must_use]
    pub fn create_new(self) -> Self {
        match self {
            Self::Staged(staged) => Self::Staged(staged.create_new()),
            Self::InPlace { path, .. } => Self::InPlace {
                path,
                create_new: true,
            },
        }
    }

    /// Writes at the path from the start, not beside it: a recording cut short by a fault or
    /// a crash is then there to keep, and a dropped encoder patches a WAV's or AIFF's header
    /// to the frames written. A refusal of an existing path stays; without one, an existing
    /// file is truncated at the open, and when the encoder cannot begin after it the file is
    /// removed, not left emptied.
    #[must_use]
    pub fn in_place(self) -> Self {
        match self {
            Self::Staged(staged) => Self::at(staged.target(), true, staged.refuses_existing()),
            in_place @ Self::InPlace { .. } => in_place,
        }
    }

    /// The same kind of target, with the same refusal, at another path.
    pub(crate) fn with_path(&self, path: &Path) -> Self {
        Self::at(
            path,
            matches!(self, Self::InPlace { .. }),
            self.refuses_existing(),
        )
    }

    fn refuses_existing(&self) -> bool {
        match self {
            Self::Staged(staged) => staged.refuses_existing(),
            Self::InPlace { create_new, .. } => *create_new,
        }
    }

    fn at(path: &Path, in_place: bool, refuses: bool) -> Self {
        let target = if in_place {
            Self::InPlace {
                path: path.to_path_buf(),
                create_new: false,
            }
        } else {
            Self::Staged(Staged::new(path))
        };
        if refuses { target.create_new() } else { target }
    }

    /// The path the file lands at.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Staged(staged) => staged.target(),
            Self::InPlace { path, .. } => path,
        }
    }
}

impl From<Staged> for DiskTarget {
    fn from(staged: Staged) -> Self {
        Self::Staged(staged)
    }
}

impl From<&Path> for DiskTarget {
    fn from(path: &Path) -> Self {
        Staged::new(path).into()
    }
}

impl From<&PathBuf> for DiskTarget {
    fn from(path: &PathBuf) -> Self {
        Staged::new(path).into()
    }
}

impl From<PathBuf> for DiskTarget {
    fn from(path: PathBuf) -> Self {
        Staged::new(&path).into()
    }
}

impl From<&str> for DiskTarget {
    fn from(path: &str) -> Self {
        Staged::new(Path::new(path)).into()
    }
}
