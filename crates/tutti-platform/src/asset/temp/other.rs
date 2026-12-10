//! Elsewhere: the file has the platform's default permissions.

use tempfile::Builder;

pub(super) fn create_at_umask_mode(_builder: &mut Builder<'_, '_>) {}
