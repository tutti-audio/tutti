//! The VST3 host against the shared traits: the halves of an activation, the
//! edit ring between them, the plugin's requests, and the transitions, driven
//! on the in-repo reference plugin (`audio-probe`).
//!
//! The probe reads `TUTTI_PROBE_MISBEHAVIOUR` once per instance, so every test
//! holds [`PROBE_LOCK`] and a [`Probe`] guard.

use crate::probe::probe_path;
use std::sync::MutexGuard;
use tutti_buffers::InputOutput;
use tutti_fixtures::main_thread;
use tutti_rt::Mutex;

use assert_no_alloc::assert_no_alloc;
use tutti_buffers::FloatWidth;
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{
    Activation, Control, Controller, Driven, Loaded, MaxBlock, ParamEdit, ParameterChanges,
    PluginError, PluginIo, PluginTail, Prepare, PresetId, ProcessContext, ProcessOutput, Processor,
    RenderMode, Request, RescanScope, SampleRate, Samples, Wraps, Writes,
};
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_vst3_host::host::conformance::plugin_restart_component;
use tutti_vst3_host::{LoadOptions, ProcessorAny, Vst3Loaded};

static PROBE_LOCK: Mutex<()> = Mutex::new(());

/// `kParamMode`, `kParamRamp`, `kParamUiState` (`probeids.h`).
const PARAM_MODE: u32 = 100;
const PARAM_RAMP: u32 = 101;
const PARAM_UI_STATE: u32 = 104;
/// `kModeParamRamp` as a normalized mode (`index / kModeStepCount`): every
/// sample of every output channel is the ramp parameter's value.
const MODE_PARAM_RAMP: f64 = 1.0 / 10.0;

/// `ProbeMisbehaviour` codes (`probeids.h`).
const SET_ACTIVE_FAILS: &str = "1";
const PROCESS_FAILS: &str = "4";
const STATE_FAILS: &str = "6";
const REFUSES_HIGH_RATES: &str = "14";
const REFUSES_OFFLINE: &str = "15";

fn prepare() -> Prepare {
    Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(256)))
}

/// The lock, and the misbehaviour the next load sees.
struct Probe {
    _lock: MutexGuard<'static, ()>,
    previous: Option<String>,
}

impl Probe {
    fn behaving() -> Self {
        Self::enter(None)
    }

    fn misbehaving(code: &str) -> Self {
        Self::enter(Some(code))
    }

    fn enter(code: Option<&str>) -> Self {
        let lock = PROBE_LOCK.lock();
        let previous = std::env::var("TUTTI_PROBE_MISBEHAVIOUR").ok();
        // SAFETY: `PROBE_LOCK` is held for the life of this guard, and this
        // binary's tests are its only readers of the variable.
        unsafe {
            match code {
                Some(c) => std::env::set_var("TUTTI_PROBE_MISBEHAVIOUR", c),
                None => std::env::remove_var("TUTTI_PROBE_MISBEHAVIOUR"),
            }
        }
        Self {
            _lock: lock,
            previous,
        }
    }

    /// The misbehaviour the next load sees, from here on.
    fn misbehave(&self, code: &str) {
        // SAFETY: as in `enter`: `PROBE_LOCK` is held for the life of `self`.
        unsafe { std::env::set_var("TUTTI_PROBE_MISBEHAVIOUR", code) };
    }

    fn load(&self) -> Vst3Loaded {
        Vst3Loaded::load(
            main_thread(),
            &tutti_fixtures::detached_work(),
            probe_path(),
            LoadOptions::new(),
        )
        .expect("the probe loads")
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        // SAFETY: as in `enter`; the lock outlives this guard.
        unsafe {
            match self.previous.take() {
                Some(v) => std::env::set_var("TUTTI_PROBE_MISBEHAVIOUR", v),
                None => std::env::remove_var("TUTTI_PROBE_MISBEHAVIOUR"),
            }
        }
    }
}

fn id(raw: u32) -> ParamId {
    ParamId::new(raw)
}

