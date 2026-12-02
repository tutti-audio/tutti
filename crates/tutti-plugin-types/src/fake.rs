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
use tutti_graph::Offset;
use tutti_units::Normalized;
use tutti_units::ParamId;

/// What the rows of `main_calls_via!` name from `tutti-plugin-ipc-ffi` and `tutti-rt`, so a
/// crate that expands them needs no dependency of its own on those two. The rows name
/// `tutti_units` and `tutti_platform` (its `Instant`) by their own paths.
pub use tutti_plugin_ipc_ffi::Ready;
pub use tutti_rt::PushError;
pub use tutti_units::{Calls, Losses};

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
    declared: Mutex<Vec<(ParamId, bool)>>,
    /// The failure the fake's editor reports for its state mirror at each open
    /// (`FakePlugin::with_editor_mirror_failure`).
    mirror_failure: Mutex<Option<crate::EditorMirrorError>>,
    /// What `set_track_info` was handed, in order, and the answer it gives
    /// (`FakePlugin::answer_track_info`).
    track_infos: Mutex<Vec<crate::TrackInfo>>,
    track_answer: Mutex<Result<(), tutti_rt::PushError>>,
    /// What `set_app_midi_map` was handed, in order.
    app_midi_maps: Mutex<Vec<Vec<crate::MidiAssignment>>>,
    /// The controller table the fake declares and who applies it and the app's
    /// entries (`FakePlugin::declare_midi_map`).
    midi_map: Mutex<FakeMidiMap>,
}

#[derive(Debug)]
struct FakeMidiMap {
    declared: Vec<MidiAssignment>,
    applied: MidiMapApplied,
}

