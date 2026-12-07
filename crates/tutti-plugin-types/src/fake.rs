//! [`FakePlugin`]: a plugin that implements [`Loaded`], [`Processor`] and
//! [`Controller`] without a plugin behind them.
//!
//! It records every call it receives in a preallocated lock-free log, so a test
//! asserts the sequence of calls rather than a render. It refuses a chosen
//! rate, can be told to lose itself on a refusal, to panic in `activate`, to
//! refuse a deactivation or a rebuild, and to fail a block. Both halves write
//! the log, so [`FakeProcessor`] takes no lock and may run inside
//! `assert_no_alloc`.
//!
//! [`FakePlugin`] is the test's handle on the shared state: it outlives the
//! halves, changes the figures they report, and raises plugin-initiated
//! requests on the word the shell would take.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use tutti_rt::Mutex;

use dpi::PhysicalSize;
pub use dpi::Size;
use tutti_plugin_ipc_ffi::FdId;
use tutti_rt::AtomicRequestFlags;

use crate::PluginClass;
use crate::{
    Activation, BypassWrite, ChannelLayout, ContentScale, Control, Controller, Driven, EditPasses,
    EditReader, EditWriter, EditorError, EditorWindow, InProcess, Layout, Loaded, MainThreadMarker,
    MainWork, MainWorkHandle, MidiAssignment, MidiMapApplied, ModeAnswer, ParamEdit, ParamFlags,
    ParameterInfo, PluginBus, PluginDescriptor, PluginError, PluginIo, PluginRef, PluginResult,
    PluginTail, PluginWiring, Prepare, Processor, Rebuilt, Refused, RenderMode, RenderModeSupport,
    Request, RescanScope, RestartRules, SampleRate, Samples, Stuck, TimerId, Widths, WindowHandle,
    Wraps, Writes, edit_slots, write_bypass_parameter,
};
use tutti_buffers::{Float, FloatWidth};
use tutti_graph_node::Offset;
use tutti_units::Normalized;
use tutti_units::ParamId;

/// One call the fake received.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Call {
    /// `Loaded::activate`, at this rate and block size.
    Activate(SampleRate, Samples),
    /// `Loaded::deactivate` that rejoined.
    Deactivate,
    /// `Loaded::rebuild`.
    Rebuild,
    /// `Processor::process`, with this many frames.
    Process(usize),
    /// `Processor::stop`.
    Stop,
    /// `Processor::reset`.
    Reset,
    /// An edit the Processor applied at the head of a block.
    Edit(ParamId, Normalized),
    /// `Driven::latency`.
    Latency,
    /// `Driven::tail`.
    Tail,
    /// `Driven::wiring`.
    Wiring,
    /// `Writes::set_parameter` on the Controller or the loaded plugin.
    SetParameter(ParamId),
    /// `Control::save_state`.
    SaveState,
    /// `Writes::load_state`, with this many bytes.
    LoadState(usize),
    /// `EditPasses::rescan_parameters`.
    RescanParameters(RescanScope),
    /// `Driven::rebuild_midi_mapping`.
    RebuildMidiMapping,
    /// `Driven::run_main_thread`.
    RunMainThread,
    /// `Driven::run_timer`.
    RunTimer(TimerId),
    /// `Driven::service_fd`.
    ServiceFd(FdId),
    /// `EditorWindow::open_editor`.
    OpenEditor,
    /// `EditorWindow::close_editor`.
    CloseEditor,
    /// `EditorWindow::editor_idle`.
    EditorIdle,
    /// `EditorWindow::set_editor_scale`, with the factor's bits.
    SetEditorScale(u64),
    /// `Writes::inform_controller`: the plugin's edit controller was told of a
    /// host write.
    InformController(ParamId, Normalized),
    /// A parameter value a block's context carried: the last point of a queue.
    BlockParam(ParamId, Normalized),
    /// `Processor::flush_parameters`, with this many parameters' changes.
    FlushParameters(usize),
    /// The MIDI events a block's context carried (not logged for a block with none).
    BlockMidi(usize),
}

const SCOPES: [RescanScope; 4] = [
    RescanScope::Values,
    RescanScope::Text,
    RescanScope::Info,
    RescanScope::All,
];

impl Call {
    /// The slot's three words: a kind (never zero) and two arguments.
    fn encode(self) -> [u64; 3] {
        match self {
            Self::Activate(rate, block) => [1, rate.get().to_bits(), block.get() as u64],
            Self::Deactivate => [2, 0, 0],
            Self::Rebuild => [3, 0, 0],
            Self::Process(frames) => [4, frames as u64, 0],
            Self::Stop => [5, 0, 0],
            Self::Edit(id, value) => [6, u64::from(id.get()), value.get().to_bits()],
            Self::Latency => [7, 0, 0],
            Self::Tail => [8, 0, 0],
            Self::Wiring => [9, 0, 0],
            Self::SetParameter(id) => [10, u64::from(id.get()), 0],
            Self::SaveState => [11, 0, 0],
            Self::LoadState(len) => [12, len as u64, 0],
            Self::RescanParameters(scope) => {
                let at = SCOPES.iter().position(|&s| s == scope).unwrap_or(0);
                [13, at as u64, 0]
            }
            Self::RunMainThread => [14, 0, 0],
            Self::RunTimer(id) => [15, u64::from(id.0), 0],
            Self::ServiceFd(id) => [16, u64::from(id.get() as u32), 0],
            Self::RebuildMidiMapping => [17, 0, 0],
            Self::Reset => [18, 0, 0],
            Self::OpenEditor => [19, 0, 0],
            Self::CloseEditor => [20, 0, 0],
            Self::EditorIdle => [21, 0, 0],
            Self::SetEditorScale(bits) => [22, bits, 0],
            Self::InformController(id, value) => [23, u64::from(id.get()), value.get().to_bits()],
            Self::BlockParam(id, value) => [24, u64::from(id.get()), value.get().to_bits()],
            Self::FlushParameters(count) => [25, count as u64, 0],
            Self::BlockMidi(count) => [26, count as u64, 0],
        }
    }

    fn decode([kind, a, b]: [u64; 3]) -> Option<Self> {
        Some(match kind {
            1 => Self::Activate(
                SampleRate::new(f64::from_bits(a))?,
                Samples::new(b as usize),
            ),
            2 => Self::Deactivate,
            3 => Self::Rebuild,
            4 => Self::Process(a as usize),
            5 => Self::Stop,
            6 => Self::Edit(
                ParamId::new(a as u32),
                Normalized::clamped(f64::from_bits(b)),
            ),
            7 => Self::Latency,
            8 => Self::Tail,
            9 => Self::Wiring,
            10 => Self::SetParameter(ParamId::new(a as u32)),
            11 => Self::SaveState,
            12 => Self::LoadState(a as usize),
            13 => Self::RescanParameters(SCOPES[a as usize]),
            14 => Self::RunMainThread,
            15 => Self::RunTimer(TimerId(a as u32)),
            16 => Self::ServiceFd(
                FdId::new((a as u32 & i32::MAX as u32) as i32).expect("masked non-negative"),
            ),
            17 => Self::RebuildMidiMapping,
            18 => Self::Reset,
            19 => Self::OpenEditor,
            20 => Self::CloseEditor,
            21 => Self::EditorIdle,
            22 => Self::SetEditorScale(a),
            24 => Self::BlockParam(
                ParamId::new(a as u32),
                Normalized::clamped(f64::from_bits(b)),
            ),
            25 => Self::FlushParameters(a as usize),
            26 => Self::BlockMidi(a as usize),
            23 => Self::InformController(
                ParamId::new(a as u32),
                Normalized::clamped(f64::from_bits(b)),
            ),
            _ => return None,
        })
    }
}

