//! Where a format can run: the hosting markers.
//!
//! A format is [`Loaded`] in its `-host` crate. Whether the host may load it
//! into its own process, or serve it from another one with an editor-only
//! second instance here, is a fact the format states by implementing
//! [`InProcess`] or [`OutOfProcess`]. A host that needs one names it as a
//! bound, so a format without it is refused at compile time, not at load.
//!
//! The markers are safe traits: a wrong impl is a behaviour bug (an editor that
//! drifts from its audio instance), not undefined behaviour. They are explicit
//! opt-in, so a format that writes neither impl is hostable nowhere. Every impl
//! is listed in the plugin contract's `hostings` (`cargo xtask check-hosting`).

use std::path::Path;
use tutti_platform::Instant;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use dpi::Size;
use tutti_plugin_ipc_ffi::Ready;

use crate::{
    AutomationMode, ContentScale, Control, EditorCapabilities, EditorError, EditorOpened, KeyEvent,
    KeyUse, Loaded, MainThreadMarker, MainWorkHandle, ParamEdit, PluginDescriptor, PluginError,
    PluginId, PluginRef, PluginResult, Request, Wakeups, WindowHandle, Wraps,
};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// The format can run in the host's own process.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be hosted in this process",
    note = "implement `InProcess` only if the plugin can be loaded and run here"
)]
pub trait InProcess:
    Loaded<Later = std::convert::Infallible, Controller: Wraps<Plugin = Self>> + Control
{
    /// Loads the plugin into this process, not activated, honouring the
    /// format's own thread rules.
    ///
    /// # Errors
    ///
    /// The file cannot be opened, the chosen plugin is not in it, the id names a
    /// plugin of another format ([`PluginRef::id_for`]), or the plugin refuses
    /// to be created.
    ///
    /// `work` is the collector of the instance's owner: a drop that finds
    /// itself off the main thread hands its close there (see
    /// [`MainWork`](crate::MainWork)).
    fn load_in_process(
        main: MainThreadMarker,
        work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self>;

    /// Where this instance came from, however it was loaded: what [`Reopen`]
    /// loads again. The file is the one the format opened (a module, or a
    /// library a format was pointed at in place of its bundle), and the id is
    /// the plugin's, filled in when the load chose none.
    fn origin(&self) -> &PluginRef;

    /// The collector this instance hands a close to from a drop off the main
    /// thread: what [`Reopen`] gives the instance it loads.
    fn main_work(&self) -> &MainWorkHandle;
}

/// The format lists the plugins of a file without activating any.
///
/// The listing is the catalog's: identity, class and an editor flag, read as far
/// as the format allows. A CLAP factory gives each plugin it lists, a VST3 factory
/// each audio class it can create, an AU bundle each unit it declares and the
/// system has registered, a VST2 shell each sub-plugin. VST2 has no listing short
/// of a load (the plugin's init runs, it is not resumed), so its listing loads.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot list the plugins of a file without activating any",
    note = "implement `Describe` only if the file can be read without activating a plugin"
)]
pub trait Describe: Loaded {
    /// Every plugin in the file at `path`, each with its id (never `None`), in the file's own
    /// order, and whether the file's plugin lets that list be cached.
    /// `main` is the caller's proof that it is on the main thread, which a
    /// format that loads to describe needs and the others ignore.
    ///
    /// # Errors
    ///
    /// [`PluginError::Load`] at the stage the format's loader refused the file
    /// (a path that is no file or bundle for the format included), or another
    /// [`PluginError`] for a refusal with no stage.
    fn describe(main: MainThreadMarker, path: &Path) -> PluginResult<Listing>;
}

/// What [`Describe::describe`] read of one file: its plugins, each with its id,
/// and whether the file's plugin allows the list to be cached.
///
/// The cacheability is the file's, one per listing, never one per plugin.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(Serialize, Deserialize),
    serde(
        try_from = "(Vec<(PluginId, PluginDescriptor)>, Cacheability)",
        into = "(Vec<(PluginId, PluginDescriptor)>, Cacheability)"
    )
)]
pub struct Listing {
    plugins: Vec<(PluginId, PluginDescriptor)>,
    cacheability: Cacheability,
}

#[cfg(feature = "serde")]
#[expect(
    clippy::infallible_try_from,
    reason = "every plugin list and cacheability is a listing; `try_from` is the spelling `check-range-types` accepts for a private-field type"
)]
impl TryFrom<(Vec<(PluginId, PluginDescriptor)>, Cacheability)> for Listing {
    type Error = std::convert::Infallible;

    fn try_from(
        (plugins, cacheability): (Vec<(PluginId, PluginDescriptor)>, Cacheability),
    ) -> Result<Self, Self::Error> {
        Ok(Self {
            plugins,
            cacheability,
        })
    }
}

