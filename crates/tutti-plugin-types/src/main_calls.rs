//! A plugin's main-thread calls as its handle makes them: [`MainThreadCalls`].

use dpi::Size;
use tutti_platform::Instant;
use tutti_plugin_ipc_ffi::Ready;
use tutti_rt::PushError;
use tutti_units::{Calls, Losses};

use crate::{
    AutomationMode, AutomationModeError, ContentScale, EditorCapabilities, EditorError,
    EditorOpened, EditorSize, KeyEvent, KeyUse, MainThreadMarker, MidiAssignment, MidiMapApplied,
    PluginLearnError, PluginPreset, PluginWiring, PresetError, PresetId, TrackInfo, Wakeups,
    WindowHandle,
};

/// The calls a plugin's handle makes on its main thread that both hostings
/// answer, each as the hosting reaches the plugin: a plugin in this process is
/// locked and called, one in a plugin server is asked on the bridge.
///
/// A call takes the [`MainThreadMarker`] where the plugin's format needs the
/// main thread, and a lost plugin answers each in its own typed way, never a
/// default that looks like an answer.
pub trait MainThreadCalls: Send + Sync {
    /// Announces the host's automation mode, for the editor's UI feedback
    /// (VST3 `IAutomationState`). Applies to the whole plugin. `Ok(())` means
    /// delivered, not that the plugin visibly reacted.
    ///
    /// # Errors
    ///
    /// [`AutomationModeError`]: the plugin is gone, the push was dropped (the
    /// command queue was full, or an in-process plugin's main thread did not
    /// run the call), or this plugin carries no such advisory.
    fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError>;

    /// Tells the plugin what the host says of the track it sits on. A format
    /// with no place for it takes it and drops it, which is `Ok`.
    ///
    /// # Errors
    ///
    /// [`PushError::Disconnected`] when the plugin is lost, [`PushError::Full`]
    /// when a plugin server's queue was full.
    fn set_track_info(&self, main: MainThreadMarker, info: &TrackInfo) -> Result<(), PushError>;

    /// The plugin's wiring read now, so a controller table it re-declared
    /// shows; `None` when the plugin is lost.
    fn wiring(&self, main: MainThreadMarker) -> Option<PluginWiring>;

    /// Hands the plugin the app's controller entries, replacing the last set,
    /// and says who applies them. [`Host`](MidiMapApplied::Host) when the plugin
    /// is lost: the host translates what no plugin took.
    fn set_app_midi_map(&self, main: MainThreadMarker, app: &[MidiAssignment]) -> MidiMapApplied;

    /// Arms or disarms the plugin's own MIDI learn.
    ///
    /// # Errors
    ///
    /// The plugin's refusal, or [`Lost`](PluginLearnError::Lost) when it is
    /// gone.
    fn arm_plugin_midi_learn(
        &self,
        main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), PluginLearnError>;

    /// Every preset the plugin advertises, in its own order: the list is read
    /// once at load, in both hostings.
    ///
    /// # Errors
    ///
    /// [`PresetError::Lost`] when the plugin is gone.
    fn presets(&self, main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError>;

    /// The preset the plugin considers current, when it will say: `None` when
    /// the format has no query for it, the plugin declined or it is lost.
    fn current_preset(&self, main: MainThreadMarker) -> Option<PresetId>;

    /// Embeds the plugin's editor into `parent` and returns the size it asked
    /// for ([`EditorWindow::open_editor`](crate::EditorWindow::open_editor)).
    ///
    /// # Errors
    ///
    /// [`EditorError`]: the plugin is lost, has no editor, or refuses it.
    fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<Size>, EditorError>;

    /// Opens the editor as a window the plugin owns
    /// ([`EditorWindow::open_floating_editor`](crate::EditorWindow::open_floating_editor)).
    ///
    /// # Errors
    ///
    /// As [`open_editor`](Self::open_editor).
    fn open_floating_editor(&self, main: MainThreadMarker)
    -> Result<EditorOpened<()>, EditorError>;

    /// Tells the open editor its window's backing-store scale changed.
    ///
    /// # Errors
    ///
    /// [`EditorError::ScaleUnsupported`] for a format that takes the scale only
    /// at open, and otherwise as [`open_editor`](Self::open_editor).
    fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError>;

    /// Forwards a key to the open editor and reports whether it used it.
    ///
    /// # Errors
    ///
    /// [`EditorError::KeysUnsupported`] for a format that takes no keys, and
    /// otherwise as [`open_editor`](Self::open_editor).
    fn editor_key(&self, main: MainThreadMarker, event: KeyEvent) -> Result<KeyUse, EditorError>;

    /// Closes the editor, if one is open.
    fn close_editor(&self, main: MainThreadMarker);

    /// The editor's tick: the format's idle tick and, for a plugin in this
    /// process, the pump of what the plugin asked of the host.
    fn editor_idle(&self, main: MainThreadMarker);

    /// What the plugin wants the host's main loop to wait on, added to `out`
    /// ([`EditorWindow::wakeups`](crate::EditorWindow::wakeups)); nothing for a
    /// plugin that is lost or whose server runs its own loop.
    fn editor_wakeups(&self, main: MainThreadMarker, out: &mut Wakeups);

    /// Hands the plugin what fired of what [`editor_wakeups`](Self::editor_wakeups)
    /// asked ([`EditorWindow::wake`](crate::EditorWindow::wake)).
    fn editor_wake(&self, main: MainThreadMarker, ready: &[Ready], now: Instant);

    /// Asks the plugin to resize its editor and returns the size it applied.
    ///
    /// # Errors
    ///
    /// As [`open_editor`](Self::open_editor), and an editor that cannot be
    /// resized.
    fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: EditorSize,
    ) -> Result<Size, EditorError>;

    /// What the open editor supports: resizing, DPI scaling and the rest; the
    /// default capabilities when the plugin is lost.
    fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities;

    /// A size the plugin asked its window to take since the last poll.
    fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<Size>;

    /// How many parameter-change events the plugin sent that the host lost, over
    /// the plugin's life ([`EditPasses::dropped_reported_edits`](crate::EditPasses::dropped_reported_edits));
    /// zero once the plugin is lost.
    fn dropped_parameter_events(&self) -> Losses;

    /// How many callbacks the plugin made from a thread its format's rules
    /// forbid, which the host refused, over the plugin's life; zero once it is
    /// lost.
    fn refused_off_thread_calls(&self) -> Calls;

    /// How many calls of the plugin into a host callback panicked, over its
    /// life; zero once it is lost.
    fn panicked_callbacks(&self) -> Calls;

    /// How many of the plugin's own log lines were lost before the node could
    /// log them, over its life; none once it is lost.
    fn log_lines_lost(&self) -> Losses;
}
