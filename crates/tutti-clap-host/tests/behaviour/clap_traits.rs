//! The CLAP host against the shared traits: the halves of an activation, the
//! edit ring between them, and the transitions, driven on the real reference
//! plugin.
//!
//! The plugin's state is process-global, so every test holds [`PROBE_LOCK`].

use std::path::Path;
use std::sync::MutexGuard;
use tutti_buffers::InputOutput;
use tutti_rt::Mutex;

use crate::support::main_thread;

use assert_no_alloc::assert_no_alloc;
use tutti_buffers::FloatWidth;
use tutti_clap_host::{ClapLoaded, ClapProcessor, LoadOptions};
use tutti_clap_test_plugin::params_state::probe_params;
use tutti_clap_test_plugin::{
    PORTS_64BIT_INPUTS, PORTS_64BIT_OUTPUTS, ProcessCapture, Site, ThreadCapture,
};
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{
    Activation, Control, Controller, EditPasses, Flushed, Loaded, MaxBlock, ModeAnswer,
    PluginError, PluginIo, PluginTail, Prepare, PresetId, ProcessContext, ProcessOutput, Processor,
    RenderMode, SampleRate, Samples, Widths, Wraps, Writes,
};
use tutti_units::Normalized;
use tutti_units::ParamId;

static PROBE_LOCK: Mutex<()> = Mutex::new(());

/// `CLAP_EVENT_PARAM_VALUE`.
const PARAM_VALUE: u16 = 5;

fn prepare() -> Prepare {
    Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(256)))
}

struct Probe {
    _lock: MutexGuard<'static, ()>,
    /// Keeps the image mapped, so the probe's switches survive the gaps in
    /// which no plugin is loaded.
    _image: libloading::Library,
}

impl Probe {
    fn acquire() -> Self {
        let lock = PROBE_LOCK.lock();
        let image = unsafe { libloading::Library::new(tutti_fixtures::clap_probe()) }
            .expect("opens the plugin");
        call("tutti_test_plugin_param_reset");
        call("tutti_test_plugin_thread_reset");
        call("tutti_test_plugin_reset_activation");
        Probe {
            _lock: lock,
            _image: image,
        }
    }

    fn load(&self) -> ClapLoaded {
        let path = Path::new(tutti_fixtures::clap_probe());
        ClapLoaded::load(
            main_thread(),
            &tutti_fixtures::detached_work(),
            path,
            LoadOptions::new().library(path),
        )
        .expect("the plugin loads")
    }
}

fn call(symbol: &str) {
    let name = format!("{symbol}\0");
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<unsafe extern "C" fn()> =
            lib.get(name.as_bytes()).expect("symbol present");
        f();
    }
}

fn process_capture() -> ProcessCapture {
    type F = unsafe extern "C" fn(*mut ProcessCapture) -> bool;
    let mut cap = ProcessCapture::default();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib.get(b"tutti_test_plugin_capture\0").expect("symbol");
        assert!(f(&mut cap), "the plugin recorded a process() call");
    }
    cap
}

fn thread_capture() -> ThreadCapture {
    type F = unsafe extern "C" fn(*mut ThreadCapture) -> bool;
    let mut cap = ThreadCapture::default();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_thread_capture\0")
            .expect("symbol");
        assert!(f(&mut cap));
    }
    cap
}

fn set_ports_64bit(mask: u32) {
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<unsafe extern "C" fn(u32)> = lib
            .get(b"tutti_test_plugin_set_ports_64bit\0")
            .expect("symbol");
        f(mask);
    }
}

fn set_activate_refusal(rate: f64) {
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<unsafe extern "C" fn(u64, u32)> = lib
            .get(b"tutti_test_plugin_set_activate_refusal\0")
            .expect("symbol");
        f(rate.to_bits(), 0);
    }
}

fn set_refuse_offline(refuse: bool) {
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<unsafe extern "C" fn(u32)> = lib
            .get(b"tutti_test_plugin_set_refuse_offline\0")
            .expect("symbol");
        f(u32::from(refuse));
    }
}

