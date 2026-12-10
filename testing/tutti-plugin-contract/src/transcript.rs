//! The plugin's state blob, read and patched. The layout is the one
//! documented in `tutti-shared-plugin`'s `core` module.
//!
//! The plugin is configured and observed through its state, the one channel
//! every format and every process boundary has: nothing here depends on an
//! environment variable or a symbol of the plugin image.

use crate::active::main_thread;
use tutti_plugin_types::{
    Control, Controller, Driven, EditPasses, EditorWindow, MainThreadMarker, PluginResult,
    StateUse, Wraps, Writes,
};

use crate::Format;
use crate::spec::Mode;
pub use tutti_shared_plugin::transcript::{
    CLOSED_ON_CREATOR, Kind, Logged, MAGIC, PoolSeen, Pulled, Told, Transcript, close_record_path,
    find_blob, replace_blob,
};

/// The calls a shell makes of a plugin, each through the half that answers it.
/// A loaded plugin answers all of them itself; an active in-process plugin
/// answers its edit passes and writes through its controller, which adds the
/// Processor's side, and the rest through the plugin ([`ThroughController`]); a
/// served plugin answers through the bridge.
pub trait Shell {
    /// What the lifecycle drives.
    fn driven(&mut self) -> &mut dyn Driven;
    /// The passes over the plugin's parameter edits.
    fn edit_passes(&mut self) -> &mut dyn EditPasses;
    /// The plugin's state, saved for a project.
    ///
    /// # Errors
    ///
    /// The plugin cannot save.
    fn save_project(&mut self) -> PluginResult<Vec<u8>>;
    /// Restores a project's state `bytes`.
    ///
    /// # Errors
    ///
    /// The plugin refuses them.
    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()>;
    /// Whether the plugin has an editor.
    fn has_editor(&mut self, main: MainThreadMarker) -> bool;
}

impl<C: Control> Shell for C {
    fn driven(&mut self) -> &mut dyn Driven {
        self
    }

    fn edit_passes(&mut self) -> &mut dyn EditPasses {
        self
    }

    fn save_project(&mut self) -> PluginResult<Vec<u8>> {
        Control::save_state(self, main_thread(), StateUse::Project)
    }

    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()> {
        Writes::load_state(self, main_thread(), bytes, StateUse::Project)
    }

    fn has_editor(&mut self, main: MainThreadMarker) -> bool {
        EditorWindow::has_editor(self, main)
    }
}

/// An active in-process plugin, through its controller.
pub struct ThroughController<'a, C>(pub &'a mut C);

impl<C> std::fmt::Debug for ThroughController<'_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThroughController").finish_non_exhaustive()
    }
}

impl<C: Controller + Wraps> Shell for ThroughController<'_, C> {
    fn driven(&mut self) -> &mut dyn Driven {
        self.0.driven()
    }

    fn edit_passes(&mut self) -> &mut dyn EditPasses {
        self.0
    }

    fn save_project(&mut self) -> PluginResult<Vec<u8>> {
        Control::save_state(self.0.plugin_mut(), main_thread(), StateUse::Project)
    }

    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()> {
        Writes::load_state(self.0, main_thread(), bytes, StateUse::Project)
    }

    fn has_editor(&mut self, main: MainThreadMarker) -> bool {
        EditorWindow::has_editor(self.0.plugin_mut(), main)
    }
}

/// The transcript of what `c`'s plugin has been sent.
///
/// # Panics
///
/// When the plugin's log overflowed.
pub fn transcript<F: Format, S: Shell + ?Sized>(c: &mut S) -> Transcript {
    let state = c.save_project().expect("the plugin saves");
    Transcript::parse(&F::extract_blob(&state)).complete()
}

/// Selects the plugin's mode by saving its state, patching the mode word of the
/// plugin's blob and loading it back. A mode parameter would not do: a write to
/// a VST3 separate controller reaches the component only inside a block, after
/// setup has read the mode.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn set_mode<F: Format, S: Shell + ?Sized>(c: &mut S, mode: Mode) {
    patch_state::<F, S>(c, |blob| patch_mode(blob, mode));
}

/// Saves `c`'s project state, patches the plugin's blob with `patch` and loads
/// it back: how every `set_*` selects a configuration.
fn patch_state<F: Format, S: Shell + ?Sized>(c: &mut S, patch: impl FnOnce(Vec<u8>) -> Vec<u8>) {
    let state = c.save_project().expect("the plugin saves");
    let patched = F::embed_blob(&state, &patch(F::extract_blob(&state)));
    c.load_project(&patched)
        .expect("the plugin takes its configuration");
}

/// Selects the plugin's `level` the same way: through the state, so it reaches
/// the component itself and not a controller that a host delivers separately.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn set_level<F: Format, S: Shell + ?Sized>(c: &mut S, level: f64) {
    let state = c.save_project().expect("the plugin saves");
    let patched = F::embed_blob(&state, &patch_level(F::extract_blob(&state), level));
    c.load_project(&patched)
        .expect("the plugin takes its configuration");
}

