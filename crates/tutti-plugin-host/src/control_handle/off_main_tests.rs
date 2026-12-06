//! The off-main-thread routing of the handle's methods, against the reference
//! VST2 plugin: a question is answered at the main thread's tick, an advisory
//! is accepted at once and queued as one job.

use tutti_fixtures::main_thread;
use tutti_plugin_types::{
    AutomationMode, MainWork, MainWorkHandle, ParamAskError, PluginState, PluginValue, RenderMode,
    StateUse,
};
use tutti_units::ParamId;
use tutti_units::{Normalized, SampleRate};
use tutti_vst2_host::Vst2Loaded;

use crate::PluginHandle;

/// The node of the probe, prepared and driven by hand.
type Unit = tutti_graph::contract::Direct<crate::PluginNode<Vst2Loaded>>;

/// The probe, loaded in process on this thread, which is not the main thread
/// (the harness runs tests on threads it spawns), with a thread standing in for
/// the main thread's tick: every call through the handle hops to it.
fn loaded() -> (Unit, PluginHandle, tutti_fixtures::Pump) {
    let (collector, work) = MainWork::new();
    let pump = tutti_fixtures::pump(collector);
    let (unit, handle) = load(&work);
    (unit, handle, pump)
}

/// The state the plugin saves for a project, waited for.
fn saved(handle: &PluginHandle) -> PluginState {
    futures_lite::future::block_on(handle.save_state(StateUse::Project))
        .expect("answered")
        .expect("the probe saves")
}

/// The probe, loaded in process, with parameter 1 written to 0.75 and one
/// block run, which applies it; its main-thread work goes to `work`.
fn load(work: &MainWorkHandle) -> (Unit, PluginHandle) {
    let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
        main_thread(),
        work,
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
        SampleRate::SR_48K,
    )
    .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
    let mut unit = Unit::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    handle
        .send_parameter(ParamId::new(1), Normalized::of(0.75))
        .expect("a declared parameter");
    unit.block();
    (unit, handle)
}

/// **A pool thread's call on the handle is answered by the main thread's
/// tick**, with the real values: the state equals one saved on the main
/// thread, and the parameter reads what was written. This is what the
/// session's snapshot and parameter-mirror tasks do.
#[test]
fn a_pool_threads_calls_are_answered_by_the_main_threads_tick() {
    let (_unit, handle, _pump) = loaded();
    let expected = saved(&handle);
    let id = ParamId::new(1);
    let job = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            (
                saved(&handle),
                futures_lite::future::block_on(handle.parameter_value(id)).and_then(Result::ok),
            )
        })
    };
    let (state, value) = job.join().expect("the job returns");
    assert_eq!(state, expected, "saved off the main thread");
    assert_eq!(value.map(|v| v.plugin.get()), Some(0.75));
}

/// **With a collector that has never run, an off-main question is queued
/// and answered by the first pump**, a state save and a preset load as a
/// parameter read.
#[test]
fn a_never_run_collector_queues_the_question_for_the_first_pump() {
    let (collector, work) = MainWork::new();
    let (_unit, handle) = load(&work);
    let id = ParamId::new(1);
    let (state, value) = std::thread::spawn(move || {
        (
            handle.save_state(StateUse::Project),
            handle.parameter_value(id),
        )
    })
    .join()
    .expect("the job returns");
    assert_eq!(collector.run(main_thread()), 2, "both were queued");
    let state = futures_lite::future::block_on(state)
        .expect("the first pump answered")
        .expect("saved");
    assert!(!state.bytes.is_empty());
    assert_eq!(
        futures_lite::future::block_on(value)
            .and_then(Result::ok)
            .map(|v| v.plugin.get()),
        Some(0.75)
    );
}

