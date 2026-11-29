//! Automation timing, the plugin's own edits, and the parameters a unit flags
//! `NonRealTime`, against Apple's Audio Units.
//!
//! The properties come from the AudioToolbox headers:
//!
//! - `AUComponent.h`, `AudioUnitScheduleParameters`: events schedule "intra-buffer
//!   changes to the value of a parameter" at a `bufferOffset`, and apply to the
//!   render call in flight only.
//! - `AudioUnitUtilities.h`: a parameter listener hears the changes the unit's own
//!   editor makes (a write through `AUParameterSet`).
//! - `AudioUnitProperties.h`, `kAudioUnitParameterFlag_NonRealTime`: changing the
//!   parameter "in real-time will cause a glitch".

#![cfg(target_os = "macos")]

use coreaudio_sys::kAudioUnitType_Effect;
use tutti_au_host::component::{ComponentKey, find_component};
use tutti_au_host::{AuController, AuLoaded, AuProcessor};
use tutti_buffers::InputOutput;
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{
    Loaded, MaxBlock, ParamEdit, ParameterChanges, PluginIo, Prepare, ProcessContext,
    ProcessOutput, Processor,
};
use tutti_units::ParamId;

const RATE: tutti_units::SampleRate = tutti_units::SampleRate::SR_48K;
const BLOCK: usize = 512;

fn delay_loaded() -> AuLoaded {
    let desc = ComponentKey::new(
        kAudioUnitType_Effect,
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    )
    .expect("an exact key");
    let comp = find_component(desc).expect("AUDelay ships with macOS");
    AuLoaded::new(comp, RATE, BLOCK as u32, &tutti_fixtures::detached_work()).unwrap()
}

fn activate(au: AuLoaded) -> (AuProcessor, AuController) {
    let prepare = Prepare::new(RATE, MaxBlock::of(tutti_units::Samples::new(BLOCK as _)));
    au.activate(tutti_fixtures::main_thread(), prepare)
        .map(|activation| (activation.processor, activation.controller))
        .unwrap_or_else(|e| panic!("AUDelay activates: {}", e.reason))
}

/// One block of `level` on both channels through `processor` with `changes`.
fn render_block(processor: &mut AuProcessor, level: f32, changes: &ParameterChanges) -> Vec<f32> {
    let input = vec![vec![level; BLOCK]; 2];
    let mut output = vec![vec![0.0f32; BLOCK]; 2];
    let inputs: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
    let mut outputs: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();
    let ctx = ProcessContext::new().params(changes);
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
    output.swap_remove(0)
}

const DRY_WET: u32 = 0;
const DELAY_TIME: u32 = 1;

/// The plugin's own edit of the unit's Lowpass Cutoff (id 3) to `value`: told
/// to every listener, and the barrier a test waits on to know the notifications
/// due before it have been delivered.
fn plugin_edits_cutoff(controller: &AuController, value: f32) {
    tutti_au_ffi::set_parameter_notifying(
        controller.unit(),
        CUTOFF,
        tutti_au_ffi::EventAddress::GLOBAL,
        value,
        0,
    )
    .unwrap();
}

const CUTOFF: u32 = 3;

/// The unit's own plain value of `id`.
fn plain(controller: &AuController, id: u32) -> f32 {
    tutti_au_host::parameters::get(controller.unit(), id).expect("the unit answers")
}

/// `AUDelay`'s Delay Time carries `kAudioUnitParameterFlag_NonRealTime`
/// ("changing the parameter in real-time will cause a glitch"), Dry/Wet does
/// not. The flag is read from the unit's own parameter info.
/// Spec: au.param.flag.NonRealTime
#[test]
fn the_non_realtime_flag_is_read_from_the_unit() {
    let au = delay_loaded();
    let list = au.get_parameter_list();
    let flag = |id: u32| list.iter().find(|p| p.id == id).unwrap().non_realtime;
    assert!(flag(DELAY_TIME), "Delay Time is flagged NonRealTime");
    assert!(!flag(DRY_WET), "Dry/Wet is not");
}

