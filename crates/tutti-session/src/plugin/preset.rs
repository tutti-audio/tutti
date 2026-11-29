//! A plugin's presets as calls the app awaits: [`Session::load_preset`] and
//! [`Session::load_preset_file`] hand back a [`LoadPreset`], a future that
//! resolves when the plugin has answered, in both hostings alike, as
//! [`Session::restore_state`]'s does (see [`RestoreState`](crate::RestoreState)).
//!
//! A plugin that has no preset with the id answers
//! [`PresetError::Unlisted`], one that declines a preset it has
//! [`PresetError::Refused`]. A preset the plugin took leaves a note in the
//! plugin part's inbox, and the next [`update`](Session::update) reads the
//! plugin's parameters again.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use tutti_graph::NodeKey;
use tutti_plugin_types::{MainThreadMarker, PresetError, PresetId, PresetSupport};

use super::state::Landing;
use super::{AnyPlugin, Awaiting, HostedPlugin, Race};
use crate::{AppKey, Clock, Key, KeyError, ListedPreset, PeerError, Session};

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

/// A preset being loaded into a plugin ([`Session::load_preset`],
/// [`Session::load_preset_file`]): resolves once the plugin has taken it, or to
/// why it did not.
///
/// `Send`, and the same in both hostings, as [`SaveState`](crate::SaveState)
/// is. The load makes the host's parameter writes made before it stale.
/// **The session's mirror of the plugin's parameters follows at the next
/// [`update`](Session::update) after the future resolves.**
///
/// Dropped after the call was sent, it is not recalled: **the plugin may still
/// load the preset**, and the session's mirror is stale until the parameters
/// are read again.
///
/// # Errors
///
/// The [`PeerError`] of the plugin's [`PresetError`]:
/// [`Disconnected`](PeerError::Disconnected) when it is gone,
/// [`TimedOut`](PeerError::TimedOut) when it did not answer in time (the preset
/// may have loaded), [`Unsupported`](PeerError::Unsupported) when it has no
/// such operation, [`Refused`](PeerError::Refused) with its own error otherwise
/// ([`Unlisted`](PresetError::Unlisted), [`Refused`](PresetError::Refused), a
/// full queue, a failed server);
/// [`Released`](PeerError::Released) when its node was removed or its plugin
/// replaced before it answered.
#[must_use = "a load is answered only when it is awaited"]
#[derive(Debug)]
pub struct LoadPreset {
    call: Awaiting<(), PresetError>,
    landing: Option<Landing>,
}

/// # Panics
///
/// When polled again after it returned `Ready`.
impl Future for LoadPreset {
    type Output = Result<(), PeerError<PresetError>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut this.call).poll(cx).map_ok(|()| {
            let landing = this
                .landing
                .take()
                .expect("a future is not polled once ready");
            landing.land(None);
        })
    }
}

/// `f32` because a plugin format is `f32` at its FFI.
impl<K: AppKey, C: Clock<Float = f32>> Session<K, C> {
    /// The listed `preset`, to load into the plugin declared under `key`: a
    /// [`LoadPreset`] to await. The preset must be one the key's own plugin
    /// listed: the check compares the plugin instance that listed it with the
    /// key's. A crash recovery, a reload and a replace each load the plugin
    /// again, which is another instance, so a preset listed before one is
    /// refused after it as [`PresetStartError::OtherPlugin`]: list again from
    /// the key's plugin.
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
    ) -> Result<LoadPreset, PresetStartError<K>> {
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
    ) -> Result<LoadPreset, PresetStartError<K>> {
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
    ) -> LoadPreset {
        let asked = tutti_platform::Instant::now();
        let race = Race::of(hosted, &self.plugins.timer, asked, hosted.timeouts().state);
        LoadPreset {
            call: Awaiting::new(hosted.handle.load_preset(id), race),
            landing: Some(Landing::of(self, node, hosted)),
        }
    }
}