/// One block through `processor` as the trait takes it, at `format`, and the
/// first sample of the first output channel. Three channels in and three out:
/// the probe's buses are `[2, 1]` each way.
fn render(
    processor: &mut ProcessorAny,
    format: FloatWidth,
    ctx: &ProcessContext<'_>,
) -> Result<f64, PluginError> {
    const FRAMES: usize = 64;
    let mut out = ProcessOutput::default();
    match format {
        FloatWidth::F32 => {
            let input = [0.0f32; FRAMES];
            let mut o = [[1.0f32; FRAMES], [1.0; FRAMES], [1.0; FRAMES]];
            let inputs = [input.as_slice(), input.as_slice(), input.as_slice()];
            let [a, b, c] = &mut o;
            let mut outputs = [a.as_mut_slice(), b.as_mut_slice(), c.as_mut_slice()];
            let mut io = PluginIo {
                buffer: InputOutput::from_slices(
                    tutti_plugin_types::Samples::new(inputs[0].len()),
                    &inputs,
                    &mut outputs,
                )
                .expect("equal channels"),
                ctx,
                out: &mut out,
            };
            processor.process(&mut io)?;
            Ok(f64::from(o[0][0]))
        }
        _ => {
            let input = [0.0f64; FRAMES];
            let mut o = [[1.0f64; FRAMES], [1.0; FRAMES], [1.0; FRAMES]];
            let inputs = [input.as_slice(), input.as_slice(), input.as_slice()];
            let [a, b, c] = &mut o;
            let mut outputs = [a.as_mut_slice(), b.as_mut_slice(), c.as_mut_slice()];
            let mut io = PluginIo {
                buffer: InputOutput::from_slices(
                    tutti_plugin_types::Samples::new(inputs[0].len()),
                    &inputs,
                    &mut outputs,
                )
                .expect("equal channels"),
                ctx,
                out: &mut out,
            };
            processor.process(&mut io)?;
            Ok(o[0][0])
        }
    }
}

/// One `f32` block through `processor` with `ctx`, and the last sample of the
/// first output channel.
fn render_last_f32(processor: &mut ProcessorAny, ctx: &ProcessContext<'_>) -> f64 {
    const FRAMES: usize = 64;
    let mut out = ProcessOutput::default();
    let input = [0.0f32; FRAMES];
    let mut o = [[1.0f32; FRAMES], [1.0; FRAMES], [1.0; FRAMES]];
    let inputs = [input.as_slice(), input.as_slice(), input.as_slice()];
    let [a, b, c] = &mut o;
    let mut outputs = [a.as_mut_slice(), b.as_mut_slice(), c.as_mut_slice()];
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(Samples::new(FRAMES), &inputs, &mut outputs)
            .expect("equal channels"),
        ctx,
        out: &mut out,
    };
    processor.process(&mut io).expect("a block renders");
    f64::from(o[0][FRAMES - 1])
}

fn render_f32_result(processor: &mut ProcessorAny) -> Result<f64, PluginError> {
    render(processor, FloatWidth::F32, &ProcessContext::new())
}

fn render_f32(processor: &mut ProcessorAny) -> f64 {
    render(processor, FloatWidth::F32, &ProcessContext::new()).expect("a block renders")
}

