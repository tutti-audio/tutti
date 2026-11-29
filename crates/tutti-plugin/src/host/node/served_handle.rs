//! The backend of a served plugin's [`PluginHandle`](tutti_plugin_host::PluginHandle).

use tutti_plugin_host::LiveView;
use tutti_plugin_ipc::{Ipc, IpcController};
use tutti_plugin_types::{
    AnyThread, AutomationMode, AutomationModeError, Health, PipelineCounts, PluginFailure,
    RateRefusal, RenderMode, StateError, StateUse, TerminationReason,
};

/// What a handle over a served plugin reaches it through, beside its parameters
/// (the bridge's own [`ParameterCalls`](tutti_plugin_types::ParameterCalls)): the
/// bridge's [`AnyThread`], except that a render mode is announced through the
/// plugin's lifecycle, which records the want and the tell, so the plugin's
/// answer settles it and is never read as a mode nobody asked for.
pub(super) struct ServedHandle {
    served: IpcController,
    live: LiveView<Ipc>,
}

impl ServedHandle {
    pub(super) fn new(served: IpcController, live: LiveView<Ipc>) -> Self {
        Self { served, live }
    }
}

impl AnyThread for ServedHandle {
    fn save_state(
        &self,
        state_use: StateUse,
    ) -> Result<tutti_plugin_types::PluginState, StateError> {
        self.served.save_state(state_use)
    }

    fn set_render_mode(&self, mode: RenderMode) -> bool {
        self.live
            .announce_render_mode(mode, |mode| AnyThread::set_render_mode(&self.served, mode))
    }

    fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
        self.served.set_automation_mode(mode)
    }
}

impl Health for ServedHandle {
    fn is_crashed(&self) -> bool {
        Health::is_crashed(&self.served)
    }

    fn crash_cause(&self) -> Option<PluginFailure> {
        self.served.crash_cause()
    }

    fn rate_refusal(&self) -> Option<RateRefusal> {
        self.served.rate_refusal()
    }

    fn block_counts(&self) -> PipelineCounts {
        self.served.block_counts()
    }

    fn refused_edits(&self) -> u64 {
        self.served.refused_edits()
    }

    fn terminate(&self, reason: TerminationReason) {
        self.served.terminate(reason);
    }
}
