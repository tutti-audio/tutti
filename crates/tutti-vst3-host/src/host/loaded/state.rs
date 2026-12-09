//! Programs and units, the compatibility JSON, and the state container.

use tutti_plugin_types::{BareFrame, MAX_STATE_BYTES, MainThreadMarker, Opened, StateFrameError};

use super::*;

impl Vst3Loaded {
    /// The guard of the host objects the plugin's processing calls into: a
    /// panic in one counts in [`panicked_callbacks`](Self::panicked_callbacks).
    pub(crate) fn panics(&self) -> tutti_rt::PanicTally {
        tutti_rt::PanicTally::new(self.panicked_callbacks.writer())
    }

    /// The plugin's program lists — the named preset sets its units select
    /// from. Empty if the plugin doesn't implement `IUnitInfo`.
    ///
    /// Read before [`units`](Self::units), which needs the list ids to tell a
    /// unit's real program list from one it names but the plugin never
    /// publishes. Main/UI thread.
    pub fn program_lists(&self, main: MainThreadMarker) -> Vec<Vst3ProgramListInfo> {
        self.plugin.program_lists(main)
    }

    /// The plugin's unit tree — the groups it sorts parameters, programs and
    /// note expressions into. Empty if the plugin doesn't implement
    /// `IUnitInfo`.
    ///
    /// Returned flat, in the plugin's own order, with each unit naming its
    /// parent. Assembling a tree is the caller's job: a host that only wants to
    /// label parameter groups never needs one, and the shapes a plugin can
    /// report (orphans, cycles) have no single right resolution to bake in
    /// here.
    ///
    /// A unit whose `programListId` names no published list gets
    /// `program_list: None` — see [`Vst3UnitInfo::program_list`] for why, and
    /// [`Vst3UnitInfo::has_dangling_program_list`] to detect it. Main/UI
    /// thread.
    pub fn units(&self, main: MainThreadMarker) -> Vec<Vst3UnitInfo> {
        self.plugin.units(main)
    }

    /// Name of one program in a list, or `None` if the plugin doesn't
    /// implement `IUnitInfo` or refuses the index.
    ///
    /// `list_id` is a [`Vst3ProgramListInfo::id`], **not** an index into
    /// [`program_lists`](Self::program_lists) — the two spaces differ, and a
    /// plugin is free to number its lists however it likes. Main/UI thread.
    pub fn program_name(
        &self,
        main: MainThreadMarker,
        list_id: i32,
        program_index: u32,
    ) -> Option<String> {
        self.plugin.program_name(main, list_id, program_index)
    }

    /// The unit the plugin currently considers selected — which part of a
    /// multitimbral instrument its editor is showing. `None` if the plugin
    /// doesn't implement `IUnitInfo`.
    ///
    /// Unlike the other accessors here this cannot fail: `getSelectedUnit`
    /// returns the id directly with no result code, so a plugin that
    /// implements the interface always answers. Main/UI thread.
    pub fn selected_unit(&self, main: MainThreadMarker) -> Option<crate::UnitId> {
        self.plugin.selected_unit(main)
    }

    /// Tells the plugin which unit the host's UI is now showing, so a plugin
    /// with its own editor can follow. Returns `false` if the plugin doesn't
    /// implement `IUnitInfo` or refuses the id.
    ///
    /// The one write on this interface. Pass
    /// [`UnitId::ROOT`](crate::UnitId::ROOT) to select the implicit
    /// top-level unit. Main/UI thread.
    #[must_use]
    pub fn select_unit(&mut self, main: MainThreadMarker, unit_id: crate::UnitId) -> bool {
        self.plugin.select_unit(main, unit_id)
    }

    /// Which unit a given bus channel belongs to, or `None` if the plugin
    /// doesn't implement `IUnitInfo` or maps nothing to that channel.
    ///
    /// Main/UI thread.
    pub fn unit_by_bus(
        &self,
        main: MainThreadMarker,
        media_type: tutti_vst3_ffi::MediaType,
        direction: tutti_vst3_ffi::BusDirection,
        bus_index: i32,
        channel: i32,
    ) -> Option<crate::UnitId> {
        self.plugin
            .unit_by_bus(main, media_type, direction, bus_index, channel)
    }

