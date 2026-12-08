use std::io::{ErrorKind, Write};

use super::InPlace;

#[test]
fn the_file_is_at_its_path_while_written_and_a_drop_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    let mut file = InPlace::new(&path).open().unwrap();
    file.write_all(b"partial").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"partial");
    drop(file);
    assert_eq!(std::fs::read(&path).unwrap(), b"partial");
}

#[test]
fn the_default_open_truncates_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    std::fs::write(&path, b"old old old").unwrap();
    let mut file = InPlace::new(&path).open().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    file.write_all(b"new").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

#[test]
fn create_new_refuses_an_existing_path_and_leaves_it_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    std::fs::write(&path, b"old").unwrap();
    let error = InPlace::new(&path).create_new().open().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    InPlace::new(&dir.path().join("b.bin"))
        .create_new()
        .open()
        .unwrap();
}
