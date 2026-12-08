//! What a plugin's handle answers about a parameter: one value as a read states
//! it ([`PluginValue`]) and why a question has no answer ([`ParamAskError`]).

use thiserror::Error;
use tutti_units::Normalized;

/// Why a question about a parameter has no answer from the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Error)]
pub enum ParamAskError {
    /// The plugin is lost, or its hosting ended before it answered.
    #[error("the plugin is lost")]
    Lost,
    /// The plugin was asked and did not answer in time: out of process the
    /// query deadline passed. (In process the question waits for the main
    /// thread, and the session's own deadline ends it.)
    #[error("the plugin did not answer in time")]
    Stalled,
    /// The hosting's queue is full: the question was refused and the plugin
    /// was not asked.
    #[error("the hosting's queue is full; the plugin was not asked")]
    Busy,
    /// The plugin has no answer: it does not declare the parameter, or its
    /// format has no such conversion for it.
    #[error("the plugin has no answer")]
    Unsupported,
}

/// One parameter as a read answers it: the value the plugin holds beside the
/// host's newest write it has not applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginValue {
    /// The plugin's own value.
    pub plugin: Normalized,
    /// The host's newest write no block has applied, if there is one.
    pub pending: Option<Normalized>,
}

impl PluginValue {
    /// A plugin's value with no write pending.
    #[must_use]
    pub const fn new(plugin: Normalized) -> Self {
        Self {
            plugin,
            pending: None,
        }
    }

    /// What the host wants the parameter to be: the pending write, else the
    /// plugin's value.
    #[must_use]
    pub fn wanted(self) -> Normalized {
        self.pending.unwrap_or(self.plugin)
    }
}
