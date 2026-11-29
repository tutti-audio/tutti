//! A plugin's state as calls the app awaits: [`Session::save_state`] and
//! [`Session::restore_state`] hand back a [`SaveState`] and a [`RestoreState`],
//! futures that resolve when the plugin has answered, in both hostings alike.
//!
//! A plugin in this process answers on its main thread: at once when the call
//! is made there, else at the session's next main-thread tick, the first one
//! included, and a call that finds no answer by the state timeout resolves to
//! [`PeerError::TimedOut`]. A plugin in a `plugin-server` process answers at
//! the server's reply or at the bridge's deadline. Neither needs
//! [`Session::update`] to run: the futures are `Send`, and any thread awaits
//! them. There is no blocking form.
//!
//! A save is pure data ([`Saved`]: the plugin's [`PeerState`] and the parameter
//! writes the state does not hold yet). A restore that landed leaves a note
//! in the plugin part's inbox, and the next [`update`](Session::update) reads
//! the plugin's parameters again and, for a plugin in a server, loads the
//! state into its editor-only in-process instance (an Audio Unit's): **the
//! session's mirror of the parameters follows at the next update after the
//! future resolves**, so a read made between the two is the old one.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tutti_graph::NodeKey;
use tutti_plugin_host::PluginHandle;
use tutti_plugin_types::{PluginRef, PluginState, StateError, StateUse};
use tutti_units::{Normalized, ParamId};

use super::inbox::Post;
use super::{AnyPlugin, Awaiting, Gate, HostedPlugin, Race};
use crate::{
    AppKey, Clock, Key, KeyError, NoSuchNode, OtherPeer, PeerError, PeerState, SavedPeer, Session,
};

/// A plugin's saved state: the [`PeerState`] its own bytes make, and the
/// parameter writes the host made that those bytes do not hold yet.
///
/// A save never waits for a block ([`Session::save_state`]): a write a block has
/// not applied is stated in [`pending`](Self::pending), the newest value of each
/// parameter, and [`Session::restore_state`] replays it after the load, so the
/// plugin ends on what the host wanted. A state with nothing pending is one the
/// plugin's bytes hold whole.
///
/// **The one gap.** A change the plugin made itself (its editor, its own
/// automation) whose report has not reached the host yet is not in the host's
/// record: replaying a pending write over it can overwrite it, by one report's
/// latency. The record follows the plugin's reports.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Saved {
    state: PeerState,
    pending: Vec<(ParamId, Normalized)>,
}

impl Saved {
    /// `state` with nothing pending.
    #[must_use]
    pub fn new(state: PeerState) -> Self {
        Self::with_pending(state, Vec::new())
    }

    /// `state` with the writes it does not hold yet, to replay after a load.
    #[must_use]
    pub fn with_pending(state: PeerState, pending: Vec<(ParamId, Normalized)>) -> Self {
        Self { state, pending }
    }

    /// The plugin's own state.
    #[must_use]
    pub fn state(&self) -> &PeerState {
        &self.state
    }

    /// The newest unapplied host write of each parameter: what a restore replays
    /// after the load.
    #[must_use]
    pub fn pending(&self) -> &[(ParamId, Normalized)] {
        &self.pending
    }

    /// The plugin's own state, with the pending writes dropped.
    #[must_use]
    pub fn into_state(self) -> PeerState {
        self.state
    }
}

/// Why [`Session::restore_state`] made no value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StateStartError<K> {
    /// The key names no hosted plugin.
    #[error(transparent)]
    Key(#[from] KeyError<K>),
    /// The state was saved from another peer: nothing is sent to the plugin.
    #[error(transparent)]
    OtherPeer(OtherPeer),
}

