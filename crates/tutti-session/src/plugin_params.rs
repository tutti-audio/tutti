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
//! # use tutti_graph_node::NodeKey;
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
//! # use tutti_graph_node::NodeKey;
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
//! (`text`, `plain`) is a [`PluginCall`]: a round trip to the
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

use tutti_platform::{Instant, Timer};

use tutti_graph_node::NodeKey;

use tutti_plugin_types::{ParamAskError, ParameterInfo};
use tutti_rt::Mutex;
use tutti_units::Normalized;
use tutti_units::ParamId;

use crate::plugin::{HostedPlugin, PluginCall, Race};
use crate::{PluginParamRefusal, PluginParamTarget, PluginUnit, UnitError};

/// The lane knobs of a plugin's driven parameters: where a set of one goes,
/// whether the host made it or the plugin reported it. The modulation apply
/// replaces it after every lane it built or dropped,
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
    /// The phase clock's last reading, the `now` a question races on.
    now: Instant,
}

impl<'a> PluginParams<'a> {
    pub(crate) fn new(
        node: NodeKey,
        hosted: &'a HostedPlugin,
        timer: &'a Timer,
        now: Instant,
    ) -> Self {
        Self {
            node,
            hosted,
            timer,
            now,
        }
    }

    /// Whether the plugin's parameters have been read: a read lands through
    /// [`Session::update`](crate::Session::update).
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
        Race::of(hosted, self.timer, self.now, hosted.timeouts().param)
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
    /// plugin, answered when it replies. [`PeerError::Unsupported`](crate::PeerError::Unsupported) when the
    /// plugin (or its format) has none, and
    /// [`PeerError::Refused`](crate::PeerError::Refused)`(`[`ParamAskError::Busy`]`)` when the
    /// hosting's queue was full and the plugin was not asked. A plugin in this process answers on its
    /// main thread, so a host does not ask per frame per parameter.
    pub fn text(&self) -> PluginCall<String, ParamAskError> {
        let hosted = self.params.hosted;
        PluginCall::new(
            hosted.handle.parameter_text(self.id(), self.normalized()),
            self.params.race(),
        )
    }

    /// The value now in the plugin's own units, through the format's own map:
    /// a question to the plugin, answered as [`text`](Self::text) is.
    /// [`PeerError::Unsupported`](crate::PeerError::Unsupported) where the format has none;
    /// a full hosting queue is `PeerError::Refused(ParamAskError::Busy)` there too.
    ///
    /// A bare `f64`, on purpose: a plugin's plain value has no tutti unit unless
    /// the plugin declares one, and [`PluginParam::unit`] is the typed door for that.
    pub fn plain(&self) -> PluginCall<f64, ParamAskError> {
        let hosted = self.params.hosted;
        PluginCall::new(
            hosted.handle.parameter_plain(self.id(), self.normalized()),
            self.params.race(),
        )
    }
}
