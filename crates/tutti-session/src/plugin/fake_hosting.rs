//! A hosted plugin's record over a fake backend (no `plugin-server`): the
//! plugin is a `PluginHandle::in_process`, put in the record of a node the
//! test added, as the session's own load does with a loaded plugin.

use std::sync::Arc;

use tutti_graph::NodeKey;
use tutti_plugin_host::{PluginControls, PluginHandle};
use tutti_plugin_types::fake::FakeLoaded;
use tutti_plugin_types::{
    Answer, Control, PluginFailure, PluginTail, PresetError, StateError, Writes,
};
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::{SampleRate, Samples};

use crate::plugin::HostedPlugin;
use crate::{AnyPlugin, Clock, Key, Session};
use tutti_plugin_types::PluginRef;

mod editor;
mod losses;
mod plugin_health;
mod plugin_midi_map;
mod plugin_params;
mod plugin_state;
mod plugin_track_info;

/// `handle` (the plugin `plugin`) hosted at `node`, which a test added to the
/// graph and which hosts nothing yet.
pub(super) fn host<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: impl Into<NodeKey>,
    handle: PluginHandle,
    plugin: PluginRef,
) -> Key<AnyPlugin> {
    let node = node.into();
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let previous = session
        .graph
        .plugins
        .insert(node, HostedPlugin::new(handle, plugin, (*controls).clone()));
    assert!(previous.is_none(), "{node:?} hosts one plugin");
    session.graph.provide_plugin(node);
    session.graph.write_own_bypass(node);
    Key::new(node)
}

/// [`host`] for a plugin served from a plugin server: its record drops where it
/// is retired.
pub(super) fn host_served<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: impl Into<NodeKey>,
    handle: PluginHandle,
    plugin: PluginRef,
) -> Key<AnyPlugin> {
    let node = node.into();
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let mut record = HostedPlugin::new(handle, plugin, (*controls).clone());
    record.placement = crate::plugin::Placement::Served;
    record.controls = Some(controls);
    let previous = session.graph.plugins.insert(node, record);
    assert!(previous.is_none(), "{node:?} hosts one plugin");
    session.graph.provide_plugin(node);
    session.graph.write_own_bypass(node);
    Key::new(node)
}

/// Waits until the session has no plugin task in flight ([`Session::plugin_tasks`]): the
/// ends the tasks sent are in the inbox for the next update. The guard only bounds a hang.
/// One update's events, still subject to graph keys: a fake plugin is hosted at
/// a node no key names, and `Session::update` leaves such a node's events out.
pub(super) fn update_raw<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    main: Option<tutti_platform::MainThreadMarker>,
) -> Vec<crate::SessionEvent<tutti_graph::NodeKey>> {
    let mut cx = crate::PhaseCx::at(tutti_platform::Instant::now());
    cx.main = main;
    let mut out = Vec::new();
    for &phase in crate::PHASES {
        session.run_phase_raw(phase, cx, &mut out);
    }
    out
}

pub(super) fn await_tasks<K: crate::AppKey, C: Clock<Float = f32>>(session: &Session<K, C>) {
    let guard = tutti_platform::Instant::now() + std::time::Duration::from_secs(60);
    while session.plugin_tasks() > 0 {
        assert!(
            tutti_platform::Instant::now() < guard,
            "{} plugin task(s) never ended",
            session.plugin_tasks()
        );
        std::thread::yield_now();
    }
}

/// A backend that answers nothing but what its `route` does: the main-thread
/// calls are the fake plugin's own when it is given one.
pub(super) struct Inert {
    /// The thread the backend dropped on: the last owner of the handle lets go there.
    pub(super) dropped_on: Arc<tutti_rt::Mutex<Option<std::thread::ThreadId>>>,
    /// How a parameter write is answered: [`Inert::TAKES`] takes it (and
    /// records it in `sent`).
    pub(super) refuse: Arc<std::sync::atomic::AtomicU8>,
    /// The writes the backend took, in order.
    pub(super) sent: Arc<tutti_rt::Mutex<Vec<(ParamId, Normalized)>>>,
    /// The fake plugin the state calls answer through.
    pub(super) plugin: Option<FakeLoaded>,
    /// What the main-thread calls answer through: [`NoRoute`](tutti_plugin_types::fake::NoRoute)
    /// unless a test routes them to its fake plugin.
    pub(super) route: tutti_plugin_types::fake::Routed,
}