    /// Reads the bundle's machine-readable compatibility / migration info as a
    /// JSON string, via the factory's `IPluginCompatibility` class (the
    /// moduleinfo "compatibility" section). Describes which older plugins this
    /// one can replace, so a host can offer to swap an unavailable plugin for a
    /// compatible successor and migrate its state.
    ///
    /// Unlike the other accessors this is a **factory-level** class, not a
    /// controller/processor extension: it enumerates the factory's classes,
    /// finds the one in the "Plugin Compatibility Class" category, instantiates
    /// it, and reads its JSON. Returns `None` if the bundle ships no such class.
    /// Main/UI thread.
    pub fn compatibility_json(&self, _main: MainThreadMarker) -> Option<String> {
        self._library.module().compatibility_json(self.panics())
    }

    /// Captures the plugin's state as an opaque byte blob suitable for
    /// persisting and later feeding back to [`load_state`](tutti_plugin_types::Writes::load_state).
    ///
    /// This carries **both** of the plugin's streams. The spec gives the
    /// controller its own `getState`/`setState` pair, distinct from the
    /// component's, holding what only the UI knows: scroll position, the
    /// selected tab, a meter's display mode. Saving just the component stream
    /// discards all of it on every save/restore.
    ///
    /// The two are length-prefixed rather than concatenated, because each half
    /// is a private format of unknown length — only an explicit length prefix
    /// can split them again.
    ///
    /// The bytes within each half are the plugin's private format; the host
    /// never interprets them. A plugin with no state at all yields an empty
    /// blob, which `set_state` accepts back as a no-op.
    ///
    /// The component's stream holds only what a process call has delivered. A
    /// write made while the plugin is not active waits in `carried` for the
    /// next activation's first block, and one handed to a Processor waits for a
    /// block to take it: the blob does not hold them, and
    /// [`Writes::pending`](tutti_plugin_types::Writes::pending) states them
    /// beside it. A write a plugin makes
    /// itself (`performEdit`) while no block runs is the plugin's to carry; the
    /// host sees it only if the app relays it through `set_parameter`.
    ///
    /// # Errors
    ///
    /// Returns [`Vst3Error::StateError`] if the
    /// host-side `IBStream` wrapper cannot be created,
    /// [`Vst3Error::StateTooLarge`] if a stream or the packed state passes the size limit, or
    /// [`Vst3Error::PluginError`] if the plugin
    /// fails `getState`. A parameter dump is **not** substituted: a plugin's
    /// state covers more than parameters (active preset, internal DSP state,
    /// sample references), so a lossy synthetic blob would restore incorrectly
    /// while masquerading as faithful state.
    ///
    /// A controller that fails its own `getState` is **not** an error: the
    /// component half is the one a project cannot be restored without, and
    /// plenty of controllers have no UI state to give. That half degrades to
    /// empty and the component half is still returned.
    pub(in crate::host) fn read_state(&self, main: MainThreadMarker) -> Result<Vec<u8>> {
        let component = self.read_component_state(main)?;
        let controller = self.read_controller_state(main)?;
        let packed = pack_state(&component, &controller)?;
        if packed.len() > MAX_STATE_BYTES {
            return Err(Vst3Error::StateTooLarge {
                bytes: packed.len(),
            });
        }
        Ok(packed)
    }

    /// Reads the controller's own `getState` stream, or `None` when there is no
    /// controller, it does not implement the call, or it fails.
    ///
    /// Failure is folded into `None` rather than surfaced: see
    /// [`save_state`](tutti_plugin_types::Control::save_state) for why a controller's UI state is best-effort
    /// while the component's is not. A stream the host's size limit refused is no failure of the
    /// controller's: it is [`Vst3Error::StateTooLarge`].
    pub(super) fn read_controller_state(&self, main: MainThreadMarker) -> Result<Option<Vec<u8>>> {
        self.plugin.controller_state(main).map_err(state_error)
    }

    /// Writes the component's `getState` blob into a fresh `IBStream` and return
    /// the bytes. Shared by [`save_state`](tutti_plugin_types::Control::save_state) and the load-time
    /// controller state-sync in [`initialize`](Self::initialize).
    ///
    /// A `kResultFalse` return (plugin has no state) yields an empty blob;
    /// only a genuine error tresult is surfaced as [`Vst3Error::PluginError`].
    pub(super) fn read_component_state(&self, main: MainThreadMarker) -> Result<Vec<u8>> {
        self.plugin.component_state(main).map_err(state_error)
    }