/// How many calls the log holds.
const LOG_CAPACITY: usize = 4096;

/// A preallocated, lock-free record of calls. Any thread appends; read it once
/// the threads are quiet.
#[derive(Debug)]
struct CallLog {
    next: AtomicUsize,
    slots: Box<[[AtomicU64; 3]]>,
}

impl CallLog {
    fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
            slots: (0..LOG_CAPACITY)
                .map(|_| [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)])
                .collect(),
        }
    }

    fn push(&self, call: Call) {
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        let Some(slot) = self.slots.get(at) else {
            return;
        };
        let [kind, a, b] = call.encode();
        slot[1].store(a, Ordering::Relaxed);
        slot[2].store(b, Ordering::Relaxed);
        slot[0].store(kind, Ordering::Release);
    }

    fn snapshot(&self) -> Vec<Call> {
        let used = self.next.load(Ordering::Relaxed);
        assert!(used <= LOG_CAPACITY, "the call log overflowed");
        self.slots[..used]
            .iter()
            .filter_map(|slot| {
                let kind = slot[0].load(Ordering::Acquire);
                Call::decode([
                    kind,
                    slot[1].load(Ordering::Relaxed),
                    slot[2].load(Ordering::Relaxed),
                ])
            })
            .collect()
    }

    fn clear(&self) {
        let used = self.next.swap(0, Ordering::Relaxed).min(LOG_CAPACITY);
        for slot in &self.slots[..used] {
            slot[0].store(0, Ordering::Relaxed);
        }
    }
}

#[derive(Debug)]
struct Shared {
    log: CallLog,
    refuse_rate: AtomicU64,
    lose_on_refuse: AtomicBool,
    panic_on_activate: AtomicBool,
    stuck: AtomicU32,
    rebuild_fails: AtomicBool,
    panic_in_deactivate: AtomicBool,
    panic_in_rebuild: AtomicBool,
    panic_in_latency: AtomicBool,
    process_fails: AtomicBool,
    latency: AtomicUsize,
    tail: AtomicUsize,
    outputs: AtomicU32,
    requests: AtomicRequestFlags,
    state: Mutex<Vec<u8>>,
    /// Frames the fake sounds after each trigger, or `0` for a silent fake
    /// (`FakePlugin::ring_out`).
    ring: AtomicUsize,
    /// Whether the fake says it is asleep over sound (`FakePlugin::sleep_over_sound`).
    sleeps_over_sound: AtomicBool,
    /// The plugin processes 32-bit audio only ([`FakePlugin::only_32_bit`]).
    only_32_bit: AtomicBool,
    /// `activate` refuses 64-bit audio although the fake declares it
    /// ([`FakePlugin::refuse_64_bit`]).
    refuse_64_bit: AtomicBool,
    /// The width of the last activation: 0 before one, else 1 (32-bit) or 2.
    activated: AtomicU8,
    /// The callback size of the last activation, in frames (0: none).
    quantum: AtomicUsize,
    /// Blocks processed at 32-bit, and at 64-bit.
    blocks_32: AtomicU64,
    blocks_64: AtomicU64,
    /// Whether the fake has an editor (`FakePlugin::with_editor`).
    editor: AtomicBool,
    /// Whether the editor takes a new scale live (`FakePlugin::with_editor_scale`).
    takes_scale: AtomicBool,
    /// The size the plugin asked its window to take, packed `width << 32 | height`,
    /// until the host polls it; `0` when it has not asked.
    resize_request: AtomicU64,
    /// The events per block the fake's input storage takes
    /// (`FakePlugin::hold_events`); `0` for the node's intake room.
    event_input: AtomicU32,
    /// How the fake takes a render mode (`FakePlugin::take_render_mode`):
    /// `0` at activation, `1` live, `2` not at all.
    render_mode_support: AtomicU8,
    /// The mode the fake was last told live: `0` none, `1` realtime, `2`
    /// offline.
    told_mode: AtomicU8,
    /// What the host bound for the plugin's request to be processed again.
    process_wake: std::sync::OnceLock<crate::ProcessWake>,
    /// The edits the fake reports the host did not hear
    /// (`FakePlugin::drop_reported_edits`).
    dropped_edits: AtomicU64,
    refused_off_thread: AtomicU64,
    panicked_callbacks: AtomicU64,
    /// The parameters the fake declares and whether each is read-only. None
    /// until [`FakePlugin::declare`]: the fake refuses a write to an id it does
    /// not declare, as every format does.
    declared: Mutex<Vec<ParameterInfo>>,
    /// The value the plugin holds of each parameter it was given or took a
    /// write of ([`FakePlugin::set_value`]).
    values: ValueTable,
    /// The presets the fake lists and what a preset load answers
    /// ([`FakePlugin::with_presets`], [`FakePlugin::answer_preset_load`]).
    presets: Mutex<Vec<crate::PluginPreset>>,
    preset_answer: Mutex<Result<(), crate::PresetError>>,
    /// The edits the plugin reported outside a block and the host has not
    /// taken ([`FakePlugin::report_edit`]).
    reported: Mutex<Vec<ParamEdit>>,
    /// The failure the fake's editor reports for its state mirror at each open
    /// (`FakePlugin::with_editor_mirror_failure`).
    mirror_failure: Mutex<Option<crate::EditorMirrorError>>,
    /// What `set_track_info` was handed, in order, and the answer it gives
    /// (`FakePlugin::answer_track_info`).
    track_infos: Mutex<Vec<crate::TrackInfo>>,
    track_answer: Mutex<Result<(), tutti_rt::PushError>>,
    /// The controller table the fake declares and who applies it
    /// (`FakePlugin::declare_midi_map`).
    midi_map: Mutex<FakeMidiMap>,
    /// The failure a save answers with ([`FakePlugin::refuse_saves`]).
    save_refusal: Mutex<Option<crate::StateError>>,
    /// The parameters the plugin has no plain map of.
    unmapped: Mutex<Vec<ParamId>>,
    /// Whether the fake is an Audio Unit that takes the host's gestures, and
    /// the gestures it was applied (`FakePlugin::with_host_gestures`).
    host_gestures: AtomicBool,
    host_edits: Arc<crate::HostEdits>,
    gestures: Mutex<Vec<ParamEdit>>,
    /// Whether the fake is a CLAP plugin (`FakePlugin::as_clap`), and the
    /// queue its host built for the plugin's transport requests, if it built
    /// one (`FakePlugin::with_transport_cells`).
    clap: AtomicBool,
    transport: std::sync::OnceLock<crate::TransportCells>,
    /// The threads the fake's loads were dropped on (`FakePlugin::dropped_on`).
    dropped_on: Mutex<Vec<std::thread::ThreadId>>,
}

#[derive(Debug)]
struct FakeMidiMap {
    declared: Vec<MidiAssignment>,
    applied: MidiMapApplied,
}

impl Shared {
    /// The declared parameters, if the fake declares any.
    fn declared(&self) -> Vec<ParameterInfo> {
        self.declared.lock().clone()
    }

