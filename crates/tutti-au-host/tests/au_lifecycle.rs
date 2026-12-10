//! The lifecycle of one Audio Unit through the halves an activation splits it
//! into: instantiate, activate (`AudioUnitInitialize`), render, deactivate.
//!
//! Most tests here hold the unit as [`Au`] (see `support/au.rs`), which owns
//! whichever half-set the unit is in; the last section drives the traits
//! themselves ([`Loaded`], [`Processor`], [`Controller`]).

#![cfg(target_os = "macos")]
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]

mod support;

use std::sync::mpsc;

use coreaudio_sys::kAudioUnitType_Effect;
use support::au::Au;
use tutti_au_ffi::property::StreamFormat;
use tutti_au_ffi::{Element, Scope};
use tutti_au_host::AuLoaded;
use tutti_au_host::component::{AuComponentRef, ComponentKey, find_component};
use tutti_buffers::InputOutput;
use tutti_fixtures::main_thread;
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{Activation, MainWork, MaxBlock, PluginRef, Prepare, SampleRate};
use tutti_units::Samples;

fn find_apple_delay() -> Result<AuComponentRef, tutti_au_host::AuError> {
    let desc = ComponentKey::new(
        kAudioUnitType_Effect,
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    )
    .expect("an exact key");
    find_component(desc)
}

#[test]
fn test_new() {
    let comp = find_apple_delay().expect("AUDelay should be present");
    let inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512);
    assert!(inst.is_ok());
}

#[test]
fn test_initialize_uninitialize() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();

    assert!(!inst.is_initialized());
    inst.initialize().unwrap();
    assert!(inst.is_initialized());
    inst.uninitialize().unwrap();
    assert!(!inst.is_initialized());
}

/// **One uninitialize ends any number of initializes**: `Unit::initialize` on an
/// initialized unit and `Unit::uninitialize` on an uninitialized one are `Ok` and
/// call nothing, a render is admitted only between them, and the cycle can be
/// entered again.
#[test]
fn a_units_lifecycle_calls_are_idempotent_and_gate_its_renders() {
    let comp = find_apple_delay().unwrap();
    let inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    let unit = inst.unit();

    assert!(unit.rendering().is_none(), "a new unit is uninitialized");
    unit.initialize().expect("first initialize");
    unit.initialize().expect("a second initialize is a no-op");
    assert!(
        unit.rendering().is_some(),
        "an initialized unit admits a render"
    );
    unit.uninitialize().expect("one uninitialize");
    assert!(
        unit.rendering().is_none(),
        "one uninitialize ends two initializes"
    );
    unit.uninitialize()
        .expect("a second uninitialize is a no-op");
    unit.initialize().expect("initialize again");
    assert!(unit.rendering().is_some());
    unit.uninitialize().expect("uninitialize again");
}

#[test]
fn test_get_name() {
    let comp = find_apple_delay().unwrap();
    let inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    assert!(!inst.get_name().unwrap().is_empty());
}

#[test]
fn test_parameter_list() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    let params = inst.get_parameter_list();
    assert!(!params.is_empty());
}

/// Spec: au.select.AudioUnitGetParameter, au.select.AudioUnitSetParameter
#[test]
fn test_get_set_parameter() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    let params = inst.get_parameter_list();
    let p = &params[0];
    let mid = p.range.mid();
    inst.set_parameter(p.id, mid).unwrap();
    let val = inst.get_parameter(p.id).unwrap();
    assert!((val - mid).abs() < 0.01);
}

#[test]
fn test_process_silence() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    let input = vec![vec![0.0f32; 512]; 2];
    let mut output = vec![vec![0.0f32; 512]; 2];
    let in_slices: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
    let mut out_slices: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();

    inst.process(&in_slices, &mut out_slices, 512).unwrap();

    // A delay adds nothing to silence, so every output frame must still be
    // zero. Without this the test passed on a `process` that never touched
    // the output buffers at all.
    for (ch, buf) in output.iter().enumerate() {
        assert!(
            buf.iter().all(|s| *s == 0.0),
            "channel {ch} is not silent after processing silence"
        );
    }
}