    /// Feed a component-state blob to the edit controller via
    /// `IEditController::setComponentState`, so a separate controller reflects
    /// the processor's state. No-op if the plugin has no controller or the
    /// blob is empty. Errors from the controller are tolerated (some plugins
    /// return `kResultFalse` when they have no controller state to load) —
    /// this is best-effort synchronisation, shared by
    /// [`load_state`](tutti_plugin_types::Writes::load_state) and [`initialize`](Self::initialize).
    pub(super) fn push_controller_state(&self, main: MainThreadMarker, data: &[u8]) {
        self.plugin.sync_controller_to_component_state(main, data);
    }

    /// Restores plugin state from a blob produced by [`save_state`](tutti_plugin_types::Control::save_state).
    ///
    /// Three things happen, in the order the spec requires. The component gets
    /// its own stream via `IComponent::setState`. The controller is then shown
    /// that same component stream through `setComponentState`, so a separate
    /// controller mirrors the processor's values. Finally the controller gets
    /// its *own* stream via `IEditController::setState` — the UI state that
    /// `setComponentState` cannot carry.
    ///
    /// An empty blob (from a plugin that had no state to save) is a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`Vst3Error::StateError`] if the blob carries this host's container magic and
    /// the container is malformed (an unknown version, a field cut short, a length past the
    /// end), if the
    /// `IBStream` wrapper cannot be created, or
    /// [`Vst3Error::PluginError`] if the plugin
    /// rejects the component blob via `setState`. A controller that rejects its
    /// own stream is tolerated, matching [`save_state`](tutti_plugin_types::Control::save_state).
    pub(in crate::host) fn write_state(
        &mut self,
        main: MainThreadMarker,
        data: &[u8],
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }

        let Unpacked {
            component,
            controller,
        } = unpack_full(data)?;

        // A plugin with no component state still gets the controller's stream.
        if !component.is_empty() {
            self.plugin
                .set_component_state(main, component)
                .map_err(|e| Vst3Error::PluginError {
                    stage: LoadStage::Initialization,
                    source: e,
                })?;

            self.push_controller_state(main, component);
        }

        if let Some(controller) = controller {
            self.push_controller_own_state(main, controller);
        }

        Ok(())
    }

    /// Hands the controller its own `setState` stream — the half
    /// `setComponentState` does not cover.
    ///
    /// Best-effort for the same reason as
    /// [`read_controller_state`](Self::read_controller_state): losing the UI's
    /// scroll position must not fail a project load whose audio state restored
    /// perfectly.
    pub(super) fn push_controller_own_state(&self, main: MainThreadMarker, data: &[u8]) {
        self.plugin.set_controller_state(main, data);
    }
}

/// A failure of a state save as this crate's error: the host's limit is its own variant, any
/// other refusal is the plugin's.
fn state_error(error: tutti_vst3_ffi::Vst3Error) -> Vst3Error {
    match error {
        tutti_vst3_ffi::Vst3Error::StateTooLarge { bytes } => Vst3Error::StateTooLarge { bytes },
        source => Vst3Error::PluginError {
            stage: LoadStage::Initialization,
            source,
        },
    }
}

/// Magic prefixing a two-stream state blob. Chosen to be something no VST3 plugin would
/// plausibly open its own private state with; [`pack_state`] frames a component stream that
/// does begin with it, so a blob that carries the magic is always a container.
pub(super) const STATE_MAGIC: &[u8] = b"TUTTIVS3";

/// How a VST3 state blob opens: the host's magic is the one tag, and a blob without it is the
/// component's own stream.
///
/// VST3 defines no container for a saved state: `IComponent::getState` and
/// `IEditController::getState` each write a stream whose bytes are the plugin's own
/// (`ivstcomponent.h`, `ivsteditcontroller.h`). The container is this host's, so a blob
/// without its magic is accepted as the component stream alone, which [`pack_state`] writes
/// when the controller has no state of its own.
const FRAME: BareFrame = BareFrame::new("VST3", &[STATE_MAGIC]);

/// Container version: the component's length, then the component, then the controller.
pub(super) const STATE_VERSION: u8 = 1;