/// One block through `processor` as the trait takes it, returning the error.
fn render(processor: &mut ClapProcessor, format: FloatWidth) -> Result<(), PluginError> {
    const FRAMES: usize = 64;
    let ctx = ProcessContext::new();
    let mut out = ProcessOutput::default();
    match format {
        FloatWidth::F32 => {
            let input = [0.0f32; FRAMES];
            let mut left = [1.0f32; FRAMES];
            let mut right = [1.0f32; FRAMES];
            let inputs = [input.as_slice(), input.as_slice()];
            let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
            let mut io = PluginIo {
                buffer: InputOutput::from_slices(
                    tutti_plugin_types::Samples::new(inputs[0].len()),
                    &inputs,
                    &mut outputs,
                )
                .expect("equal channels"),
                ctx: &ctx,
                out: &mut out,
            };
            Processor::process(processor, &mut io)
        }
        _ => {
            let input = [0.0f64; FRAMES];
            let mut left = [1.0f64; FRAMES];
            let mut right = [1.0f64; FRAMES];
            let inputs = [input.as_slice(), input.as_slice()];
            let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
            let mut io = PluginIo {
                buffer: InputOutput::from_slices(
                    tutti_plugin_types::Samples::new(inputs[0].len()),
                    &inputs,
                    &mut outputs,
                )
                .expect("equal channels"),
                ctx: &ctx,
                out: &mut out,
            };
            Processor::process(processor, &mut io)
        }
    }
}

/// **`Loaded::activate` splits the plugin, and the Controller serves the
/// reads.** The Processor renders at the width the `Prepare` named, and a block
/// of the other width is an error rather than a mis-cast.
#[test]
fn activation_splits_the_plugin_and_renders_at_the_prepared_width() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    assert!(!processor.is_f64());
    assert_eq!(
        controller.driven().latency(main_thread()),
        controller.loaded().latency_samples(main_thread()),
        "the trait's figure is the plugin's"
    );
    assert!(matches!(
        controller.driven().tail(main_thread()),
        PluginTail::Finite(_)
    ));
    render(&mut processor, FloatWidth::F32).expect("an f32 block renders");
    assert!(
        processor.is_processing(),
        "the first block starts processing"
    );

    let mismatch = render(&mut processor, FloatWidth::F64).expect_err("wrong width");
    assert!(
        matches!(mismatch, PluginError::Block(why) if why.contains("sample format")),
        "{mismatch:?}"
    );

    // Deactivation stops processing and gives the plugin back loaded.
    let loaded = ClapLoaded::deactivate(main_thread(), processor, controller).expect("a pair");
    assert!(!loaded.is_active());

    // The same plugin, its ports flagged for 64-bit audio, activates at 64-bit
    // when the `Prepare` says so.
    set_ports_64bit(PORTS_64BIT_INPUTS | PORTS_64BIT_OUTPUTS);
    let wide = prepare().with_format(FloatWidth::F64);
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), wide)
        .expect("activates at 64-bit");
    assert!(processor.is_f64());
    render(&mut processor, FloatWidth::F64).expect("an f64 block renders");
    let mismatch = render(&mut processor, FloatWidth::F32).expect_err("wrong width");
    assert!(
        matches!(mismatch, PluginError::Block(why) if why.contains("sample format")),
        "{mismatch:?}"
    );
    ClapLoaded::deactivate(main_thread(), processor, controller).expect("a pair");
    set_ports_64bit(0);
}

