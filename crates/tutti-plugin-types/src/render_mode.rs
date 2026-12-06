//! [`RenderModeSupport`]: how a format takes a change of
//! [`RenderMode`](tutti_graph_node::RenderMode).
//!
//! The mode is the session's, carried by `tutti_graph_node::Prepare` and copied into
//! a plugin's [`Prepare`](crate::Prepare); the mapping onto a plugin ABI lives
//! at each format's edge. Only VST3 carries it on the block
//! (`ProcessData::processMode`), and even VST3 reaches `kOffline` only through
//! `setupProcessing`. CLAP's `clap_plugin_render.set` is `[main-thread]`
//! (`ext/render.h:33`), AU's `kAudioUnitProperty_OfflineRender` may size
//! buffers at `AudioUnitInitialize`, and VST2 answers it through a host
//! callback, so a plugin takes it beside the sample rate and block size.

/// How a plugin takes a change of [`RenderMode`](tutti_graph_node::RenderMode), fixed for a loaded plugin.
///
/// Every format has the concept, but they differ in when the plugin reads it,
/// and a plugin may lack it altogether. A host asks this once and acts on the
/// answer: a [`Live`](Self::Live) plugin is told, an
/// [`OnActivation`](Self::OnActivation) one is deactivated and activated again
/// in the new mode, and an [`Unsupported`](Self::Unsupported) one is left
/// running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderModeSupport {
    /// The plugin takes the mode while active: CLAP's `render.set`, or VST2's
    /// answer to `audioMasterGetCurrentProcessLevel`, which the host changes
    /// whenever it likes.
    Live,
    /// The plugin reads the mode only when it is activated: VST3's
    /// `setupProcessing`, AU's `AudioUnitInitialize`. A change is a
    /// deactivation and an activation in the new mode, whose answer
    /// ([`Activation::mode`](crate::Activation::mode)) says which mode the
    /// plugin runs in.
    OnActivation,
    /// The plugin has no render mode (a CLAP plugin without `clap.render`, an
    /// Audio Unit that refuses `kAudioUnitProperty_OfflineRender`) and renders
    /// the same either way. A change is recorded for the next activation and
    /// never reactivates the plugin.
    Unsupported,
}

/// What a plugin answered to the render mode it was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeAnswer {
    /// The plugin runs in the mode.
    Took,
    /// The plugin has a render mode and did not take this one: it runs in the
    /// mode it had.
    Refused,
    /// The plugin has no render mode to tell. Asked one anyway, the lifecycle
    /// reads a live tell as a refusal: the plugin did not take it. An
    /// activation that answers it leaves the mode with the host, and reports
    /// nothing.
    Unsupported,
}

/// What a plugin did with the render mode it was told
/// ([`Driven::set_render_mode`](crate::Driven::set_render_mode), or an
/// activation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeTold {
    /// The plugin answered at once.
    Answered(ModeAnswer),
    /// The plugin was told and answers later, through
    /// [`Driven::take_answers`](crate::Driven::take_answers). An activation
    /// that answers it runs in the mode it had until the answer comes.
    Asked,
}