#[cfg(feature = "serde")]
impl From<Listing> for (Vec<(PluginId, PluginDescriptor)>, Cacheability) {
    fn from(listing: Listing) -> Self {
        (listing.plugins, listing.cacheability)
    }
}

impl Listing {
    /// A cacheable listing of `plugins`, each by the id its format names it by.
    #[must_use]
    pub fn new(plugins: Vec<(PluginId, PluginDescriptor)>) -> Self {
        Self {
            plugins,
            cacheability: Cacheability::Cacheable,
        }
    }

    /// The same listing, which the file's plugin says is not to be cached.
    #[must_use]
    pub fn uncacheable(mut self) -> Self {
        self.cacheability = Cacheability::Uncacheable;
        self
    }

    /// The same file's listing with `plugins` in place of its own, to set what a
    /// later read of each adds to its descriptor; its cacheability is kept.
    #[must_use]
    pub fn replacing_plugins(self, plugins: Vec<(PluginId, PluginDescriptor)>) -> Self {
        Self { plugins, ..self }
    }

    /// Every plugin of the file, in the file's own order.
    #[must_use]
    pub fn plugins(&self) -> &[(PluginId, PluginDescriptor)] {
        &self.plugins
    }

    /// The plugins, owned, each with its id.
    #[must_use]
    pub fn into_plugins(self) -> Vec<(PluginId, PluginDescriptor)> {
        self.plugins
    }

    /// Whether a scan may answer "what does this file hold?" from this listing
    /// later.
    #[must_use]
    pub fn cacheability(&self) -> Cacheability {
        self.cacheability
    }
}

/// Whether a file's listing may be kept and answered from later.
///
/// A plugin that says its list is not to be cached (a VST3 factory's
/// `kClassesDiscardable`) makes a scan read the file again each time, whatever
/// its modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Cacheability {
    /// The listing stands until the file changes.
    #[default]
    Cacheable,
    /// The plugin says its list is not to be cached: every scan reads the file.
    Uncacheable,
}

/// The format can be served from another process, with its editor elsewhere.
///
/// The promise: the audio instance runs in another process;
/// an editor-only second instance of the same module runs here and shows what
/// the audio instance holds; state and parameters cross only by id and by
/// blob, never as a pointer, handle or callback of the plugin's.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be hosted over IPC",
    note = "its editor cannot run apart from its audio instance"
)]
pub trait OutOfProcess: Loaded {
    /// The editor-only instance in the host process.
    type Editor: Editor;

