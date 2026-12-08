//! A file written beside its target and put in place when whole.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use thiserror::Error;

use crate::monotonic_ns;

/// A file to be written beside a target path, and put in place when whole.
///
/// A `Staged` is a value: it names the target and whether to refuse an existing one, and
/// holds no file. [`open`](Self::open) chooses the temporary's name and creates it, so two
/// clones of one `Staged` open two distinct temporaries.
///
/// This is how a path [`WriteTarget`](crate::WriteTarget) is written: the bytes go
/// to a temporary in the target's directory, so the rename is within one file
/// system and the target holds either what it held before or the whole new
/// file, never a part. [`open`](Self::open) creates the temporary and hands out
/// the [`StagedFile`] that owns it.
///
/// - The temporary's name, chosen at `open`, carries the target's name, a process-wide counter (two
///   stagings in one process never share a name) and the wall clock's
///   nanoseconds (two processes staging one target do not share one, unless
///   they stage in the same nanosecond with the same count).
/// - The commit replaces an existing target by default, as [`std::fs::write`]
///   does; a symlink at the target is replaced, not followed, and the new file
///   has the default permissions. With [`create_new`](Self::create_new) it
///   refuses an existing target instead.
///
/// ```
/// use std::io::Write;
/// use tutti_platform::Staged;
///
/// # fn main() -> std::io::Result<()> {
/// let dir = tempfile::tempdir()?;
/// let target = dir.path().join("out.txt");
/// let mut file = Staged::new(&target).open()?;
/// file.write_all(b"whole")?;
/// file.commit().map_err(|e| e.into_source())?;
/// assert_eq!(std::fs::read(&target)?, b"whole");
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Staged {
    target: PathBuf,
    create_new: bool,
}

impl Staged {
    /// A staging for `target`: nothing is created until [`open`](Self::open).
    pub fn new(target: &Path) -> Self {
        Self {
            target: target.to_path_buf(),
            create_new: false,
        }
    }

    /// Makes the commit refuse a target that exists, whatever it is (a file, a
    /// directory, a symlink), instead of replacing it.
    ///
    /// The refusal is atomic: the commit is a hard link of the temporary to
    /// the target, which the file system refuses when the target exists, so a
    /// file that appears between the staging and the commit is refused too. A
    /// file system without hard links fails the commit and never overwrites.
    #[must_use]
    pub fn create_new(mut self) -> Self {
        self.create_new = true;
        self
    }

    /// Whether the commit refuses an existing target ([`create_new`](Self::create_new)).
    #[must_use]
    pub fn refuses_existing(&self) -> bool {
        self.create_new
    }

    /// The path the file is put in place at.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Creates the temporary and opens it for writing.
    ///
    /// # Errors
    ///
    /// The file system's error when the file cannot be created, or
    /// [`io::ErrorKind::AlreadyExists`] if one is at the temporary's name.
    pub fn open(self) -> io::Result<StagedFile> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = self
            .target
            .file_name()
            .map_or_else(|| "export".to_owned(), |n| n.to_string_lossy().into_owned());
        let nanos = monotonic_ns();
        let count = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = self
            .target
            .with_file_name(format!(".{name}.{nanos}.{count}.tmp"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        Ok(StagedFile {
            file: Some(file),
            temp,
            staged: self,
            keep: Arc::default(),
        })
    }
}

/// The open temporary of a [`Staged`]: written like a file, put in place by
/// [`commit`](Self::commit), and removed if dropped first.
///
/// It is unbuffered and implements [`Write`] and [`Seek`]; a caller that
/// writes in small pieces wraps it in a [`BufWriter`](std::io::BufWriter) and
/// takes it back with `into_inner` before the commit. The commit owns the file,
/// so it runs only once the file is closed (an open file cannot be renamed on
/// Windows) and only on a file this staging made. A leftover that cannot be
/// removed on drop is logged, not an error: the write's outcome is already
/// decided. A failed commit keeps the file ([`StagedCommitError`]).
#[derive(Debug)]
#[must_use = "a staged file is removed when dropped; commit it"]
pub struct StagedFile {
    /// `None` only inside `commit` and `drop`, once the file is closed.
    file: Option<File>,
    /// The temporary's path; empty once renamed away.
    temp: PathBuf,
    staged: Staged,
    /// Set when the file is to outlive the drop: a failed commit's, or a
    /// [`keep`](Self::keep).
    keep: Arc<AtomicBool>,
}

impl StagedFile {
    /// The temporary's path.
    pub fn temp(&self) -> &Path {
        &self.temp
    }

    /// Closes the file as it is and leaves it at its temporary path, returned
    /// here: it is the caller's to move or delete, and nothing removes it. The
    /// target is untouched.
    ///
    /// For a write that failed part way: the bytes written so far are the
    /// caller's to keep. The file is synced on a best effort, and a failure of
    /// the sync is not reported.
    pub fn keep(mut self) -> PathBuf {
        if let Some(file) = &self.file {
            let _ = file.sync_all();
        }
        self.keep.store(true, Ordering::Release);
        std::mem::take(&mut self.temp)
    }