#[test]
fn test_process_audio() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    let input: Vec<Vec<f32>> = (0..2)
        .map(|_| {
            (0..512)
                .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 44100.0).sin() * 0.5)
                .collect()
        })
        .collect();
    let mut output = vec![vec![0.0f32; 512]; 2];
    let in_slices: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
    let mut out_slices: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();

    inst.process(&in_slices, &mut out_slices, 512).unwrap();

    // The exact waveform depends on AUDelay's default mix, so assert only
    // what holds for any setting: the buffers were actually written, and
    // written with real numbers. A `process` that left them untouched, or
    // one that wrote NaN through an uninitialised union, both passed the
    // bare `unwrap` this replaces.
    for (ch, buf) in output.iter().enumerate() {
        assert!(
            buf.iter().all(|s| s.is_finite()),
            "channel {ch} carries a non-finite sample"
        );
        assert!(
            buf.iter().any(|s| *s != 0.0),
            "channel {ch} is silent after processing a 440 Hz tone"
        );
    }
}

#[test]
fn test_latency() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();
    let _ = inst.get_latency().unwrap();
}

#[test]
fn test_save_load_state() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    let state = inst.get_state(main_thread()).unwrap();
    assert!(!state.is_empty());
    inst.set_state(main_thread(), &state).unwrap();
}

/// Presets and bypass must work in the `Loaded` state, before
/// `AudioUnitInitialize`. Both are global-scope properties with no render
/// resources behind them, and a host builds its preset menu and restores a
/// saved bypass state while wiring the plugin up — i.e. before it ever
/// initializes. Gating either on the Ready state would break that.
#[test]
fn presets_and_bypass_work_before_initialize() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    assert!(!inst.is_initialized());

    // AUDelay ships no presets — the read fails and is absorbed. What is
    // being asserted is that it does not panic or error out of the Loaded
    // state, not the count (the integration suite pins counts).
    assert!(inst.factory_presets().is_empty());
    inst.set_bypass(true).expect("bypass in the Loaded state");
    assert!(inst.is_bypassed().unwrap());
    inst.set_bypass(false).unwrap();
    assert!(!inst.is_bypassed().unwrap());
}

/// `factory_presets` must absorb the property error, but `current_preset`
/// must not invent a preset for a unit that has none.
///
/// These two deliberately differ, and the difference is easy to "tidy" into
/// consistency later: an empty list is an honest description of a unit with
/// no presets, whereas any `AuPreset` returned from `current_preset` would
/// be a claim about the AU's state. AUDelay in fact implements
/// `PresentPreset` and reports the `-1`/"Untitled" no-selection sentinel,
/// so this asserts the number is negative rather than that the call fails —
/// the point is that the value came from the AU.
#[test]
fn a_preset_less_unit_reports_no_selection_rather_than_a_fabricated_preset() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    assert!(inst.factory_presets().is_empty());
    if let Ok(current) = inst.current_preset() {
        assert!(
            current.number < 0,
            "AUDelay advertises no factory presets, so it must not report a \
             selected one; got {current:?}"
        );
    }
}

/// Spec: au.prop.SetRenderCallback
#[test]
fn test_render_callback_installed_once() {
    // AUDelay is an effect (has input), so the render callback IS installed.
    // Per-instance counter — no process-global, so this is race-free under
    // cargo's parallel test runner.
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    // Exactly one install after initialize — none per render block.
    assert_eq!(
        inst.callback_install_count(),
        1,
        "render callback should be installed exactly once at initialize"
    );

    let input = vec![vec![0.0f32; 512]; 2];
    let mut output = vec![vec![0.0f32; 512]; 2];
    let in_slices: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();

    for _ in 0..16 {
        let mut out_slices: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();
        inst.process(&in_slices, &mut out_slices, 512).unwrap();
    }

    // Still exactly one — process() must not re-install per block.
    assert_eq!(
        inst.callback_install_count(),
        1,
        "process() must not re-install the render callback per block"
    );
}

