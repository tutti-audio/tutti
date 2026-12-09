//! A question asked of a hosted plugin as a future: [`PluginCall`], the one
//! future of every restore, preset and parameter question: the hosting's
//! [`Answer`], raced against the end of the plugin's node and, for a plugin in
//! this process, a limit. [`SaveState`](crate::SaveState) wraps one and adds the
//! plugin's reference to its answer.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tutti_platform::{Deadline, Instant, Shutdown, Sleep, Timer};
use tutti_plugin_types::{Answer, ParamAskError, PresetError, StateError};

use super::{Gate, HostedPlugin};
use crate::PeerError;

pub(crate) mod sealed {
    /// Implemented only for the plugin error types of `tutti-plugin-types` that a
    /// [`PluginCall`](super::PluginCall) resolves from.
    pub trait Sealed {}
}

/// How the error of a call on a plugin is the [`PeerError`] its future
/// resolves to: lost or hosting ended is `Disconnected`, no answer in time is
/// `TimedOut`, no such operation is `Unsupported`, the plugin's own refusal is
/// `Refused`. A node removed or a plugin replaced is `Released` for every
/// error ([`PluginCall`]).
///
/// Sealed: the errors are the plugin types'.
pub trait IntoPeerError: sealed::Sealed {
    /// What the plugin refused with, when the call can be refused.
    type Refusal;

    /// The error as the peer's.
    fn into_peer(self) -> PeerError<Self::Refusal>;
}

impl sealed::Sealed for ParamAskError {}

impl IntoPeerError for ParamAskError {
    type Refusal = Self;

    fn into_peer(self) -> PeerError<Self> {
        match self {
            Self::Lost => PeerError::Disconnected,
            Self::Stalled => PeerError::TimedOut,
            Self::Unsupported => PeerError::Unsupported,
            Self::Busy => PeerError::Refused(Self::Busy),
        }
    }
}

impl sealed::Sealed for StateError {}

impl IntoPeerError for StateError {
    type Refusal = Self;

    fn into_peer(self) -> PeerError<Self> {
        match self {
            Self::PluginCrashed | Self::NoPlugin => PeerError::Disconnected,
            Self::Stalled { .. } => PeerError::TimedOut,
            Self::NoStateRoute => PeerError::Unsupported,
            refusal => PeerError::Refused(refusal),
        }
    }
}

impl sealed::Sealed for PresetError {}

impl IntoPeerError for PresetError {
    type Refusal = Self;

    fn into_peer(self) -> PeerError<Self> {
        match self {
            Self::Lost => PeerError::Disconnected,
            Self::Stalled { .. } => PeerError::TimedOut,
            Self::Unsupported => PeerError::Unsupported,
            refusal => PeerError::Refused(refusal),
        }
    }
}

/// What a [`PluginCall`] is raced against besides the plugin: the end of the
/// node, and for a plugin in this process the call's limit. A plugin in a
/// plugin server has its own, the bridge's, and races nothing here.
#[derive(Debug)]
pub(crate) struct Race {
    /// Ended when the node is removed or its plugin replaced.
    gate: Gate,
    pub(super) limit: Option<CallLimit>,
}

impl Race {
    /// The race of a call made at `asked` on the plugin `hosted`, which a
    /// plugin in this process loses at `limit` after it. `asked` is the call's
    /// real instant, read at the call site, never the ask's phase date.
    pub(crate) fn of(
        hosted: &HostedPlugin,
        timer: &Timer,
        asked: Instant,
        limit: Duration,
    ) -> Self {
        Self {
            gate: hosted.gate.clone(),
            limit: hosted
                .runs_in_process()
                .then(|| CallLimit::new(timer.clone(), asked, limit)),
        }
    }
}

/// The limit of a call made on a plugin in this process: its [`Deadline`], the instant
/// it was asked plus the limit computed once, and the session's timer sleeping until
/// it. A limit the clock cannot represent never ends.
#[derive(Debug)]
pub(super) struct CallLimit {
    timer: Timer,
    /// When the call times out.
    pub(super) at: Deadline,
    sleep: Option<Sleep>,
}

impl CallLimit {
    fn new(timer: Timer, asked: Instant, limit: Duration) -> Self {
        Self {
            timer,
            at: Deadline::after(asked, limit),
            sleep: None,
        }
    }

    /// Whether the limit has come: `Ok(())`; `Err(Shutdown)` when the executor
    /// that fires it is gone; pending for ever for a limit that never ends.
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Shutdown>> {
        let Some(at) = self.at.instant() else {
            return Poll::Pending;
        };
        let timer = &self.timer;
        let sleep = self.sleep.get_or_insert_with(|| timer.sleep_until(at));
        Pin::new(sleep).poll(cx)
    }
}