/// A plugin's state being saved ([`Session::save_state`]): resolves to the
/// [`Saved`] state, or to why the plugin gave none.
///
/// `Send`, and the same in both hostings: a plugin in this process answers at
/// the main thread's next tick (at once when the call was made on it), one in a
/// plugin server at the server's reply. A save never waits for a block: it
/// states the parameter writes no block has applied beside the bytes.
///
/// Dropping it drops the answer; a save changes nothing in the plugin.
///
/// ```
/// fn send<T: Send>() {}
/// send::<tutti_session::SaveState>();
/// send::<tutti_session::RestoreState>();
/// send::<tutti_session::LoadPreset>();
/// ```
///
/// # Errors
///
/// The [`PeerError`] of the plugin's [`StateError`]:
/// [`Disconnected`](PeerError::Disconnected) when it is gone or its hosting
/// ended, [`TimedOut`](PeerError::TimedOut) when it did not answer in time,
/// [`Unsupported`](PeerError::Unsupported) when it has no state route,
/// [`Refused`](PeerError::Refused) with its own error otherwise (busy, refused
/// the state, too large); [`Released`](PeerError::Released) when its node was
/// removed or its plugin replaced before it answered.
#[must_use = "a save is answered only when it is awaited"]
#[derive(Debug)]
pub struct SaveState {
    pub(super) call: Awaiting<PluginState, StateError>,
    plugin: Option<PluginRef>,
}

/// # Panics
///
/// When polled again after it returned `Ready`.
impl Future for SaveState {
    type Output = Result<Saved, PeerError<StateError>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut this.call).poll(cx).map_ok(|state| {
            let plugin = this
                .plugin
                .take()
                .expect("a future is not polled once ready");
            Saved::with_pending(PeerState::of_plugin(plugin, state.bytes), state.pending)
        })
    }
}

/// A saved state being put back into a plugin ([`Session::restore_state`]):
/// resolves once the plugin has taken it and the writes the state did not hold
/// were sent, or to why it did not.
///
/// `Send`, and the same in both hostings, as [`SaveState`] is. The restore
/// makes the host's parameter writes made before it stale; the pending writes
/// of the state are sent after it, each as any write is: one the plugin does
/// not answer for is owed, one it refuses is told. **The session's mirror of
/// the plugin's parameters follows at the next
/// [`update`](Session::update) after the future resolves.**
///
/// Dropped after the call was sent, it is not recalled: **the plugin may still
/// apply the state**, and the session's mirror is stale until the parameters
/// are read again.
///
/// # Errors
///
/// As [`SaveState`]: [`Refused`](PeerError::Refused) carries
/// [`StateError::Rejected`] when the plugin declined the state.
#[must_use = "a restore is answered only when it is awaited"]
#[derive(Debug)]
pub struct RestoreState {
    pub(super) call: Awaiting<(), StateError>,
    landing: Option<Restoring>,
}

/// What a restore does once the plugin took the state.
#[derive(Debug)]
struct Restoring {
    landing: Landing,
    saved: Saved,
    /// The plugin's handle and its write ledger, which the pending writes are
    /// replayed through once the state has loaded: the one write path.
    handle: PluginHandle,
    writes: Arc<crate::value::WriteLedger>,
}

/// # Panics
///
/// When polled again after it returned `Ready`.
impl Future for RestoreState {
    type Output = Result<(), PeerError<StateError>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut this.call).poll(cx).map_ok(|()| {
            let Restoring {
                landing,
                saved,
                handle,
                writes,
            } = this
                .landing
                .take()
                .expect("a future is not polled once ready");
            // The writes the state does not hold, after it: the load made every
            // write before it stale, so these are the plugin's wanted values.
            writes.send_each(&handle, saved.pending());
            landing.land(Some(saved.into_state()));
        })
    }
}

/// Where a plugin took a state or a preset: the note it leaves in the plugin
/// part's inbox, which `Phase::Plugins` lands at the next update.
#[derive(Debug)]
pub(super) struct Landing {
    post: Post,
    node: NodeKey,
    /// The plugin instance the call was made on: a note of a plugin the node
    /// no longer hosts lands nowhere.
    gate: Gate,
    /// Whether the plugin runs in a plugin server, whose editor-only instance
    /// loads the state.
    served: bool,
}