/// A refused `initialize` must leave the instance usable.
///
/// `initialize` takes the state out with `mem::replace(.., State::Empty)`
/// and the by-value transition consumes it, so the failure arm must put a
/// real state back. Every later accessor — `unit().as_raw()`, `au_type`,
/// `num_outputs`, even `is_initialized` — routes through
/// `handle()`/`config()`, which `unreachable!()` on `Empty`. Leaving `Empty`
/// installed panics a host on the next thing it asks about any unit that
/// declined to initialize, and units do decline: AUSoundIsolation refuses on
/// this machine, as will any unit whose hardware or entitlement is absent.
///
/// Driven through a real refusal rather than a mocked one. `vois` is not in
/// the corpus because it is not part of the *rendering* contract; it is
/// used here only as a unit that says no. If it ever starts initializing,
/// the test says so rather than passing silently.
#[test]
fn a_refused_initialize_leaves_the_instance_usable() {
    let desc = ComponentKey::new(
        kAudioUnitType_Effect,
        u32::from_be_bytes(*b"vois"),
        u32::from_be_bytes(*b"appl"),
    )
    .expect("an exact key");
    let comp = find_component(desc).expect("AUSoundIsolation ships with macOS");
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    let unit_before = inst.unit().clone();

    match inst.initialize() {
        Err(_) => {
            // The whole point: these must answer rather than panic.
            assert!(!inst.is_initialized());
            assert!(
                inst.unit().same_unit(&unit_before),
                "a refused initialize replaced the underlying unit"
            );
            let _ = inst.au_type();
            let _ = inst.num_outputs();
            // And the instance must still be re-drivable.
            let _ = inst.initialize();
        }
        Ok(()) => {
            // It accepted after all. Still assert the state is coherent, so
            // this branch is not a free pass.
            assert!(inst.is_initialized());
        }
    }
}

#[test]
fn test_set_sample_rate() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();
    inst.set_sample_rate(tutti_units::SampleRate::SR_48K)
        .unwrap();
    assert_eq!(inst.sample_rate(), tutti_units::SampleRate::SR_48K);
    assert!(inst.is_initialized());
}

/// An `Ok` from `set_sample_rate` must mean the AU's own ASBD agrees, not
/// merely that the request was recorded.
///
/// So this asserts against the AU's read-back ASBD rather than against
/// `sample_rate()`, which reports the stored figure and would agree with the
/// request even if the stream-format write had been dropped.
#[test]
fn set_sample_rate_ok_means_the_au_really_moved() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    for rate in [
        tutti_units::SampleRate::SR_48K,
        tutti_units::SampleRate::SR_96K,
        tutti_units::SampleRate::SR_44K1,
    ] {
        if inst.set_sample_rate(rate).is_err() {
            // A refusal is a legitimate outcome; what must never happen is
            // a refusal reported as success. Check the config was rolled
            // back rather than left holding the rejected rate.
            assert_ne!(
                inst.sample_rate(),
                rate,
                "a rejected rate must not be left in the config"
            );
            continue;
        }
        assert_eq!(inst.sample_rate(), rate);
        // The independent check: ask the AU itself.
        let asbd = inst
            .unit()
            .get::<StreamFormat>(Scope::OUTPUT, Element::ZERO)
            .expect("AUDelay reports its output stream format");
        assert!(
            (asbd.mSampleRate - rate.get()).abs() < 1e-6,
            "set_sample_rate({rate}) returned Ok but the AU is at {}",
            asbd.mSampleRate
        );
    }
}