/// The future of a question asked of a plugin: a restore
/// ([`Session::restore_state`](crate::Session::restore_state)), a preset load
/// ([`Session::load_preset`](crate::Session::load_preset)) or a question about
/// one parameter ([`PluginParam::text`](crate::PluginParam::text),
/// [`plain`](crate::PluginParam::plain)). It resolves when the plugin has
/// answered, with no [`Session::update`](crate::Session::update), to the figure
/// or to the [`PeerError`] of why there is none.
///
/// `Send`, and the same in both hostings: a plugin in this process answers on its
/// main thread, at once when the call is made there, else at the next tick, and
/// is bounded by the call's limit; one in a plugin server answers at its reply or
/// at the bridge's deadline.
///
/// **The call is sent when the method is called, not at the first poll, and
/// dropping the future loses only the answer**: a call already sent to a plugin
/// is not recalled.
///
/// ```
/// fn send<T: Send>() {}
/// send::<tutti_session::SaveState>();
/// send::<tutti_session::PluginCall<(), tutti_plugin_types::StateError>>();
/// send::<tutti_session::PluginCall<(), tutti_plugin_types::PresetError>>();
/// send::<tutti_session::PluginCall<String, tutti_plugin_types::ParamAskError>>();
/// ```
///
/// # Errors
///
/// The [`PeerError`] of the plugin's error ([`IntoPeerError`]):
/// [`Disconnected`](PeerError::Disconnected) when it is gone or its hosting
/// ended, [`TimedOut`](PeerError::TimedOut) when it did not answer in time,
/// [`Unsupported`](PeerError::Unsupported) when it has no such operation,
/// [`Refused`](PeerError::Refused) with its own error where the call can be
/// refused. [`Released`](PeerError::Released) when its node was removed or its
/// plugin replaced and the future saw no answer by then: an answer that arrived
/// first is the answer.
#[must_use = "a call is answered only when it is awaited"]
#[derive(Debug)]
pub struct PluginCall<T, E> {
    answer: Answer<Result<T, E>>,
    pub(super) race: Race,
}

impl<T, E> PluginCall<T, E> {
    pub(crate) fn new(answer: Answer<Result<T, E>>, race: Race) -> Self {
        Self { answer, race }
    }
}

