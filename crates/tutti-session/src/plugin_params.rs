//! A hosted plugin's parameters as views:
//! [`PluginParams`] and [`PluginParam`].
//!
//! Every one of them borrows the session through [`Plugin`](crate::Plugin), so
//! none can outlive what it names. The descriptors a [`PluginParams`] shows are the
//! session's own, read at load and read again when the plugin announces a
//! session's own, read at load and read again when the plugin announces a
//! rescan ([`PluginChange::ParamsRescanned`](crate::PluginChange::ParamsRescanned),
//! [`ParamTitlesChanged`](crate::PluginChange::ParamTitlesChanged)); the read
//! is handed to the plugin host and answered in [`Session::update`](crate::Session::update), which
//! takes `&mut Session`. So **a handle cannot be stale**: holding one across
//! an update is a borrow error, and what a host keeps across updates is the
//! `ParamId`, resolved again with [`PluginParams::get`] (which refuses an id the
//! plugin stopped declaring). No generation counter is checked, because there
//! is no state to check it against.
//!
//! The kept id resolved again after an update:
//!
//! ```
//! # use tutti_session::Session;
//! # use tutti_graph::NodeKey;
//! # use tutti_units::ParamId;
//! # fn rescan(session: &mut Session, node: NodeKey) {
//! let id = ParamId::new(0);
//! let before = session.plugin_view(node).unwrap().params().get(id).unwrap().normalized();
//! let _events = session.update();
//! let after = session.plugin_view(node).unwrap().params().get(id).map(|p| p.normalized());
//! # let _ = (before, after);
//! # }
//! ```
//!
//! A handle held across the update is the stale one, and does not compile:
//!
//! ```compile_fail
//! # use tutti_session::Session;
//! # use tutti_graph::NodeKey;
//! # use tutti_units::ParamId;
//! # fn rescan(session: &mut Session, node: NodeKey) {
//! let level = session.plugin_view(node).unwrap().params().get(ParamId::new(0)).unwrap();
//! let _events = session.update();
//! let _ = level.normalized();
//! # }
//! ```
//!
//! None of the calls takes the main thread: a value reaches the plugin through
//! its handle's token-free calls (a parameter set goes to the plugin's edit ring
//! from any thread), so the views belong on the read-only `Plugin<'_>`, which
//! `Session::plugin_view` lends. A call that asks the plugin something
//! (`text`, `plain`) is a [`ParamAnswer`]: a round trip to the
//! plugin, and for an in-process plugin an answer from its main thread, so a
//! host does not make one per frame per parameter.
//!
//! What the host sets reads back at once (`normalized` answers the value just
//! set) and is not reported as a [`PluginChange`](crate::PluginChange): the
//! changes a session reports are the plugin's own.
//!
//! A drag is a [`Gesture`](crate::Gesture) over `key.param(id)`: the plugin is
//! told the host holds the parameter where its format has a call for it (VST3's
//! `IEditControllerHostEditing`, AU's gesture notifications), and the values
//! follow through the one write path.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tutti_platform::{Instant, Shutdown, Sleep, Timer};

use tutti_graph::NodeKey;

use tutti_plugin_types::{Answer, ParamAskError, ParameterInfo};
use tutti_rt::Mutex;
use tutti_units::Normalized;
use tutti_units::ParamId;

use crate::plugin::{Gate, HostedPlugin};
use crate::{PeerError, PluginParamRefusal, PluginParamTarget, PluginUnit, UnitError};

/// The lane knobs of a plugin's driven parameters: where a set of one goes,
/// whether the host made it or the plugin reported it. The modulation apply
/// replaces it (`Graph::refresh_driven`) after every lane it built or dropped,
/// so within one update a parameter without a lane, or whose lane was removed,
/// is absent and a set of it goes to the plugin.
#[derive(Clone, Debug, Default)]
pub(crate) struct Driven {
    knobs: std::sync::Arc<Mutex<Knobs>>,
}

/// The lanes with a knob, by the parameter they drive.
pub(crate) type Knobs =
    std::collections::BTreeMap<ParamId, tutti_nodes::automation::ForeignLaneControls>;

impl Driven {
    /// Writes `value` into parameter `id`'s lane knob. `false` when no lane
    /// with a knob drives it.
    pub(crate) fn write(&self, id: ParamId, value: Normalized) -> bool {
        self.knobs
            .lock()
            .get(&id)
            .is_some_and(|lane| lane.store(value))
    }