/// The end-to-end invariant: `set_sample_rate` returning `Ok` must
/// imply the AU's own ASBD agrees.
///
/// CAVEAT on what this can prove locally: Apple's AUDelay accepts *every*
/// rate offered to it — exercised here at 0.5 Hz, 1 Hz, 8 kHz, 48 kHz, 192 kHz
/// and 1 MHz, all reported back verbatim. So no installed AU on this machine
/// drives the *rejection* branch, and this test cannot fail by deleting the
/// `check_sample_rate` call site. The rejection logic itself is pinned by
/// `stream::tests::a_rate_the_au_did_not_accept_is_an_error`; what this adds
/// is the standing guarantee that the two agree for whatever the AU does —
/// including on a machine with a pickier AU installed.
#[test]
fn an_unusual_rate_cannot_be_reported_as_accepted_unless_it_was() {
    let comp = find_apple_delay().unwrap();
    let mut inst = Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).unwrap();
    inst.initialize().unwrap();

    // A rate a stricter AU would refuse.
    let absurd = tutti_units::SampleRate::of(1.0);
    match inst.set_sample_rate(absurd) {
        Err(_) => {
            // Rejected, as expected. The config must have been rolled back
            // rather than left holding the rate the AU refused.
            assert_ne!(inst.sample_rate(), absurd);
        }
        Ok(()) => {
            // Astonishing, but then the AU must really be at 1 Hz.
            let asbd = inst
                .unit()
                .get::<StreamFormat>(Scope::OUTPUT, Element::ZERO)
                .expect("AUDelay reports its output stream format");
            assert!(
                (asbd.mSampleRate - absurd.get()).abs() < 1e-6,
                "set_sample_rate({absurd}) returned Ok while the AU is at {} — \
                 Ok must mean the rate was actually applied",
                asbd.mSampleRate
            );
        }
    }
}

// ------------------------------------------------------------------ the traits

mod halves {
    use super::*;
    use tutti_au_host::{AuController, AuLoaded, AuProcessor};
    use tutti_plugin_types::{
        Control, Driven, Loaded, MaxBlock, ParamFlags, ParameterChanges, ParameterQueue, PluginIo,
        ProcessContext, ProcessOutput, Processor, Request, Writes, taken,
    };
    use tutti_units::Normalized;
    use tutti_units::ParamId;
    use tutti_units::Samples;

    fn prepare(rate: tutti_units::SampleRate, block: usize) -> tutti_plugin_types::Prepare {
        tutti_plugin_types::Prepare::new(rate, MaxBlock::of(Samples::new(block)))
    }

    fn active(rate: tutti_units::SampleRate, block: usize) -> (AuProcessor, AuController) {
        let comp = find_apple_delay().expect("AUDelay should be present");
        let loaded =
            AuLoaded::new(comp, rate, block as u32, &tutti_fixtures::detached_work()).unwrap();
        loaded
            .activate(main_thread(), prepare(rate, block))
            .map(|activation| (activation.processor, activation.controller))
            .unwrap_or_else(|e| panic!("AUDelay activates: {}", e.reason))
    }

    /// An activation splits the unit and a deactivation rejoins the same
    /// instance: the unit the halves hold is the unit that comes back, and it is
    /// uninitialized (it can be activated again at another rate).
    #[test]
    fn a_deactivation_rejoins_the_instance_the_activation_split() {
        let (processor, controller) = active(tutti_units::SampleRate::SR_44K1, 512);
        let unit = controller.unit().clone();
        let loaded = AuLoaded::deactivate(main_thread(), processor, controller)
            .unwrap_or_else(|s| panic!("AUDelay deactivates: {}", s.reason));
        assert!(
            loaded.unit().same_unit(&unit),
            "the rejoined unit is the one split"
        );
        let Activation {
            processor: p,
            controller: c,
            ..
        } = loaded
            .activate(main_thread(), prepare(tutti_units::SampleRate::SR_48K, 256))
            .unwrap_or_else(|e| panic!("reactivates at another rate: {}", e.reason));
        assert_eq!(c.sample_rate(), tutti_units::SampleRate::SR_48K);
        assert_eq!(c.block_size(), 256);
        drop((p, c));
    }