    /// A handle that makes the drop of this file leave it, for a writer that
    /// owns the file and can lose it to an error ([`StagedKeep::keep`]).
    pub fn keeper(&self) -> StagedKeep {
        StagedKeep(Arc::clone(&self.keep))
    }

    fn file(&mut self) -> &mut File {
        self.file.as_mut().expect("the file is open until commit")
    }

    /// Flushes the file to the disk, closes it and puts it in place of the
    /// target, so that after a crash the target holds every byte written.
    ///
    /// # Errors
    ///
    /// A [`StagedCommitError`] when the sync or the move fails (a locked target on
    /// Windows, a permission change, a file system without hard links), or
    /// with [`io::ErrorKind::AlreadyExists`] under
    /// [`create_new`](Staged::create_new) when the target exists. The target is
    /// untouched, and the complete file is **kept** at
    /// [`kept`](StagedCommitError::kept) for the caller to move or delete: the
    /// bytes may be the only copy.
    pub fn commit(mut self) -> Result<(), StagedCommitError> {
        // Kept unless the move succeeds: only an uncommitted drop removes it.
        self.keep.store(true, Ordering::Release);
        let kept = |temp: &Path, source| StagedCommitError {
            kept: temp.to_path_buf(),
            source,
        };
        self.file().sync_all().map_err(|e| kept(&self.temp, e))?;
        self.file = None;
        let temp = &self.temp;
        let Staged { target, create_new } = &self.staged;
        if *create_new {
            std::fs::hard_link(temp, target).map_err(|e| kept(temp, e))?;
            // The target is whole and named; only the extra name is left, and
            // the drop removes it (a failure there is logged, not an error).
            self.keep.store(false, Ordering::Release);
        } else {
            std::fs::rename(temp, target).map_err(|e| kept(temp, e))?;
            // Renamed away: there is nothing for the drop to remove.
            self.temp = PathBuf::new();
        }
        Ok(())
    }
}

/// A handle to a [`StagedFile`] that makes it outlive its drop
/// ([`StagedFile::keeper`]).
///
/// A format writer owns the file's sink and drops it when it fails, so the
/// caller no longer holds the file to [`keep`](StagedFile::keep). The handle is
/// a flag shared with the file that survives that drop: set it before the
/// writer runs, and the drop leaves the file if the writer is lost.
#[derive(Clone, Debug)]
pub struct StagedKeep(Arc<AtomicBool>);

impl StagedKeep {
    /// The file is left at its temporary path when it is dropped, instead of
    /// removed.
    pub fn keep(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// The file is removed when it is dropped again, as if
    /// [`keep`](Self::keep) had not been called.
    pub fn release(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A [`StagedFile::commit`] that failed: the complete file is kept at
/// [`kept`](Self::kept) and the target is untouched.
///
/// The file is the caller's to move or delete; nothing removes it.
#[derive(Debug, Error)]
#[error("could not put the staged file in place; it is kept at {}", kept.display())]
pub struct StagedCommitError {
    kept: PathBuf,
    #[source]
    source: io::Error,
}

impl StagedCommitError {
    /// Where the complete file is kept.
    pub fn kept(&self) -> &Path {
        &self.kept
    }

    /// The kind of the file system's error: [`io::ErrorKind::AlreadyExists`]
    /// when [`create_new`](Staged::create_new) refused an existing target.
    pub fn kind(&self) -> io::ErrorKind {
        self.source.kind()
    }

    /// The file system's error.
    pub fn into_source(self) -> io::Error {
        self.source
    }
}

impl Clone for StagedCommitError {
    /// A copy that keeps the I/O error's kind and message, not its source.
    fn clone(&self) -> Self {
        Self {
            kept: self.kept.clone(),
            source: io::Error::new(self.source.kind(), self.source.to_string()),
        }
    }
}

impl From<&Path> for Staged {
    fn from(target: &Path) -> Self {
        Self::new(target)
    }
}

impl From<PathBuf> for Staged {
    fn from(target: PathBuf) -> Self {
        Self::new(&target)
    }
}

impl From<&PathBuf> for Staged {
    fn from(target: &PathBuf) -> Self {
        Self::new(target)
    }
}

impl From<&str> for Staged {
    fn from(target: &str) -> Self {
        Self::new(Path::new(target))
    }
}

impl Write for StagedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file().flush()
    }
}

impl Seek for StagedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file().seek(pos)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        // Closed first: an open file cannot be removed on Windows.
        self.file = None;
        if self.keep.load(Ordering::Acquire) || self.temp.as_os_str().is_empty() {
            return;
        }
        match std::fs::remove_file(&self.temp) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(
                "platform: could not remove the staged file {}: {e}",
                self.temp.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests;