    /// The range the fake converts `id`'s values over, when it declares one.
    fn bounds(&self, id: ParamId) -> Option<(f64, f64)> {
        self.declared
            .lock()
            .iter()
            .find(|info| info.id() == id)
            .and_then(ParameterInfo::bounds)
    }

    fn set_value(&self, id: ParamId, value: Normalized) {
        self.values.set(id, value);
    }

    fn wiring(&self) -> PluginWiring {
        self.log.push(Call::Wiring);
        let outputs = ChannelLayout::try_from(self.outputs.load(Ordering::Relaxed))
            .expect("a fake plugin has few outputs");
        let (assignments, assignments_applied) = {
            let map = self.midi_map.lock();
            (map.declared.clone(), map.applied)
        };
        PluginWiring {
            inputs: vec![PluginBus::main(ChannelLayout::STEREO)],
            outputs: vec![PluginBus::main(outputs)],
            latency_samples: Samples::new(self.latency.load(Ordering::Relaxed)),
            tail: self.tail(),
            assignments,
            assignments_applied,
            own_bypass: None,
            features: if self.editor.load(Ordering::Relaxed) {
                crate::Features::EDITOR
            } else {
                crate::Features::empty()
            },
            ..PluginWiring::default()
        }
    }

    fn tail(&self) -> PluginTail {
        match self.tail.load(Ordering::Relaxed) {
            0 => PluginTail::None,
            n => PluginTail::Finite(Samples::new(n)),
        }
    }

    fn descriptor(&self) -> PluginDescriptor {
        let class = if self.host_gestures.load(Ordering::Relaxed) {
            PluginClass::Au {
                component_type: crate::AuComponentType::Effect,
            }
        } else if self.clap.load(Ordering::Relaxed) {
            PluginClass::Clap {
                features: Vec::new(),
            }
        } else {
            PluginClass::Unknown
        };
        PluginDescriptor::new("Fake", class)
    }
}

/// The test's handle on a fake plugin: it outlives the halves, and everything
/// it sets is seen by them.
#[derive(Debug, Clone)]
pub struct FakePlugin(Arc<Shared>);

impl FakePlugin {
    /// A loaded fake and the handle on it. Reports no latency or tail and a
    /// stereo output.
    #[must_use]
    pub fn new() -> (Self, FakeLoaded) {
        let shared = Arc::new(Shared {
            log: CallLog::new(),
            refuse_rate: AtomicU64::new(0),
            lose_on_refuse: AtomicBool::new(false),
            panic_on_activate: AtomicBool::new(false),
            stuck: AtomicU32::new(0),
            rebuild_fails: AtomicBool::new(false),
            panic_in_deactivate: AtomicBool::new(false),
            panic_in_rebuild: AtomicBool::new(false),
            panic_in_latency: AtomicBool::new(false),
            process_fails: AtomicBool::new(false),
            latency: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            outputs: AtomicU32::new(2),
            requests: AtomicRequestFlags::new(),
            state: Mutex::new(Vec::new()),
            ring: AtomicUsize::new(0),
            sleeps_over_sound: AtomicBool::new(false),
            only_32_bit: AtomicBool::new(false),
            refuse_64_bit: AtomicBool::new(false),
            activated: AtomicU8::new(0),
            quantum: AtomicUsize::new(0),
            blocks_32: AtomicU64::new(0),
            blocks_64: AtomicU64::new(0),
            editor: AtomicBool::new(false),
            takes_scale: AtomicBool::new(false),
            resize_request: AtomicU64::new(0),
            event_input: AtomicU32::new(0),
            render_mode_support: AtomicU8::new(0),
            told_mode: AtomicU8::new(0),
            process_wake: std::sync::OnceLock::new(),
            dropped_edits: AtomicU64::new(0),
            refused_off_thread: AtomicU64::new(0),
            panicked_callbacks: AtomicU64::new(0),
            declared: Mutex::new(Vec::new()),
            values: ValueTable::new(),
            reported: Mutex::new(Vec::new()),
            presets: Mutex::new(Vec::new()),
            preset_answer: Mutex::new(Err(crate::PresetError::Unsupported)),
            mirror_failure: Mutex::new(None),
            track_infos: Mutex::new(Vec::new()),
            track_answer: Mutex::new(Ok(())),
            midi_map: Mutex::new(FakeMidiMap {
                declared: Vec::new(),
                applied: MidiMapApplied::Host,
            }),
            save_refusal: Mutex::new(None),
            unmapped: Mutex::new(Vec::new()),
            host_gestures: AtomicBool::new(false),
            host_edits: Arc::default(),
            gestures: Mutex::new(Vec::new()),
            clap: AtomicBool::new(false),
            transport: std::sync::OnceLock::new(),
            dropped_on: Mutex::new(Vec::new()),
        });
        let origin = open_as(&shared);
        (
            Self(shared.clone()),
            FakeLoaded {
                descriptor: shared.descriptor(),
                shared,
                origin,
                work: MainWork::new().1,
                traced: false,
            },
        )
    }

    /// Makes the fake declare `table` as its controller table
    /// ([`PluginWiring::assignments`]), as the plugin does after
    /// `Request::MidiCcAssignmentChanged`.
    pub fn declare_midi_map(&self, table: &[MidiAssignment]) {
        self.0.midi_map.lock().declared = table.to_vec();
    }

    /// Makes the fake say `applied` applies its declared table
    /// ([`PluginWiring::assignments_applied`]), as an AU does with `Plugin`.
    pub fn apply_midi_map(&self, applied: MidiMapApplied) {
        self.0.midi_map.lock().applied = applied;
    }