/// A block's point for a `NonRealTime` parameter is not written by the render:
/// the unit still holds its value when the block returns, and the control
/// side's tick (`flush_edits`) is what applies it. The point for an ordinary
/// parameter in the same block lands in the block.
#[test]
fn a_non_realtime_parameter_is_written_between_blocks_not_by_the_render() {
    use tutti_plugin_types::EditPasses;
    let main = tutti_fixtures::main_thread();
    let (mut processor, mut controller) = activate(delay_loaded());
    let delay_before = plain(&controller, DELAY_TIME);
    let mix_before = plain(&controller, DRY_WET);

    let mut changes = ParameterChanges::reserved(2, 4);
    assert!(changes.add_change(ParamId::new(DELAY_TIME), at_frame(0), unit_value(1.0)));
    assert!(changes.add_change(ParamId::new(DRY_WET), at_frame(0), unit_value(1.0)));
    render_block(&mut processor, 0.0, &changes);

    assert_eq!(
        plain(&controller, DELAY_TIME),
        delay_before,
        "the render wrote a NonRealTime parameter"
    );
    assert_eq!(plain(&controller, DRY_WET), 100.0, "an ordinary one lands");
    assert_ne!(
        mix_before, 100.0,
        "the fixture moves the ordinary parameter"
    );

    EditPasses::flush_edits(&mut controller, main);
    assert_eq!(
        plain(&controller, DELAY_TIME),
        2.0,
        "the control side's tick applies the deferred write, at the declared maximum"
    );
}

/// A block's automation does not reach the unit's other listeners (the plugin's
/// editor) by itself: only `AUParameterSet` and `AUParameterListenerNotify`
/// notify them (`AudioUnitUtilities.h`), and their listener machinery takes
/// locks and dispatches, so the render calls neither. The control side's tick
/// tells them, notifying with no write: they read the unit's value. A listener of our own
/// (not the host's, which `AUParameterSet` leaves out) hears nothing while the
/// block has only rendered, and then the block's last value after the tick.
#[test]
fn the_blocks_last_value_reaches_other_listeners_at_the_tick_not_the_render() {
    use std::sync::Arc;
    use tutti_au_ffi::{AuEvent, AuParameterListener, EventAddress};
    use tutti_plugin_types::EditPasses;
    use tutti_rt::Mutex;

    let main = tutti_fixtures::main_thread();
    let (mut processor, mut controller) = activate(delay_loaded());
    let heard: Arc<Mutex<Vec<(u32, f32)>>> = Arc::default();
    let sink = Arc::clone(&heard);
    let editor = AuParameterListener::new(
        controller.unit(),
        tutti_fixtures::panic_tally(),
        move |event| {
            if let AuEvent::ParameterChanged { id, value, .. } = event {
                sink.lock().push((id, value));
            }
        },
    )
    .expect("a listener registers");
    for id in [DRY_WET, CUTOFF] {
        editor.watch_parameter(id, EventAddress::GLOBAL).unwrap();
    }

    let mut changes = ParameterChanges::reserved(1, 4);
    assert!(changes.add_change(ParamId::new(DRY_WET), at_frame(100), unit_value(0.75)));
    render_block(&mut processor, 0.0, &changes);
    assert_eq!(plain(&controller, DRY_WET), 75.0, "the automation landed");

    // The plugin's edit of another parameter, after the render, is told to the
    // listener; by the time it is heard, the render's own would have been.
    plugin_edits_cutoff(&controller, 1000.0);
    wait_until(|| heard.lock().iter().any(|(id, _)| *id == CUTOFF));
    assert!(
        heard.lock().iter().all(|(id, _)| *id == CUTOFF),
        "the render notified a listener: {:?}",
        heard.lock()
    );

    EditPasses::flush_edits(&mut controller, main);
    wait_until(|| heard.lock().iter().any(|(id, _)| *id == DRY_WET));
    let heard = heard.lock();
    assert_eq!(
        heard.last().copied(),
        Some((DRY_WET, 75.0)),
        "the tick tells the listener the block's last value: {heard:?}"
    );
}

/// The tick tells the listeners of an automated value the unit already
/// applied; it never writes one. A block that ran after the one being told
/// about may have moved the parameter on, and a write of the older end value
/// would undo it. So the unit still holds the later value after the tick.
#[test]
fn the_tick_does_not_write_the_value_back_over_a_later_one() {
    use tutti_plugin_types::EditPasses;

    let main = tutti_fixtures::main_thread();
    let (mut processor, mut controller) = activate(delay_loaded());

    let mut changes = ParameterChanges::reserved(1, 4);
    assert!(changes.add_change(ParamId::new(DRY_WET), at_frame(100), unit_value(0.75)));
    render_block(&mut processor, 0.0, &changes);
    assert_eq!(plain(&controller, DRY_WET), 75.0, "the automation landed");

    // As if a later block had moved the parameter on.
    tutti_au_host::parameters::set(controller.unit(), DRY_WET, 10.0).unwrap();
    EditPasses::flush_edits(&mut controller, main);
    assert_eq!(
        plain(&controller, DRY_WET),
        10.0,
        "the tick wrote the earlier block's end over the later value"
    );
}