    /// Replaces the driven parameters with `knobs`; nothing is touched while
    /// there were none and there are none.
    pub(crate) fn replace(&self, knobs: Knobs) {
        let mut held = self.knobs.lock();
        if held.is_empty() && knobs.is_empty() {
            return;
        }
        *held = knobs;
    }

    /// Reports each driven parameter's knob into `mirror`: a read of the
    /// plugin lands the value it plays (the knob plus the lane's routes), and
    /// the mirror holds the knob.
    pub(crate) fn report_knobs(&self, mirror: &tutti_plugin_host::PluginParamValues) {
        for (&id, lane) in self.knobs.lock().iter() {
            if let Some(knob) = lane.value() {
                mirror.report(id, knob);
            }
        }
    }
}

/// A hosted plugin's parameters, lent by [`Plugin::params`](crate::Plugin::params).
#[derive(Debug, Clone, Copy)]
pub struct PluginParams<'a> {
    node: NodeKey,
    hosted: &'a HostedPlugin,
    /// The session's deadlines, which bound a question asked of a plugin in this
    /// process.
    timer: &'a Timer,
}

impl<'a> PluginParams<'a> {
    pub(crate) fn new(node: NodeKey, hosted: &'a HostedPlugin, timer: &'a Timer) -> Self {
        Self {
            node,
            hosted,
            timer,
        }
    }

    /// Whether the plugin's parameters have been read. A plugin loaded through
    /// the session is read at load; one the host inserted itself
    /// ([`Graph::add_plugin`](crate::Graph::add_plugin)) is read by the
    /// plugin host and answered in [`Session::update`](crate::Session::update).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.hosted.mirror.is_ready()
    }

    /// What the plugin declares, in the order it lists it. Empty until the
    /// parameters are [read](Self::is_ready).
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'a ParameterInfo> + use<'a> {
        self.hosted.mirror.descriptors().iter()
    }

    /// How many parameters the plugin declares.
    #[must_use]
    pub fn len(&self) -> usize {
        self.hosted.mirror.descriptors().len()
    }

    /// Whether the plugin declares none, or they are not read yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Resolves parameter `id` once. The [`PluginParam`] reads its value from the
    /// session's mirror.
    ///
    /// # Errors
    ///
    /// [`PluginParamRefusal::NotRead`] before the parameters are read;
    /// [`PluginParamRefusal::UnknownParam`] for an id the plugin does not declare.
    pub fn get(&self, id: ParamId) -> Result<PluginParam<'a>, PluginParamRefusal> {
        if !self.is_ready() {
            return Err(PluginParamRefusal::NotRead);
        }
        let position = self
            .hosted
            .mirror
            .position(id)
            .ok_or(PluginParamRefusal::UnknownParam(id))?;
        Ok(PluginParam {
            params: *self,
            position,
        })
    }

    /// What a question asked now races: the record's gate, and for a plugin in
    /// this process the deadline of the question.
    fn race(&self) -> Race {
        let hosted = self.hosted;
        Race {
            gate: hosted.gate.clone(),
            deadline: hosted.runs_in_process().then(|| {
                Deadline::new(self.timer.clone(), Instant::now(), hosted.timeouts().param)
            }),
        }
    }

    /// The plugin's node.
    #[must_use]
    pub fn node(&self) -> NodeKey {
        self.node
    }
}

/// One parameter of a hosted plugin, resolved by [`PluginParams::get`].
///
/// `Copy`, and good for as long as the borrow of the session it came from: see
/// the module docs for why that is as long as the parameter list can stay
/// as it is.
#[derive(Debug, Clone, Copy)]
pub struct PluginParam<'a> {
    params: PluginParams<'a>,
    /// Where the parameter is in the mirror's list: valid while the read that
    /// made it is the mirror's, which the borrow guarantees.
    position: usize,
}