    /// Every call so far, in the order they were made. Read it once the threads
    /// are quiet.
    ///
    /// # Panics
    ///
    /// If more than 4096 calls were made.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.0.log.snapshot()
    }

    /// Forgets the calls so far.
    pub fn clear_calls(&self) {
        self.0.log.clear();
    }

    /// Makes `activate` refuse this rate. `None` takes every rate again.
    pub fn refuse_rate(&self, rate: Option<SampleRate>) {
        let bits = rate.map_or(0, |r| r.get().to_bits());
        self.0.refuse_rate.store(bits, Ordering::Relaxed);
    }

    /// Makes a refused activation hand no plugin back, as AU can.
    pub fn lose_plugin_on_refusal(&self, lose: bool) {
        self.0.lose_on_refuse.store(lose, Ordering::Relaxed);
    }

    /// Makes `activate` panic.
    pub fn panic_in_activate(&self, panic: bool) {
        self.0.panic_on_activate.store(panic, Ordering::Relaxed);
    }

    /// Makes the next `n` deactivations refuse, handing both halves back.
    pub fn stick_deactivations(&self, n: u32) {
        self.0.stuck.store(n, Ordering::Relaxed);
    }

    /// Makes `rebuild` refuse.
    pub fn fail_rebuild(&self, fail: bool) {
        self.0.rebuild_fails.store(fail, Ordering::Relaxed);
    }

    /// Makes `deactivate` panic.
    pub fn panic_in_deactivate(&self, panic: bool) {
        self.0.panic_in_deactivate.store(panic, Ordering::Relaxed);
    }

    /// Makes `rebuild` panic.
    pub fn panic_in_rebuild(&self, panic: bool) {
        self.0.panic_in_rebuild.store(panic, Ordering::Relaxed);
    }

    /// Makes every block fail (`Processor::process` returns an error) while
    /// set: the block's parameter changes are then not delivered.
    pub fn fail_blocks(&self, fail: bool) {
        self.0.process_fails.store(fail, Ordering::Relaxed);
    }

    /// Makes `Driven::latency` panic.
    pub fn panic_in_latency(&self, panic: bool) {
        self.0.panic_in_latency.store(panic, Ordering::Relaxed);
    }

    /// The latency the plugin reports from now on.
    pub fn set_latency(&self, latency: Samples) {
        self.0.latency.store(latency.get(), Ordering::Relaxed);
    }

    /// The tail the plugin reports from now on: none for zero.
    pub fn set_tail(&self, tail: Samples) {
        self.0.tail.store(tail.get(), Ordering::Relaxed);
    }

    /// Makes the fake sound for `frames` after each trigger (a non-silent input
    /// frame or a MIDI event), at 0.5 on every output channel from the
    /// trigger's frame on, and say what CLAP's process status would: *sleep*
    /// in a block that gave it nothing and sounded nothing, *continue*
    /// otherwise. `0`, the default, is a silent fake that says nothing.
    pub fn ring_out(&self, frames: usize) {
        self.0.ring.store(frames, Ordering::Relaxed);
    }

    /// Makes the fake process 32-bit audio only, as a plugin that declares no
    /// 64-bit support ([`Loaded::widths`]).
    pub fn only_32_bit(&self) {
        self.0.only_32_bit.store(true, Ordering::Relaxed);
    }

    /// Makes `activate` refuse a 64-bit activation although the fake declares
    /// 64-bit ([`Loaded::widths`]).
    pub fn refuse_64_bit(&self) {
        self.0.refuse_64_bit.store(true, Ordering::Relaxed);
    }

    /// The width the host activated the fake at, as it sent it: `None` before
    /// an activation.
    #[must_use]
    pub fn activated_width(&self) -> Option<FloatWidth> {
        match self.0.activated.load(Ordering::Relaxed) {
            1 => Some(FloatWidth::F32),
            2 => Some(FloatWidth::F64),
            _ => None,
        }
    }

    /// The device callback size the host activated the fake with, as it sent
    /// it: `None` before an activation, or when none was known.
    #[must_use]
    pub fn activated_quantum(&self) -> Option<Samples> {
        match self.0.quantum.load(Ordering::Relaxed) {
            0 => None,
            frames => Some(Samples::new(frames)),
        }
    }

    /// How many blocks the host sent the fake at `width`, as the block's own
    /// sample type said.
    #[must_use]
    pub fn blocks_at(&self, width: FloatWidth) -> u64 {
        match width {
            FloatWidth::F32 => self.0.blocks_32.load(Ordering::Relaxed),
            FloatWidth::F64 => self.0.blocks_64.load(Ordering::Relaxed),
        }
    }

    /// Makes the fake say *sleep* every block, sounding or not: a plugin
    /// that lies about being asleep.
    pub fn sleep_over_sound(&self, lie: bool) {
        self.0.sleeps_over_sound.store(lie, Ordering::Relaxed);
    }

    /// The fake's Processor takes `per_block` events a block on its event
    /// input from now on (`Processor::event_input`); the node's intake room by default.
    pub fn hold_events(&self, per_block: u32) {
        self.0.event_input.store(per_block, Ordering::Relaxed);
    }

    /// How the fake takes a change of render mode from now on. The default is
    /// [`RenderModeSupport::OnActivation`], as VST3 takes it.
    pub fn take_render_mode(&self, support: RenderModeSupport) {
        let code = match support {
            RenderModeSupport::OnActivation => 0,
            RenderModeSupport::Live => 1,
            RenderModeSupport::Unsupported => 2,
        };
        self.0.render_mode_support.store(code, Ordering::Relaxed);
    }

    /// The mode the fake was last told live, through
    /// [`Driven::set_render_mode`]; `None` before any.
    #[must_use]
    pub fn told_render_mode(&self) -> Option<RenderMode> {
        match self.0.told_mode.load(Ordering::Relaxed) {
            1 => Some(RenderMode::Realtime),
            2 => Some(RenderMode::Offline),
            _ => None,
        }
    }

    /// The plugin reports `n` more parameter edits the host did not hear
    /// ([`EditPasses::dropped_reported_edits`]).
    pub fn drop_reported_edits(&self, n: u64) {
        self.0.dropped_edits.fetch_add(n, Ordering::Relaxed);
    }

    /// The plugin asks to be processed again, as CLAP's `request_process`: raises
    /// the wake the host bound ([`Driven::bind_wake`]), and nothing before one is.
    pub fn request_process(&self) {
        if let Some(wake) = self.0.process_wake.get() {
            wake.raise();
        }
    }

    /// The plugin reports `n` more callbacks the host refused for their thread
    /// ([`Control::refused_off_thread_calls`]).
    pub fn refuse_off_thread_calls(&self, n: u64) {
        self.0.refused_off_thread.fetch_add(n, Ordering::Relaxed);
    }

    /// The plugin reports `n` more callbacks that panicked
    /// ([`Control::panicked_callbacks`]).
    pub fn panic_callbacks(&self, n: u64) {
        self.0.panicked_callbacks.fetch_add(n, Ordering::Relaxed);
    }

    /// The output channel count the plugin reports from now on.
    pub fn set_outputs(&self, channels: u16) {
        self.0.outputs.store(u32::from(channels), Ordering::Relaxed);
    }

    /// Declares the fake's parameters: each `(id, read_only)`. The fake follows
    /// the write policy of every format: a write to an id it does not declare is
    /// [`Undeclared`](crate::ParamWriteError::Undeclared), and one to a read-only
    /// parameter is [`ReadOnly`](crate::ParamWriteError::ReadOnly). It declares
    /// nothing until this is called.
    pub fn declare(&self, parameters: &[(ParamId, bool)]) {
        self.declare_infos(
            parameters
                .iter()
                .map(|&(id, read_only)| {
                    let flags = if read_only {
                        ParamFlags::READ_ONLY
                    } else {
                        ParamFlags::empty()
                    };
                    ParameterInfo::new(id, "p").with_flags(ParamFlags::READ_ONLY, flags)
                })
                .collect(),
        );
    }

    /// Declares the fake's parameters as `infos` say (name, range, unit,
    /// flags), under the write policy of [`declare`](Self::declare). The fake
    /// converts a value between normalized and plain linearly over a declared
    /// range, and gives a parameter with none the identity.
    pub fn declare_infos(&self, infos: Vec<ParameterInfo>) {
        *self.0.declared.lock() = infos;
    }

    /// Makes the plugin hold `value` for `id`: the plugin changed it itself, or
    /// it was loaded with it. A parameter the plugin was never given a value of
    /// reads none.
    pub fn set_value(&self, id: ParamId, value: Normalized) {
        self.0.set_value(id, value);
    }

    /// The value the plugin holds for `id` now: what it was given or took of
    /// the host's writes ([`set_value`](Self::set_value)). `None` for a
    /// parameter it holds no value of.
    #[must_use]
    pub fn value(&self, id: ParamId) -> Option<Normalized> {
        self.0.values.get(id)
    }

    /// Makes the plugin report `edit` as one made in its editor: the host takes
    /// it at its next main-thread tick. The fake reports no edit otherwise.
    pub fn report_edit(&self, edit: ParamEdit) {
        self.0.reported.lock().push(edit);
    }

    /// Makes the plugin save `state` from now on: what a save answers, and what
    /// a restore left it holding.
    pub fn with_state(&self, state: Vec<u8>) {
        *self.0.state.lock() = state;
    }

    /// Makes every save fail with `error`: the plugin declines to give its state.
    pub fn refuse_saves(&self, error: crate::StateError) {
        *self.0.save_refusal.lock() = Some(error);
    }

    /// Makes the plugin answer no plain value, and no normalized value of a plain
    /// one, for `id`: it has no map between the two, as a format whose plugin
    /// does not define one answers.
    pub fn without_plain_map(&self, id: ParamId) {
        self.0.unmapped.lock().push(id);
    }

    /// Makes the fake take the host's gestures over a parameter, as an Audio
    /// Unit does: the plugin is of that class, and each step the host posts is
    /// applied on the main thread and kept for [`gestures`](Self::gestures). A
    /// load opened after this call is the one that takes them.
    pub fn with_host_gestures(&self) {
        self.0.host_gestures.store(true, Ordering::Relaxed);
    }

    /// Makes the fake a CLAP plugin whose host built no transport queue: a
    /// load opened after this call is the one that is.
    pub fn as_clap(&self) {
        self.0.clap.store(true, Ordering::Relaxed);
    }

    /// Makes the fake a CLAP plugin whose host built a queue for its transport
    /// requests, and returns the queue: what a test pushes is what the plugin
    /// asked. A load opened after this call is the one that has it.
    pub fn with_transport_cells(&self) -> crate::TransportCells {
        self.as_clap();
        self.0
            .transport
            .get_or_init(crate::TransportCells::new)
            .clone()
    }

    /// The host's gestures the plugin applied, in order.
    #[must_use]
    pub fn gestures(&self) -> Vec<ParamEdit> {
        self.0.gestures.lock().clone()
    }

    /// The threads the loads a host opened ([`InProcess::load_in_process`])
    /// were dropped on, in order: where the last owner of a plugin let go.
    #[must_use]
    pub fn dropped_on(&self) -> Vec<std::thread::ThreadId> {
        self.0.dropped_on.lock().clone()
    }

    /// Makes the fake list `presets`, in this order: none by default.
    pub fn with_presets(&self, presets: Vec<crate::PluginPreset>) {
        *self.0.presets.lock() = presets;
    }

    /// Makes a preset load answer `answer`: [`Unsupported`](crate::PresetError::Unsupported)
    /// by default.
    pub fn answer_preset_load(&self, answer: Result<(), crate::PresetError>) {
        *self.0.preset_answer.lock() = answer;
    }

    /// Gives the fake an editor: `open_editor` answers 640 by 480 and the
    /// window calls are logged. The default is none.
    pub fn with_editor(&self, has: bool) {
        self.0.editor.store(has, Ordering::Relaxed);
    }

    /// Makes every open of the fake's editor report `error` as its failed state
    /// mirror: the editor still opens.
    pub fn with_editor_mirror_failure(&self, error: crate::EditorMirrorError) {
        *self.0.mirror_failure.lock() = Some(error);
    }

    /// Every [`TrackInfo`](crate::TrackInfo) the plugin was handed, in order.
    #[must_use]
    pub fn track_infos(&self) -> Vec<crate::TrackInfo> {
        self.0.track_infos.lock().clone()
    }

    /// Makes `set_track_info` answer `answer`; the default is `Ok`.
    pub fn answer_track_info(&self, answer: Result<(), tutti_rt::PushError>) {
        *self.0.track_answer.lock() = answer;
    }

    /// Makes the fake's editor take a new scale live. The default is the trait's
    /// refusal, `EditorError::ScaleUnsupported`, as VST2 and AU answer.
    pub fn with_editor_scale(&self, takes: bool) {
        self.0.takes_scale.store(takes, Ordering::Relaxed);
    }

    /// The plugin asks its window to take `size`; the host's next
    /// `poll_editor_resize_request` answers it, once. The fake counts in device
    /// pixels, as it answers `open_editor`.
    pub fn request_editor_size(&self, size: PhysicalSize<u32>) {
        let packed = (u64::from(size.width) << 32) | u64::from(size.height);
        self.0.resize_request.store(packed, Ordering::Relaxed);
    }

    /// The word the plugin's host callbacks raise, which the shell takes.
    #[must_use]
    pub fn request_flags(&self) -> &AtomicRequestFlags {
        &self.0.requests
    }
}

