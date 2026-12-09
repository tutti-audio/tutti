//! Error types returned by plugin loading and processing.

use std::path::PathBuf;
use thiserror::Error;

/// The loading step a [`Vst3Error`] belongs to.
///
/// Re-exported from `tutti-plugin-types`, which shares it across all plugin
/// formats; VST3 uses every phase.
pub use tutti_plugin_types::LoadStage;
use tutti_plugin_types::StateFrameError;

/// Convenience alias for `Result<T, Vst3Error>`.
pub type Result<T> = std::result::Result<T, Vst3Error>;

/// Why a load failed before the plugin could be instantiated.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum LoadCause {
    /// The path does not exist.
    #[error("Plugin file not found")]
    FileNotFound,
    /// The module could not be opened or its factory resolved; the source names the
    /// step, the path and the OS loader's error.
    #[error("the module could not be loaded")]
    Module(#[source] tutti_vst3_ffi::LoadError),
    /// The factory exports no classes.
    #[error("VST3 factory contains no classes")]
    NoClasses,
    /// The factory exports no audio-processor class.
    #[error("No audio processor classes found in VST3")]
    NoAudioClass,
    /// The bundle has no audio class with the requested id.
    #[error("no audio class with id {wanted:?}; this bundle exports {offered:?}")]
    ClassNotFound {
        /// The class id asked for (a [`Uid`](tutti_plugin_types::Uid)'s text).
        wanted: String,
        /// The audio classes the bundle does export, each as its id and name.
        offered: Vec<String>,
    },
    /// The class was created but does not implement `IAudioProcessor`.
    #[error("VST3 plugin does not support IAudioProcessor")]
    NoAudioProcessor,
}

/// Errors produced while loading, initializing, or driving a VST3 plugin.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum Vst3Error {
    /// A file-system or factory-level failure that aborted loading before the
    /// plugin could be instantiated. `stage` pinpoints which step failed.
    #[error("Failed to load plugin at {path}: {stage} - {cause}")]
    LoadFailed {
        /// Bundle or DSO path the host attempted to load.
        path: PathBuf,
        /// Which loading step failed.
        stage: LoadStage,
        /// What went wrong.
        cause: LoadCause,
    },

    /// A plugin call returned a non-OK `tresult` (`pluginterfaces/base/funknown.h`).
    #[error("Plugin error at {stage}")]
    PluginError {
        /// Which step the failing call belonged to.
        stage: LoadStage,
        /// The `tresult` the call answered, by name.
        #[source]
        source: tutti_vst3_ffi::Vst3Error,
    },

    /// An audio bus reports a channel count no layout holds (negative, or
    /// above `u16::MAX`). Refused at load, naming the bus.
    #[error("The plugin's audio {direction} bus {index} reports {channels} channels")]
    BusTooWide {
        /// `"input"` or `"output"`.
        direction: &'static str,
        /// The bus index within its direction.
        index: i32,
        /// The raw `channelCount` the plugin reported.
        channels: i32,
    },

    /// Operation requires the plugin to be in the active (processing) state.
    #[error("Plugin is not active")]
    NotActive,

    /// Feature requested by the host is not supported by this plugin — 64-bit
    /// processing, a prefetch mode, a bus arrangement.
    ///
    /// Editor failures are [`Vst3Error::EditorError`], not this: "the plugin
    /// publishes no view" and "the view refused this platform's window type"
    /// are both editor outcomes a caller handles at the editor call site.
    #[error("Feature not supported: {0}")]
    NotSupported(String),

    /// Opening, embedding, resizing or closing the plugin's native editor
    /// failed — including a plugin that publishes no view at all.
    #[error("Editor error: {0}")]
    EditorError(String),

    /// Parameter index, id, or value fell outside the plugin's allowed range.
    #[error("Invalid parameter: {0}")]
    InvalidParameter(String),

    /// Saving or restoring plugin state failed — truncated data, mismatched
    /// format, or the plugin rejected the stream.
    #[error("State error: {0}")]
    StateError(String),

    /// A saved state passed the host's size limit
    /// ([`MAX_STATE_BYTES`](tutti_plugin_types::MAX_STATE_BYTES)): a stream write, or the two
    /// streams packed. The host refused it; the plugin rejected nothing.
    #[error("State of {bytes} bytes is over the limit")]
    StateTooLarge {
        /// The size that passed the limit.
        bytes: usize,
    },

    /// A saved state carries this host's container magic and the container is malformed.
    /// Which way, is the [`StateFrameError`] variant.
    #[error("State error: {0}")]
    StateFrame(#[from] StateFrameError),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A load failure reads with its stage and the cause's own message, and a
    /// missing class names what the bundle does export.
    #[test]
    fn load_failed_displays_its_cause() {
        let err = Vst3Error::LoadFailed {
            path: PathBuf::from("/x.vst3"),
            stage: LoadStage::Scanning,
            cause: LoadCause::FileNotFound,
        };
        assert!(err.to_string().contains("Plugin file not found"));

        let missing = LoadCause::ClassNotFound {
            wanted: "00000000-00000000-00000000-00000000".into(),
            offered: vec!["11111111-11111111-11111111-11111111 (\"Delay\")".into()],
        };
        let text = missing.to_string();
        assert!(
            text.contains("00000000-00000000") && text.contains("Delay"),
            "{text}"
        );
    }
}