/// **`Loaded::activate` splits the plugin, and the Controller serves the
/// reads.** The Processor renders at the width the `Prepare` named, and a block
/// of the other width is an error rather than a mis-cast.
#[test]
fn activation_splits_the_plugin_and_renders_at_the_prepared_width() {
    let probe = Probe::behaving();
    let loaded = probe.load();
    assert!(
        loaded.plugin_info().supports_f64,
        "the probe advertises 64-bit"
    );
    let Activation {
        mut processor,
        mut controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates");
    assert!(!processor.is_f64());
    assert_eq!(
        controller.driven().latency(main_thread()),
        Samples::new(controller.loaded().latency_samples(main_thread()) as usize),
        "the trait's figure is the plugin's"
    );
    assert_eq!(
        controller.driven().tail(main_thread()),
        PluginTail::from_vst3_samples(controller.loaded().tail_samples(main_thread()))
    );
    render_f32(&mut processor);
    assert!(processor.is_processing());

    let mismatch =
        render(&mut processor, FloatWidth::F64, &ProcessContext::new()).expect_err("wrong width");
    assert!(matches!(mismatch, PluginError::Block(_)), "{mismatch:?}");

    let loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    assert!(!loaded.is_active());

    let wide = prepare().with_format(FloatWidth::F64);
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), wide)
        .expect("activates at 64-bit");
    assert!(processor.is_f64());
    render(&mut processor, FloatWidth::F64, &ProcessContext::new()).expect("an f64 block renders");
    let mismatch =
        render(&mut processor, FloatWidth::F32, &ProcessContext::new()).expect_err("wrong width");
    assert!(matches!(mismatch, PluginError::Block(_)), "{mismatch:?}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A refused activation hands the plugin back**, loaded and not active, with
/// the reason: the failure path used to consume it. The plugin's own parameters
/// still read, which is what a caller that falls back to another format needs.
#[test]
fn a_refused_activation_hands_the_plugin_back() {
    let probe = Probe::misbehaving(SET_ACTIVE_FAILS);
    let refused = probe
        .load()
        .activate(main_thread(), prepare())
        .expect_err("the probe refuses setActive(true)");
    let plugin = refused.plugin.expect("the plugin comes back");
    assert!(!plugin.is_active(), "a plugin that declined is not active");
    assert!(matches!(
        refused.reason,
        PluginError::Load {
            stage: tutti_plugin_types::LoadStage::Activation,
            ..
        }
    ));
    assert!(
        Control::parameter(&plugin, main_thread(), id(PARAM_MODE)).is_some(),
        "the returned plugin is the live one"
    );
}

/// **A block VST3 cannot carry is refused, before any buffer is sized.**
/// `maxSamplesPerBlock` is an `i32`; a `MaxBlock` goes to `u32::MAX`. The
/// plugin comes back, and a block of exactly `i32::MAX` is not refused for size.
#[cfg(target_pointer_width = "64")]
#[test]
fn a_block_past_i32_max_is_refused() {
    let probe = Probe::behaving();
    let too_big = Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(i32::MAX as usize + 1)),
    );
    let refused = probe
        .load()
        .activate(main_thread(), too_big)
        .expect_err("a block past i32::MAX");
    assert!(refused.plugin.is_some(), "the plugin comes back");
    assert!(
        matches!(&refused.reason, PluginError::Other(why) if why.contains("i32")),
        "{:?}",
        refused.reason
    );
}