/// The fake, loaded.
///
/// `Clone`: a clone shares the fake's state, parameter values and call log.
#[derive(Debug, Clone)]
pub struct FakeLoaded {
    shared: Arc<Shared>,
    descriptor: PluginDescriptor,
    origin: PluginRef,
    work: MainWorkHandle,
    /// Whether dropping this load is recorded ([`FakePlugin::dropped_on`]): the
    /// loads a host opened, not the one a test holds.
    traced: bool,
}

impl Drop for FakeLoaded {
    fn drop(&mut self) {
        if self.traced {
            self.shared
                .dropped_on
                .lock()
                .push(std::thread::current().id());
        }
    }
}

/// The realtime half of an active fake.
#[derive(Debug)]
pub struct FakeProcessor {
    shell: Arc<ActivationShell>,
    shared: Arc<Shared>,
    drain: EditReader,
    /// Frames of the voice still to sound (`FakePlugin::ring_out`).
    sounding: usize,
}

/// The main-thread half of an active fake.
#[derive(Debug)]
pub struct FakeController {
    shell: Arc<ActivationShell>,
    plugin: FakeLoaded,
    sink: EditWriter,
}

/// What the two halves of one activation share, so a pair from two activations
/// is told apart by identity.
#[derive(Debug)]
struct ActivationShell;

/// The values a fake holds of its parameters: a fixed table the Processor
/// writes without a lock, one slot per parameter, `FAKE_PARAMETERS` at most.
#[derive(Debug)]
struct ValueTable(Box<[(AtomicU64, AtomicU64)]>);

/// How many parameters a fake holds a value of.
const FAKE_PARAMETERS: usize = 64;

impl ValueTable {
    fn new() -> Self {
        Self(
            (0..FAKE_PARAMETERS)
                .map(|_| (AtomicU64::new(0), AtomicU64::new(0)))
                .collect(),
        )
    }

    /// A slot's owner is `id + 1`, so a free slot reads `0`.
    fn owner(id: ParamId) -> u64 {
        u64::from(id.get()) + 1
    }

    fn set(&self, id: ParamId, value: Normalized) {
        let owner = Self::owner(id);
        for (slot_owner, slot_value) in &self.0 {
            let held = slot_owner
                .compare_exchange(0, owner, Ordering::AcqRel, Ordering::Acquire)
                .unwrap_or_else(|held| held);
            if held == 0 || held == owner {
                slot_value.store(value.get().to_bits(), Ordering::Release);
                return;
            }
        }
        panic!("a fake holds the value of at most {FAKE_PARAMETERS} parameters");
    }

    fn get(&self, id: ParamId) -> Option<Normalized> {
        let owner = Self::owner(id);
        self.0
            .iter()
            .find(|(slot_owner, _)| slot_owner.load(Ordering::Acquire) == owner)
            .map(|(_, value)| Normalized::clamped(f64::from_bits(value.load(Ordering::Acquire))))
    }
}

impl Driven for FakeLoaded {
    fn transport_cells(&self) -> Option<&crate::TransportCells> {
        self.shared.transport.get()
    }

    fn host_edits(&self) -> Option<&Arc<crate::HostEdits>> {
        self.shared
            .host_gestures
            .load(Ordering::Relaxed)
            .then_some(&self.shared.host_edits)
    }