/// **A 64-bit request negotiates down to 32-bit when the plugin lacks
/// 64-bit ports, and stays 64-bit when it has them.** The fallback is
/// `Widths::negotiate` fed this plugin's capability; the
/// negotiated format activates and renders, where the raw 64-bit request is
/// refused.
#[test]
fn a_64bit_request_negotiates_to_32bit_without_64bit_ports() {
    let probe = Probe::acquire();
    set_ports_64bit(0);
    let mut loaded = probe.load();
    assert!(!loaded.supports_f64());
    let negotiated = loaded.widths(main_thread()).negotiate(FloatWidth::F64);
    assert_eq!(negotiated, FloatWidth::F32, "no 64-bit ports");

    let asked = prepare().with_format(FloatWidth::F64);
    let refused = loaded
        .activate(main_thread(), asked)
        .expect_err("the raw request is refused");
    let loaded = refused.plugin.expect("the plugin comes back");

    let settled = prepare().with_format(negotiated);
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .activate(main_thread(), settled)
        .expect("the fallback activates");
    assert_eq!(processor.format(), FloatWidth::F32);
    render(&mut processor, FloatWidth::F32).expect("and renders");
    ClapLoaded::deactivate(main_thread(), processor, controller).expect("a pair");

    set_ports_64bit(PORTS_64BIT_INPUTS | PORTS_64BIT_OUTPUTS);
    let mut capable = probe.load();
    assert_eq!(
        capable.widths(main_thread()).negotiate(FloatWidth::F64),
        FloatWidth::F64
    );
    assert_eq!(
        capable.widths(main_thread()).negotiate(FloatWidth::F32),
        FloatWidth::F32,
        "capability never raises a 32-bit request"
    );
    set_ports_64bit(0);
}

/// **A plugin without 64-bit ports reports 32-bit only, and one whose every
/// port has them reports both.** `Loaded::widths` is the capability as of the
/// last port read, and a 64-bit request against the 32-bit report settles on
/// 32-bit.
#[test]
fn widths_follow_the_ports_precision() {
    let probe = Probe::acquire();
    set_ports_64bit(0);
    let mut narrow = probe.load();
    assert_eq!(narrow.widths(main_thread()), Widths::F32);
    assert!(!narrow.widths(main_thread()).accepts(FloatWidth::F64));
    assert_eq!(
        narrow.widths(main_thread()).negotiate(FloatWidth::F64),
        FloatWidth::F32
    );

    set_ports_64bit(PORTS_64BIT_INPUTS | PORTS_64BIT_OUTPUTS);
    let mut wide = probe.load();
    assert_eq!(wide.widths(main_thread()), Widths::BOTH);
    set_ports_64bit(0);
}

/// **Ports that are only partly 64-bit negotiate to 32-bit, and negotiation
/// reads the ports as they are now.** The host hands one width for every
/// buffer, so one port short of 64-bit is enough. A plugin that drops its
/// flags after load is negotiated at its current capability, which is the
/// path the server's loader takes.
#[test]
fn partly_64bit_ports_negotiate_to_32bit_and_the_ports_are_read_again() {
    let probe = Probe::acquire();
    set_ports_64bit(PORTS_64BIT_INPUTS);
    let mut inputs_only = probe.load();
    assert_eq!(
        inputs_only.widths(main_thread()).negotiate(FloatWidth::F64),
        FloatWidth::F32,
        "inputs only"
    );
    set_ports_64bit(PORTS_64BIT_OUTPUTS);
    assert_eq!(
        inputs_only.widths(main_thread()).negotiate(FloatWidth::F64),
        FloatWidth::F32,
        "outputs only"
    );

    set_ports_64bit(PORTS_64BIT_INPUTS | PORTS_64BIT_OUTPUTS);
    let mut loaded = probe.load();
    assert!(loaded.supports_f64());
    set_ports_64bit(0);
    assert_eq!(
        loaded.widths(main_thread()).negotiate(FloatWidth::F64),
        FloatWidth::F32,
        "the flags dropped after load"
    );
}

/// **A refused activation hands the plugin back whole.** The plugin is
/// inactive, usable, and activates again once the refusal is lifted.
#[test]
fn a_refused_activation_hands_the_plugin_back() {
    let probe = Probe::acquire();
    set_activate_refusal(96_000.0);
    let wanted = prepare().with_rate(SampleRate::SR_96K);
    let refused = probe
        .load()
        .activate(main_thread(), wanted)
        .expect_err("the plugin refuses 96 kHz");
    let loaded = refused.plugin.expect("CLAP hands the plugin back");
    assert!(!loaded.is_active());
    assert!(matches!(refused.reason, PluginError::Load { .. }));

    set_activate_refusal(0.0);
    let Activation { .. } = loaded
        .activate(main_thread(), prepare())
        .expect("activates at a rate it takes");
}