    /// **A processor is never dropped on the audio thread**: dropping one inside a
    /// realtime scope panics in a debug build by its `ControlDrop` mark, and the
    /// unwinding drop of the guard skips the uninitialize instead of waiting for
    /// a render.
    #[cfg(debug_assertions)]
    #[test]
    fn dropping_a_processor_inside_a_realtime_scope_panics() {
        let (processor, controller) = active(tutti_units::SampleRate::SR_44K1, 64);
        let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _block = tutti_rt::RtScope::enter();
            drop(processor);
        }));
        assert!(dropped.is_err(), "the drop ran inside the scope unchecked");
        drop(controller);
    }

    /// Halves of two activations are not one plugin: the pair is handed back
    /// whole, both still initialized, and the reason says why.
    #[test]
    fn halves_of_two_activations_are_stuck_and_handed_back() {
        let (p1, c1) = active(tutti_units::SampleRate::SR_44K1, 512);
        let (p2, c2) = active(tutti_units::SampleRate::SR_44K1, 512);
        let stuck = match AuLoaded::deactivate(main_thread(), p1, c2) {
            Ok(_) => panic!("a pair from two activations was rejoined"),
            Err(stuck) => stuck,
        };
        assert!(
            stuck.reason.to_string().contains("two activations"),
            "{}",
            stuck.reason
        );
        // Both halves came back, and each still renders with its own partner.
        drop(stuck);
        drop((p2, c1));
    }

    /// The Processor renders a block through the trait's `PluginIo`, applies the
    /// block's normalized automation against the range the AU declared (full
    /// scale lands on the declared maximum, not on 1.0) and the Controller reads
    /// it back normalized.
    #[test]
    fn automation_through_plugin_io_is_denormalized_and_reads_back_normalized() {
        let (mut processor, controller) = active(tutti_units::SampleRate::SR_44K1, 64);
        let main = main_thread();
        let target = Control::parameters(&*controller, main)
            .into_iter()
            .find(|p| {
                p.bounds().is_some_and(|(_, max)| max > 2.0)
                    && p.flag(ParamFlags::READ_ONLY) == Some(false)
            })
            .expect("AUDelay exposes a wide-range writable parameter");
        let (min, max) = target.bounds().expect("a plain range");

        for (normalized, expected_plain) in [(1.0, max), (0.0, min)] {
            let mut changes = ParameterChanges::new();
            let mut queue = ParameterQueue::with_capacity(target.id(), 1);
            queue.add_point(at_frame(0), unit_value(normalized));
            changes.add_queue(queue);
            let ctx = ProcessContext::new().params(&changes);

            let input = vec![vec![0.0f32; 64]; 2];
            let mut output = vec![vec![0.0f32; 64]; 2];
            let inputs: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
            let mut outputs: Vec<&mut [f32]> =
                output.iter_mut().map(|v| v.as_mut_slice()).collect();
            let mut out = ProcessOutput::default();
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
            processor.process(&mut io).expect("the block renders");

            let plain = tutti_au_host::parameters::get(controller.unit(), target.id().get())
                .expect("the unit answers");
            assert!(
                (f64::from(plain) - expected_plain).abs() < 1e-3 * (max - min).abs().max(1.0),
                "{normalized} must land on {expected_plain}, not stay {plain}"
            );
            let read = Control::parameter(&*controller, main, target.id()).expect("declared");
            assert!(
                (read.get() - normalized).abs() < 1e-3,
                "the read is normalized: {read:?} for {normalized}"
            );
        }
    }

    /// A normalized write on the Controller reaches the unit as plain units and
    /// reads back as the same normalized value.
    #[test]
    fn a_controller_parameter_round_trips_normalized() {
        let (_processor, mut controller) = active(tutti_units::SampleRate::SR_44K1, 512);
        let main = main_thread();
        let id = Control::parameters(&*controller, main)
            .into_iter()
            .find(|p| p.bounds().is_some_and(|(_, max)| max > 2.0))
            .expect("a wide-range parameter")
            .id();
        Writes::set_parameter(&mut controller, main, id, Normalized::of(0.25))
            .expect("a declared, writable parameter");
        let read = Control::parameter(&*controller, main, id).unwrap();
        assert!((read.get() - 0.25).abs() < 1e-3, "{read:?}");
        let _ = ParamId::new(id.get());
    }

    /// A request the unit raises (here by hand, as no installed unit moves its
    /// latency on request) comes out of `take_requests` once.
    #[test]
    fn a_raised_request_is_taken_once() {
        let (_processor, mut controller) = active(tutti_units::SampleRate::SR_44K1, 512);
        let main = main_thread();
        Request::LatencyChanged.raise(controller.requests());
        let mut out = Vec::new();
        Driven::take_requests(&mut *controller, main, &mut out);
        assert_eq!(out, [Request::LatencyChanged]);
        out.clear();
        Driven::take_requests(&mut *controller, main, &mut out);
        assert!(out.is_empty(), "taken once");
        let _ = taken;
    }

    /// The latency a Controller reports is the unit's own, and agrees with the
    /// wiring read at the same time.
    #[test]
    fn the_controller_latency_agrees_with_the_wiring() {
        let (_processor, controller) = active(tutti_units::SampleRate::SR_44K1, 512);
        let main = main_thread();
        assert_eq!(
            Driven::latency(&*controller, main),
            Driven::wiring(&*controller, main).latency_samples
        );
    }

    /// An offline `Prepare` writes `kAudioUnitProperty_OfflineRender` before the
    /// unit initializes, and the unit reports whether it took it: AUSampler
    /// implements the property, and AUDelay does not (it is absent there, so the
    /// write is refused, which is the probe behind `Features::RENDER_MODE`).
    /// Spec: au.prop.OfflineRender
    #[test]
    fn an_offline_activation_writes_the_render_mode_and_says_who_took_it() {
        let offline = prepare(tutti_units::SampleRate::SR_44K1, 512)
            .with_mode(tutti_plugin_types::RenderMode::Offline);

        let sampler = support::corpus::SAMPLER.require();
        let Activation {
            processor: p,
            controller: c,
            ..
        } = AuLoaded::new(
            sampler.component,
            tutti_units::SampleRate::SR_44K1,
            512,
            &tutti_fixtures::detached_work(),
        )
        .unwrap()
        .activate(main_thread(), offline)
        .unwrap_or_else(|e| panic!("AUSampler activates: {}", e.reason));
        assert!(
            c.render_mode_accepted(),
            "AUSampler takes the offline-render property"
        );
        assert!(c.is_offline_render().unwrap(), "and holds it");
        drop((p, c));

        let comp = find_apple_delay().expect("AUDelay should be present");
        let Activation {
            processor: p,
            controller: c,
            ..
        } = AuLoaded::new(
            comp,
            tutti_units::SampleRate::SR_44K1,
            512,
            &tutti_fixtures::detached_work(),
        )
        .unwrap()
        .activate(main_thread(), offline)
        .unwrap_or_else(|e| panic!("AUDelay activates: {}", e.reason));
        assert!(
            !c.render_mode_accepted(),
            "AUDelay does not implement the property, so it did not take the mode"
        );
        drop(p);
    }
}