    fn apply_host_edit(&mut self, _main: MainThreadMarker, edit: ParamEdit) {
        self.shared.gestures.lock().push(edit);
    }

    fn wiring(&self, _main: MainThreadMarker) -> PluginWiring {
        self.shared.wiring()
    }

    fn rebuild_midi_mapping(&mut self, _main: MainThreadMarker) {
        self.shared.log.push(Call::RebuildMidiMapping);
    }

    fn run_main_thread(&mut self, _main: MainThreadMarker) {
        self.shared.log.push(Call::RunMainThread);
    }

    fn run_timer(&mut self, _main: MainThreadMarker, id: TimerId) {
        self.shared.log.push(Call::RunTimer(id));
    }

    fn service_fd(&mut self, _main: MainThreadMarker, id: FdId) {
        self.shared.log.push(Call::ServiceFd(id));
    }

    /// What a test raised on [`FakePlugin::request_flags`], taken once.
    fn take_requests(&mut self, _main: MainThreadMarker, out: &mut Vec<Request>) {
        out.extend(crate::taken(&self.shared.requests));
    }

    /// As [`FakePlugin::take_render_mode`] set it; at activation by
    /// default, as VST3 takes it.
    fn render_mode_support(&self, _main: MainThreadMarker) -> RenderModeSupport {
        match self.shared.render_mode_support.load(Ordering::Relaxed) {
            1 => RenderModeSupport::Live,
            2 => RenderModeSupport::Unsupported,
            _ => RenderModeSupport::OnActivation,
        }
    }

    /// Takes the mode where the fake is [`RenderModeSupport::Live`],
    /// recording it for [`FakePlugin::told_render_mode`].
    fn set_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode) -> crate::ModeTold {
        if self.render_mode_support(main) != RenderModeSupport::Live {
            return crate::ModeTold::Answered(crate::ModeAnswer::Unsupported);
        }
        let code = if mode.is_offline() { 2 } else { 1 };
        self.shared.told_mode.store(code, Ordering::Relaxed);
        crate::ModeTold::Answered(crate::ModeAnswer::Took)
    }

    /// The first binding stands, as in a format host.
    fn bind_wake(&self, wake: crate::ProcessWake) {
        let _ = self.shared.process_wake.set(wake);
    }

    fn latency(&self, _main: MainThreadMarker) -> Samples {
        self.shared.log.push(Call::Latency);
        assert!(
            !self.shared.panic_in_latency.load(Ordering::Relaxed),
            "the fake was told to panic in latency"
        );
        Samples::new(self.shared.latency.load(Ordering::Relaxed))
    }

    fn tail(&self, _main: MainThreadMarker) -> PluginTail {
        self.shared.log.push(Call::Tail);
        self.shared.tail()
    }
}

impl EditPasses for FakeLoaded {
    fn flush_edits(&mut self, main: MainThreadMarker) {
        let _ = main;
    }

    fn rescan_parameters(&mut self, _main: MainThreadMarker, scope: RescanScope) {
        self.shared.log.push(Call::RescanParameters(scope));
    }

    /// What a test made the plugin report ([`FakePlugin::report_edit`]).
    fn take_reported_edits(&mut self, _main: MainThreadMarker, out: &mut Vec<ParamEdit>) {
        out.append(&mut self.shared.reported.lock());
    }

    /// As [`FakePlugin::drop_reported_edits`] counted them: none until a
    /// test says so (the fake reports edits in `ProcessOutput`, like
    /// CLAP and VST3).
    fn dropped_reported_edits(&self) -> u64 {
        self.shared.dropped_edits.load(Ordering::Relaxed)
    }
}

impl Writes for FakeLoaded {
    fn set_bypassed(&mut self, main: MainThreadMarker, bypassed: bool) -> BypassWrite {
        write_bypass_parameter(&self.parameters(main), self, main, bypassed)
            .unwrap_or(BypassWrite::NoOwnBypass)
    }

    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        Vec::new()
    }

    fn inform_controller(&mut self, _main: MainThreadMarker, id: ParamId, value: Normalized) {
        self.shared.log.push(Call::InformController(id, value));
    }

    /// Follows the write policy: only a parameter the fake declares
    /// ([`FakePlugin::declare`]) is written.
    fn set_parameter(
        &mut self,
        main: MainThreadMarker,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), crate::ParamWriteError> {
        self.parameter_writable(main, id)?;
        self.shared.log.push(Call::SetParameter(id));
        self.shared.set_value(id, value);
        Ok(())
    }

    fn load_preset(
        &mut self,
        _main: MainThreadMarker,
        _id: &crate::PresetId,
    ) -> Result<(), crate::PresetError> {
        self.shared.preset_answer.lock().clone()
    }

    fn load_state(
        &mut self,
        _main: MainThreadMarker,
        bytes: &[u8],
        _: crate::StateUse,
    ) -> PluginResult<()> {
        self.shared.log.push(Call::LoadState(bytes.len()));
        *self.shared.state.lock() = bytes.to_vec();
        Ok(())
    }
}

impl Control for FakeLoaded {
    /// A count that never moves: The fake refuses no write at the drain.
    fn refused_edits(&self) -> tutti_rt::Tally<u64> {
        tutti_rt::tally()
    }

    fn info(&self) -> &PluginDescriptor {
        &self.descriptor
    }

    fn set_track_info(
        &mut self,
        _main: MainThreadMarker,
        info: &crate::TrackInfo,
    ) -> Result<(), tutti_rt::PushError> {
        self.shared.track_infos.lock().push(info.clone());
        *self.shared.track_answer.lock()
    }

    fn parameters(&self, _main: MainThreadMarker) -> Vec<ParameterInfo> {
        self.shared.declared()
    }

    fn parameter(&self, _main: MainThreadMarker, id: ParamId) -> Option<Normalized> {
        self.shared.values.get(id)
    }

    fn parameter_plain(
        &self,
        _main: MainThreadMarker,
        id: ParamId,
        value: Normalized,
    ) -> Option<f64> {
        if self.shared.unmapped.lock().contains(&id) {
            return None;
        }
        Some(match self.shared.bounds(id) {
            Some((min, max)) => min + (max - min) * value.get(),
            None => value.get(),
        })
    }

    fn parameter_normalized(
        &self,
        _main: MainThreadMarker,
        id: ParamId,
        plain: f64,
    ) -> Option<Normalized> {
        if self.shared.unmapped.lock().contains(&id) {
            return None;
        }
        match self.shared.bounds(id) {
            Some((min, max)) => Normalized::new((plain - min) / (max - min)),
            None => Normalized::new(plain),
        }
    }

    /// `"0.25 units"` for a quarter: the figure to two places.
    fn parameter_text(
        &self,
        _main: MainThreadMarker,
        _id: ParamId,
        value: Normalized,
    ) -> Option<String> {
        Some(format!("{:.2} units", value.get()))
    }

    /// The figure of a text [`parameter_text`](Self::parameter_text) wrote.
    fn parameter_value_from_text(
        &self,
        _main: MainThreadMarker,
        _id: ParamId,
        text: &str,
    ) -> Option<Normalized> {
        text.strip_suffix(" units")
            .and_then(|figure| figure.parse().ok())
            .and_then(Normalized::new)
    }

    fn presets(&mut self, _main: MainThreadMarker) -> Vec<crate::PluginPreset> {
        self.shared.presets.lock().clone()
    }

