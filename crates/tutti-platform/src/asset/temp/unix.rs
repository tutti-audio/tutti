//! Unix: the file is created at `0o666`, which the umask narrows as it does for
//! `std::fs::write`.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use tempfile::Builder;

pub(super) fn create_at_umask_mode(builder: &mut Builder<'_, '_>) {
    builder.permissions(Permissions::from_mode(0o666));
}