/// A parameter automated in far more blocks than the old ring of ids held
/// (1024) between two ticks is still told to the listeners once at the tick,
/// each parameter exactly once and none dropped: a flag is a level, not a count.
#[test]
fn many_blocks_between_ticks_tell_each_parameter_once() {
    use std::sync::Arc;
    use tutti_au_ffi::{AuEvent, AuParameterListener, EventAddress};
    use tutti_plugin_types::EditPasses;
    use tutti_rt::Mutex;

    let main = tutti_fixtures::main_thread();
    let (mut processor, mut controller) = activate(delay_loaded());
    let heard: Arc<Mutex<Vec<(u32, f32)>>> = Arc::default();
    let sink = Arc::clone(&heard);
    let editor = AuParameterListener::new(
        controller.unit(),
        tutti_fixtures::panic_tally(),
        move |event| {
            if let AuEvent::ParameterChanged { id, value, .. } = event {
                sink.lock().push((id, value));
            }
        },
    )
    .expect("a listener registers");
    for id in [DRY_WET, DELAY_TIME, CUTOFF] {
        editor.watch_parameter(id, EventAddress::GLOBAL).unwrap();
    }

    const BLOCKS: usize = 3000;
    for n in 0..BLOCKS {
        let mut changes = ParameterChanges::reserved(2, 4);
        let level = (n % 100) as f64 / 100.0;
        assert!(changes.add_change(ParamId::new(DRY_WET), at_frame(100), unit_value(level)));
        assert!(changes.add_change(ParamId::new(DELAY_TIME), at_frame(100), unit_value(0.5)));
        render_block(&mut processor, 0.0, &changes);
    }
    let mut last = ParameterChanges::reserved(1, 4);
    assert!(last.add_change(ParamId::new(DRY_WET), at_frame(100), unit_value(0.75)));
    render_block(&mut processor, 0.0, &last);

    // The plugin's edit of another parameter, after the renders, is told to the
    // listener; by the time it is heard, the renders' own would have been.
    plugin_edits_cutoff(&controller, 1000.0);
    wait_until(|| heard.lock().iter().any(|(id, _)| *id == CUTOFF));
    assert!(
        heard.lock().iter().all(|(id, _)| *id == CUTOFF),
        "the render notified a listener"
    );

    EditPasses::flush_edits(&mut controller, main);
    wait_until(|| {
        let heard = heard.lock();
        [DRY_WET, DELAY_TIME]
            .iter()
            .all(|want| heard.iter().any(|(id, _)| id == want))
    });
    // A surplus notification of the tick would be delivered before the plugin's
    // next edit is.
    plugin_edits_cutoff(&controller, 2000.0);
    wait_until(|| heard.lock().iter().filter(|(id, _)| *id == CUTOFF).count() >= 2);
    let heard = heard.lock();
    for id in [DRY_WET, DELAY_TIME] {
        let told: Vec<_> = heard.iter().filter(|(i, _)| *i == id).collect();
        assert_eq!(
            told.len(),
            1,
            "parameter {id} told {} times: {heard:?}",
            told.len()
        );
    }
    assert!(
        heard.contains(&(DRY_WET, 75.0)),
        "the last value was told: {heard:?}"
    );
}