/// **The parameter reads answer on the main thread**: the catalog lists
/// the probe's parameters, the value is the one written, and the text
/// and parse are the plugin's own (a text it cannot parse is `None`, never a
/// default that looks like an answer).
#[test]
fn the_parameter_reads_answer_on_the_main_thread() {
    let (_unit, handle, _pump) = loaded();
    let catalog = futures_lite::future::block_on(handle.parameter_descriptors())
        .expect("answered")
        .expect("the probe lists");
    assert!(catalog.iter().any(|p| p.id() == ParamId::new(1)));
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
            .and_then(Result::ok)
            .map(|v| v.plugin.get()),
        Some(0.75)
    );
    let text = futures_lite::future::block_on(
        handle.parameter_text(ParamId::new(1), Normalized::of(0.75)),
    );
    assert!(
        matches!(&text, Some(Ok(t)) if t.contains("0.75")),
        "the plugin's own display string: {text:?}"
    );
    assert_eq!(
        futures_lite::future::block_on(
            handle.parameter_value_from_text(ParamId::new(1), "no such value")
        ),
        Some(Err(ParamAskError::Unsupported)),
        "a text the plugin cannot parse leaves the field where it was"
    );
}

/// **A parameter write lands on the plugin** at the head of the next block.
#[test]
fn a_parameter_write_lands_on_the_plugin() {
    let (mut unit, handle, _pump) = loaded();
    handle
        .send_parameter(ParamId::new(1), Normalized::of(0.25))
        .expect("a declared parameter");
    unit.block();
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
            .and_then(Result::ok)
            .map(|v| v.plugin.get()),
        Some(0.25)
    );
}

/// **A read after a write with no block answers the plugin's old value and
/// the new one pending, and a block makes it the plugin's.** The read waits
/// for no block: the plugin reads what it held, the host's record says what
/// was written since.
#[test]
fn a_read_after_a_write_with_no_block_states_the_write_pending() {
    let (mut unit, handle, _pump) = loaded();
    let id = ParamId::new(1);
    let read = || {
        futures_lite::future::block_on(handle.parameter_value(id))
            .and_then(Result::ok)
            .expect("a declared parameter")
    };
    assert_eq!(read(), PluginValue::new(Normalized::of(0.75)));
    handle
        .send_parameter(id, Normalized::of(0.25))
        .expect("a declared parameter");
    assert_eq!(
        read(),
        PluginValue {
            plugin: Normalized::of(0.75),
            pending: Some(Normalized::of(0.25)),
        },
        "no block has run: the plugin still holds the old value"
    );
    unit.block();
    assert_eq!(read(), PluginValue::new(Normalized::of(0.25)));
}

/// **A save after a write with no block states the write in `pending`, and
/// a block makes it the plugin's.** The bytes are the plugin's as it holds
/// it (the chunk of this probe does not follow its parameters); the write is
/// beside them, and a state restored with it replays it.
#[test]
fn a_save_after_a_write_with_no_block_states_the_write_pending() {
    let (mut unit, handle, _pump) = loaded();
    let id = ParamId::new(1);
    let applied = saved(&handle);
    assert!(
        applied.pending.is_empty(),
        "the load's block applied its write"
    );
    handle
        .send_parameter(id, Normalized::of(0.25))
        .expect("a declared parameter");
    let held = saved(&handle);
    assert_eq!(held.pending, [(id, Normalized::of(0.25))]);
    assert_eq!(held.bytes, applied.bytes, "the plugin has not changed");
    unit.block();
    let after = saved(&handle);
    assert!(after.pending.is_empty(), "the block applied the write");
}

/// **A write to a parameter the plugin does not declare fails at the call**,
/// naming it, from any thread.
#[test]
fn a_write_to_an_unknown_parameter_fails_at_the_call() {
    let (_unit, handle, _pump) = loaded();
    assert_eq!(
        handle.send_parameter(ParamId::new(9_999), Normalized::of(0.5)),
        Err(tutti_plugin_types::ParamWriteError::Undeclared(
            ParamId::new(9_999)
        ))
    );
}

/// **The state saved on the main thread is the plugin's own**: not
/// `Unavailable` (nothing waited) and not empty.
#[test]
fn the_state_saves_on_the_main_thread() {
    let (_unit, handle, _pump) = loaded();
    let state = saved(&handle);
    assert!(!state.bytes.is_empty());
}