impl Landing {
    pub(super) fn of<K: AppKey, C: Clock>(
        session: &Session<K, C>,
        node: NodeKey,
        hosted: &HostedPlugin,
    ) -> Self {
        Self {
            post: session.plugins.inbox.post(),
            node,
            gate: hosted.gate.clone(),
            served: !hosted.runs_in_process(),
        }
    }

    /// Leaves the note: the plugin's parameters are to be read again, and
    /// `state`, when the plugin runs in a server, is for its editor-only
    /// instance.
    pub(super) fn land(self, state: Option<PeerState>) {
        let Self {
            post,
            node,
            gate,
            served,
        } = self;
        post.landed(node, gate, state.filter(|_| served));
    }
}

/// `f32` because a plugin format is `f32` at its FFI.
impl<K: AppKey, C: Clock<Float = f32>> Session<K, C> {
    /// The state of the plugin declared under `key`, to save for `state_use`
    /// ([`StateUse::Project`] is the state a project keeps): a [`SaveState`]
    /// to await.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when `key` names no hosted plugin
    /// ([`plugin_key`](Self::plugin_key)).
    pub fn save_state(&self, key: &K, state_use: StateUse) -> Result<SaveState, KeyError<K>> {
        let node = self.plugin_key(key)?;
        let hosted = self
            .hosted_at(&node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        Ok(self.saving(hosted, state_use))
    }

    /// Puts `saved` back into the plugin declared under `key`: its state, then
    /// its pending writes, in the one call: a [`RestoreState`] to await.
    ///
    /// # Errors
    ///
    /// [`StateStartError::Key`] when `key` names no hosted plugin;
    /// [`StateStartError::OtherPeer`] when `saved` was saved from another peer
    /// than this plugin (nothing is sent).
    pub fn restore_state(&self, key: &K, saved: Saved) -> Result<RestoreState, StateStartError<K>> {
        let node = self.plugin_key(key)?;
        let hosted = self
            .hosted_at(&node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        self.restoring(node.erase(), hosted, saved)
            .map_err(StateStartError::OtherPeer)
    }

    /// The save of the plugin `hosted`, asked now.
    pub(super) fn saving(&self, hosted: &HostedPlugin, state_use: StateUse) -> SaveState {
        let asked = tutti_platform::Instant::now();
        let race = Race::of(hosted, &self.plugins.timer, asked, hosted.timeouts().state);
        SaveState {
            call: Awaiting::new(hosted.handle.save_state(state_use), race),
            plugin: Some(hosted.plugin.clone()),
        }
    }

    /// The restore of `saved` into the plugin `hosted` at `node`, asked now.
    ///
    /// # Errors
    ///
    /// [`OtherPeer`] when `saved` was saved from another peer than the plugin.
    pub(super) fn restoring(
        &self,
        node: NodeKey,
        hosted: &HostedPlugin,
        saved: Saved,
    ) -> Result<RestoreState, OtherPeer> {
        saved
            .state()
            .check_for(&SavedPeer::Plugin(hosted.plugin.clone()))?;
        let asked = tutti_platform::Instant::now();
        let race = Race::of(hosted, &self.plugins.timer, asked, hosted.timeouts().state);
        let call = Awaiting::new(hosted.handle.load_state(saved.state().bytes()), race);
        Ok(RestoreState {
            call,
            landing: Some(Restoring {
                landing: Landing::of(self, node, hosted),
                saved,
                handle: hosted.handle.clone(),
                writes: Arc::clone(&hosted.writes),
            }),
        })
    }

    /// The record of the plugin hosted at `node`.
    pub(super) fn hosted_at(&self, node: &Key<AnyPlugin>) -> Result<&HostedPlugin, NoSuchNode> {
        let node: NodeKey = node.erase();
        self.graph
            .plugins
            .get(&node)
            .ok_or_else(|| NoSuchNode::new(node))
    }
}
