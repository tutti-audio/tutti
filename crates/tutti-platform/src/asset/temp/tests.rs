use std::io::{ErrorKind, Write};
use std::path::Path;

use super::{directory_of, temp_beside};

#[cfg(unix)]
mod unix;

fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_bare_name_lies_in_the_working_directory_and_a_path_in_its_parent() {
    assert_eq!(directory_of(Path::new("out.wav")), Path::new("."));
    assert_eq!(directory_of(Path::new("a/out.wav")), Path::new("a"));
    assert_eq!(directory_of(Path::new("/out.wav")), Path::new("/"));
}

#[test]
fn a_target_that_names_no_file_is_invalid_input() {
    for target in ["..", "/", ""] {
        let err = temp_beside(Path::new(target)).expect_err(target);
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "{target:?}");
    }
}

#[test]
fn the_temporary_lies_in_the_targets_directory_and_is_not_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.wav");
    let tmp = temp_beside(&target).unwrap();
    assert_eq!(tmp.path().parent(), Some(dir.path()));
    assert_ne!(tmp.path(), target);
    assert!(!target.exists());
    let name = tmp.path().file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with(".a.wav.") && name.ends_with(".tmp"),
        "{name}"
    );
}

#[test]
fn a_bare_name_gets_its_temporary_in_the_working_directory() {
    let tmp = temp_beside(Path::new("out.wav")).unwrap();
    let path = tmp.path().to_path_buf();
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(path.parent(), Some(cwd.as_path()));
    assert!(
        std::fs::metadata(&path).is_ok(),
        "{path:?} is in the working directory"
    );
    drop(tmp);
    assert!(std::fs::metadata(&path).is_err());
}

#[test]
fn two_temporaries_of_one_target_differ() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.wav");
    let (a, b) = (temp_beside(&target).unwrap(), temp_beside(&target).unwrap());
    assert_ne!(a.path(), b.path());
}

#[test]
fn dropping_the_temporary_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = temp_beside(&dir.path().join("a.wav")).unwrap();
    assert_eq!(names(dir.path()).len(), 1);
    drop(tmp);
    assert!(names(dir.path()).is_empty());
}

#[test]
fn a_persisted_temporary_replaces_the_target_whole_and_leaves_only_it() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.wav");
    std::fs::write(&target, b"old").unwrap();
    let mut tmp = temp_beside(&target).unwrap();
    tmp.write_all(b"new").unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    tmp.persist(&target).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert_eq!(names(dir.path()), ["a.wav"]);
}

/// The refusal a write that must not replace relies on: `persist_noclobber` over an
/// existing file fails `AlreadyExists`, leaves its bytes, and returns the whole
/// temporary.
#[test]
fn persist_noclobber_over_an_existing_file_is_refused_and_returns_the_temporary() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a.wav");
    std::fs::write(&target, b"mine").unwrap();
    let mut tmp = temp_beside(&target).unwrap();
    tmp.write_all(b"theirs").unwrap();
    let err = tmp.persist_noclobber(&target).expect_err("must refuse");
    assert_eq!(err.error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    assert_eq!(std::fs::read(err.file.path()).unwrap(), b"theirs");
}