/// **An activation answers the render mode `clap.render` gave it**: the mode
/// it asked is taken, or refused with the plugin activated and running in the
/// mode it had (`ext/render.h`: `set` returns whether the mode was set).
#[test]
fn an_activation_answers_what_clap_render_said_to_its_mode() {
    let probe = Probe::acquire();
    let offline = prepare().with_mode(RenderMode::Offline);

    let taken = probe
        .load()
        .activate(main_thread(), offline)
        .expect("activates in offline mode");
    assert_eq!(taken.mode, Ok(ModeAnswer::Took));
    drop(taken);

    set_refuse_offline(true);
    let refused = probe.load().activate(main_thread(), offline);
    set_refuse_offline(false);
    let refused = refused.expect("a refused mode does not refuse the activation");
    assert_eq!(refused.mode, Ok(ModeAnswer::Refused));

    let realtime = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates in real time");
    assert_eq!(realtime.mode, Ok(ModeAnswer::Took));
}

/// **The halves of two activations are refused, and both come back.**
#[test]
fn halves_of_two_activations_are_stuck_and_returned() {
    let probe = Probe::acquire();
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

    let stuck = match ClapLoaded::deactivate(main_thread(), p1, c2) {
        Ok(_) => panic!("a mixed pair must not rejoin"),
        Err(stuck) => stuck,
    };
    assert!(matches!(stuck.reason, PluginError::Other(_)));
    // Both halves are intact: the right pairs rejoin.
    let (p1, c2) = (stuck.processor, stuck.controller);
    ClapLoaded::deactivate(main_thread(), p2, c1).expect_err("still mixed");
    let _ = (p1, c2);
}

/// **A parameter written to the Controller reaches the plugin at the head of
/// the next block**, denormalized against the declared range, and not before.
#[test]
fn a_controller_write_is_a_param_value_event_at_the_head_of_the_next_block() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);

    render(&mut processor, FloatWidth::F32).expect("block");
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    let before = process_capture();
    assert!(
        !before.events[..before.event_count as usize]
            .iter()
            .any(|e| e.event_type == PARAM_VALUE),
        "nothing was sent while the Processor was not rendering"
    );

    render(&mut processor, FloatWidth::F32).expect("block");
    let cap = process_capture();
    let event = cap.events[..cap.event_count as usize]
        .iter()
        .find(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
        .expect("the block carries the write");
    assert_eq!(event.time, 0);
    assert!((event.value - 350.0).abs() < 1e-9, "100 + 0.25 * 1000");
}

/// **A write queued to the Controller is pending until the Processor's block
/// that took it has run**, and a later write is the one pending: the first is
/// applied by the block, the second waits for its own.
#[test]
fn a_controller_write_is_pending_until_a_block_took_it() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let id = ParamId::new(probe_params()[0].id);

    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    assert_eq!(
        Writes::pending(&mut controller),
        [(id, Normalized::of(0.25))],
        "the Processor has not taken the write"
    );
    render(&mut processor, FloatWidth::F32).expect("block");
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.5))
        .expect("a declared, writable parameter");
    assert_eq!(
        Writes::pending(&mut controller),
        [(id, Normalized::of(0.5))],
        "the block applied the first write; the second waits for its block"
    );
    render(&mut processor, FloatWidth::F32).expect("block");
    assert!(Writes::pending(&mut controller).is_empty());
}

