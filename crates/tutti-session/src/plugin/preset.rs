//! A plugin's presets as calls the app awaits: [`Session::load_preset`] and
//! [`Session::load_preset_file`] hand back a [`PluginCall`], a future that
//! resolves when the plugin has answered, in both hostings alike, as
//! [`Session::restore_state`]'s does.
//!
//! A plugin that has no preset with the id answers
//! [`PresetError::Unlisted`], one that declines a preset it has
//! [`PresetError::Refused`]. A preset the plugin took leaves a note in the
//! plugin part's inbox, and the next [`update`](Session::update) reads the
//! plugin's parameters again.

use std::path::PathBuf;

use tutti_graph_node::NodeKey;
use tutti_platform::Instant;
use tutti_plugin_types::{Answer, MainThreadMarker, PresetError, PresetId, PresetSupport};

use super::{AnyPlugin, HostedPlugin, PluginCall, Race};
use crate::{AppKey, Clock, Key, KeyError, ListedPreset, Session};

/// Why [`Session::load_preset`] or [`Session::load_preset_file`] made no value:
/// nothing is sent to the plugin.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PresetStartError<K> {
    /// The key names no hosted plugin.
    #[error(transparent)]
    Key(#[from] KeyError<K>),
    /// The preset was listed by another plugin instance than the key's.
    #[error("the preset was listed by another plugin")]
    OtherPlugin,
    /// The plugin takes no preset file: its
    /// [`support`](crate::PluginPresets::support) is not
    /// [`LoadByPath`](PresetSupport::LoadByPath).
    #[error("the plugin takes no preset file")]
    Unsupported,
}

/// `f32` because a plugin format is `f32` at its FFI.
impl<K: AppKey, C: Clock<Float = f32>> Session<K, C> {
    /// The listed `preset`, to load into the plugin declared under `key`: a
    /// [`PluginCall`] to await. The preset must be one the key's own plugin
    /// listed: the check compares the plugin instance that listed it with the
    /// key's. A crash recovery, a reload and a replace each load the plugin
    /// again, which is another instance, so a preset listed before one is
    /// refused after it as [`PresetStartError::OtherPlugin`]: list again from
    /// the key's plugin.
    ///
    /// The load makes the host's parameter writes made before it stale. The
    /// plugin loads the preset whatever becomes of the future, and the session's
    /// mirror of the plugin's parameters follows at the next
    /// [`update`](Session::update) after the plugin answered, so a read between
    /// the two is the old one. A [`TimedOut`](crate::PeerError::TimedOut) call
    /// may have loaded the preset.
    ///
    /// # Errors
    ///
    /// [`PresetStartError::Key`] when `key` names no hosted plugin;
    /// [`PresetStartError::OtherPlugin`] when `preset` was listed by another
    /// plugin (nothing is sent).
    pub fn load_preset(
        &self,
        key: &K,
        preset: &ListedPreset,
    ) -> Result<PluginCall<(), PresetError>, PresetStartError<K>> {
        let node = self.plugin_key(key)?;
        let hosted = self
            .hosted_at(&node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        if preset.plugin != hosted.handle.instance() {
            return Err(PresetStartError::OtherPlugin);
        }
        Ok(self.loading_preset(node.erase(), hosted, preset.id()))
    }

    /// The preset file at `path`, to load into the plugin declared under `key`
    /// (a plugin whose [`support`](crate::PluginPresets::support) is
    /// [`LoadByPath`](PresetSupport::LoadByPath), CLAP), as
    /// [`load_preset`](Self::load_preset) does.
    ///
    /// # Errors
    ///
    /// [`PresetStartError::Key`] when `key` names no hosted plugin;
    /// [`PresetStartError::Unsupported`] when the plugin takes no preset file,
    /// as one that lists its presets does (nothing is sent).
    pub fn load_preset_file(
        &self,
        key: &K,
        path: impl Into<PathBuf>,
    ) -> Result<PluginCall<(), PresetError>, PresetStartError<K>> {
        let node = self.plugin_key(key)?;
        let hosted = self
            .hosted_at(&node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        if hosted.handle.preset_support() != PresetSupport::LoadByPath {
            return Err(PresetStartError::Unsupported);
        }
        Ok(self.loading_preset(node.erase(), hosted, &PresetId::Location(path.into())))
    }

    /// The preset the plugin hosted at `node` says is loaded, when it will say:
    /// not every format has the query, and the plugin may decline. Never "the
    /// first one". A node with no plugin, or a plugin that is gone, answers
    /// `None`.
    pub fn current_preset(
        &self,
        node: &Key<AnyPlugin>,
        main: MainThreadMarker,
    ) -> Option<PresetId> {
        self.hosted_at(node).ok()?.handle.current_preset(main)
    }

    /// The load of the preset `id` into the plugin `hosted` at `node`, asked
    /// now.
    pub(super) fn loading_preset(
        &self,
        node: NodeKey,
        hosted: &HostedPlugin,
        id: &PresetId,
    ) -> PluginCall<(), PresetError> {
        let ask = hosted.ask(self.plugins.now);
        let race = Race::of(
            hosted,
            &self.plugins.timer,
            Instant::now(),
            hosted.timeouts().state,
        );
        let answer = match hosted.handle.load_preset(id) {
            Ok(answer) => self.followed(node, hosted, ask, answer, Vec::new(), None),
            // Nothing was sent: the epoch stands.
            Err(refused) => Answer::ready(Err(refused)),
        };
        PluginCall::new(answer, race)
    }
}
