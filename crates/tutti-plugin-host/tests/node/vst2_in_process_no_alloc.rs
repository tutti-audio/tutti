//! RT-safety regression: the in-process VST2 audio path must not
//! allocate on the audio thread in steady state.
//!
//! Mirrors the harness in `tutti-graph/tests/meter.rs`'s allocation gate, and loads the
//! reference probe (`tutti-vst2-test-plugin`) built from this tree in the same
//! `cargo test` invocation — the same plugin every other VST2 test here uses.
//!
//! Third-party plugins may allocate inside their own `process` callback and
//! trip the harness for a reason that is not our bug; the in-repo probe's
//! `process` we control (the same argument `vst2-host`'s own
//! `vst2_host_process_no_alloc.rs` makes). So it runs by default: a failure
//! means the in-process backend (or the `vst2-host` codec) introduced a
//! per-block alloc.

use tutti_fixtures::main_thread;
use tutti_rt::Mutex;
use tutti_vst2_host::Vst2Loaded;

use tutti_fixtures::midi;
use tutti_graph::Node as _;
use tutti_graph::contract::Direct;
use tutti_graph::{Event, Offset, ParamEvent};

use tutti_ump::{MidiChannel, NoteVelocity, U7, Ump};
use tutti_units::{ParamId, SampleRate, Samples};

static PLUGIN_LOAD_LOCK: Mutex<()> = Mutex::new(());

/// `event` on frame 0 of a 64-frame block.
fn at_start(event: Ump) -> Event {
    Event::midi(Offset::of(Samples::new(0), Samples::new(64)), event)
}

#[test]
fn process_steady_state_does_not_allocate() {
    let _lock = PLUGIN_LOAD_LOCK.lock();
    let (unit, handle) = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .expect("load failed");
    // Prepared (outside the gate) as a graph prepares a node, then driven by
    // hand through `Node::process`.
    let mut unit = Direct::new(unit.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);

    // Warm up: many plugins allocate on their first few process calls
    // (sample buffers, lookup tables). Run enough blocks to settle.
    for _ in 0..32 {
        unit.block();
    }

    // Steady state: no allocation per block.
    for _ in 0..256 {
        unit.block();
    }

    // Keep the handle alive past the assertion — dropping it would
    // free the Arc and could allocate as part of teardown. (Outside
    // the assert block this is fine.)
    drop(handle);
}

