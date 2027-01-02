//! A plugin in a patch.

use std::any::Any;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tutti_graph::{RenderConfig, RenderMode};
use tutti_nodes_plugin::{PluginNode, PluginNodeConfig, PluginNodeControls, PluginNodeError};
use tutti_plugin_client::{Plugin as ClientPlugin, Reports};
use tutti_plugin_slot::Epoch;

use crate::controls::AnyControls;
use crate::key::{Key, NodeId};
use crate::patch::{
    AnySettings, BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode,
};
use crate::sample::SessionSample;

use super::Plugin;
use super::record::PluginRecord;

/// How long a block of an offline session waits for a plugin before it goes on without it.
const OFFLINE_BLOCK_LIMIT: Duration = Duration::from_secs(10);

/// What the node of a plugin is made of: equal while it is the same plugin, and the node that
/// runs still fits it.
pub(crate) struct PluginNodeSettings<F: SessionSample> {
    record: Arc<PluginRecord<F>>,
    /// The plugin's node epoch that the node was made for, once it is made.
    made_for: OnceLock<Epoch>,
}

impl<F: SessionSample> PluginNodeSettings<F> {
    fn new(record: Arc<PluginRecord<F>>) -> Self {
        Self {
            record,
            made_for: OnceLock::new(),
        }
    }

    pub(crate) fn is_of(&self, record: &Arc<PluginRecord<F>>) -> bool {
        Arc::ptr_eq(&self.record, record)
    }
}

impl<F: SessionSample> PartialEq for PluginNodeSettings<F> {
    fn eq(&self, other: &Self) -> bool {
        let made_for = self.made_for.get().or(other.made_for.get());
        self.is_of(&other.record)
            && made_for.is_none_or(|&epoch| epoch == self.record.state.lock().slot.node_epoch())
    }
}

/// Makes a patch of one node, which plays `plugin`: an instrument or an effect.
///
/// The node is silent while the plugin has none to play, and an effect passes its input on, late
/// by the plugin's latency. When the plugin changes its ports, latency or parameters, the session
/// makes the node again by itself, with the same wires. [`Session::controls`] then gives the new
/// knobs, and the ones that were taken before do nothing. A plugin that restarts itself ends the
/// notes it has down.
///
/// One plugin plays under one key: load it twice to have two.
///
/// [`Session::controls`]: crate::Session::controls
///
/// # Examples
///
/// A synthesizer that plays the notes the app sends:
///
/// ```no_run
/// use tutti_session::{Key, NotesControls, PluginControls, Speakers, notes, plugin, wire};
///
/// const KEYS: Key<NotesControls> = Key::new(1);
/// const SYNTH: Key<PluginControls> = Key::new(2);
///
/// # fn example(session: tutti_session::Session, synth: tutti_session::Plugin)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// session.patch((
///     notes(KEYS),
///     plugin(SYNTH, &synth),
///     wire(KEYS, SYNTH),
///     wire(SYNTH, Speakers),
/// ))?;
/// # Ok(())
/// # }
/// ```
pub fn plugin<Id: NodeId, F: SessionSample>(
    key: Key<PluginNodeControls, Id>,
    plugin: &Plugin<F>,
) -> Patch<Id, F> {
    let settings = PluginNodeSettings::new(Arc::clone(&plugin.record));
    Patch::with_node(
        key.id().clone(),
        settings,
        |settings: &PluginNodeSettings<F>, running: Option<RunningNode<'_>>, context| {
            // A session's transport is its own, so it tells the sessions apart.
            if !std::ptr::eq(
                settings.record.session.as_ptr(),
                Arc::as_ptr(&context.transport),
            ) {
                return Err(PlanError::PluginElsewhere);
            }
            let running = running
                .and_then(RunningNode::downcast::<PluginNodeSettings<F>, PluginNodeControls>);
            // Only a node of the same plugin has anything to go on from.
            let running = running
                .filter(|(running, _)| running.is_of(&settings.record))
                .map(|(_, controls)| controls);
            let built = build_node(settings, running, context).map_err(PlanError::Plugin)?;
            Ok(PlannedNode::New(built))
        },
    )
}

/// Makes a node of the plugin of `settings` as it is now, going on from the one of `running`.
pub(crate) fn build_node<F: SessionSample>(
    settings: &PluginNodeSettings<F>,
    running: Option<&PluginNodeControls>,
    context: &NodeContext,
) -> Result<BuiltNode<F>, PluginNodeError> {
    let mut config = PluginNodeConfig::new(context.transport.source())
        .with_block_limit(find_block_limit(&context.config));
    if let Some(running) = running {
        config = config.continuing(running);
    }
    let (node, controls) = PluginNode::<(ClientPlugin, Reports), F>::new(
        &mut settings.record.state.lock().slot,
        config,
    )?;
    // Settings are built from once.
    let _ = settings.made_for.set(controls.node_epoch());
    let record = Arc::clone(&settings.record);
    // The plugin's work tells what it kept for a patch, and looks whether the node still fits.
    Ok(BuiltNode::new(node, controls).when_accepted(move || {
        record.state.lock().epoch_not_remade = None;
        record.signal.raise();
    }))
}

/// Returns how long a block waits for a plugin: the length of the longest block when it is played,
/// and far longer when it is only rendered.
fn find_block_limit(config: &RenderConfig) -> Duration {
    if config.mode() == RenderMode::Offline {
        return OFFLINE_BLOCK_LIMIT;
    }
    let frames = config.max_block().samples().get() as f64;
    Duration::from_secs_f64(frames / config.sample_rate().get())
}

/// Returns the plugin that the node of `settings` plays, if it is one of a plugin.
pub(crate) fn played_plugin<F: SessionSample>(
    settings: &dyn AnySettings,
) -> Option<&Arc<PluginRecord<F>>> {
    let settings: &dyn Any = settings;
    let settings = settings.downcast_ref::<PluginNodeSettings<F>>()?;
    Some(&settings.record)
}

/// Returns the plugin that the node of `settings` plays, as its address, if it is one of a plugin.
pub(crate) fn find_plugin<F: SessionSample>(settings: &dyn AnySettings) -> Option<*const ()> {
    played_plugin::<F>(settings).map(|record| Arc::as_ptr(record).cast())
}

/// A node to put in the place of one that no longer fits its plugin.
pub(crate) type NewPluginNode<F> = (Box<dyn AnySettings>, BuiltNode<F>);

/// Makes the node of `record` anew, if the one with these controls was made for a plugin that is
/// another by now.
pub(crate) fn remake_node<F: SessionSample>(
    record: &Arc<PluginRecord<F>>,
    controls: &dyn AnyControls,
    context: &NodeContext,
) -> Result<Option<NewPluginNode<F>>, PluginNodeError> {
    let controls: &dyn Any = controls;
    let running = controls
        .downcast_ref::<PluginNodeControls>()
        .expect("the node of a plugin has the controls of one");
    if running.node_epoch() == record.state.lock().slot.node_epoch() {
        return Ok(None);
    }
    let settings = PluginNodeSettings::new(Arc::clone(record));
    let built = build_node(&settings, Some(running), context)?;
    Ok(Some((Box::new(settings), built)))
}