/// Pack the component and controller streams into one opaque blob.
///
/// Layout: magic, version, then the component length as a little-endian `u32`,
/// then the two payloads. The controller half is whatever remains, so it needs
/// no length of its own.
///
/// A plugin with no controller state at all packs to `component` alone, with no header, unless
/// the component's own bytes begin with the magic: then the container is written with an
/// empty controller half, so the blob is never read as a container it is not. The common
/// case stays the component's own bytes, so nothing re-saves a project merely for having been
/// opened.
///
/// # Errors
///
/// [`StateFrameError::TooLarge`] for a component whose own bytes begin with the magic and
/// whose length no `u32` holds: it cannot be framed, and unframed it would read as a
/// container. Any other component too long to describe is kept alone, dropping the
/// controller's half.
pub(super) fn pack_state(
    component: &[u8],
    controller: &Option<Vec<u8>>,
) -> std::result::Result<Vec<u8>, StateFrameError> {
    let controller = controller.as_deref().unwrap_or_default();
    let magic_led = component.starts_with(STATE_MAGIC);
    if controller.is_empty() && !magic_led {
        return Ok(component.to_vec());
    }

    // A component stream too long to describe in a u32 cannot be split back
    // apart, so keep the half a project cannot be restored without and drop
    // the UI half. 4 GiB of component state is not a case worth a wider field.
    let len = match length_field(component.len(), "component") {
        Ok(len) => len,
        Err(e) if magic_led => return Err(e),
        Err(_) => return Ok(component.to_vec()),
    };

    let mut out = Vec::with_capacity(STATE_MAGIC.len() + 5 + component.len() + controller.len());
    out.extend_from_slice(STATE_MAGIC);
    out.push(STATE_VERSION);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(component);
    out.extend_from_slice(controller);
    Ok(out)
}

/// `len` as a container length field.
fn length_field(len: usize, field: &'static str) -> std::result::Result<u32, StateFrameError> {
    length_of(len as u64, field)
}

/// `len` bytes as a container length field.
fn length_of(len: u64, field: &'static str) -> std::result::Result<u32, StateFrameError> {
    u32::try_from(len).map_err(|_| StateFrameError::TooLarge {
        format: FRAME.format(),
        field,
        len,
    })
}

/// What [`unpack_full`] found in a blob.
#[derive(Debug, PartialEq)]
pub(super) struct Unpacked<'a> {
    pub(super) component: &'a [u8],
    pub(super) controller: Option<&'a [u8]>,
}

/// Splits a blob into its component and controller halves.
///
/// A blob without [`STATE_MAGIC`] is the component's own stream ([`FRAME`]). A blob with it
/// is a container, and one that does not read (an unknown version, a field cut short, a
/// length past the end) is refused by name: splitting at a length there is reason to distrust
/// would hand the component a corrupt stream, and handing it the whole blob would hand it
/// the host's header.
///
/// # Errors
///
/// [`StateFrameError`] for a container that is malformed.
pub(super) fn unpack_full(data: &[u8]) -> std::result::Result<Unpacked<'_>, StateFrameError> {
    let body = match FRAME.open(data) {
        Opened::Bare(component) => {
            return Ok(Unpacked {
                component,
                controller: None,
            });
        }
        Opened::Framed { body, .. } => body,
    };
    let mut reader = FRAME.reader(body);
    match reader.u8("version")? {
        STATE_VERSION => {}
        found => {
            return Err(StateFrameError::UnknownVersion {
                format: FRAME.format(),
                found,
            });
        }
    }
    let len = reader.u32_le("component length")?;
    let component = reader.bytes(u64::from(len), "component")?;
    let controller = reader.take_rest();
    Ok(Unpacked {
        component,
        controller: (!controller.is_empty()).then_some(controller),
    })
}

#[cfg(test)]
mod state_container_tests {
    use super::{
        STATE_MAGIC, STATE_VERSION, StateFrameError, length_of, pack_state as try_pack_state,
        unpack_full,
    };

    fn pack_state(component: &[u8], controller: &Option<Vec<u8>>) -> Vec<u8> {
        try_pack_state(component, controller).unwrap()
    }

    /// Both halves survive the round trip, split back at the right byte.
    #[test]
    fn both_halves_survive_a_round_trip() {
        let component = b"component-private-bytes".as_slice();
        let controller = b"scroll=42;tab=2".to_vec();

        let packed = pack_state(component, &Some(controller.clone()));
        let got = unpack_full(&packed).unwrap();

        assert_eq!(got.component, component);
        assert_eq!(got.controller, Some(controller.as_slice()));
    }