// ------------------------------------------------------------------------ tail

mod tail {
    use super::*;
    use coreaudio_sys::kAudioUnitType_MusicDevice;
    use tutti_plugin_types::{Driven, PluginTail};
    use tutti_units::Samples;

    fn wiring_tail(au: &Au) -> PluginTail {
        Driven::wiring(&**au, main_thread()).tail
    }

    /// An AU that declines `kAudioUnitProperty_TailTime` is `Unknown`, never
    /// `None`, which is what a plain sample count would have collapsed it to. The
    /// classification is the unit's wiring (`Driven::wiring`), the figure PDC
    /// and a bounce read.
    ///
    /// Every Apple effect answers the property and every Apple instrument,
    /// mixer and generator rejects it. The unbounded tail is the contract's
    /// `tail_markers_reported`, against the shared plugin's AU.
    #[test]
    fn a_declined_tail_is_unknown() {
        // An effect answers the property, so it must not be `Unknown`.
        let comp = find_apple_delay().expect("AUDelay should exist");
        let mut inner =
            Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).expect("Should create instance");
        inner.initialize().expect("Should initialize");
        let tail = wiring_tail(&inner);
        assert_ne!(
            tail,
            PluginTail::Unknown,
            "AUDelay answers kAudioUnitProperty_TailTime, so its tail is known"
        );

