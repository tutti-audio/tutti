//! A plugin's state as calls the app awaits: [`Session::save_state`] and
//! [`Session::restore_state`] hand back a [`SaveState`] and a [`PluginCall`],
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
use std::task::{Context, Poll, Waker};

use tutti_graph_node::NodeKey;
use tutti_platform::Instant;
use tutti_plugin_types::{Answer, PluginRef, PluginState, StateError, StateUse};
use tutti_units::{Normalized, ParamId};

use super::inbox::{Post, Replay};
use super::{AnyPlugin, Ask, Gate, HostedPlugin, PluginCall, Race};
use crate::session::parts::Loop;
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
/// The call is sent when `save_state` is called, not at the first poll, and
/// dropping the future loses only the answer: a save changes nothing in the
/// plugin.
///
/// # Errors
///
/// As [`PluginCall`]: the [`PeerError`] of the plugin's [`StateError`]
/// ([`Unsupported`](PeerError::Unsupported) when it has no state route,
/// [`Refused`](PeerError::Refused) with its own error otherwise: busy, refused
/// the state, too large).
#[must_use = "a save is answered only when it is awaited"]
#[derive(Debug)]
pub struct SaveState {
    pub(super) call: PluginCall<PluginState, StateError>,
    plugin: Option<PluginRef>,
    /// Where a [`StateUse::Project`] save's answer goes as the plugin's last
    /// good state.
    feeds: Option<SaveFeed>,
}

impl Future for SaveState {
    type Output = Result<Saved, PeerError<StateError>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut this.call).poll(cx).map_ok(|state| {
            let plugin = this
                .plugin
                .take()
                .expect("a future is not polled once ready");
            let saved =
                Saved::with_pending(PeerState::of_plugin(plugin, state.bytes), state.pending);
            if let Some(feed) = this.feeds.take() {
                feed.post
                    .saved(feed.node, feed.gate, saved.clone(), feed.ask);
            }
            saved
        })
    }
}

/// Where a [`StateUse::Project`] save's answer is posted: the plugin it was
/// asked of and the ask.
#[derive(Debug)]
struct SaveFeed {
    post: Post,
    node: NodeKey,
    /// The plugin instance the save was asked of.
    gate: Gate,
    ask: Ask,
}