    fn save_state(&mut self, _main: MainThreadMarker, _: crate::StateUse) -> PluginResult<Vec<u8>> {
        self.shared.log.push(Call::SaveState);
        if let Some(error) = self.shared.save_refusal.lock().clone() {
            return Err(PluginError::StateFailed(error));
        }
        Ok(self.shared.state.lock().clone())
    }

    /// As [`FakePlugin::refuse_off_thread_calls`] counted them.
    fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        tutti_units::Calls::new(self.shared.refused_off_thread.load(Ordering::Relaxed))
    }

    /// As [`FakePlugin::panic_callbacks`] counted them.
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        tutti_units::Calls::new(self.shared.panicked_callbacks.load(Ordering::Relaxed))
    }

    /// The fake carries no log line.
    fn log_lines_lost(&self) -> tutti_units::Losses {
        tutti_units::Losses::NONE
    }
}

/// The fake has an editor only when the test gave it one.
impl EditorWindow for FakeLoaded {
    fn has_editor(&self, _main: MainThreadMarker) -> bool {
        self.shared.editor.load(Ordering::Relaxed)
    }

    fn open_editor(
        &mut self,
        _main: MainThreadMarker,
        _parent: WindowHandle,
        _scale: ContentScale,
    ) -> PluginResult<crate::EditorOpened<Size>> {
        if !self.shared.editor.load(Ordering::Relaxed) {
            return Err(PluginError::Editor(EditorError::PluginError(
                "the fake plugin has no editor".into(),
            )));
        }
        self.shared.log.push(Call::OpenEditor);
        let opened = crate::EditorOpened::new(PhysicalSize::new(640, 480).into());
        Ok(match self.shared.mirror_failure.lock().clone() {
            Some(error) => opened.mirror_failed(error),
            None => opened,
        })
    }

    fn set_editor_scale(
        &mut self,
        _main: MainThreadMarker,
        scale: ContentScale,
    ) -> PluginResult<()> {
        if !self.shared.takes_scale.load(Ordering::Relaxed) {
            return Err(PluginError::Editor(EditorError::ScaleUnsupported));
        }
        self.shared
            .log
            .push(Call::SetEditorScale(scale.get().to_bits()));
        Ok(())
    }

    fn close_editor(&mut self, _main: MainThreadMarker) {
        self.shared.log.push(Call::CloseEditor);
    }

    fn editor_idle(&mut self, _main: MainThreadMarker) {
        self.shared.log.push(Call::EditorIdle);
    }

    /// The default capabilities: this surface reports no resize support.
    fn editor_capabilities(&mut self, _main: MainThreadMarker) -> crate::EditorCapabilities {
        crate::EditorCapabilities::default()
    }

    /// Not supported here.
    fn set_editor_size(
        &mut self,
        _main: MainThreadMarker,
        _requested: dpi::Size,
    ) -> crate::PluginResult<dpi::Size> {
        Err(crate::PluginError::Editor(crate::EditorError::PluginError(
            "set_editor_size not supported".into(),
        )))
    }

    /// What the test asked the plugin to request, once.
    fn poll_editor_resize_request(&mut self, _main: MainThreadMarker) -> Option<dpi::Size> {
        match self.shared.resize_request.swap(0, Ordering::Relaxed) {
            0 => None,
            packed => Some(dpi::PhysicalSize::new((packed >> 32) as u32, packed as u32).into()),
        }
    }
}

impl Loaded for FakeLoaded {
    type Processor = FakeProcessor;
    type Controller = FakeController;
    type Later = std::convert::Infallible;

    const RESTARTS: RestartRules = RestartRules::CLAP;

    fn widths(&mut self, _main: MainThreadMarker) -> Widths {
        Widths::new(!self.shared.only_32_bit.load(Ordering::Relaxed))
    }

    fn activate(
        self,
        _main: MainThreadMarker,
        prepare: Prepare,
    ) -> Result<Activation<Self>, Refused<Self>> {
        let shared = self.shared.clone();
        shared.activated.store(
            match prepare.format() {
                FloatWidth::F32 => 1,
                FloatWidth::F64 => 2,
            },
            Ordering::Relaxed,
        );
        shared
            .quantum
            .store(prepare.quantum().map_or(0, |q| q.get()), Ordering::Relaxed);
        shared.log.push(Call::Activate(
            prepare.rate(),
            prepare.max_block().samples(),
        ));
        assert!(
            !shared.panic_on_activate.load(Ordering::Relaxed),
            "the fake was told to panic in activate"
        );
        let refused = f64::from_bits(shared.refuse_rate.load(Ordering::Relaxed));
        if refused != 0.0 && refused == prepare.rate().get() {
            let reason = PluginError::Other(format!("the fake refuses {refused} Hz"));
            let plugin = (!shared.lose_on_refuse.load(Ordering::Relaxed)).then_some(self);
            return Err(Refused { plugin, reason });
        }
        if prepare.format() == FloatWidth::F64 && shared.refuse_64_bit.load(Ordering::Relaxed) {
            let reason = PluginError::Other("the fake refuses 64-bit audio".into());
            return Err(Refused {
                plugin: Some(self),
                reason,
            });
        }
        let shell = Arc::new(ActivationShell);
        let (sink, drain) = edit_slots(shared.declared().iter().map(ParameterInfo::id));
        Ok(Activation {
            processor: FakeProcessor {
                shell: shell.clone(),
                shared: shared.clone(),
                drain,
                sounding: 0,
            },
            controller: FakeController {
                shell,
                plugin: self,
                sink,
            },
            mode: Ok(ModeAnswer::Took),
        })
    }

    fn deactivate(
        _main: MainThreadMarker,
        processor: FakeProcessor,
        controller: FakeController,
    ) -> Result<Self, Stuck<FakeProcessor, FakeController>> {
        if !Arc::ptr_eq(&processor.shell, &controller.shell) {
            return Err(Stuck {
                processor,
                controller,
                reason: PluginError::Other("the halves are of two activations".into()),
            });
        }
        let shared = controller.plugin.shared.clone();
        assert!(
            !shared.panic_in_deactivate.load(Ordering::Relaxed),
            "the fake was told to panic in deactivate"
        );
        if shared
            .stuck
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(Stuck {
                processor,
                controller,
                reason: PluginError::Other("the fake will not stop".into()),
            });
        }
        shared.log.push(Call::Deactivate);
        Ok(controller.plugin)
    }

    fn rebuild(self, _main: MainThreadMarker) -> Result<Rebuilt<Self>, Refused<Self>> {
        self.shared.log.push(Call::Rebuild);
        assert!(
            !self.shared.panic_in_rebuild.load(Ordering::Relaxed),
            "the fake was told to panic in rebuild"
        );
        if self.shared.rebuild_fails.load(Ordering::Relaxed) {
            return Err(Refused {
                plugin: Some(self),
                reason: PluginError::Other("the fake cannot rebuild".into()),
            });
        }
        Ok(Rebuilt::whole(self))
    }
}

impl Wraps for FakeController {
    type Plugin = FakeLoaded;

    fn plugin(&self) -> &FakeLoaded {
        &self.plugin
    }

    fn plugin_mut(&mut self) -> &mut FakeLoaded {
        &mut self.plugin
    }

    fn inform_controller(&mut self, main: MainThreadMarker, id: ParamId, value: Normalized) {
        Writes::inform_controller(&mut self.plugin, main, id, value);
    }