    /// A blob with none of the host's magic is the component's own stream, which VST3 gives
    /// no container (`FRAME`'s rule), and is accepted whole. The fixture is binary and its
    /// leading bytes parse as a valid version-1 header if the magic check were skipped: a
    /// version byte, then a little-endian length well inside the blob.
    #[test]
    fn a_blob_without_the_magic_is_the_component_stream() {
        let mut bare = vec![STATE_VERSION];
        bare.extend_from_slice(&3u32.to_le_bytes());
        bare.extend_from_slice(b"abcdefghijklmno");

        let got = unpack_full(&bare).unwrap();
        assert_eq!(got.component, bare.as_slice());
        assert_eq!(got.controller, None);
    }

    /// A plugin with no controller state packs to exactly the component bytes,
    /// so a project does not churn on disk merely for being opened by a build
    /// that knows about the second stream.
    #[test]
    fn no_controller_state_packs_to_the_bare_component_bytes() {
        let component = b"component-only".as_slice();
        assert_eq!(pack_state(component, &None), component);
        assert_eq!(pack_state(component, &Some(Vec::new())), component);
    }

    /// A component half whose own bytes begin with the magic is not mistaken for a
    /// container, with a controller half and without one.
    #[test]
    fn a_component_blob_starting_with_the_magic_round_trips() {
        let mut component = STATE_MAGIC.to_vec();
        component.extend_from_slice(b"...plugin's own bytes");
        let controller = b"ui".to_vec();

        let packed = pack_state(&component, &Some(controller.clone()));
        let got = unpack_full(&packed).unwrap();
        assert_eq!(got.component, component);
        assert_eq!(got.controller, Some(controller.as_slice()));

        let packed = pack_state(&component, &None);
        let got = unpack_full(&packed).unwrap();
        assert_eq!(got.component, component);
        assert_eq!(got.controller, None);
    }

    /// A container that does not read is refused by name, never read as the component's own
    /// stream: a field cut short, a length past the end, a version this host does not know.
    ///
    /// Spec: tutti.state.model#2
    #[test]
    fn a_malformed_container_is_refused_by_name() {
        let mut truncated = STATE_MAGIC.to_vec();
        truncated.push(STATE_VERSION);
        truncated.extend_from_slice(&[0u8, 1]); // a 2-byte length field, not 4
        assert_eq!(
            unpack_full(&truncated),
            Err(StateFrameError::Truncated {
                format: "VST3",
                field: "component length"
            })
        );

        let mut past_the_end = STATE_MAGIC.to_vec();
        past_the_end.push(STATE_VERSION);
        past_the_end.extend_from_slice(&99u32.to_le_bytes());
        past_the_end.extend_from_slice(b"short");
        assert_eq!(
            unpack_full(&past_the_end),
            Err(StateFrameError::LengthPastEnd {
                format: "VST3",
                field: "component",
                claimed: 99,
                available: 5
            })
        );

        let mut unknown_version = STATE_MAGIC.to_vec();
        unknown_version.push(2);
        unknown_version.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            unpack_full(&unknown_version),
            Err(StateFrameError::UnknownVersion {
                format: "VST3",
                found: 2
            })
        );

        // The magic alone, with no version byte.
        assert_eq!(
            unpack_full(STATE_MAGIC),
            Err(StateFrameError::Truncated {
                format: "VST3",
                field: "version"
            })
        );
    }

    /// An empty controller half is spelled `None`, never `Some(&[])`, so a
    /// caller cannot hand a plugin a zero-length `setState` stream that means
    /// nothing.
    #[test]
    fn an_empty_controller_half_reads_back_as_absent() {
        let packed = pack_state(b"component", &Some(b"x".to_vec()));
        let controller = unpack_full(&packed).unwrap().controller;
        assert_eq!(controller, Some(b"x".as_slice()));

        // Built by hand: a container claiming the whole payload is component.
        let mut zero_tail = STATE_MAGIC.to_vec();
        zero_tail.push(STATE_VERSION);
        zero_tail.extend_from_slice(&9u32.to_le_bytes());
        zero_tail.extend_from_slice(b"component");
        let got = unpack_full(&zero_tail).unwrap();
        assert_eq!(
            (got.component, got.controller),
            (b"component".as_slice(), None)
        );
    }

    /// A length no `u32` holds is refused by name, with its size; one that fits is the field.
    #[test]
    fn a_length_past_four_gibibytes_is_too_large_to_frame() {
        assert_eq!(length_of(7, "component"), Ok(7));
        assert_eq!(
            length_of(u64::from(u32::MAX) + 1, "component"),
            Err(StateFrameError::TooLarge {
                format: "VST3",
                field: "component",
                len: 1 << 32
            })
        );
    }
}