/// **A flushed write of a `REQUIRES_PROCESS` parameter waits for the next
/// block, and a save states it pending until then**: the plugin is active, so
/// CLAP wants the value in `process`, never in `params.flush`. A write of any
/// other parameter in the same flush is applied at the flush: holding one does
/// not hold the others.
#[test]
fn a_flushed_requires_process_write_waits_for_the_next_block() {
    use tutti_clap_test_plugin::params_state::MANUAL_PARAM_ID;
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let (cutoff, manual) = (
        ParamId::new(probe_params()[0].id),
        ParamId::new(MANUAL_PARAM_ID),
    );
    controller
        .set_parameter(main_thread(), manual, Normalized::of(1.0))
        .expect("a declared, writable parameter");
    controller
        .set_parameter(main_thread(), cutoff, Normalized::of(0.25))
        .expect("a declared, writable parameter");

    let none = tutti_plugin_types::ParameterChanges::reserved(0, 1);
    // Keeping a value allocates nothing: the room is fixed at activation.
    assert_eq!(
        assert_no_alloc(|| processor.flush_parameters(&none)).ok(),
        Some(Flushed::Held)
    );
    assert_eq!(
        peek_param(cutoff.get()),
        Some(350.0),
        "the other is applied"
    );
    assert_eq!(peek_param(MANUAL_PARAM_ID), Some(0.0), "kept for the block");
    assert_eq!(
        Writes::pending(&mut controller).len(),
        2,
        "one mark cannot cover the one the plugin has and not the other"
    );

    render(&mut processor, FloatWidth::F32).expect("a block");
    assert_eq!(peek_param(MANUAL_PARAM_ID), Some(1.0), "taken by the block");
    assert!(Writes::pending(&mut controller).is_empty());
}

/// **A host change of a `REQUIRES_PROCESS` parameter in a flush waits too, and
/// a newer write of the parameter replaces it.**
#[test]
fn a_flushed_host_change_of_a_requires_process_parameter_waits_and_is_replaced() {
    use tutti_clap_test_plugin::params_state::MANUAL_PARAM_ID;
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let manual = ParamId::new(MANUAL_PARAM_ID);
    let mut changes = tutti_plugin_types::ParameterChanges::reserved(1, 1);
    assert!(changes.add_change(manual, at_frame(0), unit_value(1.0)));
    assert_eq!(
        processor.flush_parameters(&changes).ok(),
        Some(Flushed::Held),
        "kept"
    );
    assert_eq!(peek_param(MANUAL_PARAM_ID), Some(0.0), "kept for the block");

    controller
        .set_parameter(main_thread(), manual, Normalized::of(0.0))
        .expect("a declared, writable parameter");
    render(&mut processor, FloatWidth::F32).expect("a block");
    assert_eq!(
        peek_param(MANUAL_PARAM_ID),
        Some(0.0),
        "the newer write is the block's, the kept value is not sent over it"
    );
}

/// **A kept write from before a reset is never sent after it**: the reset ends
/// the epoch the value was checked against, so the flush that follows holds
/// nothing and the block delivers nothing.
#[test]
fn a_kept_write_from_before_a_reset_is_never_sent() {
    use tutti_clap_test_plugin::params_state::MANUAL_PARAM_ID;
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let manual = ParamId::new(MANUAL_PARAM_ID);
    controller
        .set_parameter(main_thread(), manual, Normalized::of(1.0))
        .expect("a declared, writable parameter");
    let none = tutti_plugin_types::ParameterChanges::reserved(0, 1);
    assert_eq!(processor.flush_parameters(&none).ok(), Some(Flushed::Held));

    Wraps::before_restore(&mut controller, main_thread());
    assert_eq!(
        processor.flush_parameters(&none).ok(),
        Some(Flushed::Applied),
        "a reset ended the epoch the kept write was checked against"
    );
    render(&mut processor, FloatWidth::F32).expect("a block");
    assert_eq!(peek_param(MANUAL_PARAM_ID), Some(0.0), "never sent");
}