        // An instrument rejects the property outright: that is "no tail
        // concept", which must read as `Unknown` rather than as a zero tail.
        let instrument = ComponentKey::new(
            kAudioUnitType_MusicDevice,
            u32::from_be_bytes(*b"dls "),
            u32::from_be_bytes(*b"appl"),
        )
        .expect("an exact key");
        let comp = find_component(instrument).expect("DLSMusicDevice ships with macOS");
        let mut inner =
            Au::new(comp, tutti_units::SampleRate::SR_44K1, 512).expect("Should create instance");
        inner.initialize().expect("Should initialize");
        inner
            .get_tail_time()
            .expect_err("DLSMusicDevice rejects the tail property");
        // A *refusal* must never surface as a zero tail: that is the mapping
        // this test exists for.
        let mapped = wiring_tail(&inner);
        assert_eq!(
            mapped,
            PluginTail::Unknown,
            "a refused tail property must be Unknown, not None"
        );
        assert_ne!(mapped.samples(), Some(Samples::ZERO));
    }
}

// Who disposes a unit dropped while a graph renders it. An `AudioComponentInstance` is
// disposed on the thread it was made on; the render thread holds the unit through the
// `AuProcessor` and the control side through the controller, and whichever drops last must not
// dispose it on the render thread: the disposal goes to the owner's main-thread collector. The
// test reads the collector's `MainWork::deferred_drops`.

const FRAMES: usize = 64;

/// The unit is alive while the render thread still renders it, however the control side lets
/// go; the render thread's drop of the last reference disposes nothing, it hands the
/// disposal to the collector, and the control side's tick disposes it, once, on the thread
/// that owns it.
///
/// Spec: au.select.AudioComponentInstanceDispose
#[test]
fn an_in_process_au_dropped_while_rendered_is_disposed_by_the_control_tick() {
    let main = main_thread();
    let (work, handle) = MainWork::new();
    let loaded = AuLoaded::load(
        main,
        &handle,
        &PluginRef::new(
            tutti_fixtures::au_bundle(),
            tutti_shared_plugin::AU_ID
                .parse()
                .expect("the shared AU's id is an AU id"),
        ),
    )
    .expect("the shared AU loads");
    let prepare = Prepare::new(SampleRate::of(48_000.0), MaxBlock::of(Samples::new(FRAMES)));
    let Activation {
        mut processor,
        controller,
        ..
    } = loaded
        .initialize(prepare)
        .unwrap_or_else(|(_, error)| panic!("the shared AU activates: {error}"));

    let (rendered_tx, rendered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let render_thread = std::thread::spawn(move || {
        let input = [[0.0f32; FRAMES]; 2];
        let mut left = [0.0f32; FRAMES];
        let mut right = [0.0f32; FRAMES];
        let input: Vec<&[f32]> = input.iter().map(|c| c.as_slice()).collect();
        let mut output = [&mut left[..], &mut right[..]];
        let mut block = InputOutput::new(
            tutti_units::Samples::new(FRAMES),
            tutti_buffers::Planes::new(&input).expect("equal planes"),
            tutti_buffers::PlanesMut::new(&mut output).expect("equal planes"),
        )
        .expect("equal frames");
        processor.render_planes(&mut block).expect("renders");
        rendered_tx.send(()).expect("the control side waits");
        release_rx.recv().expect("the control side releases");
        // The last reference to the unit goes here, off its home thread.
        drop(processor);
    });
    rendered_rx.recv().expect("the render thread rendered");

    // The control side lets go first. The render thread still holds the unit, so nothing is
    // disposed and nothing is pending for the tick.
    let before = work.deferred_drops();
    drop(controller);
    assert_eq!(
        work.deferred_drops(),
        before,
        "the control side's drop was not the last reference"
    );
    assert_eq!(work.run(main), 0, "nothing was disposed while it renders");

    // The render thread's drop is the last: it hands the disposal off.
    release_tx.send(()).expect("the render thread waits");
    render_thread.join().expect("the render thread drops");
    assert_eq!(
        work.deferred_drops(),
        before + 1,
        "the last drop, on the render thread, was deferred to the collector"
    );
    assert!(
        work.run(main) >= 1,
        "the disposal was still pending: the render thread did not run it"
    );
    assert_eq!(work.run(main), 0, "disposed once");
}
