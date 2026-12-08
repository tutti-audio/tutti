//! A file written at its path from the start.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// A file written at its path from the start, not beside it ([`Staged`](crate::Staged)'s
/// opposite).
///
/// An `InPlace` is a value: it names the path and whether to refuse an existing file, and holds
/// no file. [`open`](Self::open) creates the file at the path, so a write cut short by a fault
/// or a crash leaves what was written there. Nothing removes the file: it is the caller's once
/// opened, and the caller's drop leaves it.
///
/// By default an existing file is replaced, truncated at once, and a symlink at the path is
/// written through; [`create_new`](Self::create_new) refuses an existing file.
///
/// ```
/// use std::io::Write;
/// use tutti_platform::InPlace;
///
/// # fn main() -> std::io::Result<()> {
/// let dir = tempfile::tempdir()?;
/// let path = dir.path().join("take.bin");
/// let mut file = InPlace::new(&path).create_new().open()?;
/// file.write_all(b"partial")?;
/// drop(file);
/// assert_eq!(std::fs::read(&path)?, b"partial");
/// assert!(InPlace::new(&path).create_new().open().is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct InPlace {
    path: PathBuf,
    create_new: bool,
}

impl InPlace {
    /// A file at `path`, replacing one that exists; nothing is created until
    /// [`open`](Self::open).
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            create_new: false,
        }
    }

    /// Makes the open refuse a path that exists, whatever it is, with
    /// [`io::ErrorKind::AlreadyExists`]: the file system decides, so a file that appears
    /// between two calls is refused too.
    #[must_use]
    pub fn create_new(mut self) -> Self {
        self.create_new = true;
        self
    }

    /// Whether the open refuses an existing path ([`create_new`](Self::create_new)).
    #[must_use]
    pub fn refuses_existing(&self) -> bool {
        self.create_new
    }

    /// The path the file is written at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates the file at its path and opens it for writing.
    ///
    /// # Errors
    ///
    /// The file system's error when the file cannot be created, or
    /// [`io::ErrorKind::AlreadyExists`] under [`create_new`](Self::create_new) when the path
    /// exists.
    pub fn open(self) -> io::Result<File> {
        let mut open = OpenOptions::new();
        open.write(true);
        if self.create_new {
            open.create_new(true);
        } else {
            open.create(true).truncate(true);
        }
        open.open(&self.path)
    }
}

#[cfg(test)]
mod tests;