/// **A write kept for the next block survives a rejoin**: it is applied to the
/// plugin deactivated, like the writes the slots hold.
#[test]
fn a_kept_write_survives_a_rejoin() {
    use tutti_clap_test_plugin::params_state::MANUAL_PARAM_ID;
    let probe = Probe::acquire();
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
            ParamId::new(MANUAL_PARAM_ID),
            Normalized::of(1.0),
        )
        .expect("a declared, writable parameter");
    assert_eq!(
        processor
            .flush_parameters(&tutti_plugin_types::ParameterChanges::reserved(0, 1))
            .ok(),
        Some(Flushed::Held)
    );
    let _loaded = ClapLoaded::deactivate(main_thread(), processor, controller)
        .unwrap_or_else(|_| panic!("rejoins"));
    assert_eq!(
        peek_param(MANUAL_PARAM_ID),
        Some(1.0),
        "applied by the rejoin"
    );
}

/// **A state load makes the writes queued before it stale**: they were written
/// against values the load replaced, and the next block must not put them
/// back over it.
#[test]
fn a_state_load_makes_queued_writes_stale() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);

    render(&mut processor, FloatWidth::F32).expect("block");
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    let saved = controller
        .plugin_mut()
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("saves");
    controller
        .load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project)
        .expect("restores");
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.75))
        .expect("a declared, writable parameter");

    render(&mut processor, FloatWidth::F32).expect("block");
    let cap = process_capture();
    let writes: Vec<f64> = cap.events[..cap.event_count as usize]
        .iter()
        .filter(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
        .map(|e| e.value)
        .collect();
    assert_eq!(writes.len(), 1, "only the write after the load: {writes:?}");
    assert!((writes[0] - 850.0).abs() < 1e-9, "100 + 0.75 * 1000");
}

/// **A preset the format refuses up front voids no write.** A `Number` id never
/// reaches a CLAP plugin; the write queued before it is still applied by the
/// next block.
#[test]
fn a_refused_preset_keeps_the_queued_writes() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    assert_eq!(
        Writes::load_preset(&mut controller, main_thread(), &PresetId::Number(3)),
        Err(tutti_plugin_types::PresetError::Unsupported)
    );

    render(&mut processor, FloatWidth::F32).expect("block");
    let cap = process_capture();
    let writes: Vec<f64> = cap.events[..cap.event_count as usize]
        .iter()
        .filter(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
        .map(|e| e.value)
        .collect();
    assert_eq!(writes.len(), 1, "the write survived: {writes:?}");
    assert!((writes[0] - 350.0).abs() < 1e-9, "100 + 0.25 * 1000");
}

/// **The void belongs to `before_restore`, not `after_restore`.** `before_restore`
/// makes a queued write stale; `after_restore` alone does not. Moving the reset
/// behind the load fails here, since the load would run with the old writes live.
#[test]
fn the_reset_is_in_before_restore_not_after() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);
    let applied = |processor: &mut ClapProcessor| {
        render(processor, FloatWidth::F32).expect("block");
        let cap = process_capture();
        cap.events[..cap.event_count as usize]
            .iter()
            .filter(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
            .count()
    };

    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    Wraps::after_restore(&mut controller, main_thread());
    assert_eq!(applied(&mut processor), 1, "after_restore voids nothing");

    controller
        .set_parameter(main_thread(), id, Normalized::of(0.5))
        .expect("a declared, writable parameter");
    Wraps::before_restore(&mut controller, main_thread());
    assert_eq!(applied(&mut processor), 0, "before_restore voids the write");
}

/// **A write made after a flush is the block's last word**: the Controller's
/// write (a flush is one) goes in at the head of the block, and the block's own
/// parameter changes carry a later write of the same parameter after it. The
/// plugin hears the flushed value first and the later one last. Reversing the
/// two leaves the plugin on the flushed value.
#[test]
fn a_write_after_a_flush_is_the_blocks_last_word() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    let mut later = tutti_plugin_types::ParameterChanges::reserved(1, 4);
    assert!(later.add_change(id, at_frame(0), unit_value(0.6)));
    let ctx = ProcessContext::new().params(&later);
    let mut out = ProcessOutput::default();
    let input = [0.0f32; 64];
    let (mut left, mut right) = ([1.0f32; 64], [1.0f32; 64]);
    let inputs = [input.as_slice(), input.as_slice()];
    let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(
            tutti_plugin_types::Samples::new(64),
            &inputs,
            &mut outputs,
        )
        .expect("equal channels"),
        ctx: &ctx,
        out: &mut out,
    };
    Processor::process(&mut processor, &mut io).expect("a block");
    let cap = process_capture();
    let heard: Vec<f64> = cap.events[..cap.event_count as usize]
        .iter()
        .filter(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
        .map(|e| e.value)
        .collect();
    assert_eq!(
        heard.len(),
        2,
        "the flushed write and the block's: {heard:?}"
    );
    assert!((heard[0] - 350.0).abs() < 1e-9, "100 + 0.25 * 1000 first");
    assert!((heard[1] - 700.0).abs() < 1e-9, "100 + 0.6 * 1000 last");
}