/// Selects the plugin's editor and notice behaviours (the second and third
/// bytes of the mode word, which the plugin documents in its `core`), keeping
/// its mode, through the state like [`set_mode`]. A load that selects a notice
/// raises one.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn select<F: Format, S: Shell + ?Sized>(c: &mut S, editor: u32, notice: u32) {
    let state = c.save_project().expect("the plugin saves");
    let mut blob = F::extract_blob(&state);
    let at = MAGIC.len();
    let mode = blob[at];
    blob[at..at + 4].copy_from_slice(&(u32::from(mode) | editor << 8 | notice << 16).to_le_bytes());
    let patched = F::embed_blob(&state, &blob);
    c.load_project(&patched)
        .expect("the plugin takes its configuration");
}

/// Selects the plugin's controller table (the high nibble of the third byte of
/// the mode word, bits 20 to 23), keeping the rest of the word, through the
/// state like [`set_mode`]. A load that changes the selection raises the
/// format's change notice.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn select_table<F: Format, S: Shell + ?Sized>(c: &mut S, table: u32) {
    let state = c.save_project().expect("the plugin saves");
    let mut blob = F::extract_blob(&state);
    let at = MAGIC.len();
    let mut word = [0u8; 4];
    word.copy_from_slice(&blob[at..at + 4]);
    let kept = u32::from_le_bytes(word) & !(0xF << 20);
    blob[at..at + 4].copy_from_slice(&(kept | table << 20).to_le_bytes());
    let patched = F::embed_blob(&state, &blob);
    c.load_project(&patched)
        .expect("the plugin takes its configuration");
}

/// Selects the plugin's tail behaviour (the fourth byte of the mode word),
/// keeping the rest of the word, through the state like [`set_mode`].
pub(crate) fn select_tail<F: Format, S: Shell + ?Sized>(c: &mut S, tail: u32) {
    let state = c.save_project().expect("the plugin saves");
    let mut blob = F::extract_blob(&state);
    let at = MAGIC.len();
    let mut word = [0u8; 4];
    word.copy_from_slice(&blob[at..at + 4]);
    let kept = u32::from_le_bytes(word) & 0x00FF_FFFF;
    blob[at..at + 4].copy_from_slice(&(kept | tail << 24).to_le_bytes());
    let patched = F::embed_blob(&state, &blob);
    c.load_project(&patched)
        .expect("the plugin takes its configuration");
}

/// The state of a fresh plugin of format `F` with its ring behaviour and tail
/// behaviour selected (bits 28 to 30 and the low nibble of the fourth byte of the mode
/// word), as the format's own `save_state` writes it: what a probe given
/// `--state` is told to load. Nothing is loaded into a plugin here.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
#[must_use]
pub fn state_with_rings<F: Format>(rings: u32, tail: u32) -> Vec<u8> {
    let state = F::load()
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("the plugin saves");
    let mut blob = F::extract_blob(&state);
    let at = MAGIC.len();
    let mut word = [0u8; 4];
    word.copy_from_slice(&blob[at..at + 4]);
    let kept = u32::from_le_bytes(word) & 0x00FF_FFFF;
    blob[at..at + 4].copy_from_slice(&(kept | (tail | rings << 4) << 24).to_le_bytes());
    F::embed_blob(&state, &blob)
}

/// The state of a fresh plugin of format `F` with its fault behaviour selected
/// (bits 4 and 5 of the mode word), as the format's own
/// `save_state` writes it. Nothing is loaded into a plugin here.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
#[must_use]
pub fn state_with_fault<F: Format>(fault: u32) -> Vec<u8> {
    let state = F::load()
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("the plugin saves");
    let mut blob = F::extract_blob(&state);
    blob[MAGIC.len()] = blob[MAGIC.len()] & 0x0F | (fault as u8) << 4;
    F::embed_blob(&state, &blob)
}

/// Selects the plugin's port behaviour (`spec::PORTS_*`, bits 6 and 7 of the mode
/// word), keeping the rest of it, through the state like [`set_mode`]. A port
/// declaration the state changes is read when the plugin is activated.
///
/// # Panics
///
/// Panics when the plugin does not save or take its state.
pub fn set_ports<F: Format, S: Shell + ?Sized>(c: &mut S, ports: u32) {
    patch_state::<F, S>(c, |mut blob| {
        let at = MAGIC.len();
        blob[at] = blob[at] & 0x3F | (ports as u8) << 6;
        blob
    });
}

/// Makes the plugin ask the host's thread pool for its tasks on every state
/// load (the state's pool behaviour, bit 31 of the mode word), keeping the rest
/// of the word, through the state like [`set_mode`]. The load that selects it
/// makes the first request, from the thread that loads, outside any block.
///
/// # Panics
///
/// Panics when the plugin does not save or take its state.
pub fn select_pool_on_load<F: Format, S: Shell + ?Sized>(c: &mut S) {
    patch_state::<F, S>(c, |mut blob| {
        blob[MAGIC.len() + 3] |= 0x80;
        blob
    });
}