/// **A VST2 plugin that advertises the soft bypass and refuses it claims no
/// bypass of its own**: the reference plugin answers `canDo(bypass)` and
/// declines `effSetBypass`, so its node keeps the executor's bypass and the
/// handle writes nothing.
#[test]
fn a_plugin_that_refuses_its_soft_bypass_claims_no_bypass_of_its_own() {
    let (_unit, handle, _pump) = loaded();
    assert_eq!(handle.loaded().own_bypass, None);
    assert_eq!(
        handle.set_bypassed(true),
        tutti_plugin_types::BypassWrite::NoOwnBypass
    );
}

/// **A healthy in-process plugin reads alive, with no refusal and zero
/// block counts, and a `terminate` ends nothing**: there is no process to
/// end.
#[test]
fn a_healthy_in_process_plugin_reads_alive() {
    let (_unit, handle, _pump) = loaded();
    assert!(!handle.is_crashed());
    assert!(matches!(handle.status(), crate::PluginStatus::Alive));
    assert_eq!(
        handle.block_counts(),
        tutti_plugin_types::PipelineCounts::default()
    );
    handle.terminate(tutti_plugin_types::TerminationReason::Hung {
        blocks: 16,
        held: std::time::Duration::from_secs(5),
    });
    assert!(
        matches!(handle.status(), crate::PluginStatus::Alive),
        "there is no process to end"
    );
}
/// **An off-main advisory is accepted at once, before any tick has run, and
/// a burst of them is one queued job each**: the render mode and the automation
/// mode answer acceptance from a thread that is not the main one while the
/// collector has never run, and the first tick runs two jobs for the six calls.
/// What the plugin sees at that tick is the newest mode
/// (`vst2_in_process_render_mode`).
#[test]
fn an_off_main_advisory_is_accepted_at_once_and_a_burst_is_one_job() {
    let (collector, work) = MainWork::new();
    let (_unit, handle) = load(&work);
    let answers = std::thread::spawn(move || {
        let modes = [
            RenderMode::Offline,
            RenderMode::Realtime,
            RenderMode::Offline,
        ];
        let automation = [
            AutomationMode::Reading,
            AutomationMode::Writing,
            AutomationMode::Off,
        ];
        (
            modes.map(|mode| handle.announce_render_mode(mode)),
            automation.map(|mode| handle.set_automation_mode(mode)),
        )
    })
    .join()
    .expect("the job returns");
    assert_eq!(answers, ([true; 3], [Ok(()), Ok(()), Ok(())]));
    assert_eq!(collector.run(main_thread()), 2, "one job per advisory");
    assert_eq!(collector.run(main_thread()), 0, "nothing is owed after it");
}

/// **The questions stay pending until the first pump answers them**: the
/// catalog, the text and the parse are asked before any tick and answered by
/// the pump that comes, as a served plugin's are by its reply.
#[test]
fn an_unpumped_main_thread_answers_the_questions_at_its_first_pump() {
    let (collector, work) = MainWork::new();
    let (_unit, handle) = load(&work);
    let (catalog, text, from_text) = std::thread::spawn(move || {
        (
            handle.parameter_descriptors(),
            handle.parameter_text(ParamId::new(1), Normalized::of(0.75)),
            handle.parameter_value_from_text(ParamId::new(1), "0.5"),
        )
    })
    .join()
    .expect("the job returns");
    // Asked before any pump: nothing has answered yet.
    let mut text = std::pin::pin!(text);
    assert_eq!(
        futures_lite::future::block_on(futures_lite::future::poll_once(&mut text)),
        None,
        "pending, not refused"
    );
    collector.run(main_thread());
    assert!(
        futures_lite::future::block_on(catalog)
            .and_then(Result::ok)
            .is_some_and(|list| list.iter().any(|p| p.id() == ParamId::new(1)))
    );
    assert!(matches!(
        futures_lite::future::block_on(text),
        Some(Ok(t)) if t.contains("0.75")
    ));
    // The probe declines `effString2Parameter` unless its switch is set, so
    // the pumped parse answers that the plugin has no parse for the text.
    assert_eq!(
        futures_lite::future::block_on(from_text),
        Some(Err(ParamAskError::Unsupported))
    );
}