/// Polls until `holds`, the event a test waits on, or fails after a minute: a
/// guard against a hang, not a limit on how long delivery takes.
fn wait_until(holds: impl Fn() -> bool) {
    let until = tutti_platform::Instant::now() + std::time::Duration::from_secs(60);
    while !holds() {
        assert!(
            tutti_platform::Instant::now() < until,
            "the event never came"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// What a listener on another queue is given a moment to deliver.
fn wait_for_edits(controller: &mut AuController, want: usize) -> Vec<ParamEdit> {
    use tutti_plugin_types::EditPasses;
    let main = tutti_fixtures::main_thread();
    let mut heard = Vec::new();
    let until = tutti_platform::Instant::now() + std::time::Duration::from_secs(60);
    while heard.len() < want && tutti_platform::Instant::now() < until {
        EditPasses::take_reported_edits(controller, main, &mut heard);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    heard
}

/// A parameter the plugin's own editor moves is reported: the editor's write is
/// `AUParameterSet` with no sending listener, which tells every listener
/// (`AudioUnitUtilities.h`), and the report is the value on the declared range
/// (Dry/Wet is `[0, 100]`, so 25 is 0.25).
#[test]
fn an_edit_in_the_plugins_own_editor_is_reported() {
    let mut au = delay_loaded();
    assert!(au.watch_properties());
    let (_processor, mut controller) = activate(au);

    tutti_au_ffi::set_parameter_notifying(
        controller.unit(),
        DRY_WET,
        tutti_au_ffi::EventAddress::GLOBAL,
        25.0,
        0,
    )
    .unwrap();

    let heard = wait_for_edits(&mut controller, 1);
    assert_eq!(heard.len(), 1, "one edit: {heard:?}");
    assert_eq!(heard[0].id(), ParamId::new(DRY_WET));
    let value = heard[0].value().expect("a value change is a Change");
    assert!(
        (value.get() - 0.25).abs() < 1e-6,
        "normalized on the declared range: {value:?}"
    );
}

/// A gesture the plugin's own editor makes is reported as its three edits, in
/// the order it made them: the begin
/// (`kAudioUnitEvent_BeginParameterChangeGesture`), the change, the end
/// (`EndParameterChangeGesture`, `AudioUnitUtilities.h`), on Dry/Wet's declared
/// range `[0, 100]`. The begin and the end carry no value in AU. The listener's
/// queue is serial, so the order is the order of the notifications. One change,
/// not two: AudioToolbox coalesces the value changes of a parameter that arrive
/// within the listener's notification interval into the last, while the gesture
/// events are never merged with them.
#[test]
fn a_gesture_in_the_plugins_own_editor_is_reported_in_order() {
    use tutti_au_ffi::{EventAddress, emit_gesture, set_parameter_notifying};

    let mut au = delay_loaded();
    assert!(au.watch_properties());
    let (_processor, mut controller) = activate(au);
    let global = EventAddress::GLOBAL;

    emit_gesture(controller.unit(), DRY_WET, global, true).unwrap();
    set_parameter_notifying(controller.unit(), DRY_WET, global, 75.0, 0).unwrap();
    emit_gesture(controller.unit(), DRY_WET, global, false).unwrap();

    let heard = wait_for_edits(&mut controller, 3);
    let id = ParamId::new(DRY_WET);
    assert_eq!(heard.len(), 3, "the gesture, in order: {heard:?}");
    assert_eq!(heard[0], ParamEdit::Begin(id));
    assert_eq!(heard[2], ParamEdit::End(id));
    let ParamEdit::Change {
        id: changed,
        value,
        record,
    } = heard[1]
    else {
        panic!("the middle edit is a change: {heard:?}");
    };
    assert_eq!(changed, id);
    assert!(record);
    assert!(
        (value.get() - 0.75).abs() < 1e-6,
        "on the declared range: {value:?}"
    );
}

/// The host's own writes are not the plugin's edits: automation through the
/// processor and a `set_parameter` of the host both name the host's listener as
/// their sender, which `AUParameterSet` leaves out of the notification. Were
/// they heard, every recorded automation point would come back as an edit.
/// The plugin's edit of another parameter, written after them, is what proves
/// the listener was live and had delivered by then.
#[test]
fn the_hosts_own_writes_are_not_reported_as_the_plugins_edits() {
    let mut au = delay_loaded();
    assert!(au.watch_properties());
    // A host write of Feedback (id 2) before activation.
    au.set_parameter(2, 10.0).unwrap();
    let (mut processor, mut controller) = activate(au);

    let mut changes = ParameterChanges::reserved(1, 4);
    assert!(changes.add_change(ParamId::new(DRY_WET), at_frame(0), unit_value(0.5)));
    render_block(&mut processor, 0.0, &changes);
    assert_eq!(plain(&controller, DRY_WET), 50.0, "the automation landed");

    // The plugin's own edit, of Lowpass Cutoff (id 3), and then of Delay Time:
    // a delayed report of a host write would be delivered before the second.
    plugin_edits_cutoff(&controller, 1000.0);
    let mut all = wait_for_edits(&mut controller, 1);
    tutti_au_ffi::set_parameter_notifying(
        controller.unit(),
        DELAY_TIME,
        tutti_au_ffi::EventAddress::GLOBAL,
        0.25,
        0,
    )
    .unwrap();
    all.append(&mut wait_for_edits(&mut controller, 1));
    let ids: Vec<u32> = all.iter().map(|e| e.id().get()).collect();
    assert_eq!(
        ids,
        [CUTOFF, DELAY_TIME],
        "only the plugin's own edits: {all:?}"
    );
}