impl Default for Inert {
    fn default() -> Self {
        Self {
            dropped_on: Arc::default(),
            refuse: Arc::default(),
            sent: Arc::default(),
            plugin: None,
            route: Default::default(),
        }
    }
}

impl Inert {
    /// A backend whose main-thread calls answer through `plugin`.
    pub(super) fn routed(plugin: FakeLoaded) -> Self {
        let mut inert = Self::default();
        inert.route = tutti_plugin_types::fake::Routed::to(plugin);
        inert
    }

    /// A backend whose state calls answer through `plugin`.
    pub(super) fn answering(plugin: FakeLoaded) -> Self {
        Self {
            dropped_on: Arc::default(),
            refuse: Arc::default(),
            sent: Arc::default(),
            plugin: Some(plugin),
            route: Default::default(),
        }
    }

    pub(super) const TAKES: u8 = 0;
    pub(super) const UNDECLARED: u8 = 1;
    pub(super) const UNANSWERED: u8 = 2;
}

impl Drop for Inert {
    fn drop(&mut self) {
        *self.dropped_on.lock() = Some(std::thread::current().id());
    }
}

impl tutti_plugin_types::ParameterCalls for Inert {
    tutti_plugin_types::no_parameter_rows!(
        descriptors,
        value,
        edit,
        plain,
        normalized,
        text,
        from_text
    );

    fn set_parameter_value(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), tutti_plugin_types::ParamWriteError> {
        match self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            Self::UNDECLARED => Err(tutti_plugin_types::ParamWriteError::Undeclared(id)),
            Self::UNANSWERED => Err(tutti_plugin_types::ParamWriteError::Unanswered(id)),
            _ => {
                self.sent.lock().push((id, value));
                Ok(())
            }
        }
    }
}

impl tutti_plugin_types::InProcessCalls for Inert {
    tutti_plugin_types::no_parameter_rows!(bypassed, property_bypass, render_mode);
}

/// The state calls answer through the fake plugin's own control, on the test's
/// thread standing in for the main thread, when the backend has one; none, a
/// plugin with no state route.
impl tutti_plugin_types::StateCalls for Inert {
    fn save_state(
        &self,
        state_use: tutti_plugin_types::StateUse,
    ) -> Answer<Result<tutti_plugin_types::PluginState, StateError>> {
        let Some(mut plugin) = self.plugin.clone() else {
            return Answer::ready(Err(StateError::NoStateRoute));
        };
        let pending = Writes::pending(&mut plugin);
        Answer::ready(
            Control::save_state(&mut plugin, tutti_fixtures::main_thread(), state_use)
                .map(|bytes| tutti_plugin_types::PluginState { bytes, pending })
                .map_err(StateError::from),
        )
    }

    fn load_state(&self, state: &[u8]) -> Answer<Result<(), StateError>> {
        let Some(mut plugin) = self.plugin.clone() else {
            return Answer::ready(Err(StateError::NoStateRoute));
        };
        Answer::ready(
            Writes::load_state(
                &mut plugin,
                tutti_fixtures::main_thread(),
                state,
                tutti_plugin_types::StateUse::Project,
            )
            .map_err(StateError::from),
        )
    }

    fn load_preset(&self, id: &tutti_plugin_types::PresetId) -> Answer<Result<(), PresetError>> {
        let Some(mut plugin) = self.plugin.clone() else {
            return Answer::ready(Err(PresetError::Unsupported));
        };
        Answer::ready(Writes::load_preset(
            &mut plugin,
            tutti_fixtures::main_thread(),
            id,
        ))
    }
}

impl tutti_plugin_types::MainThreadCalls for Inert {
    tutti_plugin_types::main_calls_via!(self.route);
}

impl tutti_plugin_types::Health for Inert {
    fn is_crashed(&self) -> bool {
        false
    }
    fn crash_cause(&self) -> Option<PluginFailure> {
        None
    }
    fn rate_refusal(&self) -> Option<tutti_plugin_types::RateRefusal> {
        None
    }
    fn block_counts(&self) -> tutti_plugin_types::PipelineCounts {
        tutti_plugin_types::PipelineCounts::default()
    }
    fn refused_edits(&self) -> u64 {
        0
    }

    fn terminate(&self, _reason: tutti_plugin_types::TerminationReason) {}
}