/// **A Controller write reaches the plugin at the head of the next block.** The
/// probe's component is separate from its controller, so a write that only
/// reached the controller never changes what it renders.
#[test]
fn a_controller_write_reaches_the_plugin_in_the_next_block() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.25))
        .expect("a declared, writable parameter");
    assert_eq!(
        controller
            .plugin()
            .parameter(main_thread(), id(PARAM_RAMP))
            .map(Normalized::get),
        Some(0.25),
        "the edit controller has it at once"
    );
    assert_eq!(render_f32(&mut processor), 0.25);
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **The block's own automation has the last word over a queued write** that
/// lands on the same frame.
#[test]
fn automation_in_the_block_overrides_a_queued_write() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.25))
        .expect("a declared, writable parameter");
    let mut automation = tutti_plugin_types::ParameterChanges::reserved(1, 4);
    automation.add_change(ParamId::new(PARAM_RAMP), at_frame(0), unit_value(0.75));
    let ctx = ProcessContext::new().params(&automation);
    assert_eq!(
        render(&mut processor, FloatWidth::F32, &ctx).expect("renders"),
        0.75
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A flood of writes to one parameter reaches the plugin as its latest
/// value.** The slot holds the last write, not an older one replayed.
#[test]
fn a_flood_of_writes_reaches_the_plugin_as_the_latest_value() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    for step in 0..600 {
        controller
            .set_parameter(
                main_thread(),
                id(PARAM_RAMP),
                Normalized::clamped(f64::from(step) / 1000.0),
            )
            .expect("a declared, writable parameter");
    }
    let rendered = render_f32(&mut processor);
    assert!(
        (rendered - 0.599).abs() < 1e-6,
        "the last write arrived: {rendered}"
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A write no block took survives the rejoin**, and reaches the plugin in
/// the first block of the next activation: the slots die with their Processor,
/// and the probe's component never heard of the write any other way.
#[test]
fn a_write_survives_a_rejoin() {
    let probe = Probe::behaving();
    let Activation {
        processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.4))
        .expect("a declared, writable parameter");
    // No block has run: both writes are still in their slots.
    let loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates again");
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.4).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// A block's buffers, built once so a gate measures only the Processor's work.
struct Block {
    input: [f32; 64],
    outputs: [[f32; 64]; 3],
    out: ProcessOutput,
}

impl Block {
    fn new() -> Self {
        Self {
            input: [0.0; 64],
            outputs: [[1.0; 64]; 3],
            out: ProcessOutput::default(),
        }
    }

    /// One block through `processor`; builds nothing on the heap.
    fn run(&mut self, processor: &mut ProcessorAny) -> Result<(), PluginError> {
        let Self {
            input,
            outputs,
            out,
        } = self;
        out.clear();
        let inputs = [input.as_slice(), input.as_slice(), input.as_slice()];
        let [a, b, c] = outputs;
        let mut channels = [a.as_mut_slice(), b.as_mut_slice(), c.as_mut_slice()];
        let ctx = ProcessContext::new();
        let mut io = PluginIo {
            buffer: InputOutput::from_slices(
                tutti_plugin_types::Samples::new(inputs[0].len()),
                &inputs,
                &mut channels,
            )
            .expect("equal channels"),
            ctx: &ctx,
            out,
        };
        processor.process(&mut io)
    }
}

/// **An erroring block does not allocate.** The audio thread builds the error
/// for every failed block, so it is a constant.
#[test]
fn an_erroring_block_does_not_allocate() {
    let probe = Probe::misbehaving(PROCESS_FAILS);
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let mut block = Block::new();
    // Warm: the first block sizes anything the plugin sizes lazily.
    let _ = block.run(&mut processor);
    let error = assert_no_alloc(|| block.run(&mut processor));
    assert!(matches!(error, Err(PluginError::Block(_))), "{error:?}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A block that finds the input list held by a plugin thread fails with the
/// cause "event list busy"**, which the node counts in `BlockLosses.failed` and
/// logs; the next block, with the list free, renders.
#[cfg(feature = "conformance")]
#[test]
fn a_held_event_list_fails_the_block_with_its_cause() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let ProcessorAny::F32(inner) = &processor else {
        panic!("activated at 32-bit");
    };
    let list = inner.input_event_list();
    let held = {
        let _plugin_inside_get_event = list.hold_as_plugin();
        render_f32_result(&mut processor)
    };
    assert!(
        matches!(held, Err(PluginError::Block("event list busy"))),
        "{held:?}"
    );
    render_f32(&mut processor);
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A block that drains the ring does not allocate**, with the Controller's
/// writes waiting for it: the drain merges them into scratch reserved at
/// activation.
#[test]
fn draining_the_ring_does_not_allocate() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let mut block = Block::new();
    block.run(&mut processor).expect("warm");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    for step in 0..64 {
        controller
            .set_parameter(
                main_thread(),
                id(PARAM_RAMP),
                Normalized::clamped(f64::from(step) / 100.0),
            )
            .expect("a declared, writable parameter");
    }
    assert_no_alloc(|| block.run(&mut processor)).expect("renders");
    assert_eq!(block.outputs[0][0], 0.63, "the writes were drained");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **Each `restartComponent` flag is the request the core plans from**, and the
/// flags nothing acts on raise none. Raised by the plugin's own call into the
/// host, as a plugin would, and taken as the shell takes them.
#[test]
fn a_restart_flag_is_the_request_the_core_plans_from() {
    use tutti_plugin_types::Request::{
        IoChanged, LatencyChanged, MidiCcAssignmentChanged, NoteExpressionChanged, Reload,
        RescanParams, Restart,
    };
    // `RestartFlags_` (`ivsteditcontroller.h`).
    let table: [(i32, &[Request]); 12] = [
        (1 << 0, &[Reload]),
        (1 << 1, &[IoChanged]),
        (1 << 2, &[RescanParams(RescanScope::Values)]),
        (1 << 3, &[LatencyChanged]),
        (1 << 4, &[RescanParams(RescanScope::Info)]),
        (1 << 5, &[MidiCcAssignmentChanged]),
        (1 << 6, &[NoteExpressionChanged]),
        (1 << 7, &[]),
        (1 << 8, &[Restart]),
        (1 << 9, &[]),
        (1 << 10, &[]),
        (1 << 11, &[RescanParams(RescanScope::Info)]),
    ];
    let probe = Probe::behaving();
    let mut loaded = probe.load();
    for (flag, expected) in table {
        plugin_restart_component(&loaded, flag);
        let mut got = Vec::new();
        loaded.take_requests(main_thread(), &mut got);
        assert_eq!(got, expected, "flag {flag:#x}");
    }
    // Every flag at once is every request once, in the core's order.
    plugin_restart_component(&loaded, 0xFFF);
    plugin_restart_component(&loaded, 0xFFF);
    let mut got = Vec::new();
    loaded.take_requests(main_thread(), &mut got);
    assert_eq!(got.len(), 8, "{got:?}");
    got.clear();
    loaded.take_requests(main_thread(), &mut got);
    assert!(got.is_empty(), "a take consumes the requests");
}

/// **Halves of two activations are `Stuck`, not mixed**: both come back, and
/// each pair still works afterwards.
#[test]
fn halves_of_two_activations_are_stuck() {
    let probe = Probe::behaving();
    let Activation {
        processor: p1,
        controller: c1,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("first");
    let Activation {
        processor: p2,
        controller: c2,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("second");
    let stuck = Vst3Loaded::deactivate(main_thread(), p1, c2).expect_err("a mixed pair");
    assert!(
        matches!(stuck.reason, PluginError::Other(_)),
        "{:?}",
        stuck.reason
    );
    let (p1, c2) = (stuck.processor, stuck.controller);
    Vst3Loaded::deactivate(main_thread(), p2, c1).expect_err("the other mixed pair too");
    // The pairs the caller still holds are as they were: drop them in the
    // order a `Lifecycle` does, the Controller with its Processor.
    drop((p1, c2));
}

/// **A rebuild loads the plugin again from where it came, state and all**
/// (`kReloadComponent`). The controller-only UI value is in the state stream
/// that only `IEditController::getState` carries, so it tells a restored
/// instance from a fresh one.
#[test]
fn a_rebuild_keeps_the_state() {
    let probe = Probe::behaving();
    let mut loaded = probe.load();
    Writes::set_parameter(
        &mut loaded,
        main_thread(),
        id(PARAM_UI_STATE),
        Normalized::of(0.625),
    )
    .expect("a declared, writable parameter");
    let rebuilt = loaded
        .rebuild(main_thread())
        .expect("the probe loads again");
    assert!(rebuilt.restored.is_ok(), "{:?}", rebuilt.restored);
    let rebuilt = rebuilt.plugin;
    assert_eq!(
        Control::parameter(&rebuilt, main_thread(), id(PARAM_UI_STATE)).map(Normalized::get),
        Some(0.625)
    );
    assert!(!rebuilt.is_active());
}

/// **A rebuilt plugin that refuses its own saved state is reported beside the
/// plugin**, not returned as though it were restored: the probe saves its
/// state, then the next instance (`kMisbehaveStateFails`) rejects every
/// restore, so the rebuild is `Ok` with `restored` an error and the controller's
/// UI value at its default.
#[test]
fn a_rebuild_reports_a_plugin_that_refuses_its_saved_state() {
    let probe = Probe::behaving();
    let mut loaded = probe.load();
    Writes::set_parameter(
        &mut loaded,
        main_thread(),
        id(PARAM_UI_STATE),
        Normalized::of(0.625),
    )
    .expect("a declared, writable parameter");
    probe.misbehave(STATE_FAILS);
    let rebuilt = loaded
        .rebuild(main_thread())
        .expect("a refused state is not a refused rebuild");
    assert!(rebuilt.restored.is_err(), "{:?}", rebuilt.restored);
    assert_ne!(
        Control::parameter(&rebuilt.plugin, main_thread(), id(PARAM_UI_STATE)).map(Normalized::get),
        Some(0.625)
    );
}

/// **A write queued to an active plugin is in the state it saves**, before any
/// block has carried it: the write reaches the edit controller when it is made,
/// and the state a save reads is that controller's.
#[test]
fn a_write_is_in_the_state_saved_before_any_block() {
    let probe = Probe::behaving();
    let Activation {
        processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(main_thread(), id(PARAM_UI_STATE), Normalized::of(0.375))
        .expect("a declared, writable parameter");
    let saved = controller
        .plugin_mut()
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("the probe saves");
    let Activation {
        processor: processor2,
        controller: mut fresh,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("a second instance");
    fresh
        .load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project)
        .expect("restores");
    assert_eq!(
        fresh
            .plugin()
            .parameter(main_thread(), id(PARAM_UI_STATE))
            .map(Normalized::get),
        Some(0.375)
    );
    drop((processor, controller, processor2, fresh));
}

/// **A mode is delivered by the activation**, and a plugin that cannot take it
/// is `Refused` with the plugin handed back: `kOffline` reaches the plugin in
/// `setupProcessing` and nowhere else.
#[test]
fn the_render_mode_is_the_activations() {
    let probe = Probe::misbehaving(REFUSES_OFFLINE);
    let loaded = probe.load();
    let Activation {
        processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("realtime is accepted");
    let loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    let offline = prepare().with_mode(RenderMode::Offline);
    let refused = loaded
        .activate(main_thread(), offline)
        .expect_err("offline is refused");
    assert!(refused.plugin.is_some(), "the plugin comes back");
    let Activation {
        processor,
        controller,
        ..
    } = refused
        .plugin
        .expect("the plugin comes back")
        .activate(main_thread(), prepare())
        .expect("and runs at the mode it had");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A rate the plugin refuses leaves it loaded, and the next rate revives
/// it.** (The server bridge's rollback to the previous rate is tested there.)
#[test]
fn a_refused_rate_leaves_the_plugin_loaded() {
    let probe = Probe::misbehaving(REFUSES_HIGH_RATES);
    let Activation {
        processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("48 kHz");
    let loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    let high = prepare().with_rate(SampleRate::SR_96K);
    let refused = loaded
        .activate(main_thread(), high)
        .expect_err("96 kHz is refused");
    let plugin = refused.plugin.expect("the plugin comes back");
    assert!(!plugin.is_active());
    let Activation {
        processor,
        controller,
        ..
    } = plugin
        .activate(main_thread(), prepare())
        .expect("48 kHz again");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **The Processor renders on after the Controller is dropped**, and the
/// plugin is destroyed when the last half goes. Dropped in the order a user
/// who holds the Processor on a realtime thread might.
///
/// The property is the `Arc` the halves share, and a
/// version that destroyed the plugin with the Controller crashes inside the
/// plugin rather than failing an assertion.
#[test]
fn the_processor_renders_on_after_the_controller_is_dropped() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    drop(controller);
    render_f32(&mut processor);
    render_f32(&mut processor);
    drop(processor);
}

/// The probe's parameters read and write through the trait, in both states.
#[test]
fn the_control_surface_is_the_same_loaded_and_active() {
    let probe = Probe::behaving();
    let loaded = probe.load();
    let listed = Control::parameters(&loaded, main_thread());
    assert!(listed.len() >= 5, "{listed:?}");
    assert!(!Control::info(&loaded).name.is_empty());
    let Activation {
        processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates");
    assert_eq!(
        Control::parameters(controller.plugin(), main_thread()).len(),
        listed.len()
    );
    assert_eq!(
        Driven::wiring(controller.plugin(), main_thread())
            .inputs
            .len(),
        2,
        "the probe's [2, 1] input buses"
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// The probe's state at its defaults: the mode is the tagged passthrough, so a
/// block renders `probe_tag(0, 0) == 1.0` from silence.
fn default_state(probe: &Probe) -> Vec<u8> {
    let mut fresh = probe.load();
    Control::save_state(
        &mut fresh,
        main_thread(),
        tutti_plugin_types::StateUse::Project,
    )
    .expect("the probe saves")
}

/// What a block renders from silence in the probe's default mode.
const PASSTHROUGH: f64 = 1.0;

/// **A write on a loaded plugin overrides the one a rejoin carried** for the
/// same parameter: the user's later value is not put back under by the earlier
/// one at the next activation.
#[test]
fn a_write_on_a_loaded_plugin_overrides_a_carried_one() {
    let probe = Probe::behaving();
    let Activation {
        processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    let mut loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    Writes::set_parameter(
        &mut loaded,
        main_thread(),
        id(PARAM_RAMP),
        Normalized::of(0.9),
    )
    .expect("a declared, writable parameter");
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates again");
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.9).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A state load on a loaded plugin makes the carried writes stale**: they
/// were written against a state it replaced.
#[test]
fn a_state_load_on_a_loaded_plugin_drops_the_carried_writes() {
    let probe = Probe::behaving();
    let state = default_state(&probe);
    let Activation {
        processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    let mut loaded = Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
    Writes::load_state(
        &mut loaded,
        main_thread(),
        &state,
        tutti_plugin_types::StateUse::Project,
    )
    .expect("restores");
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates again");
    assert_eq!(render_f32(&mut processor), PASSTHROUGH);
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A state load on the Controller makes the writes queued before it stale**,
/// and a write after it is not.
#[test]
fn a_state_load_makes_the_queued_writes_stale() {
    let probe = Probe::behaving();
    let state = default_state(&probe);
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    controller
        .load_state(main_thread(), &state, tutti_plugin_types::StateUse::Project)
        .expect("restores");
    assert_eq!(
        render_f32(&mut processor),
        PASSTHROUGH,
        "the stale writes did not land"
    );
    // What is written after the load is not stale.
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.6))
        .expect("a declared, writable parameter");
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.6).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A preset the format cannot address voids no write, and keeps what a save
/// adds.** A `Number` id is no VST3 program; the write queued before it still
/// reaches the plugin.
#[test]
fn a_refused_preset_keeps_the_queued_writes() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    assert_eq!(
        Writes::load_preset(&mut controller, main_thread(), &PresetId::Number(3)),
        Err(tutti_plugin_types::PresetError::Unsupported)
    );
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.3).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **The void belongs to `before_restore`, not `after_restore`.** `before_restore`
/// makes a queued write stale; `after_restore` alone does not. Moving the reset
/// behind the load fails here, since the load would run with the old writes live.
#[test]
fn the_reset_is_in_before_restore_not_after() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    Wraps::after_restore(&mut controller, main_thread());
    let rendered = render_f32(&mut processor);
    assert!(
        (rendered - 0.3).abs() < 1e-6,
        "after_restore voids nothing: {rendered}"
    );

    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.6))
        .expect("a declared, writable parameter");
    Wraps::before_restore(&mut controller, main_thread());
    let rendered = render_f32(&mut processor);
    assert!(
        (rendered - 0.3).abs() < 1e-6,
        "before_restore voided the write, so the render keeps 0.3: {rendered}"
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A host write reaches the edit controller and not the Processor again**:
/// `inform_controller` is `setParamNormalized` on the controller alone, so the
/// controller reads the value, and the Processor, which has it through the
/// block's parameter changes, is not handed it a second time over a later one.
#[test]
fn informing_the_controller_sets_it_and_queues_nothing_to_the_processor() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let before = render_f32(&mut processor);
    Wraps::inform_controller(
        &mut controller,
        main_thread(),
        id(PARAM_RAMP),
        Normalized::of(0.4),
    );
    assert_eq!(
        controller.plugin().parameter(main_thread(), id(PARAM_RAMP)),
        Some(Normalized::of(0.4)),
        "the controller follows the host's write"
    );
    assert_eq!(
        render_f32(&mut processor),
        before,
        "the Processor was queued nothing"
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A write made after a flush wins over it**: the Controller's write (a
/// flush is one) is queued to the Processor's slots, and the block's own
/// parameter changes carry a later write of the same parameter. The Processor
/// puts its slots ahead of the block's changes, so the later write is the last
/// word: the render reads it. Reversing the two renders the flushed value.
#[test]
fn a_write_after_a_flush_is_the_blocks_last_word() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    render_f32(&mut processor);
    controller
        .set_parameter(main_thread(), id(PARAM_RAMP), Normalized::of(0.3))
        .expect("a declared, writable parameter");
    let mut later = ParameterChanges::reserved(1, 4);
    assert!(later.add_change(id(PARAM_RAMP), at_frame(0), unit_value(0.6)));
    // The probe renders the parameter's value at the end of the block.
    let rendered = render_last_f32(&mut processor, &ProcessContext::new().params(&later));
    assert!(
        (rendered - 0.6).abs() < 1e-6,
        "the later write is the last word: {rendered}"
    );
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A flush between blocks delivers parameters to a plugin that is
/// processing**, with a `process` call of no samples (the SDK's route for
/// parameters outside a block): the next block renders the flushed value.
#[test]
fn a_flush_between_blocks_reaches_a_processing_plugin() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    render_f32(&mut processor);
    let mut changes = ParameterChanges::reserved(1, 1);
    assert!(changes.add_change(id(PARAM_RAMP), at_frame(0), unit_value(0.4)));
    assert_eq!(
        Processor::flush_parameters(&mut processor, &changes).expect("the plugin takes the flush"),
        tutti_plugin_types::Flushed::Applied
    );
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.4).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A flush while the plugin is not processing waits for the next block, and
/// does not start processing**: the SDK has `process` follow `setProcessing(true)`, which
/// a flush does not toggle, so the writes are staged for the next block's input
/// changes and that block renders them.
#[test]
fn a_flush_while_the_plugin_is_not_processing_is_staged_for_the_next_block_and_starts_nothing() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(
            main_thread(),
            id(PARAM_MODE),
            Normalized::clamped(MODE_PARAM_RAMP),
        )
        .expect("a declared, writable parameter");
    render_f32(&mut processor);
    Processor::stop(&mut processor);
    let mut changes = ParameterChanges::reserved(1, 1);
    assert!(changes.add_change(id(PARAM_RAMP), at_frame(0), unit_value(0.4)));
    assert_eq!(
        Processor::flush_parameters(&mut processor, &changes).expect("staged"),
        tutti_plugin_types::Flushed::Applied
    );
    let ProcessorAny::F32(inner) = &processor else {
        panic!("activated at f32");
    };
    assert!(!inner.is_processing(), "the flush did not start processing");
    let rendered = render_f32(&mut processor);
    assert!((rendered - 0.4).abs() < 1e-6, "{rendered}");
    Vst3Loaded::deactivate(main_thread(), processor, controller).expect("a pair");
}

/// **A Processor that outlives its Controller does not destroy the plugin
/// when it drops**: it hands it to a retirement queue that a control-side call
/// empties. The Processor is dropped on another thread, as a realtime thread
/// would drop it; the plugin is still there to be reaped on this one.
#[test]
fn a_processor_dropped_last_leaves_the_teardown_to_the_control_side() {
    let probe = Probe::behaving();
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    render_f32(&mut processor);
    drop(controller);
    std::thread::spawn(move || drop(processor))
        .join()
        .expect("the drop does not panic");
    assert_eq!(
        Vst3Loaded::reap_retired(),
        1,
        "the plugin was waiting to be destroyed"
    );
    assert_eq!(Vst3Loaded::reap_retired(), 0);
}

/// **A full retirement queue leaks the plugin and counts it, never destroying
/// it on the dropping thread**: 65 Processors outlive their Controllers and
/// drop on another thread with nothing reaped meanwhile; the queue holds 64,
/// the 65th is leaked and counted, and the 64 are still there to reap.
#[test]
fn a_retirement_past_the_queue_is_leaked_and_counted() {
    const PAIRS: usize = 65;
    let probe = Probe::behaving();
    let mut processors = Vec::with_capacity(PAIRS);
    for _ in 0..PAIRS {
        let Activation {
            mut processor,
            controller,
            ..
        } = probe
            .load()
            .activate(main_thread(), prepare())
            .expect("activates");
        render_f32(&mut processor);
        drop(controller);
        processors.push(processor);
    }
    let leaked = Vst3Loaded::leaked_retirements();
    std::thread::spawn(move || drop(processors))
        .join()
        .expect("the drops do not panic");
    assert_eq!(Vst3Loaded::leaked_retirements(), leaked + 1, "one leaked");
    assert_eq!(Vst3Loaded::reap_retired(), PAIRS - 1, "the queue's 64");
}

/// **A host gesture value the controller refuses is counted on the plugin's
/// refused edits**: the gesture list queues a value whatever its id, so the
/// write at the flush is the first place its refusal is known
/// (`setParamNormalized` answers `kResultFalse` for a parameter the controller
/// does not list). A value it takes counts nothing.
#[test]
fn a_host_gesture_value_the_controller_refuses_is_counted() {
    let probe = Probe::behaving();
    let mut plugin = probe.load();
    let refused = Control::refused_edits(&plugin);
    let change = |raw: u32| ParamEdit::Change {
        id: id(raw),
        value: Normalized::of(0.5),
        record: true,
    };

    Driven::apply_host_edit(&mut plugin, main_thread(), change(PARAM_RAMP));
    assert_eq!(
        refused.get(),
        0,
        "a value the controller takes is not counted"
    );

    Driven::apply_host_edit(&mut plugin, main_thread(), change(9_999));
    assert_eq!(
        refused.get(),
        1,
        "a value for an id the controller does not list is counted once"
    );
}
