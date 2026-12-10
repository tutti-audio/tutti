//! A temporary file beside a target, for a write that puts the target in place whole.

use std::ffi::OsString;
use std::io;
use std::path::Path;

use tempfile::{Builder, NamedTempFile};

#[cfg_attr(unix, path = "temp/unix.rs")]
#[cfg_attr(not(unix), path = "temp/other.rs")]
mod seam;

/// A new, empty temporary file in `target`'s directory, named after `target`.
///
/// A file written there and [`persist`](NamedTempFile::persist)ed over `target`
/// replaces it whole: the rename stays within one directory, so a reader sees the old
/// file or the new one, never a part. The caller writes, syncs
/// ([`as_file`](NamedTempFile::as_file)`().sync_all()`) and persists; dropping the
/// [`NamedTempFile`] removes the file.
///
/// - The name is random (`.<target's name>.<random>.tmp`), so two writers of one target
///   never share one, and a file or symlink planted at a guessed name is never opened.
/// - The file is created at the mode `std::fs::write` gives under the umask (`0o666`
///   masked), not `tempfile`'s private `0o600`, so the persisted file has the mode of a
///   file written in place.
/// - [`persist`](NamedTempFile::persist) replaces what is at `target`, a symlink
///   included (the link is replaced, never written through);
///   [`persist_noclobber`](NamedTempFile::persist_noclobber) fails with
///   [`AlreadyExists`](io::ErrorKind::AlreadyExists) instead and hands the file back.
/// - A bare file name (`out.wav`) is beside the working directory.
///
/// ```
/// use std::io::Write;
/// use tutti_platform::temp_beside;
///
/// # fn main() -> std::io::Result<()> {
/// let dir = tempfile::tempdir()?;
/// let target = dir.path().join("out.txt");
/// let mut tmp = temp_beside(&target)?;
/// tmp.write_all(b"whole")?;
/// tmp.as_file().sync_all()?;
/// tmp.persist(&target)?;
/// assert_eq!(std::fs::read(&target)?, b"whole");
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`InvalidInput`](io::ErrorKind::InvalidInput) if `target` names no file (it ends in
/// `..` or is a root); any error of creating the file (a missing directory included).
pub fn temp_beside(target: &Path) -> io::Result<NamedTempFile> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the target names no file"))?;
    let mut prefix = OsString::from(".");
    prefix.push(name);
    prefix.push(".");
    let mut builder = Builder::new();
    builder.prefix(&prefix).suffix(".tmp");
    seam::create_at_umask_mode(&mut builder);
    builder.tempfile_in(directory_of(target))
}

/// The directory a file at `path` lies in: its parent, or `.` for a bare name, whose
/// parent is the empty path that no directory call accepts.
fn directory_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(test)]
mod tests;