/// Where a plugin took a state or a preset: the note it leaves in the plugin
/// part's inbox, which `Phase::Plugins` lands at the next update.
#[derive(Debug)]
struct Landing {
    post: Post,
    node: NodeKey,
    /// The plugin instance the call was made on: a note of a plugin the node
    /// no longer hosts lands nowhere.
    gate: Gate,
    /// Whether the plugin runs in a plugin server, whose editor-only instance
    /// loads the state.
    served: bool,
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
        Ok(self.saving(node.erase(), hosted, state_use))
    }

    /// Puts `saved` back into the plugin declared under `key`: its state, then
    /// its pending writes, in the one call: a [`PluginCall`] to await.
    ///
    /// The plugin loads the state whatever becomes of the future, and the session
    /// follows the plugin's answer from its inbox. At the first
    /// [`update`](Session::update) after the plugin answered, the state's pending
    /// writes are sent (each as any write is: one the plugin does not answer for
    /// is owed, one it refuses is told), the session reads the plugin's
    /// parameters again and, for a plugin in a server, loads the state into its
    /// editor-only in-process instance. The restore makes the host's parameter
    /// writes made before it stale: when it lands, a write the plugin did not
    /// answer for is forgotten. **The session's mirror of the parameters
    /// follows at that update**, so a read between the future and the update is
    /// the old one.
    ///
    /// # Errors
    ///
    /// The call resolves as a [`SaveState`] does:
    /// [`Refused`](PeerError::Refused) carries [`StateError::Rejected`] when the
    /// plugin declined the state.
    ///
    /// Starting it fails with [`StateStartError::Key`] when `key` names no hosted plugin;
    /// [`StateStartError::OtherPeer`] when `saved` was saved from another peer
    /// than this plugin (nothing is sent).
    pub fn restore_state(
        &self,
        key: &K,
        saved: Saved,
    ) -> Result<PluginCall<(), StateError>, StateStartError<K>> {
        let node = self.plugin_key(key)?;
        let hosted = self
            .hosted_at(&node)
            .map_err(|_| KeyError::Gone(key.clone()))?;
        self.restoring(node.erase(), hosted, saved)
            .map_err(StateStartError::OtherPeer)
    }

    /// The save of the plugin `hosted`, asked now.
    pub(super) fn saving(
        &self,
        node: NodeKey,
        hosted: &HostedPlugin,
        state_use: StateUse,
    ) -> SaveState {
        let ask = hosted.ask(self.plugins.now);
        let race = Race::of(
            hosted,
            &self.plugins.timer,
            Instant::now(),
            hosted.timeouts().state,
        );
        let feeds = (state_use == StateUse::Project).then(|| SaveFeed {
            post: self.plugins.inbox.post(),
            node,
            gate: hosted.gate.clone(),
            ask,
        });
        SaveState {
            call: PluginCall::new(hosted.handle.save_state(state_use), race),
            plugin: Some(hosted.plugin.clone()),
            feeds,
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
    ) -> Result<PluginCall<(), StateError>, OtherPeer> {
        saved
            .state()
            .check_for(&SavedPeer::Plugin(hosted.plugin.clone()))?;
        let ask = hosted.ask(self.plugins.now);
        let race = Race::of(
            hosted,
            &self.plugins.timer,
            Instant::now(),
            hosted.timeouts().state,
        );
        let mut answer = hosted.handle.load_state(saved.state().bytes());
        // A request that was sent replaces the values the owed writes were
        // written against: the epoch ends at the call, so a write made after it
        // is of the new one. A refusal the call answered (a full queue, a state
        // over the limit, a plugin that is gone) is ready at once, and nothing
        // was sent.
        let polled = Pin::new(&mut answer).poll(&mut Context::from_waker(Waker::noop()));
        let refused = if let Poll::Ready(Some(result)) = polled {
            let refused = result.is_err();
            answer = Answer::ready(result);
            refused
        } else {
            false
        };
        if !refused {
            hosted.writes.end_epoch();
        }
        let replay = Replay {
            pending: saved.pending().to_vec(),
            mirror: Some(Box::new(saved.into_state())),
        };
        let answer = self.followed(node, hosted, ask, answer, Some(replay));
        Ok(PluginCall::new(answer, race))
    }

    /// `answer`, a restore's or a preset load's, as the app's future sees it,
    /// and what the session does when the plugin has answered it, whatever
    /// became of that future: a task on the session's executor awaits the
    /// plugin's answer and, when it took the call, leaves the note
    /// ([`Arrival::Landed`](super::inbox::Arrival)) that has `Phase::Plugins` read
    /// the parameters again and, for a restore's `replay`, send the `pending` writes and load `mirror` into the
    /// editor-only instance. The note carries `ask`, the load's place in the
    /// order of the plugin's asks. The task ends the future's answer with the
    /// plugin's.
    pub(super) fn followed<E: Send + 'static>(
        &self,
        node: NodeKey,
        hosted: &HostedPlugin,
        ask: Ask,
        answer: Answer<Result<(), E>>,
        replay: Option<Replay>,
    ) -> Answer<Result<(), E>> {
        let (tx, outcome) = Answer::channel();
        let landing = Landing {
            post: self.plugins.inbox.post(),
            node,
            gate: hosted.gate.clone(),
            served: !hosted.runs_in_process(),
        };
        // A refused task drops the answer it holds: the call was sent, so the
        // app's future ends as the hosting gone.
        let _ = self
            .plugins
            .spawn_future(Loop::Followup, &hosted.timeouts(), async move {
                let Some(result) = answer.await else {
                    return;
                };
                if result.is_ok() {
                    let Landing {
                        post,
                        node,
                        gate,
                        served,
                    } = landing;
                    let replay = replay.map(|replay| Replay {
                        mirror: replay.mirror.filter(|_| served),
                        ..replay
                    });
                    post.landed(node, gate, replay, ask);
                }
                // The future was dropped: nobody to tell.
                drop(tx.send(result));
            });
        outcome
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