/// Selects how the AU shell pulls its input (`spec::PULLS_*`, bits 18 and 19 of the
/// mode word), keeping the rest of it, through the state like [`set_mode`]. The
/// other shells keep the selection and ignore it.
///
/// # Panics
///
/// Panics when the plugin does not save or take its state.
pub fn set_pulls<F: Format, S: Shell + ?Sized>(c: &mut S, pulls: u32) {
    patch_state::<F, S>(c, |mut blob| {
        let at = MAGIC.len() + 2;
        blob[at] = blob[at] & !0b1100 | (pulls as u8) << 2;
        blob
    });
}

/// `blob` with its `level` set.
#[must_use]
pub fn patch_level(mut blob: Vec<u8>, level: f64) -> Vec<u8> {
    let at = MAGIC.len() + 4;
    blob[at..at + 8].copy_from_slice(&level.to_bits().to_le_bytes());
    blob
}

/// `blob` with the number of log lines the plugin writes in every `process`
/// call set (the nibble at bit 12 of the mode word), keeping the rest of it.
#[must_use]
pub fn patch_lines(mut blob: Vec<u8>, lines: u32) -> Vec<u8> {
    let at = MAGIC.len();
    let mut word = [0u8; 4];
    word.copy_from_slice(&blob[at..at + 4]);
    let kept = u32::from_le_bytes(word) & !(0xF << 12);
    blob[at..at + 4].copy_from_slice(&(kept | lines << 12).to_le_bytes());
    blob
}

/// `blob` with its mode word set.
#[must_use]
pub fn patch_mode(mut blob: Vec<u8>, mode: Mode) -> Vec<u8> {
    let at = MAGIC.len();
    blob[at..at + 4].copy_from_slice(&mode.index().to_le_bytes());
    blob
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(overflow: u32, blocks: &[u32]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend_from_slice(&1u32.to_le_bytes()); // mode
        b.extend_from_slice(&0.25f64.to_bits().to_le_bytes()); // level
        b.extend_from_slice(&0.75f64.to_bits().to_le_bytes()); // aux
        b.extend_from_slice(&5u64.to_le_bytes()); // calls
        b.extend_from_slice(&320u64.to_le_bytes()); // frames
        b.extend_from_slice(&2u32.to_le_bytes()); // prepares
        b.extend_from_slice(&48_000f64.to_bits().to_le_bytes());
        b.extend_from_slice(&64u32.to_le_bytes());
        b.extend_from_slice(&overflow.to_le_bytes());
        b.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        for n in blocks {
            b.extend_from_slice(&n.to_le_bytes());
        }
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&(2u64 << 32 | 7).to_le_bytes());
        b.extend_from_slice(&60u64.to_le_bytes());
        b.extend_from_slice(&0f64.to_bits().to_le_bytes());
        // One transport: call 3, frame 32, playing (1) with tempo (8) and beat
        // (16) valid, 132 BPM at quarter 6.5.
        b.extend_from_slice(&1u32.to_le_bytes());
        for w in [3u32, 32, 1 | 8 | 16, 0] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b.extend_from_slice(&132f64.to_bits().to_le_bytes());
        b.extend_from_slice(&6.5f64.to_bits().to_le_bytes());
        // The automation state: told 3 times, the last raw value 2.
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&2u32.to_le_bytes());
        b
    }

    #[test]
    fn a_blob_parses_to_what_it_holds() {
        let t = Transcript::parse(&blob(0, &[64, 1])).complete();
        assert_eq!(
            (t.mode, t.prepares, t.rate, t.max_block),
            (1, 2, 48_000.0, 64)
        );
        assert_eq!((t.level, t.aux, t.calls, t.frames), (0.25, 0.75, 5, 320));
        assert_eq!(t.blocks, [64, 1]);
        assert_eq!(
            t.events,
            [Logged {
                kind: Kind::NoteOn,
                offset: 7,
                id: 60,
                value: 0.0,
                ramp: None,
            }]
        );
        assert_eq!((t.automation_sent, t.automation_last), (3, 2));
        assert_eq!(t.transports_sent, 1);
        assert_eq!(
            t.transports,
            [Told {
                call: 3,
                offset: 32,
                playing: true,
                recording: false,
                cycle: false,
                tempo_valid: true,
                beat_valid: true,
                tempo: 132.0,
                beat: 6.5,
            }]
        );
    }

    #[test]
    #[should_panic(expected = "log overflowed")]
    fn an_overflowed_transcript_is_refused() {
        let _ = Transcript::parse(&blob(1, &[64])).complete();
    }

    #[test]
    fn a_blob_is_found_and_replaced_inside_a_wrapper() {
        let mut state = b"wrap".to_vec();
        let held = blob(0, &[64]);
        state.extend(&held);
        state.extend_from_slice(b"tail");
        let found = find_blob(&state);
        let patched = replace_blob(&state, &patch_mode(found, Mode::Notes));
        assert!(patched.starts_with(b"wrap") && patched.ends_with(b"tail"));
        assert_eq!(
            Transcript::parse(&find_blob(&patched)[..held.len()]).mode,
            Mode::Notes.index()
        );
    }
}