impl Shared {
    /// The declared parameters, if the fake declares any.
    fn declared(&self) -> Vec<(ParamId, bool)> {
        self.declared.lock().clone()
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

    fn descriptor() -> PluginDescriptor {
        PluginDescriptor::new("Fake", PluginClass::Unknown)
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
            mirror_failure: Mutex::new(None),
            track_infos: Mutex::new(Vec::new()),
            app_midi_maps: Mutex::new(Vec::new()),
            track_answer: Mutex::new(Ok(())),
            midi_map: Mutex::new(FakeMidiMap {
                declared: Vec::new(),
                applied: MidiMapApplied::Host,
            }),
        });
        (
            Self(shared.clone()),
            FakeLoaded {
                shared,
                descriptor: Shared::descriptor(),
                values: Vec::new(),
                origin: PluginRef::file("fake"),
                work: MainWork::new().1,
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
    /// ([`PluginWiring::assignments_applied`]) and answer it to
    /// `Control::set_app_midi_map`, as an AU does with `Plugin`.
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
        *self.0.declared.lock() = parameters.to_vec();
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

    /// Every set of the app's controller entries the plugin was handed, in
    /// order.
    #[must_use]
    pub fn app_midi_maps(&self) -> Vec<Vec<crate::MidiAssignment>> {
        self.0.app_midi_maps.lock().clone()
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
/// `Clone`, so a test can lend it as a `MainThreadCalls`: a clone shares the
/// fake's state and call log, and copies its parameter values.
#[derive(Debug, Clone)]
pub struct FakeLoaded {
    shared: Arc<Shared>,
    descriptor: PluginDescriptor,
    values: Vec<(ParamId, Normalized)>,
    origin: PluginRef,
    work: MainWorkHandle,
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

fn set_value(values: &mut Vec<(ParamId, Normalized)>, id: ParamId, value: Normalized) {
    match values.iter_mut().find(|(known, _)| *known == id) {
        Some(slot) => slot.1 = value,
        None => values.push((id, value)),
    }
}

impl Driven for FakeLoaded {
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

    /// The fake reports no edits outside a block.
    fn take_reported_edits(&mut self, _main: MainThreadMarker, _out: &mut Vec<ParamEdit>) {}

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
        set_value(&mut self.values, id, value);
        Ok(())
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

    fn set_app_midi_map(
        &mut self,
        _main: MainThreadMarker,
        app: &[crate::MidiAssignment],
    ) -> crate::MidiMapApplied {
        self.shared.app_midi_maps.lock().push(app.to_vec());
        self.shared.midi_map.lock().applied
    }

    fn parameters(&self, _main: MainThreadMarker) -> Vec<ParameterInfo> {
        self.shared
            .declared()
            .into_iter()
            .map(|(id, read_only)| {
                let flags = if read_only {
                    ParamFlags::READ_ONLY
                } else {
                    ParamFlags::empty()
                };
                ParameterInfo::new(id, "p").with_flags(ParamFlags::READ_ONLY, flags)
            })
            .collect()
    }

    fn parameter(&self, _main: MainThreadMarker, id: ParamId) -> Option<Normalized> {
        self.values.iter().find(|(k, _)| *k == id).map(|&(_, v)| v)
    }

    fn parameter_plain(
        &self,
        _main: MainThreadMarker,
        _id: ParamId,
        value: Normalized,
    ) -> Option<f64> {
        Some(value.get())
    }

    fn parameter_normalized(
        &self,
        _main: MainThreadMarker,
        _id: ParamId,
        plain: f64,
    ) -> Option<Normalized> {
        Normalized::new(plain)
    }

    fn save_state(&mut self, _main: MainThreadMarker, _: crate::StateUse) -> PluginResult<Vec<u8>> {
        self.shared.log.push(Call::SaveState);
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
        let (sink, drain) = edit_slots(shared.declared().into_iter().map(|(id, _)| id));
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

impl InProcess for FakeLoaded {
    /// Always refused: a fake is built directly by [`FakePlugin::new`] and has no
    /// file to open.
    fn load_in_process(
        _main: MainThreadMarker,
        _work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self> {
        Err(PluginError::Load {
            stage: crate::LoadStage::Opening,
            reason: format!(
                "the fake has no file; {} is not loaded",
                plugin.path().display()
            ),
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
        self.drain
            .drain(|id, value| log.push(Call::Edit(id, value)));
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
        self.drain
            .drain(|id, value| log.push(Call::Edit(id, value)));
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

/// The rows of a fake plugin that declares no parameters, for the rows a fake
/// does not answer itself: `no_parameter_rows!(plain, text)` expands, inside an
/// `impl ParameterCalls` or `impl InProcessCalls`, to those rows, each
/// answering "nothing" (an empty list, no value, nothing writable, no
/// conversion, no gesture, no bypass). Names: `descriptors`, `value`,
/// `set_value`, `edit`, `plain`, `normalized`, `text`, `from_text`, `bypassed`,
/// `property_bypass`, `render_mode`.
#[macro_export]
macro_rules! no_parameter_rows {
    ($($row:ident),* $(,)?) => { $( $crate::no_parameter_rows!(@row $row); )* };
    (@row descriptors) => {
        fn parameter_descriptors(
            &self,
        ) -> $crate::Answer<Result<Vec<$crate::ParameterInfo>, $crate::ParamAskError>> {
            $crate::Answer::ready(Ok(Vec::new()))
        }
    };
    (@row value) => {
        fn parameter_value(
            &self,
            _id: ::tutti_units::ParamId,
        ) -> $crate::Answer<Result<$crate::PluginValue, $crate::ParamAskError>> {
            $crate::Answer::ready(Err($crate::ParamAskError::Unsupported))
        }
    };
    (@row set_value) => {
        fn set_parameter_value(
            &self,
            id: ::tutti_units::ParamId,
            _value: ::tutti_units::Normalized,
        ) -> Result<(), $crate::ParamWriteError> {
            Err($crate::ParamWriteError::Undeclared(id))
        }
    };
    (@row edit) => {
        fn edit(&self, _edit: $crate::ParamEdit, _role: $crate::ParamRole) -> $crate::EditOutcome {
            $crate::EditOutcome::NotDefined
        }
    };
    (@row plain) => {
        fn parameter_plain(
            &self,
            _id: ::tutti_units::ParamId,
            _value: ::tutti_units::Normalized,
        ) -> $crate::Answer<Result<f64, $crate::ParamAskError>> {
            $crate::Answer::ready(Err($crate::ParamAskError::Unsupported))
        }
    };
    (@row normalized) => {
        fn parameter_normalized(
            &self,
            _id: ::tutti_units::ParamId,
            _plain: f64,
        ) -> $crate::Answer<Result<::tutti_units::Normalized, $crate::ParamAskError>> {
            $crate::Answer::ready(Err($crate::ParamAskError::Unsupported))
        }
    };
    (@row text) => {
        fn parameter_text(
            &self,
            _id: ::tutti_units::ParamId,
            _value: ::tutti_units::Normalized,
        ) -> $crate::Answer<Result<String, $crate::ParamAskError>> {
            $crate::Answer::ready(Err($crate::ParamAskError::Unsupported))
        }
    };
    (@row from_text) => {
        fn parameter_value_from_text(
            &self,
            _id: ::tutti_units::ParamId,
            _text: &str,
        ) -> $crate::Answer<Result<::tutti_units::Normalized, $crate::ParamAskError>> {
            $crate::Answer::ready(Err($crate::ParamAskError::Unsupported))
        }
    };
    (@row bypassed) => {
        fn bypassed(&self, _site: $crate::OwnBypass) -> Option<bool> {
            None
        }
    };
    (@row property_bypass) => {
        fn set_property_bypass(&self, _bypassed: bool) -> $crate::BypassWrite {
            $crate::BypassWrite::Lost
        }
    };
    (@row render_mode) => {
        fn set_render_mode(&self, _mode: $crate::RenderMode) -> bool {
            false
        }
    };
}

/// The rows of a fake plugin that has no state route, for the rows a fake does
/// not answer itself: `no_state_rows!(save, load, preset)` expands, inside an
/// `impl StateCalls`, to those rows, each answering that the plugin has none
/// ([`StateError::NoStateRoute`](crate::StateError::NoStateRoute), [`PresetError::Unsupported`](crate::PresetError::Unsupported)).
#[macro_export]
macro_rules! no_state_rows {
    ($($row:ident),* $(,)?) => { $( $crate::no_state_rows!(@row $row); )* };
    (@row save) => {
        fn save_state(
            &self,
            _state_use: $crate::StateUse,
        ) -> $crate::Answer<Result<$crate::PluginState, $crate::StateError>> {
            $crate::Answer::ready(Err($crate::StateError::NoStateRoute))
        }
    };
    (@row load) => {
        fn load_state(&self, _state: &[u8]) -> $crate::Answer<Result<(), $crate::StateError>> {
            $crate::Answer::ready(Err($crate::StateError::NoStateRoute))
        }
    };
    (@row preset) => {
        fn load_preset(
            &self,
            _id: &$crate::PresetId,
        ) -> $crate::Answer<Result<(), $crate::PresetError>> {
            $crate::Answer::ready(Err($crate::PresetError::Unsupported))
        }
    };
}

/// The rows of [`Health`](crate::Health) of a fake that is never lost:
/// `healthy_rows!()` expands, inside an `impl Health`, to a plugin that has not
/// crashed, refused a rate or missed a block, with nothing to terminate.
#[macro_export]
macro_rules! healthy_rows {
    () => {
        fn is_crashed(&self) -> bool {
            false
        }
        fn crash_cause(&self) -> Option<$crate::PluginFailure> {
            None
        }
        fn rate_refusal(&self) -> Option<$crate::RateRefusal> {
            None
        }
        fn block_counts(&self) -> $crate::PipelineCounts {
            $crate::PipelineCounts::default()
        }
        fn refused_edits(&self) -> $crate::fake::Losses {
            $crate::fake::Losses::NONE
        }
        fn terminate(&self, _reason: $crate::TerminationReason) {}
    };
}

/// The rows of [`MainThreadCalls`](crate::MainThreadCalls) an `impl` hands to
/// another route: `main_calls_via!(self.route)` expands, inside the `impl`, to
/// every row, each calling the same row of the `Arc<dyn MainThreadCalls>` in that
/// field, and `main_calls_via!(self.route; wiring, presets)` to the named rows
/// alone, for an `impl` that writes the others itself. `main_calls_via!(none)`
/// answers every row as [`NoRoute`] does. A fake takes the route it wants (a
/// [`FakeLoaded`], or [`NoRoute`]).
#[macro_export]
macro_rules! main_calls_via {
    (none) => {
        $crate::main_calls_via!(@all self (&$crate::fake::NoRoute));
    };
    (none; $($row:ident),* $(,)?) => {
        $( $crate::main_calls_via!(@row self (&$crate::fake::NoRoute) $row); )*
    };
    ($self:ident . $field:ident) => {
        $crate::main_calls_via!(@all $self (&*$self.$field));
    };
    ($self:ident . $field:ident; $($row:ident),* $(,)?) => {
        $( $crate::main_calls_via!(@row $self (&*$self.$field) $row); )*
    };
    (@all $self:ident ($route:expr)) => {
        $crate::main_calls_via!(@rows $self ($route); set_automation_mode, set_track_info, wiring, set_app_midi_map, arm_plugin_midi_learn, presets, current_preset, open_editor, open_floating_editor, set_editor_scale, editor_key, close_editor, editor_idle, editor_wakeups, editor_wake, set_editor_size, editor_capabilities, poll_editor_resize_request, dropped_parameter_events, refused_off_thread_calls, panicked_callbacks, log_lines_lost);
    };
    (@rows $self:ident ($route:expr); $($row:ident),*) => {
        $( $crate::main_calls_via!(@row $self ($route) $row); )*
    };
    (@row $self:ident ($route:expr) set_automation_mode) => {
        fn set_automation_mode(&$self, mode: $crate::AutomationMode) -> Result<(), $crate::AutomationModeError> {
            $crate::MainThreadCalls::set_automation_mode($route, mode)
        }
    };
    (@row $self:ident ($route:expr) set_track_info) => {
        fn set_track_info(&$self, main: $crate::MainThreadMarker, info: &$crate::TrackInfo) -> Result<(), $crate::fake::PushError> {
            $crate::MainThreadCalls::set_track_info($route, main, info)
        }
    };
    (@row $self:ident ($route:expr) wiring) => {
        fn wiring(&$self, main: $crate::MainThreadMarker) -> Option<$crate::PluginWiring> {
            $crate::MainThreadCalls::wiring($route, main)
        }
    };
    (@row $self:ident ($route:expr) set_app_midi_map) => {
        fn set_app_midi_map(&$self, main: $crate::MainThreadMarker, app: &[$crate::MidiAssignment]) -> $crate::MidiMapApplied {
            $crate::MainThreadCalls::set_app_midi_map($route, main, app)
        }
    };
    (@row $self:ident ($route:expr) arm_plugin_midi_learn) => {
        fn arm_plugin_midi_learn(&$self, main: $crate::MainThreadMarker, armed: bool) -> Result<(), $crate::PluginLearnError> {
            $crate::MainThreadCalls::arm_plugin_midi_learn($route, main, armed)
        }
    };
    (@row $self:ident ($route:expr) presets) => {
        fn presets(&$self, main: $crate::MainThreadMarker) -> Result<Vec<$crate::PluginPreset>, $crate::PresetError> {
            $crate::MainThreadCalls::presets($route, main)
        }
    };
    (@row $self:ident ($route:expr) current_preset) => {
        fn current_preset(&$self, main: $crate::MainThreadMarker) -> Option<$crate::PresetId> {
            $crate::MainThreadCalls::current_preset($route, main)
        }
    };
    (@row $self:ident ($route:expr) open_editor) => {
        fn open_editor(&$self, main: $crate::MainThreadMarker, parent: $crate::WindowHandle, scale: $crate::ContentScale) -> Result<$crate::EditorOpened<$crate::fake::Size>, $crate::EditorError> {
            $crate::MainThreadCalls::open_editor($route, main, parent, scale)
        }
    };
    (@row $self:ident ($route:expr) open_floating_editor) => {
        fn open_floating_editor(&$self, main: $crate::MainThreadMarker) -> Result<$crate::EditorOpened<()>, $crate::EditorError> {
            $crate::MainThreadCalls::open_floating_editor($route, main)
        }
    };
    (@row $self:ident ($route:expr) set_editor_scale) => {
        fn set_editor_scale(&$self, main: $crate::MainThreadMarker, scale: $crate::ContentScale) -> Result<(), $crate::EditorError> {
            $crate::MainThreadCalls::set_editor_scale($route, main, scale)
        }
    };
    (@row $self:ident ($route:expr) editor_key) => {
        fn editor_key(&$self, main: $crate::MainThreadMarker, event: $crate::KeyEvent) -> Result<$crate::KeyUse, $crate::EditorError> {
            $crate::MainThreadCalls::editor_key($route, main, event)
        }
    };
    (@row $self:ident ($route:expr) close_editor) => {
        fn close_editor(&$self, main: $crate::MainThreadMarker) -> () {
            $crate::MainThreadCalls::close_editor($route, main)
        }
    };
    (@row $self:ident ($route:expr) editor_idle) => {
        fn editor_idle(&$self, main: $crate::MainThreadMarker) -> () {
            $crate::MainThreadCalls::editor_idle($route, main)
        }
    };
    (@row $self:ident ($route:expr) editor_wakeups) => {
        fn editor_wakeups(&$self, main: $crate::MainThreadMarker, out: &mut $crate::Wakeups) -> () {
            $crate::MainThreadCalls::editor_wakeups($route, main, out)
        }
    };
    (@row $self:ident ($route:expr) editor_wake) => {
        fn editor_wake(&$self, main: $crate::MainThreadMarker, ready: &[$crate::fake::Ready], now: ::tutti_platform::Instant) -> () {
            $crate::MainThreadCalls::editor_wake($route, main, ready, now)
        }
    };
    (@row $self:ident ($route:expr) set_editor_size) => {
        fn set_editor_size(&$self, main: $crate::MainThreadMarker, requested: $crate::EditorSize) -> Result<$crate::fake::Size, $crate::EditorError> {
            $crate::MainThreadCalls::set_editor_size($route, main, requested)
        }
    };
    (@row $self:ident ($route:expr) editor_capabilities) => {
        fn editor_capabilities(&$self, main: $crate::MainThreadMarker) -> $crate::EditorCapabilities {
            $crate::MainThreadCalls::editor_capabilities($route, main)
        }
    };
    (@row $self:ident ($route:expr) poll_editor_resize_request) => {
        fn poll_editor_resize_request(&$self, main: $crate::MainThreadMarker) -> Option<$crate::fake::Size> {
            $crate::MainThreadCalls::poll_editor_resize_request($route, main)
        }
    };
    (@row $self:ident ($route:expr) dropped_parameter_events) => {
        fn dropped_parameter_events(&$self) -> $crate::fake::Losses {
            $crate::MainThreadCalls::dropped_parameter_events($route)
        }
    };
    (@row $self:ident ($route:expr) refused_off_thread_calls) => {
        fn refused_off_thread_calls(&$self) -> $crate::fake::Calls {
            $crate::MainThreadCalls::refused_off_thread_calls($route)
        }
    };
    (@row $self:ident ($route:expr) panicked_callbacks) => {
        fn panicked_callbacks(&$self) -> $crate::fake::Calls {
            $crate::MainThreadCalls::panicked_callbacks($route)
        }
    };
    (@row $self:ident ($route:expr) log_lines_lost) => {
        fn log_lines_lost(&$self) -> $crate::fake::Losses {
            $crate::MainThreadCalls::log_lines_lost($route)
        }
    };
}

/// The route a fake hands its main-thread calls to: [`NoRoute`] unless a test
/// gives it another ([`Routed::to`]), so a fake that derives `Default` has one.
#[derive(Clone)]
pub struct Routed(std::sync::Arc<dyn crate::MainThreadCalls>);

impl Routed {
    /// The route `calls`.
    pub fn to(calls: impl crate::MainThreadCalls + 'static) -> Self {
        Self(std::sync::Arc::new(calls))
    }
}

impl Default for Routed {
    fn default() -> Self {
        Self::to(NoRoute)
    }
}

impl std::ops::Deref for Routed {
    type Target = dyn crate::MainThreadCalls;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl std::fmt::Debug for Routed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routed").finish_non_exhaustive()
    }
}

/// The main-thread calls of a plugin the host has no route to: the editor is
/// not supported, there are no presets, the plugin takes the track and the map
/// and answers nothing, and no loss is counted.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRoute;

impl crate::MainThreadCalls for NoRoute {
    fn set_automation_mode(
        &self,
        _mode: crate::AutomationMode,
    ) -> Result<(), crate::AutomationModeError> {
        Err(crate::AutomationModeError::PluginDead)
    }
    fn set_track_info(
        &self,
        _main: MainThreadMarker,
        _info: &crate::TrackInfo,
    ) -> Result<(), tutti_rt::PushError> {
        Err(tutti_rt::PushError::Disconnected)
    }
    fn wiring(&self, _main: MainThreadMarker) -> Option<PluginWiring> {
        None
    }
    fn set_app_midi_map(&self, _main: MainThreadMarker, _app: &[MidiAssignment]) -> MidiMapApplied {
        MidiMapApplied::Host
    }
    fn arm_plugin_midi_learn(
        &self,
        _main: MainThreadMarker,
        _armed: bool,
    ) -> Result<(), crate::PluginLearnError> {
        Err(crate::PluginLearnError::Lost)
    }
    fn presets(
        &self,
        _main: MainThreadMarker,
    ) -> Result<Vec<crate::PluginPreset>, crate::PresetError> {
        Err(crate::PresetError::Unsupported)
    }
    fn current_preset(&self, _main: MainThreadMarker) -> Option<crate::PresetId> {
        None
    }
    fn open_editor(
        &self,
        _main: MainThreadMarker,
        _parent: WindowHandle,
        _scale: ContentScale,
    ) -> Result<crate::EditorOpened<Size>, EditorError> {
        Err(no_gui())
    }
    fn open_floating_editor(
        &self,
        _main: MainThreadMarker,
    ) -> Result<crate::EditorOpened<()>, EditorError> {
        Err(no_gui())
    }
    fn set_editor_scale(
        &self,
        _main: MainThreadMarker,
        _scale: ContentScale,
    ) -> Result<(), EditorError> {
        Err(no_gui())
    }
    fn editor_key(
        &self,
        _main: MainThreadMarker,
        _event: crate::KeyEvent,
    ) -> Result<crate::KeyUse, EditorError> {
        Err(no_gui())
    }
    fn close_editor(&self, _main: MainThreadMarker) {}
    fn editor_idle(&self, _main: MainThreadMarker) {}
    fn editor_wakeups(&self, _main: MainThreadMarker, _out: &mut crate::Wakeups) {}
    fn editor_wake(
        &self,
        _main: MainThreadMarker,
        _ready: &[tutti_plugin_ipc_ffi::Ready],
        _now: tutti_platform::Instant,
    ) {
    }
    fn set_editor_size(
        &self,
        _main: MainThreadMarker,
        _requested: crate::EditorSize,
    ) -> Result<Size, EditorError> {
        Err(no_gui())
    }
    fn editor_capabilities(&self, _main: MainThreadMarker) -> crate::EditorCapabilities {
        crate::EditorCapabilities::default()
    }
    fn poll_editor_resize_request(&self, _main: MainThreadMarker) -> Option<Size> {
        None
    }
    fn dropped_parameter_events(&self) -> tutti_units::Losses {
        tutti_units::Losses::NONE
    }
    fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        tutti_units::Calls::ZERO
    }
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        tutti_units::Calls::ZERO
    }
    fn log_lines_lost(&self) -> tutti_units::Losses {
        tutti_units::Losses::NONE
    }
}

fn no_gui() -> EditorError {
    EditorError::GuiNotSupported {
        format: "fake".to_string(),
    }
}

/// The fake's own `Control` is its main-thread route: each call runs on a clone
/// of it, which shares the fake's state and call log.
impl crate::MainThreadCalls for FakeLoaded {
    fn set_automation_mode(
        &self,
        mode: crate::AutomationMode,
    ) -> Result<(), crate::AutomationModeError> {
        // The fake's `Control` carries no automation-state channel.
        let _ = mode;
        Err(crate::AutomationModeError::Unsupported {
            format: "fake".to_string(),
        })
    }
    fn set_track_info(
        &self,
        main: MainThreadMarker,
        info: &crate::TrackInfo,
    ) -> Result<(), tutti_rt::PushError> {
        Control::set_track_info(&mut self.clone(), main, info)
    }
    fn wiring(&self, main: MainThreadMarker) -> Option<PluginWiring> {
        Some(Driven::wiring(self, main))
    }
    fn set_app_midi_map(&self, main: MainThreadMarker, app: &[MidiAssignment]) -> MidiMapApplied {
        Control::set_app_midi_map(&mut self.clone(), main, app)
    }
    fn arm_plugin_midi_learn(
        &self,
        main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), crate::PluginLearnError> {
        Control::arm_plugin_midi_learn(&mut self.clone(), main, armed)
    }
    fn presets(
        &self,
        main: MainThreadMarker,
    ) -> Result<Vec<crate::PluginPreset>, crate::PresetError> {
        Ok(Control::presets(&mut self.clone(), main))
    }
    fn current_preset(&self, main: MainThreadMarker) -> Option<crate::PresetId> {
        Control::current_preset(&mut self.clone(), main)
    }
    fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<crate::EditorOpened<Size>, EditorError> {
        editor_result(EditorWindow::open_editor(
            &mut self.clone(),
            main,
            parent,
            scale,
        ))
    }
    fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<crate::EditorOpened<()>, EditorError> {
        editor_result(EditorWindow::open_floating_editor(&mut self.clone(), main))
    }
    fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        editor_result(EditorWindow::set_editor_scale(
            &mut self.clone(),
            main,
            scale,
        ))
    }
    fn editor_key(
        &self,
        main: MainThreadMarker,
        event: crate::KeyEvent,
    ) -> Result<crate::KeyUse, EditorError> {
        editor_result(EditorWindow::editor_key(&mut self.clone(), main, event))
    }
    fn close_editor(&self, main: MainThreadMarker) {
        EditorWindow::close_editor(&mut self.clone(), main);
    }
    fn editor_idle(&self, main: MainThreadMarker) {
        EditorWindow::editor_idle(&mut self.clone(), main);
    }
    fn editor_wakeups(&self, main: MainThreadMarker, out: &mut crate::Wakeups) {
        EditorWindow::wakeups(&mut self.clone(), main, out);
    }
    fn editor_wake(
        &self,
        main: MainThreadMarker,
        ready: &[tutti_plugin_ipc_ffi::Ready],
        now: tutti_platform::Instant,
    ) {
        EditorWindow::wake(&mut self.clone(), main, ready, now);
    }
    fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: crate::EditorSize,
    ) -> Result<Size, EditorError> {
        editor_result(EditorWindow::set_editor_size(
            &mut self.clone(),
            main,
            requested.get(),
        ))
    }
    fn editor_capabilities(&self, main: MainThreadMarker) -> crate::EditorCapabilities {
        EditorWindow::editor_capabilities(&mut self.clone(), main)
    }
    fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<Size> {
        EditorWindow::poll_editor_resize_request(&mut self.clone(), main)
    }
    fn dropped_parameter_events(&self) -> tutti_units::Losses {
        tutti_units::Losses::lost(EditPasses::dropped_reported_edits(self))
    }
    fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        Control::refused_off_thread_calls(self)
    }
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        Control::panicked_callbacks(self)
    }
    fn log_lines_lost(&self) -> tutti_units::Losses {
        Control::log_lines_lost(self)
    }
}

/// A plugin's error as the editor's.
fn editor_result<R>(result: PluginResult<R>) -> Result<R, EditorError> {
    result.map_err(|error| match error {
        PluginError::Editor(editor) => editor,
        other => EditorError::PluginError(other.to_string()),
    })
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