/// With a project meter installed (`set_meter`), each block reads it — one
/// borrow of the node's meter cell — and still does not allocate.
#[test]
fn process_with_a_meter_does_not_allocate() {
    use tutti_music::{BeatsPerBar, MeterChange, MeterMap, NoteValue, TimeSignature};
    use tutti_timeline::ProjectMeter;
    use tutti_units::Beat;

    let _lock = PLUGIN_LOAD_LOCK.lock();
    let (unit, handle) = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .expect("load failed");
    unit.controls()
        .set_meter(ProjectMeter::new(MeterMap::new([MeterChange::new(
            Beat::new(0.0),
            TimeSignature::new(BeatsPerBar::of(7), NoteValue::EIGHTH),
        )])));
    let mut unit = Direct::new(unit.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    for _ in 0..32 {
        unit.block();
    }
    for _ in 0..256 {
        unit.block();
    }
    drop(handle);
}

#[test]
fn process_with_midi_does_not_allocate() {
    let _lock = PLUGIN_LOAD_LOCK.lock();
    let (unit, handle) = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .expect("load failed");
    let mut unit = Direct::new(unit.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");

    // Warm up audio path.
    for _ in 0..32 {
        unit.block();
    }

    // Pre-warm MIDI codec — first event triggers any one-shot
    // allocations inside vst2-host's MidiSendBuffer.
    let warm_event = midi::note_on(
        MidiChannel::of(1),
        60,
        NoteVelocity::from(U7::of(100)).get(),
    );
    unit.events(unit_in, &[at_start(warm_event)]);
    unit.block();
    let warm_off = midi::note_off(MidiChannel::of(1), 60, 0);
    unit.events(unit_in, &[at_start(warm_off)]);
    unit.block();

    // Steady state with periodic MIDI on the event input: no allocation.
    for i in 0..128 {
        if i % 16 == 0 {
            let ev = midi::note_on(
                MidiChannel::of(1),
                60 + (i as u8 % 12),
                NoteVelocity::from(U7::of(100)).get(),
            );
            unit.events(unit_in, &[at_start(ev)]);
        }
        if i % 16 == 8 {
            let ev = midi::note_off(MidiChannel::of(1), 60 + (i as u8 % 12), 0);
            unit.events(unit_in, &[at_start(ev)]);
        }
        unit.block();
    }

    drop(handle);
}

/// **Two hundred parameters moving in every block do not allocate.** The
/// probe is loaded with 200 parameters, and every block carries two ramps
/// for each of them (frames 0 and 32), every value new: the node's slots,
/// its block's queues and their point room, and the segment slots are all
/// reserved at load and prepare, and the plugin is set through
/// the Processor's automation write, which reads its bound without allocating.
/// After the gate the plugin holds each parameter's last value, and nothing
/// was dropped or merged for want of room.
#[test]
fn two_hundred_moving_parameters_do_not_allocate() {
    use tutti_graph::ParamRamp;

    const PARAMS: u32 = 200;
    let _lock = PLUGIN_LOAD_LOCK.lock();
    // SAFETY: the lock serializes the tests here, and nothing else in this
    // process touches the environment. The probe reads it in its constructor.
    unsafe { std::env::set_var("TUTTI_VST2_PROBE_PARAMS", PARAMS.to_string()) };
    let loaded = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    );
    // SAFETY: as above.
    unsafe { std::env::remove_var("TUTTI_VST2_PROBE_PARAMS") };
    let (unit, handle) = loaded.expect("load failed");
    let controls = unit.controls();
    let mut unit = Direct::new(unit.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");

    // Sixteenths, a different one for every parameter, frame and block.
    let value = |b: u32, k: u32, id: u32| f64::from((b * 2 + k + id) % 16) / 16.0;
    let mut events: Vec<ParamEvent> = Vec::with_capacity(2 * PARAMS as usize);
    let mut block = |unit: &mut Direct<tutti_plugin_host::PluginNode<Vst2Loaded>>, b: u32| {
        events.clear();
        for (k, frame) in [(0u32, 0usize), (1, 32)] {
            let at = Offset::of(Samples::new(frame), Samples::new(64));
            for id in 0..PARAMS {
                let ramp = ParamRamp::by_id(ParamId::new(id), value(b, k, id), Samples::new(0));
                events.push(ParamEvent::ramp(at, ramp));
            }
        }
        unit.param_events(unit_in, &events);
        unit.block();
    };
    for b in 0..8 {
        block(&mut unit, b);
    }
    for b in 8..72 {
        block(&mut unit, b);
    }

    // One read of the plugin's whole list, not one per parameter.
    let (mut values, read) = tutti_plugin_host::PluginParamValues::start(&handle);
    values.land(
        futures_lite::future::block_on(std::future::IntoFuture::into_future(read))
            .expect("the plugin lists its parameters"),
    );
    for id in 0..PARAMS {
        assert_eq!(
            values.get(ParamId::new(id)),
            Some(Some(tutti_units::Normalized::clamped(value(71, 1, id)))),
            "parameter {id}"
        );
    }
    let stats = controls.param_delivery();
    assert_eq!(stats.points_dropped, 0, "{stats:?}");
    assert_eq!(stats.points_merged, 0, "{stats:?}");
    drop(handle);
}

/// **An idle pump of an in-process plugin does not copy the lifecycle state**:
/// the state holds the layout (two lists of buses), which a copy per step would
/// allocate on the control thread every update. A warm pump with nothing to
/// deliver allocates nothing.
#[test]
fn an_idle_pump_does_not_allocate() {
    let _lock = PLUGIN_LOAD_LOCK.lock();
    let (unit, handle) = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .expect("load failed");
    let main = main_thread();
    for _ in 0..8 {
        handle.editor_idle(main);
    }
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..16 {
            handle.editor_idle(main);
        }
    });
    drop((unit, handle));
}

/// **The controller map's audio path does not allocate**: mapped Control
/// Changes become parameter points, a table the app publishes between blocks
/// is lent and the retired one let go on the control side, and a block still
/// renders without an allocation.
#[test]
fn process_with_a_mapped_controller_does_not_allocate() {
    use tutti_plugin_types::{MidiAssignment, MidiSource};
    use tutti_ump::CCNumber;

    let _lock = PLUGIN_LOAD_LOCK.lock();
    let (unit, handle) = tutti_plugin_host::load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .expect("load failed");
    let entry = |param: u32| MidiAssignment {
        channel: None,
        source: MidiSource::ControlChange(U7::of(1)),
        param: ParamId::new(param),
    };
    let translation = unit.midi_translation();
    translation.write_app(&[entry(1)]);
    let mut unit = Direct::new(unit.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    for _ in 0..32 {
        unit.block();
    }
    let controller = |i: u32| {
        at_start(midi::cc(
            MidiChannel::of(0),
            CCNumber::MOD_WHEEL,
            i.wrapping_mul(0x0101_0101),
        ))
    };
    // Warm the point path (the first point of a parameter opens its queue).
    for i in 0..4 {
        unit.events(unit_in, &[controller(i)]);
        unit.block();
    }
    for i in 0..256 {
        if i % 64 == 0 {
            // A control-side publish between blocks: allocates there, not in a block.
            translation.write_app(&[entry(1)]);
        }
        unit.events(unit_in, &[controller(i)]);
        unit.block();
    }
    drop(handle);
}