    /// The edits written through the controller that no block has applied.
    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        self.sink.pending()
    }

    /// The edit reaches the Processor at the head of its next block. The write
    /// policy refused an undeclared id before this call.
    fn queue_write(&mut self, _main: MainThreadMarker, id: ParamId, value: Normalized) {
        let _ = self.sink.write(id, value);
    }
}

impl Controller for FakeController {
    type Loaded = FakeLoaded;
    type Processor = FakeProcessor;

    fn driven(&mut self) -> &mut dyn Driven {
        self.plugin_mut()
    }
}

/// The fakes [`InProcess::load_in_process`] can open, by the path
/// [`FakePlugin::new`] named each (its [`origin`](InProcess::origin)): an open
/// is a new [`FakeLoaded`] over the same [`FakePlugin`], so a load through
/// `load_client` and a reload of it answer the test's knobs.
static OPENABLE: Mutex<Vec<(PluginRef, std::sync::Weak<Shared>)>> = Mutex::new(Vec::new());

/// Names `shared` as a file [`InProcess::load_in_process`] opens.
fn open_as(shared: &Arc<Shared>) -> PluginRef {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = PluginRef::file(format!("fake-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut openable = OPENABLE.lock();
    openable.retain(|(_, shared)| shared.strong_count() > 0);
    openable.push((name.clone(), Arc::downgrade(shared)));
    name
}

impl InProcess for FakeLoaded {
    /// Opens the fake [`FakePlugin::new`] named `plugin`, loaded afresh: no
    /// parameter value written yet, the call log and the knobs shared.
    fn load_in_process(
        _main: MainThreadMarker,
        work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self> {
        let shared = OPENABLE
            .lock()
            .iter()
            .find(|(name, _)| name == plugin)
            .and_then(|(_, shared)| shared.upgrade());
        shared
            .map(|shared| Self {
                descriptor: shared.descriptor(),
                shared,
                origin: plugin.clone(),
                work: work.clone(),
                traced: true,
            })
            .ok_or_else(|| PluginError::Load {
                stage: crate::LoadStage::Opening,
                reason: format!("{} names no fake plugin", plugin.path().display()),
            })
    }

    fn origin(&self) -> &PluginRef {
        &self.origin
    }

    fn main_work(&self) -> &MainWorkHandle {
        &self.work
    }
}

impl Processor for FakeProcessor {
    fn event_input(&self) -> std::num::NonZeroU32 {
        std::num::NonZeroU32::new(self.shared.event_input.load(Ordering::Relaxed))
            .unwrap_or(crate::MIDI_STACK_BOUND)
    }

    fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
        let log = &self.shared.log;
        match S::WIDTH {
            FloatWidth::F32 => &self.shared.blocks_32,
            FloatWidth::F64 => &self.shared.blocks_64,
        }
        .fetch_add(1, Ordering::Relaxed);
        let shared = &self.shared;
        self.drain.drain(|id, value| {
            log.push(Call::Edit(id, value));
            shared.set_value(id, value);
        });
        let drained = self.drain.swept();
        self.drain.publish_applied(drained);
        if self.shared.process_fails.load(Ordering::Relaxed) {
            return Err(PluginError::Block("the fake fails its blocks"));
        }
        if !io.ctx.midi_events.is_empty() {
            log.push(Call::BlockMidi(io.ctx.midi_events.len()));
        }
        if let Some(changes) = io.ctx.param_changes {
            for queue in &changes.queues {
                if let Some(point) = queue.points.last() {
                    log.push(Call::BlockParam(queue.param_id, point.value));
                    self.shared.set_value(queue.param_id, point.value);
                }
            }
        }
        let ring = self.shared.ring.load(Ordering::Relaxed);
        let frames = io.buffer.frames().get();
        io.buffer.output().silence();
        if ring > 0 {
            // A voice: every trigger (a non-silent input frame, a MIDI
            // event at the frame) starts `ring` frames of 0.5.
            let mut triggered = false;
            let (input, mut output) = io.buffer.split();
            for i in 0..frames {
                let hit = io
                    .ctx
                    .midi_events
                    .iter()
                    .any(|(at, _)| at.get() as usize == i)
                    || input.iter().any(|c| c.samples()[i] != S::ZERO);
                if hit {
                    self.sounding = ring;
                    triggered = true;
                }
                if self.sounding > 0 {
                    for mut out in output.iter_mut() {
                        out.samples_mut()[i] = S::lit(0.5);
                    }
                    self.sounding -= 1;
                    triggered = true;
                }
            }
            io.out.set_status(
                if triggered && !self.shared.sleeps_over_sound.load(Ordering::Relaxed) {
                    crate::BlockStatus::Continue
                } else {
                    crate::BlockStatus::Sleep
                },
            );
        }
        log.push(Call::Process(frames));
        Ok(())
    }

    fn flush_parameters(
        &mut self,
        changes: &crate::ParameterChanges,
    ) -> PluginResult<crate::Flushed> {
        let log = &self.shared.log;
        let shared = &self.shared;
        self.drain.drain(|id, value| {
            log.push(Call::Edit(id, value));
            shared.set_value(id, value);
        });
        let drained = self.drain.swept();
        self.drain.publish_applied(drained);
        log.push(Call::FlushParameters(changes.queues.len()));
        Ok(crate::Flushed::Applied)
    }

    fn stop(&mut self) {
        self.shared.log.push(Call::Stop);
    }

    fn reset(&mut self) {
        self.shared.log.push(Call::Reset);
    }
}

impl From<&FakeLoaded> for Layout {
    fn from(fake: &FakeLoaded) -> Self {
        Layout::from(&fake.shared.wiring())
    }
}

/// The offset of frame `frames` in a block of any length a test uses: a
/// parameter point's place, for a test that builds points without a block.
///
/// # Panics
///
/// When `frames` is negative or past a million.
#[must_use]
pub fn at_frame(frames: impl TryInto<usize, Error: std::fmt::Debug>) -> Offset {
    Offset::of(
        Samples::new(frames.try_into().expect("a frame count")),
        Samples::new(1 << 20),
    )
}

/// `value` as a parameter's normalized value.
///
/// # Panics
///
/// When `value` is outside `0..=1` or not finite: a test's value is never
/// clamped into range.
#[must_use]
pub fn unit_value(value: f64) -> Normalized {
    Normalized::new(value).expect("a normalized value in 0..=1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake that declares parameters follows the write policy of every
    /// format: an undeclared id and a read-only parameter are refused at the
    /// call and write nothing; a declared one is written.
    #[test]
    fn a_fake_that_declares_parameters_follows_the_write_policy() {
        let (plugin, mut loaded) = FakePlugin::new();
        let (open, meter, gone) = (ParamId::new(1), ParamId::new(2), ParamId::new(3));
        plugin.declare(&[(open, false), (meter, true)]);
        let main = tutti_fixtures::main_thread();
        let half = Normalized::of(0.5);
        assert_eq!(loaded.set_parameter(main, open, half), Ok(()));
        assert_eq!(
            loaded.set_parameter(main, meter, half),
            Err(crate::ParamWriteError::ReadOnly(meter))
        );
        assert_eq!(
            loaded.set_parameter(main, gone, half),
            Err(crate::ParamWriteError::Undeclared(gone))
        );
        assert_eq!(loaded.parameter(main, meter), None);
        assert_eq!(loaded.parameter(main, open), Some(half));
    }
}