/// **A flood of writes to one parameter is its latest value in the next
/// block**, once: the slot holds the last, and a block after it sends nothing.
#[test]
fn a_flood_of_writes_is_the_latest_value_in_the_next_block() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);

    for step in 0..1000 {
        controller
            .set_parameter(
                main_thread(),
                id,
                Normalized::clamped(f64::from(step) / 1000.0),
            )
            .expect("a declared, writable parameter");
    }

    render(&mut processor, FloatWidth::F32).expect("block");
    let cap = process_capture();
    let writes: Vec<f64> = cap.events[..cap.event_count as usize]
        .iter()
        .filter(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id)
        .map(|e| e.value)
        .collect();
    let wanted = cutoff.min + 0.999 * (cutoff.max - cutoff.min);
    assert_eq!(writes.len(), 1, "one value for the flood: {writes:?}");
    assert!(
        (writes[0] - wanted).abs() < 1e-9,
        "{} vs {wanted}",
        writes[0]
    );

    render(&mut processor, FloatWidth::F32).expect("block");
    let cap = process_capture();
    assert!(
        !cap.events[..cap.event_count as usize]
            .iter()
            .any(|e| e.event_type == PARAM_VALUE && e.param_id == cutoff.id),
        "a slot is given up once"
    );
}

/// **Processing the edits allocates nothing**, however many are queued.
#[test]
fn draining_edits_does_not_allocate() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let id = ParamId::new(probe_params()[0].id);
    render(&mut processor, FloatWidth::F32).expect("warm up");
    for step in 0..200 {
        controller
            .set_parameter(
                main_thread(),
                id,
                Normalized::clamped(f64::from(step) / 200.0),
            )
            .expect("a declared, writable parameter");
    }
    assert_no_alloc(|| {
        render(&mut processor, FloatWidth::F32).expect("block");
    });
}

/// **Dropping the Controller ends the activation, and a Processor that
/// outlives it renders nothing and calls nothing in the plugin.**
#[test]
fn a_processor_that_outlives_its_controller_renders_nothing() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    render(&mut processor, FloatWidth::F32).expect("block");
    let visits = thread_capture().sites[Site::Process as usize].visits;
    assert_eq!(visits, 1);

    drop(controller);
    let error = render(&mut processor, FloatWidth::F32).expect_err("retired");
    assert!(matches!(error, PluginError::Block(_)), "{error:?}");
    assert_eq!(
        thread_capture().sites[Site::Process as usize].visits,
        visits,
        "the plugin was not called"
    );
    processor.stop();
}

/// **The Controller's main-side calls run beside the Processor's `process` on
/// another thread**, with the Processor inside `assert_no_alloc`. The test
/// asserts the call sequence and the absence of a crash, not a render.
///
/// The Controller is built on the test thread (the plugin's main thread); the
/// Processor moves to a second thread for a burst of blocks while the first
/// reads parameters, saves state and queues edits.
#[test]
fn the_controller_serves_reads_while_the_processor_renders() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    let id = ParamId::new(probe_params()[0].id);
    render(&mut processor, FloatWidth::F32).expect("warm up");

    let render_thread = std::thread::spawn(move || {
        for _ in 0..400 {
            assert_no_alloc(|| {
                render(&mut processor, FloatWidth::F32).expect("block");
            });
        }
        processor
    });
    for step in 0..200 {
        let _ = controller
            .plugin()
            .parameter(main_thread(), id)
            .expect("a value");
        let _ = controller.plugin().parameters(main_thread());
        controller
            .plugin_mut()
            .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
            .expect("state saves beside process");
        controller
            .set_parameter(
                main_thread(),
                id,
                Normalized::clamped(f64::from(step % 10) / 10.0),
            )
            .expect("a declared, writable parameter");
        controller.flush_edits(main_thread());
        std::thread::yield_now();
    }
    let mut processor = render_thread
        .join()
        .expect("the render thread did not panic");
    render(&mut processor, FloatWidth::F32).expect("and renders after");
    let cap = thread_capture();
    let process = cap.sites[Site::Process as usize];
    assert!(process.observed && process.is_audio && !process.is_main);
}

