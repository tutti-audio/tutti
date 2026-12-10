use std::os::unix::fs::PermissionsExt;

use super::super::temp_beside;

/// The temporary is created at `0o666` under the umask, as `std::fs::write` creates a
/// file, not at the private `0o600`.
#[test]
fn the_temporary_has_the_umask_mode_not_the_private_one() {
    let dir = tempfile::tempdir().unwrap();
    let reference = dir.path().join("reference");
    std::fs::write(&reference, b"").unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode();
    let tmp = temp_beside(&dir.path().join("a.wav")).unwrap();
    assert_eq!(mode(tmp.path()), mode(&reference));
}