impl<'a> PluginParam<'a> {
    /// What the plugin declares about the parameter.
    #[must_use]
    pub fn info(&self) -> &'a ParameterInfo {
        &self.params.hosted.mirror.descriptors()[self.position]
    }

    /// The parameter's id.
    #[must_use]
    pub fn id(&self) -> ParamId {
        self.info().id()
    }

    /// The value now: what the plugin last reported or the host last set, else
    /// what was read. From the session's mirror, so it asks the plugin nothing.
    ///
    /// A parameter a modulation lane drives reads its base, the lane's knob;
    /// the value the plugin plays is that plus the lane's routes. The mirror
    /// is written with the knob: by a set of the parameter, and again when a
    /// read of the plugin lands (which finds the played value). Nothing reports
    /// the played value into it: a plugin's report of a value the host just
    /// gave it is not an edit (`PluginParamValues`).
    #[must_use]
    pub fn normalized(&self) -> Normalized {
        self.params.hosted.mirror.value_at(self.position)
    }

    /// The target of this parameter: what `session.set` writes and a
    /// modulation route targets, the one `key.param(id)` gives.
    #[must_use]
    pub fn target(&self) -> crate::PluginParamTarget {
        crate::Key::<crate::AnyPlugin>::new(self.params.node).param(self.id())
    }

    /// The target of this parameter in the tutti unit `U`: what `session.set`
    /// writes in `U`, through the parameter's declared map and unit.
    ///
    /// The declaration is checked here, and read again at every write, so a
    /// rescan that removes the unit or the map refuses later writes with the
    /// same [`UnitError`] (as [`SetRefusal::Plugin`](crate::SetRefusal::Plugin)).
    ///
    /// # Errors
    ///
    /// [`UnitError::NoUnit`] for a parameter with no declared unit or no map the
    /// host computes (every VST3 parameter, a VST2 parameter without an integer
    /// range), [`UnitError::UnitMismatch`] for a unit `U` does not read
    /// (`Db` on a parameter in hertz) and [`UnitError::RangeUnfit`] for a
    /// declared range `U` cannot hold all of.
    pub fn unit<U: PluginUnit>(&self) -> Result<PluginParamTarget<U>, UnitError> {
        PluginParamTarget::declared(self.params.node, self.info())
    }

    /// The plugin's own text for the value now ("-6.0 dB"): a question to the
    /// plugin, answered when it replies. [`PeerError::Unsupported`] when the
    /// plugin (or its format) has none.
    pub fn text(&self) -> ParamAnswer<String> {
        let hosted = self.params.hosted;
        ParamAnswer::new(
            hosted.handle.parameter_text(self.id(), self.normalized()),
            self.params.race(),
        )
    }

    /// The value now in the plugin's own units, through the format's own map:
    /// a question to the plugin, answered as [`text`](Self::text) is.
    /// [`PeerError::Unsupported`] where the format has none.
    ///
    /// A bare `f64`, on purpose: a plugin's plain value has no tutti unit unless
    /// the plugin declares one, and [`PluginParam::unit`] is the typed door for that.
    pub fn plain(&self) -> ParamAnswer<f64> {
        let hosted = self.params.hosted;
        ParamAnswer::new(
            hosted.handle.parameter_plain(self.id(), self.normalized()),
            self.params.race(),
        )
    }
}

/// A plugin's answer to a question about one parameter ([`PluginParam::text`],
/// [`PluginParam::plain`]): a future that resolves when the plugin replies, with
/// no [`Session::update`](crate::Session::update). A plugin in this process
/// answers on its main thread, at once when the question is asked there; one in a
/// plugin server answers at its reply or at the query deadline. The answer is the
/// same in both: only when it comes differs.
///
/// Dropping it drops the answer.
///
/// # Errors
///
/// [`PeerError::Unsupported`] when the plugin has no answer to give;
/// [`PeerError::Disconnected`] when it is lost or its hosting ended;
/// [`PeerError::TimedOut`] when it did not answer in time;
/// [`PeerError::Released`] when its node was removed or its plugin replaced
/// before the answer, whichever of the node's and the plugin's teardown came
/// first.
#[must_use = "a question is answered only when the future is awaited"]
#[derive(Debug)]
pub struct ParamAnswer<T> {
    answer: Answer<Result<T, ParamAskError>>,
    race: Race,
}

/// What a [`ParamAnswer`] is raced against besides the plugin: the end of the
/// node, and for a plugin in this process the question's deadline. A plugin in a
/// plugin server has its own, the bridge's, and races nothing here.
#[derive(Debug)]
struct Race {
    /// Ended when the node is removed or its plugin replaced.
    gate: Gate,
    deadline: Option<Deadline>,
}

/// The deadline of a question asked of a plugin in this process: the instant it
/// was asked plus the query timeout, computed once, and the session's timer
/// sleeping until it.
#[derive(Debug)]
struct Deadline {
    timer: Timer,
    /// When the question times out.
    at: Instant,
    sleep: Option<Sleep>,
}

impl Deadline {
    fn new(timer: Timer, asked: Instant, limit: Duration) -> Self {
        Self {
            timer,
            at: asked + limit,
            sleep: None,
        }
    }