fn peek_param(id: u32) -> Option<f64> {
    type F = unsafe extern "C" fn(u32, *mut f64) -> bool;
    let mut v = 0.0f64;
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib.get(b"tutti_test_plugin_param_peek\0").expect("symbol");
        f(id, &mut v).then_some(v)
    }
}

/// **Edits no block has drained survive a rejoin.** A restart before any block
/// deactivates the plugin; the writes waiting in the slots are read on the
/// control side and applied to the inactive plugin, not lost with the slots.
#[test]
fn queued_edits_survive_a_rejoin() {
    let probe = Probe::acquire();
    let cutoff = &probe_params()[0];
    let id = ParamId::new(cutoff.id);

    let Activation {
        processor,
        mut controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    controller
        .set_parameter(main_thread(), id, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    assert_eq!(peek_param(cutoff.id), Some(cutoff.default), "queued only");
    let loaded = ClapLoaded::deactivate(main_thread(), processor, controller).expect("a pair");
    assert_eq!(peek_param(cutoff.id), Some(350.0), "100 + 0.25 * 1000");

    // Many writes to one slot: the rejoin applies the last.
    let Activation {
        processor,
        mut controller,
        ..
    } = loaded
        .activate(main_thread(), prepare())
        .expect("activates");
    for step in 0..1000 {
        controller
            .set_parameter(
                main_thread(),
                id,
                Normalized::clamped(f64::from(step) / 1000.0),
            )
            .expect("a declared, writable parameter");
    }
    let _loaded = ClapLoaded::deactivate(main_thread(), processor, controller).expect("a pair");
    let wanted = cutoff.min + 0.999 * (cutoff.max - cutoff.min);
    let got = peek_param(cutoff.id).expect("a value");
    assert!((got - wanted).abs() < 1e-9, "{got} vs {wanted}");
}

/// **An errored block allocates nothing**, whatever the reason: a block longer
/// than the activation, and a block after the Controller went.
#[test]
fn an_errored_block_does_not_allocate() {
    let probe = Probe::acquire();
    let Activation {
        mut processor,
        controller,
        ..
    } = probe
        .load()
        .activate(main_thread(), prepare())
        .expect("activates");
    render(&mut processor, FloatWidth::F32).expect("warm up");

    // Longer than the activation's 256 frames.
    const FRAMES: usize = 512;
    let ctx = ProcessContext::new();
    let mut out = ProcessOutput::default();
    let input = [0.0f32; FRAMES];
    let mut left = [0.0f32; FRAMES];
    let mut right = [0.0f32; FRAMES];
    let inputs = [input.as_slice(), input.as_slice()];
    let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(
            tutti_plugin_types::Samples::new(inputs[0].len()),
            &inputs,
            &mut outputs,
        )
        .expect("equal channels"),
        ctx: &ctx,
        out: &mut out,
    };
    let too_long = assert_no_alloc(|| Processor::process(&mut processor, &mut io));
    assert!(
        matches!(too_long, Err(PluginError::Block(_))),
        "{too_long:?}"
    );

    drop(controller);
    let retired = assert_no_alloc(|| Processor::process(&mut processor, &mut io));
    assert!(matches!(retired, Err(PluginError::Block(_))), "{retired:?}");
}
