//! [`ToFile`]: a path, what is written there, and what happens to what is at it.

use crate::{DiskTarget, EncoderOptions, Encoding, FileEncoder, Format, Result};
use std::path::{Path, PathBuf};

/// A file: the path it lands at, the [`Encoding`] it is written as, and what happens to what
/// is at the path ([`DiskTarget`]).
///
/// `ToFile::new(path)` names the file and nothing else. The encoding is the one
/// [`encoding`](Self::encoding) states; without it the format is the path's extension
/// ([`Format::from_extension`]) at the call that writes, which fails with
/// [`EncodeError::UnknownExtension`](crate::EncodeError::UnknownExtension) for an extension no
/// enabled format has, before anything is created.
///
/// An existing file is replaced by default; the file is written beside its path and put in
/// place when whole. [`create_new`](Self::create_new) refuses an existing file
/// ([`EncodeError::Exists`](crate::EncodeError::Exists)), and [`in_place`](Self::in_place)
/// writes at the path from the start (a recording's file: it truncates an existing path when
/// opened, and refuses it only under `create_new`).
#[derive(Debug, Clone, PartialEq)]
#[must_use = "a destination does nothing until `write` or a `Chain` takes it"]
pub struct ToFile {
    target: DiskTarget,
    encoding: Option<Encoding>,
}

impl ToFile {
    /// A file at `path`, written as its extension says, staged and replacing an existing path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            target: DiskTarget::from(path.into()),
            encoding: None,
        }
    }

    /// Writes the file as `encoding`, whatever the extension says. The last one stated wins.
    pub fn encoding(mut self, encoding: Encoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

    /// Refuses a path that already exists instead of replacing it.
    pub fn create_new(mut self) -> Self {
        self.target = self.target.create_new();
        self
    }

    /// Writes the file at its path from the start, not beside it.
    pub fn in_place(mut self) -> Self {
        self.target = self.target.in_place();
        self
    }

    /// A file like this one at another `path`: the same format and resample, `create_new` and
    /// `in_place`. Its channels are its source's and its dither seed is its own, so a main
    /// output's channel set or seed is not copied onto a sibling.
    pub fn with_path(&self, path: impl Into<PathBuf>) -> Self {
        let target = self.target.with_path(&path.into());
        Self {
            target,
            encoding: self.encoding.as_ref().map(Encoding::for_another_file),
        }
    }

    /// Where the file lands.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.target.path()
    }

    /// The encoding the file is written as: the stated one, else the path's extension's format
    /// with the encoding's defaults.
    ///
    /// # Errors
    ///
    /// [`EncodeError::UnknownExtension`](crate::EncodeError::UnknownExtension) when none is
    /// stated and the path's extension names no format this build writes.
    pub fn resolve(&self) -> Result<Encoding> {
        match &self.encoding {
            Some(encoding) => Ok(encoding.clone()),
            None => Ok(Encoding::new(Format::from_path(self.path())?)),
        }
    }

    /// The file, begun with `options`' length and `encoding`'s seed.
    pub(crate) fn create(
        &self,
        encoding: &Encoding,
        options: EncoderOptions<'_>,
    ) -> Result<FileEncoder> {
        let options = match encoding.seed() {
            Some(seed) => options.dither_seed(seed),
            None => options,
        };
        options.file(self.target.clone()).create()
    }
}