    /// Whether the deadline has come: `Ok(true)`; `Err(Shutdown)` when the
    /// executor that fires it is gone.
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Shutdown>> {
        let (timer, at) = (&self.timer, self.at);
        let sleep = self.sleep.get_or_insert_with(|| timer.sleep_until(at));
        Pin::new(sleep).poll(cx)
    }
}

impl<T> ParamAnswer<T> {
    fn new(answer: Answer<Result<T, ParamAskError>>, race: Race) -> Self {
        Self { answer, race }
    }
}

impl<T> Future for ParamAnswer<T> {
    type Output = Result<T, PeerError<Infallible>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let error = match Pin::new(&mut this.answer).poll(cx) {
            Poll::Ready(Some(Ok(figure))) => return Poll::Ready(Ok(figure)),
            Poll::Ready(Some(Err(ParamAskError::Unsupported))) => PeerError::Unsupported,
            Poll::Ready(Some(Err(ParamAskError::Stalled))) => PeerError::TimedOut,
            Poll::Ready(Some(Err(ParamAskError::Lost)) | None) => PeerError::Disconnected,
            Poll::Pending => match this.race.deadline.as_mut().map(|due| due.poll(cx)) {
                Some(Poll::Ready(Ok(()))) => PeerError::TimedOut,
                Some(Poll::Ready(Err(Shutdown))) => PeerError::Disconnected,
                Some(Poll::Pending) | None => return Poll::Pending,
            },
        };
        // The gate ends before a removed node's plugin is dropped, so an end seen
        // here is the removal's, whatever it cut the question short with.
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
    use tutti_fixtures::block_on;

    /// The answer of a plugin whose question ended as `ended`, for a node that
    /// is still there (`removed` false) or was removed.
    fn resolved(
        ended: Option<Result<f64, ParamAskError>>,
        removed: bool,
    ) -> Result<f64, PeerError<Infallible>> {
        let gate = Gate::default();
        if removed {
            gate.end();
        }
        let answer = match ended {
            Some(ended) => Answer::ready(ended),
            None => {
                let (sender, answer) = Answer::channel();
                drop(sender);
                answer
            }
        };
        block_on(ParamAnswer::new(
            answer,
            Race {
                gate,
                deadline: None,
            },
        ))
    }

    /// **Each way a question ends is one `PeerError`**: lost or hosting ended
    /// is `Disconnected`, stalled is `TimedOut`, no answer to give is
    /// `Unsupported`; an answer given stands even for a removed node, and every
    /// failure of a removed node is `Released`.
    #[test]
    fn each_end_of_a_question_is_its_peer_error() {
        assert_eq!(resolved(Some(Ok(2.5)), false), Ok(2.5));
        assert_eq!(resolved(Some(Ok(2.5)), true), Ok(2.5));
        let ends = [
            (Some(Err(ParamAskError::Lost)), PeerError::Disconnected),
            (None, PeerError::Disconnected),
            (Some(Err(ParamAskError::Stalled)), PeerError::TimedOut),
            (
                Some(Err(ParamAskError::Unsupported)),
                PeerError::Unsupported,
            ),
        ];
        for (ended, error) in ends {
            assert_eq!(resolved(ended, false), Err(error), "{ended:?}");
            assert_eq!(resolved(ended, true), Err(PeerError::Released), "{ended:?}");
        }
    }

    /// **A question asked of a plugin in this process is bounded by the instant it
    /// was asked plus the query timeout, computed once, and the session's timer
    /// fires it**: a question whose deadline is past times out at its first poll,
    /// one whose executor is gone is `Disconnected`, an answer that came stands,
    /// and a removed node is `Released` before either. No deadline is waited out.
    #[test]
    fn an_in_process_question_is_bounded_by_its_deadline() {
        use std::time::Duration;
        let executor = tutti_platform::Executor::new();
        let limit = Duration::from_secs(5);
        let asked = Instant::now();
        let held = |asked, removed| {
            let gate = Gate::default();
            if removed {
                gate.end();
            }
            let (sender, answer) = Answer::<Result<f64, ParamAskError>>::channel();
            let race = Race {
                gate,
                deadline: Some(Deadline::new(executor.timer(), asked, limit)),
            };
            (sender, ParamAnswer::new(answer, race))
        };

        let (_sender, question) = held(asked, false);
        assert_eq!(
            question.race.deadline.as_ref().map(|due| due.at),
            Some(asked + limit),
            "the deadline is computed once, from when it was asked"
        );

        // Asked longer ago than the timeout: due at the first poll.
        let long_ago = asked
            .checked_sub(limit + Duration::from_secs(1))
            .expect("the monotonic clock reads past the timeout");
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
