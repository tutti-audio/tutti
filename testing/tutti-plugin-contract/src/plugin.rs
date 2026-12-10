//! Where the shared plugin is, per format. It is one cdylib; a format whose
//! host dispatches on the extension gets a link to it under that extension.

use std::path::PathBuf;

use tutti_plugin_types::PluginFormat;

use crate::Format;

#[cfg(target_os = "macos")]
pub use tutti_fixtures::au_bundle;
pub use tutti_fixtures::{bundle_of, vst3_cpp_module, vst3_module};

/// The library, as cargo built it.
#[must_use]
pub fn library() -> PathBuf {
    tutti_fixtures::cdylib("tutti_shared_plugin", "tutti-shared-plugin")
}

/// The library published as `.clap`.
#[must_use]
pub fn clap() -> PathBuf {
    tutti_fixtures::publish_with_extension(&library(), "clap")
}

/// The shared plugin's file as a plugin server or an in-process load opens it for
/// `F`: the bundle for VST3, the module otherwise.
#[must_use]
pub fn plugin_file<F: Format>() -> PathBuf {
    match F::FORMAT {
        PluginFormat::Vst3 => bundle_of(&F::module()),
        _ => F::module(),
    }
}