impl<T, E: IntoPeerError> Future for PluginCall<T, E> {
    type Output = Result<T, PeerError<E::Refusal>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let error = match Pin::new(&mut this.answer).poll(cx) {
            Poll::Ready(Some(Ok(figure))) => return Poll::Ready(Ok(figure)),
            Poll::Ready(Some(Err(error))) => error.into_peer(),
            Poll::Ready(None) => PeerError::Disconnected,
            Poll::Pending => match this.race.limit.as_mut().map(|due| due.poll(cx)) {
                Some(Poll::Ready(Ok(()))) => PeerError::TimedOut,
                Some(Poll::Ready(Err(Shutdown))) => PeerError::Disconnected,
                Some(Poll::Pending) | None => return Poll::Pending,
            },
        };
        // The gate ends before a removed node's plugin is dropped, so an end seen
        // here is the removal's, whatever it cut the call short with.
        Poll::Ready(Err(if this.race.gate.is_ended() {
            PeerError::Released
        } else {
            error
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;
    use tutti_fixtures::block_on;

    /// A race over a gate ended or not, with no deadline.
    fn race(removed: bool) -> Race {
        let gate = Gate::default();
        if removed {
            gate.end();
        }
        Race { gate, limit: None }
    }

    /// The answer of a call that ended as `ended` (`None`: its sender was
    /// dropped unanswered), for a node that is still there or was removed.
    fn resolved<T, E: IntoPeerError>(
        ended: Option<Result<T, E>>,
        removed: bool,
    ) -> Result<T, PeerError<E::Refusal>> {
        let answer = match ended {
            Some(ended) => Answer::ready(ended),
            None => {
                let (sender, answer) = Answer::channel();
                drop(sender);
                answer
            }
        };
        block_on(PluginCall::new(answer, race(removed)))
    }

    /// Every way a call ends, for a node that is there and for one that was
    /// removed: the figure it was given stands (even for a removed node), every
    /// failure of a removed node is `Released`, and a failure of a node that
    /// is there is the table's `PeerError`.
    fn each_end<T: Clone + PartialEq + Debug, E: IntoPeerError + Clone + Debug>(
        figure: T,
        ends: impl IntoIterator<Item = (Option<E>, PeerError<E::Refusal>)>,
    ) where
        E::Refusal: PartialEq + Debug,
    {
        assert_eq!(
            resolved::<T, E>(Some(Ok(figure.clone())), false),
            Ok(figure.clone())
        );
        assert_eq!(resolved::<T, E>(Some(Ok(figure.clone())), true), Ok(figure));
        for (ended, peer) in ends {
            let ended = ended.map(Err::<T, E>);
            assert_eq!(resolved(ended.clone(), false), Err(peer), "{ended:?}");
            assert_eq!(
                resolved(ended.clone(), true),
                Err(PeerError::Released),
                "{ended:?}"
            );
        }
    }

    /// **Each way a parameter question ends is one `PeerError`.**
    #[test]
    fn each_end_of_a_parameter_question_is_its_peer_error() {
        each_end(
            2.5,
            [
                (Some(ParamAskError::Lost), PeerError::Disconnected),
                (None, PeerError::Disconnected),
                (Some(ParamAskError::Stalled), PeerError::TimedOut),
                (Some(ParamAskError::Unsupported), PeerError::Unsupported),
                (
                    Some(ParamAskError::Busy),
                    PeerError::Refused(ParamAskError::Busy),
                ),
            ],
        );
    }

    /// **Each error of a state call is one `PeerError`**: a plugin gone is
    /// `Disconnected`, no answer in time is `TimedOut`, no state route is
    /// `Unsupported`, and the plugin's own refusals keep their typed cause.
    #[test]
    fn each_error_of_a_state_call_is_its_peer_error() {
        let stalled = StateError::Stalled {
            after: Duration::from_secs(1),
        };
        let refused = [
            StateError::Busy,
            StateError::Rejected("old build".into()),
            StateError::TooLarge { bytes: 9, limit: 4 },
            StateError::UnexpectedReply,
            StateError::ObjectLength {
                declared: 4,
                actual: 3,
            },
        ];
        let mut ends = vec![
            (Some(StateError::PluginCrashed), PeerError::Disconnected),
            (Some(StateError::NoPlugin), PeerError::Disconnected),
            (None, PeerError::Disconnected),
            (Some(stalled), PeerError::TimedOut),
            (Some(StateError::NoStateRoute), PeerError::Unsupported),
        ];
        ends.extend(
            refused
                .into_iter()
                .map(|error| (Some(error.clone()), PeerError::Refused(error))),
        );
        each_end((), ends);
    }

    /// **Each error of a preset call is one `PeerError`**, as a state call's.
    #[test]
    fn each_error_of_a_preset_call_is_its_peer_error() {
        let refused = [
            PresetError::Unlisted,
            PresetError::Refused,
            PresetError::Busy,
            PresetError::UnexpectedReply,
        ];
        let mut ends = vec![
            (Some(PresetError::Lost), PeerError::Disconnected),
            (None, PeerError::Disconnected),
            (
                Some(PresetError::Stalled {
                    after: Duration::from_secs(1),
                }),
                PeerError::TimedOut,
            ),
            (Some(PresetError::Unsupported), PeerError::Unsupported),
        ];
        ends.extend(
            refused
                .into_iter()
                .map(|error| (Some(error.clone()), PeerError::Refused(error))),
        );
        each_end((), ends);
    }

    /// **A call on a plugin in this process is bounded by the instant it was
    /// asked plus its limit, computed once, and the session's timer fires
    /// it**: a call whose deadline is past times out at its first poll, one
    /// whose executor is gone is `Disconnected`, an answer that came stands,
    /// and a removed node is `Released` before either. No deadline is waited
    /// out.
    #[test]
    fn a_call_in_process_is_bounded_by_its_deadline() {
        let executor = tutti_platform::Executor::new();
        let limit = Duration::from_secs(5);
        let asked = Instant::now();
        let held = |asked, removed| {
            let mut race = race(removed);
            race.limit = Some(CallLimit::new(executor.timer(), asked, limit));
            let (sender, answer) = Answer::<Result<f64, ParamAskError>>::channel();
            (sender, PluginCall::new(answer, race))
        };

        let (_sender, call) = held(asked, false);
        assert_eq!(
            call.race.limit.as_ref().map(|due| due.at),
            Some(Deadline::after(asked, limit)),
            "the deadline is computed once, from when it was asked"
        );

        // Asked longer ago than the limit: due at the first poll.
        let long_ago = asked
            .checked_sub(limit + Duration::from_secs(1))
            .expect("the monotonic clock reads past the limit");
        let (_sender, late) = held(long_ago, false);
        assert_eq!(block_on(late), Err(PeerError::TimedOut));
        let (_sender, late_and_removed) = held(long_ago, true);
        assert_eq!(block_on(late_and_removed), Err(PeerError::Released));

        // An answer that came is the answer, however late.
        let (sender, answered) = held(long_ago, false);
        assert!(sender.send(Ok(1.5)).is_ok());
        assert_eq!(block_on(answered), Ok(1.5));

        // Nothing fires deadlines once the executor is gone.
        let (_sender, orphaned) = held(asked, false);
        drop(executor);
        assert_eq!(block_on(orphaned), Err(PeerError::Disconnected));
    }
}