    /// What the server calls to build the audio instance, not activated.
    ///
    /// # Errors
    ///
    /// As [`InProcess::load_in_process`].
    fn load_served(
        main: MainThreadMarker,
        work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self>;

    /// What the host calls to build the editor instance. It is never
    /// activated and never renders.
    ///
    /// # Errors
    ///
    /// As [`InProcess::load_in_process`].
    fn load_editor(
        main: MainThreadMarker,
        work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self::Editor>;
}

/// A loaded plugin can be loaded again the same way, in the same hosting: what
/// a fork of the graph needs before it copies the state across.
///
/// Every [`InProcess`] format has it, from its [`origin`](InProcess::origin); an out-of-process
/// hosting implements it by starting a new server.
pub trait Reopen: Loaded {
    /// A fresh instance of the same plugin, not activated, with
    /// none of this one's state.
    ///
    /// # Errors
    ///
    /// As [`InProcess::load_in_process`].
    fn reopen(&self, main: MainThreadMarker) -> PluginResult<Self>;
}

impl<L: InProcess> Reopen for L {
    fn reopen(&self, main: MainThreadMarker) -> PluginResult<Self> {
        L::load_in_process(main, self.main_work(), self.origin())
    }
}

/// A plugin's editor window, in whatever object holds the plugin: a
/// [`Control`] (loaded or active) or an [`Editor`] (the
/// editor-only instance). Every method is a main-thread call, which the
/// `MainThreadMarker` proves.
///
/// Every method is required but [`open_floating_editor`](Self::open_floating_editor),
/// [`set_editor_scale`](Self::set_editor_scale) and [`editor_key`](Self::editor_key), whose default is a typed
/// refusal, so an implementation states its answer to each other rather than
/// inheriting one.
pub trait EditorWindow {
    /// Whether the plugin has an editor it can embed or open.
    fn has_editor(&self, main: MainThreadMarker) -> bool;

    /// Embeds the editor into `parent`, whose backing-store scale is `scale`
    /// (forwarded where the format takes it; see [`ContentScale`]), and returns
    /// its size, in the unit the format counts in ([`EditorUnit`](crate::EditorUnit)):
    /// a [`Size::Physical`] where the window system works in device pixels, a
    /// [`Size::Logical`] where it works in points. The editor keeps `scale` to
    /// convert a size it is later given in the other unit.
    ///
    /// The result also says whether the editor was brought in step with the
    /// audio instance ([`EditorOpened::mirrored`]): a format whose editor is
    /// the plugin's own instance has nothing to mirror.
    ///
    /// # Errors
    ///
    /// The plugin has no editor, or refuses or fails to open it.
    fn open_editor(
        &mut self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> PluginResult<EditorOpened<Size>>;

    /// Opens the editor as a plugin-owned floating window. No parent in, no
    /// size out.
    ///
    /// Defaulted to a refusal: only CLAP has the concept.
    ///
    /// # Errors
    ///
    /// The format has no floating editor, or the plugin refuses.
    fn open_floating_editor(&mut self, main: MainThreadMarker) -> PluginResult<EditorOpened<()>> {
        let _ = main;
        Err(PluginError::Editor(EditorError::PluginError(
            "this plugin format has no floating-window editor".into(),
        )))
    }

    /// Tells the open editor its window's backing-store scale changed (it moved
    /// to another monitor), without closing it: CLAP's `gui.set_scale` and VST3's
    /// `IPlugViewContentScaleSupport::setContentScaleFactor`.
    ///
    /// Defaulted to a refusal, [`EditorError::ScaleUnsupported`], as
    /// [`open_floating_editor`](Self::open_floating_editor) is: VST2 takes the
    /// scale only at open, and AU and every logical-pixel window (Cocoa) are
    /// scaled by the OS, so for them there is nothing to tell.
    ///
    /// # Errors
    ///
    /// [`EditorError::ScaleUnsupported`] as above, and any other refusal of the
    /// plugin or of a missing editor.
    fn set_editor_scale(
        &mut self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> PluginResult<()> {
        let _ = (main, scale);
        Err(PluginError::Editor(EditorError::ScaleUnsupported))
    }

    /// Forwards a key the host's window received to the open editor, and reports
    /// whether the editor used it: VST2's `effEditKeyDown` and `effEditKeyUp`.
    ///
    /// Defaulted to a refusal, [`EditorError::KeysUnsupported`], as
    /// [`set_editor_scale`](Self::set_editor_scale) is: a format states whether it takes
    /// keys rather than inheriting "not used".
    ///
    /// # Errors
    ///
    /// [`EditorError::KeysUnsupported`] as above, and any other refusal of the plugin or of
    /// a missing editor.
    fn editor_key(&mut self, main: MainThreadMarker, event: KeyEvent) -> PluginResult<KeyUse> {
        let _ = (main, event);
        Err(PluginError::Editor(EditorError::KeysUnsupported))
    }

    /// Closes the editor. The plugin stays loaded. Nothing happens when no
    /// editor is open.
    fn close_editor(&mut self, main: MainThreadMarker);

    /// The editor's main-thread tick, where the format has one that is not a
    /// request: VST2's `effEditIdle`, VST3's run loop on Linux. What a plugin
    /// asks for (CLAP's timers, descriptors and callbacks) is served by
    /// [`Driven::take_requests`](crate::Driven::take_requests) and
    /// [`Lifecycle::drive`](crate::Lifecycle::drive), so a [`Control`]
    /// that has no such tick does nothing here. An [`Editor`] has no
    /// `Lifecycle` to feed, so its idle serves those requests itself.
    fn editor_idle(&mut self, main: MainThreadMarker);

    /// What the plugin wants the host's main loop to wait on, added to `out`
    /// (the caller clears it first): the descriptors it asked to have watched
    /// and the earliest deadline of its timers (CLAP's `posix-fd-support` and
    /// `timer-support`, VST3's `Linux::IRunLoop`). The loop waits on them
    /// together with its own sources, so a plugin's event sources are the
    /// loop's, not a tick's scan. Reads only; a format with none leaves `out`
    /// empty, which is the default.
    ///
    /// A deadline is when a wait should end, not a promise to fire: a format
    /// floors a period it cannot serve at once so that a timer asking for zero
    /// does not spin the loop.
    fn wakeups(&mut self, main: MainThreadMarker, out: &mut Wakeups) {
        let _ = (main, out);
    }

    /// Hands the plugin what fired: the descriptors in `ready` and the timers
    /// due at `now`. Called after a wait on [`wakeups`](Self::wakeups) ended
    /// with something ready or due, on the main thread. A format either runs
    /// the plugin's callbacks now (VST3's handlers) or latches what is due for
    /// the pass that already serves its requests
    /// ([`Driven::take_requests`](crate::Driven::take_requests): CLAP's
    /// `on_fd` and `on_timer`, under the lifecycle's budget). The default does
    /// nothing.
    fn wake(&mut self, main: MainThreadMarker, ready: &[Ready], now: Instant) {
        let _ = (main, ready, now);
    }

    /// The view's static resize capabilities.
    fn editor_capabilities(&mut self, main: MainThreadMarker) -> EditorCapabilities;

    /// Asks the view to take `requested`, in either unit (converted at the
    /// editor's scale where the format counts in the other); it answers with the
    /// size it took, in the format's own unit as [`open_editor`](Self::open_editor)
    /// does.
    ///
    /// # Errors
    ///
    /// The format or the plugin cannot resize.
    fn set_editor_size(&mut self, main: MainThreadMarker, requested: Size) -> PluginResult<Size>;

    /// A size the plugin asked its window to take, if it asked since the last
    /// poll, in the format's own unit.
    fn poll_editor_resize_request(&mut self, main: MainThreadMarker) -> Option<Size>;
}

/// The editor-only instance an [`OutOfProcess`] format loads in the host
/// process while its audio instance runs in another.
///
/// It shows the plugin's GUI and is kept faithful to the audio instance by the
/// host: parameter writes and the state blob go to it, and the parameter edits
/// the user makes in it come back through [`poll_edits`](Self::poll_edits).
/// Every method is a main-thread call, which the `MainThreadMarker` proves. Its
/// window is an [`EditorWindow`].
pub trait Editor: EditorWindow + Send {
    /// Mirrors a parameter write so the editor's display follows a host-side
    /// edit. Normalized, as the audio path takes it; an impl denormalizes at its
    /// own edge if its format speaks plain units.
    ///
    /// This carries host writes only: a value the plugin reports of its own
    /// parameters (a meter, a read-only parameter) does not come through here.
    /// A write the plugin refuses ([`ParamWriteError`](crate::ParamWriteError):
    /// undeclared, read-only) is not mirrored either.
    fn set_parameter(&mut self, main: MainThreadMarker, id: ParamId, value: Normalized);

    /// Mirrors the audio instance's state into the editor instance.
    ///
    /// # Errors
    ///
    /// The plugin refuses the state.
    fn set_state(&mut self, main: MainThreadMarker, data: &[u8]) -> PluginResult<()>;

    /// The parameter edits the user made in the editor since the last poll, in
    /// the order the plugin made them: the changes the host sends to the audio
    /// instance, and the gesture around them.
    fn poll_edits(&mut self, main: MainThreadMarker) -> Vec<ParamEdit>;

    /// The editor instance's whole state, for the host to give the audio
    /// instance what the user changed in the editor that is not a parameter.
    ///
    /// # Errors
    ///
    /// The plugin cannot save its state.
    fn save_state(&mut self, main: MainThreadMarker) -> PluginResult<Vec<u8>>;

    /// Whether the plugin said its state changed since the last call (CLAP
    /// `state.mark_dirty`, VST3 `setDirty`). Consumes the signal. `false` for a
    /// format without one; the host still reads the state when the editor
    /// closes.
    fn take_dirty(&mut self, main: MainThreadMarker) -> bool {
        let _ = main;
        false
    }

    /// What the editor instance asked of the host since the last call, oldest
    /// first, appended to `out`: the same meaning as
    /// [`Driven::take_requests`](crate::Driven::take_requests), for the
    /// requests the host must answer. The editor instance serves its own
    /// callbacks, timers and descriptors in
    /// [`editor_idle`](EditorWindow::editor_idle) and is never active, so what
    /// it yields is a [`Request::Transport`] (CLAP `transport-control`: a
    /// plugin's own buttons call the host of the instance that shows them; they
    /// are read from the instance's [`TransportCells`](crate::TransportCells)). A
    /// format with nothing to ask keeps the default and appends nothing.
    fn take_requests(&mut self, main: MainThreadMarker, out: &mut Vec<Request>) {
        let _ = (main, out);
    }

    /// Shows the host's automation mode in the editor. No-op for a format
    /// without the concept.
    fn set_automation_state(&mut self, main: MainThreadMarker, mode: AutomationMode) {
        let _ = (main, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginClass;

    fn plugin(name: &str) -> (PluginId, PluginDescriptor) {
        (
            PluginId::Clap(name.into()),
            PluginDescriptor::new(name, PluginClass::Unknown),
        )
    }

    /// **Replacing a listing's plugins keeps the file's cacheability**: it is the
    /// file's, not the plugins'.
    ///
    /// Spec: tutti.load.describe#4
    #[test]
    fn replacing_plugins_keeps_the_cacheability_and_swaps_the_plugins() {
        let uncacheable = Listing::new(vec![plugin("a")]).uncacheable();
        let swapped = uncacheable.replacing_plugins(vec![plugin("b"), plugin("c")]);
        assert_eq!(swapped.cacheability(), Cacheability::Uncacheable);
        assert_eq!(swapped.plugins(), [plugin("b"), plugin("c")]);

        let cacheable = Listing::new(vec![plugin("a")]).replacing_plugins(vec![plugin("b")]);
        assert_eq!(cacheable.cacheability(), Cacheability::Cacheable);
    }
}
