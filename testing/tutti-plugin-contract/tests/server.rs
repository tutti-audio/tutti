//! The mode and the transcript through the plugin-server, a separate process:
//! the mode goes in as state, the transcript comes out as state, a parameter
//! reads as a parameter. The server picks the format from the path's
//! extension, so VST3 goes by its `.vst3` bundle.
//!
//! Needs `cargo build -p tutti-plugin-server --no-default-features --features
//! clap,vst3` first. VST2 is not here: the server does not serve it (its
//! `AEffect` fuses editor and audio), and its in-process
//! hosting is the contract's own `hostings`.

use std::path::PathBuf;
use tutti_fixtures::{block_on, main_thread};

use tutti_buffers::FloatWidth;
use tutti_plugin::PluginClient;
use tutti_plugin_contract::spec::{self, Mode, Param};
use tutti_plugin_contract::{
    Active, BLOCK, Clap, Format, RATE, Render, Shell, Transcript, Vst3, Vst3Cpp,
    assert_requires_process_write, bundle_of, clap_path, gesture_edits,
    live_controllers_reach_the_plugins_learn, patch_mode, prepare, select, select_table,
    table_changes_reach_the_app, vst3_cpp_module, vst3_module,
};
use tutti_plugin_ipc::{Ipc, IpcConfig, IpcEvent, Launched};
use tutti_plugin_types::{
    Editor, IpcError, IpcResult, Lifecycle, LoadStage, MainThreadMarker, ParamEdit, SampleRate,
};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// A served plugin, through the bridge: its state calls are answered at the
/// server's reply, which the shell waits for.
struct Served<'a>(pub &'a mut tutti_plugin_ipc::IpcController);

impl std::fmt::Debug for Served<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served").finish_non_exhaustive()
    }
}

impl Shell for Served<'_> {
    fn driven(&mut self) -> &mut dyn tutti_plugin_types::Driven {
        self.0
    }

    fn edit_passes(&mut self) -> &mut dyn tutti_plugin_types::EditPasses {
        self.0
    }

    fn save_project(&mut self) -> tutti_plugin_types::PluginResult<Vec<u8>> {
        block_on((*self.0).save_state(tutti_plugin_types::StateUse::Project))
            .unwrap_or(Err(tutti_plugin_types::StateError::PluginCrashed))
            .map(|state| state.bytes)
            .map_err(tutti_plugin_types::PluginError::StateFailed)
    }

    fn load_project(&mut self, bytes: &[u8]) -> tutti_plugin_types::PluginResult<()> {
        (*self.0)
            .load_state(bytes)
            .and_then(|answer| {
                block_on(answer).unwrap_or(Err(tutti_plugin_types::StateError::PluginCrashed))
            })
            .map_err(tutti_plugin_types::PluginError::StateFailed)
    }

    fn has_editor(&mut self, main: tutti_plugin_types::MainThreadMarker) -> bool {
        tutti_plugin_types::Driven::wiring(&*self.0, main)
            .features
            .contains(tutti_plugin_types::Features::EDITOR)
    }
}

/// The plugin's own value of `level`, asked of the server: the figure the plugin
/// holds, with the host's write the server has not answered for beside it.
fn level_of(controller: &tutti_plugin_ipc::IpcController) -> Option<Normalized> {
    block_on(controller.parameter_value(Param::Level.id()))
        .and_then(Result::ok)
        .map(|value| value.plugin)
}

/// The state the plugin saves for a project, waited for.
fn saved(handle: &tutti_plugin_host::PluginHandle) -> tutti_plugin_types::PluginState {
    block_on(handle.save_state(tutti_plugin_types::StateUse::Project))
        .expect("answered")
        .expect("saves")
}

/// The plugin at `path` loaded in process, with its node's client and its handle.
fn load_in_process<F: Format>(
    path: PathBuf,
) -> (
    tutti_plugin_host::InProcessClient<F::L>,
    tutti_plugin_host::PluginHandle,
)
where
    F::L: tutti_plugin_types::InProcess + 'static,
    <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
{
    tutti_plugin_host::load_client::<F::L, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(path),
        SampleRate::SR_48K,
    )
    .unwrap_or_else(|_| panic!("{}: loads", F::NAME))
}

fn through_server<F: Format>(path: PathBuf) {
    // SAFETY: set before any thread of this test reads it.
    unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
    let client = PluginClient::new(
        IpcConfig::new(),
        tutti_fixtures::executor(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(path)),
        tutti_plugin_types::SampleRate::SR_48K,
    )
    .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
    let handle = client.handle();
    let pid = handle.server_pid().expect("the plugin lives in a server");
    assert_ne!(pid, std::process::id(), "a process other than this one");

    // The tables the plugin declared ride the load reply.
    tutti_plugin_contract::assert_tables::<F>(handle.loaded(), "served");

    let state = saved(&handle).bytes;
    let blob = patch_mode(F::extract_blob(&state), Mode::Level);
    assert_eq!(
        block_on(
            handle
                .load_state(&F::embed_blob(&state, &blob))
                .expect("sent")
        ),
        Some(Ok(())),
        "loads"
    );

    let saved = saved(&handle).bytes;
    let after = Transcript::parse(&F::extract_blob(&saved));
    assert_eq!(after.mode, Mode::Level.index(), "the mode crossed");
    // The mirror a session reads: its load-time read of the served plugin's values.
    let (mut mirror, read) = tutti_plugin_host::PluginParamValues::start(&handle);
    mirror.land(
        futures_lite::future::block_on(std::future::IntoFuture::into_future(read))
            .expect("the served plugin lists its parameters"),
    );
    let level = mirror
        .get(ParamId::new(Param::Level.id().get()))
        .flatten()
        .map(|v| v.get());
    assert_eq!(level, Some(0.5), "a parameter read across the boundary");

    // The wiring a served handle answers is the load reply's table until the
    // server pushes another: the format's own declared table.
    assert_eq!(
        handle.wiring(main_thread()).assignments,
        F::SURFACE.midi_tables.first(),
        "{}: the declared table, seeded by the load reply",
        F::NAME
    );

    // A load the plugin cannot take answers the spec's variant, as in process.
    for id in spec::unlisted_ids(F::SURFACE.preset_ids) {
        assert_eq!(
            block_on(handle.load_preset(&id).expect("sent")),
            Some(Err(F::SURFACE.unlisted_preset)),
            "{}: the answer to the unlisted {id:?}, across the boundary",
            F::NAME
        );
    }

    // The conversion is the format's, asked across the boundary: each figure is
    // the spec's for the format (`spec::Tone`), never a line the client draws.
    let tone = F::SURFACE.tone;
    for (i, &n) in spec::TONE_AT.iter().enumerate() {
        let any = &handle;
        let plain = futures_lite::future::block_on(
            any.parameter_plain(Param::Tone.id(), Normalized::of(n)),
        )
        .expect("the server answers")
        .ok();
        let want = tone.plain.map(|p| p[i]);
        match (plain, want) {
            (Some(got), Some(want)) => {
                assert!(
                    (got - want).abs() <= want.abs() * 1e-12,
                    "{}: tone plain at {n} across the boundary: got {got}, want {want}",
                    F::NAME
                );
                let back =
                    futures_lite::future::block_on(any.parameter_normalized(Param::Tone.id(), got))
                        .expect("the server answers")
                        .expect("a plain value converts back");
                assert!(
                    (back.get() - n).abs() < 1e-9,
                    "{}: {back:?} is not {n}",
                    F::NAME
                );
            }
            (None, None) => {}
            (got, want) => panic!("{}: tone plain at {n}: got {got:?}, want {want:?}", F::NAME),
        }
    }
}

#[test]
fn clap_mode_and_transcript_cross_the_process_boundary() {
    through_server::<Clap>(clap_path());
}

#[test]
fn vst3_mode_and_transcript_cross_the_process_boundary() {
    through_server::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_mode_and_transcript_cross_the_process_boundary() {
    through_server::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
}

/// No editor in these tests: the served plugin is driven through `Ipc` alone.
fn no_editor(
    _: MainThreadMarker,
    _: &tutti_plugin_types::MainWorkHandle,
    plugin: &tutti_plugin_types::PluginRef,
    _: tutti_plugin_types::PluginFormat,
) -> IpcResult<Box<dyn Editor>> {
    Err(IpcError::LoadFailed {
        path: Some(plugin.path().to_path_buf()),
        stage: LoadStage::Opening,
        reason: "these tests load no editor".into(),
    })
}

/// A served plugin, loaded and not yet active.
fn launched<F: Format>(path: PathBuf) -> Ipc {
    // SAFETY: set before any thread of this test reads it.
    unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
    let Launched { ipc, .. } = Ipc::launch(
        IpcConfig::new(),
        &tutti_plugin_ipc::LoadRequest {
            origin: &tutti_plugin_types::PluginRef::file(path),
            format: F::FORMAT,
            rate: SampleRate::of(RATE),
            restore: None,
        },
        Some(tutti_plugin_ipc::EditorLoader::new(
            no_editor,
            tutti_fixtures::detached_work(),
        )),
        tutti_fixtures::executor(),
    )
    .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
    ipc
}

/// A served plugin, active: its parameter edits are heard through the bridge's
/// listener (`Ipc::forward_events`), as the plugin node hears them.
fn served<F: Format>(
    path: PathBuf,
) -> (Active<Ipc>, std::sync::Arc<tutti_rt::Mutex<Vec<ParamEdit>>>) {
    let ipc = launched::<F>(path);
    let heard = std::sync::Arc::new(tutti_rt::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&heard);
    ipc.forward_events(Some(std::sync::Arc::new(move |event| {
        if let IpcEvent::ParameterChanged { edit } = event {
            sink.lock().push(edit);
        }
    })));
    let active = Active::activate(ipc, prepare(RATE, BLOCK, FloatWidth::F32))
        .unwrap_or_else(|(_, why)| panic!("{}: the served plugin activates: {why:?}", F::NAME));
    (active, heard)
}

/// A hang guard for a loop that runs until an event: generous, so a loaded
/// runner never trips it, and failing a loop whose event never comes.
struct HangGuard {
    until: tutti_platform::Instant,
}

impl HangGuard {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

    fn new() -> Self {
        Self {
            until: tutti_platform::Instant::now() + Self::LIMIT,
        }
    }

    fn check(&self, what: &str) {
        assert!(tutti_platform::Instant::now() < self.until, "{what}");
    }
}

/// A gesture the plugin makes in the server crosses the wire as the spec's four
/// edits, in order, begin to end, each with its value: the same figures the
/// in-process case reads ([`gesture_edits`]), here from the process the plugin
/// lives in.
fn a_served_gesture_arrives_in_order<F: Format>(path: PathBuf) {
    let (mut a, heard) = served::<F>(path);
    select::<F, _>(
        &mut Served(a.controller_mut()),
        if F::SURFACE.selects_editor {
            spec::EDITOR_TIDY
        } else {
            0
        },
        spec::NOTICE_GESTURE_ON_LOAD,
    );
    // CLAP's plugin says it from `process`, so blocks run while the host waits.
    let guard = HangGuard::new();
    while heard.lock().len() < gesture_edits().len() {
        guard.check("the gesture never arrived");
        a.silent(BLOCK);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Anything else the server sent before its answer to a control request has
    // arrived by then: the control connection is one ordered stream.
    a.silent(BLOCK);
    Served(a.controller_mut()).save_project().expect("saves");
    assert_eq!(
        *heard.lock(),
        gesture_edits(),
        "{}: the gesture across the wire",
        F::NAME
    );
}

/// **A host gesture crosses the wire and reaches the plugin in the server as it
/// reaches one in process**: begin, the latest value, end on a helper parameter,
/// nothing for an automatable one, and `NotDefined` at the call for it.
fn a_served_host_gesture_reaches_the_plugin_in_order<F: Format>(path: PathBuf) {
    use tutti_plugin_types::{EditOutcome, ParamRole};
    let (mut a, _heard) = served::<F>(path);
    let helper = spec::HELPER_ID;
    let level = Param::Level.id();
    let c = a.controller();
    assert_eq!(
        c.edit(ParamEdit::Begin(level), ParamRole::Other),
        EditOutcome::NotDefined,
        "{}: an automatable parameter has no host gesture, said at the call",
        F::NAME
    );
    for edit in [
        ParamEdit::Begin(helper),
        ParamEdit::change(helper, Normalized::of(0.25)),
        ParamEdit::change(helper, Normalized::of(0.75)),
        ParamEdit::End(helper),
    ] {
        assert_eq!(c.edit(edit, ParamRole::Helper), EditOutcome::Queued);
    }
    // The control connection is one ordered stream: the server has posted the
    // steps before it answers the save, and drains them on its main loop.
    let guard = HangGuard::new();
    let seen: Vec<_> = loop {
        guard.check("the host gesture never reached the plugin");
        let t = tutti_plugin_contract::transcript::<F, _>(&mut Served(a.controller_mut()));
        let seen: Vec<_> = t
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e.kind,
                    tutti_plugin_contract::Kind::HostBegin
                        | tutti_plugin_contract::Kind::HostValue
                        | tutti_plugin_contract::Kind::HostEnd
                )
            })
            .map(|e| (e.kind, e.id, e.value))
            .collect();
        if seen
            .last()
            .is_some_and(|&(kind, ..)| kind == tutti_plugin_contract::Kind::HostEnd)
        {
            break seen;
        }
        a.silent(BLOCK);
    };
    // The server drains between the steps it has received, so the values it
    // heard are some of those sent, the last of them the final one; the begin
    // is first and the end last.
    let id = helper.get();
    let (begin, rest) = seen.split_first().expect("a begin");
    let (end, values) = rest.split_last().expect("an end");
    assert_eq!(*begin, (tutti_plugin_contract::Kind::HostBegin, id, 0.0));
    assert_eq!(*end, (tutti_plugin_contract::Kind::HostEnd, id, 0.0));
    assert!(
        values
            .iter()
            .all(|&(kind, i, _)| kind == tutti_plugin_contract::Kind::HostValue && i == id),
        "{}: only the helper's values between the ends: {seen:?}",
        F::NAME
    );
    assert_eq!(
        values.last().map(|v| v.2),
        Some(0.75),
        "{}: the last value sent is the last heard",
        F::NAME
    );
}

#[test]
fn vst3_host_gesture_reaches_the_served_plugin_in_order() {
    a_served_host_gesture_reaches_the_plugin_in_order::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_host_gesture_reaches_the_served_plugin_in_order() {
    a_served_host_gesture_reaches_the_plugin_in_order::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
}

#[test]
fn clap_host_gesture_is_not_defined_for_a_served_plugin() {
    use tutti_plugin_types::{EditOutcome, ParamRole};
    let (a, _heard) = served::<Clap>(clap_path());
    assert_eq!(
        a.controller()
            .edit(ParamEdit::Begin(Param::Level.id()), ParamRole::Other),
        EditOutcome::NotDefined,
        "CLAP defines no host gesture (ext/params.h, scenario II)"
    );
}

/// **What a plugin says while it takes parameters outside a block crosses the
/// wire as what it says in a block**: CLAP's plugin raises its gesture from
/// `params.flush` too, and no block runs here. A write and a read of the plugin
/// send the write as a flush; the gesture it raises arrives in order.
#[test]
fn clap_gesture_from_a_flush_crosses_the_process_boundary_in_order() {
    let (mut a, heard) = served::<Clap>(clap_path());
    select::<Clap, _>(
        &mut Served(a.controller_mut()),
        0,
        spec::NOTICE_GESTURE_ON_LOAD,
    );
    a.controller()
        .set_parameter_value(Param::Level.id(), Normalized::of(0.5))
        .expect("a declared parameter");
    // The read, asked as an answer, sends the write ahead of itself, as a flush.
    drop(a.controller().parameter_value(Param::Level.id()));
    tutti_fixtures::wait_until(
        "the gesture the flush raised to arrive",
        HangGuard::LIMIT,
        || heard.lock().len() >= gesture_edits().len(),
    );
    assert_eq!(*heard.lock(), gesture_edits());
}

/// **A `REQUIRES_PROCESS` write on a served plugin no block has run is stated
/// pending by a read and a save, a load replays it, and one block applies it**:
/// the in-process case's figures and oracle, from the process the plugin lives in.
#[test]
fn clap_requires_process_write_is_stated_pending_until_a_block_across_the_process_boundary() {
    use tutti_plugin_types::StateUse;
    let (mut a, _) = served::<Clap>(clap_path());
    let observed = |a: &Active<Ipc>| {
        let c = a.controller();
        let value = block_on(c.parameter_value(Param::Aux.id()))
            .expect("answered")
            .expect("a declared parameter");
        let state = block_on(c.save_state(StateUse::Project))
            .expect("answered")
            .expect("saves");
        (value.wanted().get(), state)
    };
    let check = |a: &Active<Ipc>, blocks| {
        let (wanted, state) = observed(a);
        assert_requires_process_write::<Clap>(Some(wanted), &state.bytes, &state.pending, blocks);
        state
    };
    a.controller()
        .set_parameter_value(Param::Aux.id(), Normalized::of(spec::WRITE))
        .expect("a declared, writable parameter");
    let state = check(&a, 0);
    let c = a.controller();
    block_on(c.load_state(&state.bytes).expect("sent"))
        .expect("answered")
        .expect("loads");
    for &(id, value) in &state.pending {
        c.set_parameter_value(id, value).expect("replays");
    }
    check(&a, 0);
    a.silent(BLOCK);
    // The block and the control connection are two wires: wait, as a hang guard
    // only, for the server to have taken the block's write.
    tutti_fixtures::wait_until("the block's write to apply", HangGuard::LIMIT, || {
        observed(&a).1.pending.is_empty()
    });
    check(&a, 1);
}

/// **A served plugin's changed controller table reaches the app unasked**: the
/// in-process case's body, over the production driver, from the process the plugin
/// lives in. The server's news pushes the table and the client raises the request
/// the driver's step turns into the notice; the wait is for that notice and only
/// guards a hang.
///
/// Spec: vst3.IMidiMapping.getMidiControllerAssignment, vst3.IComponentHandler.restartComponent, tutti.midimap.notice#1
fn a_served_changed_table_reaches_the_app_unasked<F: Format>(path: PathBuf) {
    table_changes_reach_the_app::<F, _>(launched::<F>(path), |lifecycle, table| {
        let Lifecycle::Active { controller, .. } = lifecycle else {
            panic!("{}: the served plugin is active", F::NAME);
        };
        let mut served = Served(controller);
        select_table::<F, _>(&mut served, table);
        // The control connection is one ordered stream: what the server sent
        // before this answer has arrived.
        served.save_project().expect("saves");
    });
}

#[test]
fn vst3_changed_table_reaches_the_app_unasked_across_the_process_boundary() {
    a_served_changed_table_reaches_the_app_unasked::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_changed_table_reaches_the_app_unasked_across_the_process_boundary() {
    a_served_changed_table_reaches_the_app_unasked::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
}

/// **A served plugin's own MIDI learn is told every unmapped live controller of a block**:
/// the in-process case's body over the production driver, forwarded by the
/// server on its own main. `aux` is the plugin's own value, asked of the server.
///
/// Spec: vst3.IMidiLearn.onLiveMIDIControllerInput, tutti.ext-vst3-midi-learn#3
fn a_served_plugins_own_midi_learn_is_told_every_live_controller<F: Format>(path: PathBuf) {
    live_controllers_reach_the_plugins_learn::<F, _>(launched::<F>(path), false, |lifecycle| {
        let Lifecycle::Active { controller, .. } = lifecycle else {
            panic!("{}: the served plugin is active", F::NAME);
        };
        block_on(controller.parameter_value(Param::Aux.id()))
            .expect("answered")
            .expect("a declared parameter")
            .plugin
            .get()
    });
}

#[test]
fn vst3_cpp_own_midi_learn_is_told_every_live_controller_across_the_process_boundary() {
    a_served_plugins_own_midi_learn_is_told_every_live_controller::<Vst3Cpp>(bundle_of(
        &vst3_cpp_module(),
    ));
}

/// A parameter value keeps its width across the wire: 0.3, which an `f32`
/// cannot hold, is read back as sent (the wire carried an `f32` before version
/// 31, which returned 0.30000001192092896).
fn a_served_value_keeps_its_f64_width<F: Format>(path: PathBuf) {
    const SENT: f64 = 0.3;
    assert_ne!(
        f64::from(SENT as f32),
        SENT,
        "the value must not fit an f32, or the test cannot tell"
    );
    let (mut a, _) = served::<F>(path);
    let before = level_of(a.controller());
    assert_ne!(
        before.map(Normalized::get),
        Some(SENT),
        "{}: a write to see",
        F::NAME
    );
    a.controller()
        .set_parameter_value(Param::Level.id(), Normalized::of(SENT))
        .expect("a declared, writable parameter");
    // A control-side write reaches the plugin at the head of a block after the
    // server's main thread has read it, not in step with a particular block:
    // it travels on the control connection and the blocks on the audio one.
    // So blocks run until the value has moved, and the
    // value it moved to is the one checked.
    let guard = HangGuard::new();
    let mut got = before;
    while got == before {
        guard.check("the value never moved");
        a.silent(BLOCK);
        got = level_of(a.controller());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        got.map(Normalized::get),
        Some(SENT),
        "{}: the value read back",
        F::NAME
    );
}

/// **A write to the read-only parameter on the realtime route is not applied by
/// the server**: `IpcController::set_parameter_value` sends it with the next block
/// (the client checks only that the plugin declares it), and the server's own
/// `Writes::set_parameter` refuses it. The plugin's record of what the host sent has an event for `level`, the
/// writable write sent the same way, and none for the meter.
fn a_read_only_write_on_the_realtime_route_is_not_applied<F: Format>(path: PathBuf) {
    use tutti_plugin_contract::Kind;

    let (mut a, _) = served::<F>(path);
    a.controller()
        .set_parameter_value(Param::Meter.id(), Normalized::of(spec::WRITE))
        .expect("a declared parameter");
    a.controller()
        .set_parameter_value(Param::Level.id(), Normalized::of(spec::WRITE))
        .expect("a declared parameter");
    // The writes ride the next block, or a read's flush on the audio
    // connection: blocks run until the writable one has landed.
    let guard = HangGuard::new();
    let mut level = level_of(a.controller());
    while level.map(Normalized::get) != Some(spec::WRITE) {
        guard.check("the writable write never landed");
        a.silent(BLOCK);
        level = level_of(a.controller());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        level.map(Normalized::get),
        Some(spec::WRITE),
        "{}: the positive control",
        F::NAME
    );
    // The read can come back before a block has run on the plugin's side, so the
    // record may lack the write yet: one more block, then the record.
    a.silent(BLOCK);
    let state = Served(a.controller_mut()).save_project().expect("saves");
    let t = Transcript::parse(&F::extract_blob(&state));
    assert!(
        t.of(Kind::Param).any(|e| e.id == Param::Level.id().get()),
        "{}: the record shows the writable write",
        F::NAME
    );
    assert!(
        t.of(Kind::Param).all(|e| e.id != Param::Meter.id().get()),
        "{}: the server applied a read-only write: {:?}",
        F::NAME,
        t.events
    );
}

#[test]
fn clap_read_only_write_on_the_realtime_route_is_not_applied() {
    a_read_only_write_on_the_realtime_route_is_not_applied::<Clap>(clap_path());
}

#[test]
fn vst3_read_only_write_on_the_realtime_route_is_not_applied() {
    a_read_only_write_on_the_realtime_route_is_not_applied::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_read_only_write_on_the_realtime_route_is_not_applied() {
    a_read_only_write_on_the_realtime_route_is_not_applied::<Vst3Cpp>(
        bundle_of(&vst3_cpp_module()),
    );
}

#[test]
fn clap_gesture_crosses_the_process_boundary_in_order() {
    a_served_gesture_arrives_in_order::<Clap>(clap_path());
}

#[test]
fn vst3_gesture_crosses_the_process_boundary_in_order() {
    a_served_gesture_arrives_in_order::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_gesture_crosses_the_process_boundary_in_order() {
    a_served_gesture_arrives_in_order::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
}

#[test]
fn clap_value_keeps_its_f64_width_across_the_process_boundary() {
    a_served_value_keeps_its_f64_width::<Clap>(clap_path());
}

#[test]
fn vst3_value_keeps_its_f64_width_across_the_process_boundary() {
    a_served_value_keeps_its_f64_width::<Vst3>(bundle_of(&vst3_module()));
}

#[test]
fn vst3_cpp_value_keeps_its_f64_width_across_the_process_boundary() {
    a_served_value_keeps_its_f64_width::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
}

/// The shared plugin's `IMidiMapping` (CC 74 on channel 0 to `level`) applied by
/// the plugin node, with the real plugin: a MIDI 2.0 Control Change reaches it as
/// a `level` point of the word over the full 32-bit scale (M2-115), and the plugin
/// holds that level.
mod node_midi_map {
    use super::*;
    use tutti_buffers::{MaxBlock, Planes};
    use tutti_graph::{
        EventCapacity, EventInletNode, EventInletWriter, GraphBuilder, Renderer, Stamp,
    };
    use tutti_plugin::{Bound, PluginClient};
    use tutti_plugin_contract::Kind;
    use tutti_plugin_host::PluginHandle;
    use tutti_plugin_types::ChannelLayout;
    use tutti_units::{Messages, Samples};

    /// The word of the Control Change sent: a quarter of the 32-bit scale.
    const WORD: u32 = 0x4000_0000;

    fn expected() -> f64 {
        f64::from(WORD) / f64::from(u32::MAX)
    }

    fn cc74() -> tutti_ump::Ump {
        tutti_fixtures::midi::cc(
            tutti_ump::MidiChannel::of(0),
            tutti_ump::CCNumber::BRIGHTNESS,
            WORD,
        )
    }

    /// What the plugin recorded of `level`: the points it was handed and the
    /// level it holds.
    fn level_points<F: Format>(handle: &PluginHandle) -> (Vec<f64>, f64) {
        let state = saved(handle).bytes;
        let t = Transcript::parse(&F::extract_blob(&state));
        let points = t
            .of(Kind::Param)
            .filter(|e| e.id == Param::Level.id().get())
            .map(|e| e.value)
            .collect();
        (points, t.level)
    }

    /// A bound client as the only node of a graph, with an event inlet.
    fn graph(client: PluginClient<Bound>) -> (Renderer, EventInletWriter, usize) {
        let (inputs, outputs) = (client.inputs(), client.outputs());
        let layout = |n: usize| ChannelLayout::from_count(u16::try_from(n).expect("a few ports"));
        let mut g = GraphBuilder::new(layout(inputs), layout(outputs));
        let (key, _controls) = g.add_with_controls(client);
        g.pipe_input(key).pipe_output(key);
        let (inlet, writer) = EventInletNode::pair(EventCapacity::of(256));
        let from = g.add(inlet);
        g.connect_events(from, 0, key, 0);
        let prepare =
            tutti_graph_node::Prepare::new(SampleRate::of(RATE), MaxBlock::of(Samples::new(BLOCK)));
        (
            g.renderer(prepare).expect("a one-plugin graph compiles"),
            writer,
            inputs,
        )
    }

    fn render(renderer: &mut Renderer, inputs: usize) {
        let silence = vec![0.0f32; BLOCK];
        let refs: Vec<&[f32]> = (0..inputs).map(|_| silence.as_slice()).collect();
        renderer.render_input(Planes::new(&refs).expect("planes"));
    }

    /// Sends the controller and renders until the plugin has recorded a `level`
    /// point: the served pipeline delivers a block or two late.
    fn drive<F: Format>(client: PluginClient<Bound>, handle: &PluginHandle) -> (Vec<f64>, f64) {
        let (mut renderer, mut writer, inputs) = graph(client);
        writer.push(Stamp::NextBlock, cc74()).expect("room");
        let guard = HangGuard::new();
        loop {
            guard.check("the controller never reached the plugin as a parameter");
            render(&mut renderer, inputs);
            let (points, level) = level_points::<F>(handle);
            if !points.is_empty() {
                return (points, level);
            }
        }
    }

    fn unpumped<F: Format>(path: PathBuf) {
        // SAFETY: set before any thread of this test reads it.
        unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
        let client = PluginClient::new(
            IpcConfig::new(),
            tutti_fixtures::executor(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(path)),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
        let handle = client.handle();
        // The live node, then a fork of it: neither is ever pumped, so the
        // table is the load-time wiring's.
        let fork = client
            .fork_instance(tutti_fixtures::tempo())
            .expect("forks");
        let fork_handle = fork.handle();
        let live = client.bind(tutti_fixtures::tempo());
        let (points, level) = drive::<F>(live, &handle);
        assert!(
            points.iter().all(|p| (p - expected()).abs() < 1e-6),
            "{}: served, the points are {points:?}, want {}",
            F::NAME,
            expected()
        );
        assert!(
            (level - expected()).abs() < 1e-6,
            "{}: the plugin holds {level}",
            F::NAME
        );
        let (points, level) = drive::<F>(fork, &fork_handle);
        assert!(
            points.iter().all(|p| (p - expected()).abs() < 1e-6),
            "{}: a fork that is never pumped: {points:?}",
            F::NAME
        );
        assert!(
            (level - expected()).abs() < 1e-6,
            "{}: the fork holds {level}",
            F::NAME
        );
    }

    /// A client over `path` served by a plugin server.
    fn served_client<F: Format>(path: PathBuf) -> PluginClient<tutti_plugin::Unbound> {
        // SAFETY: set before any thread of this test reads it.
        unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
        PluginClient::new(
            IpcConfig::new(),
            tutti_fixtures::executor(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(path)),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME))
    }

    /// What the plugin recorded of `aux`: the points it was handed.
    fn aux_points<F: Format>(handle: &PluginHandle) -> Vec<f64> {
        let state = saved(handle).bytes;
        let t = Transcript::parse(&F::extract_blob(&state));
        t.of(Kind::Param)
            .filter(|e| e.id == Param::Aux.id().get())
            .map(|e| e.value)
            .collect()
    }

    /// The controller of [`spec::APP_ENTRY`], on its channel.
    fn app_controller() -> tutti_ump::Ump {
        tutti_fixtures::midi::cc(
            tutti_ump::MidiChannel::of(2),
            tutti_ump::CCNumber::new(21).expect("a controller"),
            WORD,
        )
    }

    /// The distinct `aux` points the plugin recorded once the host translated the
    /// app's entry, served: the app's map written to the node's translation, the
    /// controller driven through a graph.
    fn served_app_points<F: Format>(path: PathBuf) -> Vec<f64> {
        let client = served_client::<F>(path);
        let handle = client.handle();
        client
            .controls()
            .midi_translation()
            .write_app(&[spec::APP_ENTRY]);
        let (mut renderer, mut writer, inputs) = graph(client.bind(tutti_fixtures::tempo()));
        writer
            .push(Stamp::NextBlock, app_controller())
            .expect("room");
        let guard = HangGuard::new();
        loop {
            guard.check("the app's entry never reached the served plugin as a parameter");
            render(&mut renderer, inputs);
            let points = aux_points::<F>(&handle);
            if !points.is_empty() {
                return distinct(points);
            }
        }
    }

    /// [`served_app_points`], in process: the same map written to the same
    /// translation, the controller driven through the node.
    fn in_process_app_points<F: Format>(path: PathBuf) -> Vec<f64>
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        let (client, handle) = load_in_process::<F>(path);
        client.midi_translation().write_app(&[spec::APP_ENTRY]);
        one_block_with(client, app_controller());
        distinct(aux_points::<F>(&handle))
    }

    /// One block of the node over `client`, with `ump` at frame 3 of its event
    /// input.
    fn one_block_with<L>(client: tutti_plugin_host::InProcessClient<L>, ump: tutti_ump::Ump)
    where
        L: tutti_plugin_types::InProcess + 'static,
        L::Processor: 'static,
    {
        use tutti_node_contract::Direct;
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let port = tutti_graph_node::Node::shape(&*unit.node)
            .event_input(0)
            .expect("an event input");
        unit.events(
            port,
            &[tutti_graph_node::Event::midi(
                tutti_graph_node::Offset::of(Samples::new(3), Samples::new(BLOCK)),
                ump,
            )],
        );
        unit.block();
    }

    fn distinct(mut points: Vec<f64>) -> Vec<f64> {
        points.dedup_by(|a, b| a == b);
        points
    }

    /// **tutti.midimap.translate#4: the app's map is translated by the host, in
    /// both hostings, and the same map gives the same points in process and
    /// served.** CC 21 on channel 2 reaches the plugin as an `aux` point of the
    /// word over the full 32-bit scale, whatever the format's own table.
    ///
    /// Spec: tutti.midimap.translate#4
    fn the_apps_map_is_translated_the_same_in_process_and_served<F: Format>(path: PathBuf)
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        let in_process = in_process_app_points::<F>(path.clone());
        let served = served_app_points::<F>(path);
        assert_eq!(
            in_process.len(),
            1,
            "{}: in process: {in_process:?}",
            F::NAME
        );
        assert!(
            (in_process[0] - expected()).abs() < 1e-6,
            "{}: in process: {in_process:?}",
            F::NAME
        );
        assert_eq!(in_process, served, "{}: the same points served", F::NAME);
    }

    #[test]
    fn the_apps_map_is_translated_the_same_in_process_and_served_for_vst3() {
        the_apps_map_is_translated_the_same_in_process_and_served::<Vst3>(
            bundle_of(&vst3_module()),
        );
    }

    #[test]
    fn the_apps_map_is_translated_the_same_in_process_and_served_for_clap() {
        the_apps_map_is_translated_the_same_in_process_and_served::<Clap>(clap_path());
    }

    /// A program change on channel 2, which no table maps.
    fn program_change() -> tutti_ump::Ump {
        tutti_fixtures::midi::program_change(tutti_ump::MidiChannel::of(2), 5, None)
    }

    /// The app's entry for a program change on any channel: the host applies it
    /// and cannot translate it.
    fn program_entry() -> tutti_plugin_types::MidiAssignment {
        tutti_plugin_types::MidiAssignment {
            channel: None,
            source: tutti_plugin_types::MidiSource::ProgramChange,
            param: Param::Level.id(),
        }
    }

    /// The entry for a polyphonic pressure on channel 2, which the host cannot
    /// translate either.
    fn poly_entry() -> tutti_plugin_types::MidiAssignment {
        tutti_plugin_types::MidiAssignment {
            channel: Some(tutti_ump::MidiChannel::of(2)),
            source: tutti_plugin_types::MidiSource::PolyPressure,
            param: Param::Level.id(),
        }
    }

    /// A note on, which no table names and the plugin records: the marker that
    /// the block's MIDI reached it.
    fn marker() -> tutti_ump::Ump {
        tutti_fixtures::midi::note_on(tutti_ump::MidiChannel::of(0), 60, 100)
    }

    /// The notes on the plugin recorded.
    fn markers_seen<F: Format>(handle: &PluginHandle) -> usize {
        let state = saved(handle).bytes;
        Transcript::parse(&F::extract_blob(&state))
            .of(Kind::NoteOn)
            .count()
    }

    /// A node under test: its translation, the plugin it hosts and a step that
    /// feeds it messages and renders one block.
    struct Rig {
        translation: tutti_plugin_host::MidiTranslation,
        handle: PluginHandle,
        step: Box<dyn FnMut(&[tutti_ump::Ump])>,
    }

    impl Rig {
        /// Renders until `done`, failing when it never holds.
        fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
            let guard = HangGuard::new();
            while !done(self) {
                guard.check(what);
                (self.step)(&[]);
            }
        }
    }

    /// The node over the plugin in process, on a node of its own.
    fn in_process_rig<F: Format>(path: PathBuf) -> Rig
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        use tutti_node_contract::Direct;
        let (client, handle) = load_in_process::<F>(path);
        let translation = client.midi_translation();
        translation.install();
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let port = tutti_graph_node::Node::shape(&*unit.node)
            .event_input(0)
            .expect("an event input");
        let step = move |messages: &[tutti_ump::Ump]| {
            let events: Vec<_> = messages
                .iter()
                .enumerate()
                .map(|(i, ump)| {
                    tutti_graph_node::Event::midi(
                        tutti_graph_node::Offset::of(Samples::new(3 + i), Samples::new(BLOCK)),
                        *ump,
                    )
                })
                .collect();
            unit.events(port, &events);
            unit.block();
        };
        Rig {
            translation,
            handle,
            step: Box::new(step),
        }
    }

    /// The node over the plugin served, in a graph.
    fn served_rig<F: Format>(path: PathBuf) -> Rig {
        let client = served_client::<F>(path);
        let handle = client.handle();
        let translation = client.controls().midi_translation().clone();
        translation.install();
        let (mut renderer, mut writer, inputs) = graph(client.bind(tutti_fixtures::tempo()));
        let step = move |messages: &[tutti_ump::Ump]| {
            for ump in messages {
                writer.push(Stamp::NextBlock, *ump).expect("room");
            }
            render(&mut renderer, inputs);
        };
        Rig {
            translation,
            handle,
            step: Box::new(step),
        }
    }

    /// **A write is pending until a block takes its table, a later write
    /// supersedes an earlier one, and a message the host cannot translate is
    /// counted once**, in process and served. A map of a program-change entry, a
    /// polyphonic-pressure entry and the app's Control Change entry reads pending
    /// after the write; a block that holds a program change, a polyphonic pressure,
    /// the mapped controller and a program change of group 1 reads it applied and
    /// counts the first two only, and the block's MIDI reaches the plugin (a note on
    /// beside them). Two writes before the next block read the second applied,
    /// which names neither, so a program change and a pressure after it count
    /// nothing.
    ///
    /// Spec: tutti.midimap.set#4, tutti.midimap.translate#3, tutti.midimap.counter#1
    fn a_written_map_is_applied_by_a_block_and_untranslatable_messages_are_counted<F: Format>(
        mut rig: Rig,
    ) {
        let poly = tutti_fixtures::midi::poly_pressure(tutti_ump::MidiChannel::of(2), 60, 1);
        let other_group = tutti_fixtures::midi::program_change(
            tutti_ump::Address {
                group: tutti_ump::MidiGroup::of(1),
                channel: tutti_ump::MidiChannel::of(2),
            },
            5,
            None,
        );
        let first = [program_entry(), poly_entry(), spec::APP_ENTRY];
        let written = rig.translation.write_app(&first);
        assert!(
            !rig.translation.applied().0.has_reached(written),
            "{}: pending with no block",
            F::NAME
        );
        (rig.step)(&[
            program_change(),
            poly,
            app_controller(),
            other_group,
            marker(),
        ]);
        rig.until("the first block never took the table", |rig| {
            rig.translation.applied().0.has_reached(written) && markers_seen::<F>(&rig.handle) == 1
        });
        assert_eq!(rig.translation.applied().1, first, "{}", F::NAME);
        assert_eq!(
            rig.translation.untranslatable(),
            Messages::new(2),
            "{}: the program change and the polyphonic pressure",
            F::NAME
        );

        rig.translation.write_app(&[program_entry(), poly_entry()]);
        let second = [spec::APP_ENTRY];
        let superseding = rig.translation.write_app(&second);
        (rig.step)(&[program_change(), poly, marker()]);
        rig.until("the second write was never taken", |rig| {
            rig.translation.applied().0.has_reached(superseding)
                && markers_seen::<F>(&rig.handle) == 2
        });
        assert_eq!(rig.translation.applied().1, second, "{}", F::NAME);
        assert_eq!(
            rig.translation.untranslatable(),
            Messages::new(2),
            "{}: no entry names a program change or a pressure now",
            F::NAME
        );
    }

    #[test]
    fn a_written_map_is_applied_and_untranslatable_messages_are_counted_in_process_for_vst3() {
        a_written_map_is_applied_by_a_block_and_untranslatable_messages_are_counted::<Vst3>(
            in_process_rig::<Vst3>(bundle_of(&vst3_module())),
        );
    }

    #[test]
    fn a_written_map_is_applied_and_untranslatable_messages_are_counted_in_process_for_clap() {
        a_written_map_is_applied_by_a_block_and_untranslatable_messages_are_counted::<Clap>(
            in_process_rig::<Clap>(clap_path()),
        );
    }

    #[test]
    fn a_written_map_is_applied_and_untranslatable_messages_are_counted_served_for_vst3() {
        a_written_map_is_applied_by_a_block_and_untranslatable_messages_are_counted::<Vst3>(
            served_rig::<Vst3>(bundle_of(&vst3_module())),
        );
    }

    #[test]
    fn a_written_map_is_applied_and_untranslatable_messages_are_counted_served_for_clap() {
        a_written_map_is_applied_by_a_block_and_untranslatable_messages_are_counted::<Clap>(
            served_rig::<Clap>(clap_path()),
        );
    }

    /// **A served fork's node translates the app's entries**: an entry the app set
    /// on the live node (CC 21 on channel 2 to `level`) moves the fork's `level`
    /// through the fork's own translation.
    #[test]
    fn a_served_fork_translates_the_app_entries_on_its_own_node() {
        let client = served_client::<Vst3>(bundle_of(&vst3_module()));
        let entry = tutti_plugin_types::MidiAssignment {
            channel: Some(tutti_ump::MidiChannel::of(2)),
            source: tutti_plugin_types::MidiSource::ControlChange(tutti_ump::U7::of(21)),
            param: Param::Level.id(),
        };
        client.controls().midi_translation().write_app(&[entry]);
        let fork = client
            .fork_instance(tutti_fixtures::tempo())
            .expect("forks");
        let fork_handle = fork.handle();
        let (mut renderer, mut writer, inputs) = graph(fork);
        writer
            .push(
                Stamp::NextBlock,
                tutti_fixtures::midi::cc(
                    tutti_ump::MidiChannel::of(2),
                    tutti_ump::CCNumber::new(21).expect("a controller"),
                    WORD,
                ),
            )
            .expect("room");
        let guard = HangGuard::new();
        loop {
            guard.check("the app's entry never moved the fork's level");
            render(&mut renderer, inputs);
            let (points, _) = level_points::<Vst3>(&fork_handle);
            if let Some(point) = points.first() {
                assert!((point - expected()).abs() < 1e-6, "{points:?}");
                break;
            }
        }
    }

    #[test]
    fn a_served_vst3_node_translates_its_declared_controller_from_its_first_block() {
        unpumped::<Vst3>(bundle_of(&vst3_module()));
    }

    #[test]
    fn a_served_vst3_cpp_node_translates_its_declared_controller_from_its_first_block() {
        unpumped::<Vst3Cpp>(bundle_of(&vst3_cpp_module()));
    }

    /// In process, through `load_client`: the same figure.
    #[test]
    fn an_in_process_vst3_node_translates_its_declared_controller() {
        let (client, handle) = tutti_plugin_host::load_client::<tutti_vst3_host::Vst3Loaded, f32>(
            main_thread(),
            &tutti_fixtures::pumped_work(),
            &tutti_plugin_types::PluginRef::file(bundle_of(&vst3_module())),
            SampleRate::SR_48K,
        )
        .expect("loads");
        one_block_with(client, cc74());
        let (points, level) = level_points::<Vst3>(&handle);
        assert_eq!(points.len(), 1, "one point: {points:?}");
        assert!((points[0] - expected()).abs() < 1e-6);
        assert!(
            (level - expected()).abs() < 1e-6,
            "the plugin holds {level}"
        );
    }

    /// In process: a host write to the read-only parameter passes the call (the
    /// slots hold every id the plugin lists), and the Processor refuses it when
    /// the block takes it: the block's refused writes, which the node counts in
    /// its dropped parameter points, read 1 after one block. A write refused at
    /// the call is not counted.
    fn an_in_process_node_counts_a_write_to_a_read_only_parameter_refused<F: Format>(path: PathBuf)
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        use tutti_node_contract::Direct;
        let (client, handle) = load_in_process::<F>(path);
        let mut unit = Direct::new(
            client.bind(tutti_fixtures::tempo()),
            SampleRate::SR_48K,
            BLOCK,
        );
        let controls = unit.node.controls();
        let dropped = || controls.param_delivery().points_dropped;
        assert_eq!(dropped(), 0);
        handle
            .send_parameter(Param::Meter.id(), Normalized::of(1.0))
            .expect("the slots hold every listed id");
        unit.block();
        assert_eq!(dropped(), 1, "{}", F::NAME);
    }

    #[test]
    fn an_in_process_vst3_node_counts_a_write_to_a_read_only_parameter_refused() {
        an_in_process_node_counts_a_write_to_a_read_only_parameter_refused::<Vst3>(bundle_of(
            &vst3_module(),
        ));
    }

    #[test]
    fn an_in_process_clap_node_counts_a_write_to_a_read_only_parameter_refused() {
        an_in_process_node_counts_a_write_to_a_read_only_parameter_refused::<Clap>(clap_path());
    }
}

/// What the host refuses of a block, as the Processor's `ProcessOutput` counts it, in
/// both hostings: the in-process Processor answers in the block's own output, and the
/// served one in the reply (`Refusals`), which reaches the client's output some blocks
/// later, so the blocks run until the count has arrived.
mod refusals {
    use super::*;
    use tutti_plugin_types::{ProcessContext, ProcessOutput};

    fn silent() -> Vec<Vec<f32>> {
        vec![vec![0.0; BLOCK]; 2]
    }

    /// Renders one block carrying `ctx`, then blocks carrying nothing, until
    /// `count` reads a nonzero figure of a block's output, and returns it: the
    /// refusals of that one block. The client's output merges every reply it
    /// drains, so a context carried by several blocks would be counted once per
    /// block whose reply was drained together with another's.
    ///
    /// A block that never reached the plugin is carried again, and the loss is
    /// always counted: a block the bridge refuses reports its MIDI lost or its
    /// parameters unsent in its own output, and a served block skipped as stale
    /// (while the bridge waits on an earlier one) counts its MIDI in
    /// `dropped_midi`, which `lost` reads (0 in process). A skipped block's
    /// parameter writes are carried into the next block by the bridge.
    fn reported<R: Render>(
        a: &mut R,
        lost: &dyn Fn() -> u64,
        ctx: &ProcessContext<'_>,
        count: fn(&ProcessOutput) -> usize,
    ) -> usize {
        let guard = HangGuard::new();
        let plain = ProcessContext::new();
        let mut seen = lost();
        let mut carrying = true;
        loop {
            guard.check("no block reported a refusal");
            let out = a
                .render_out(&silent(), BLOCK, if carrying { ctx } else { &plain })
                .1;
            let counted = count(&out);
            if counted > 0 {
                return counted;
            }
            let now = lost();
            let refused = carrying && (out.midi_lost() > 0 || out.params_unsent());
            carrying = refused || now > seen;
            seen = now;
        }
    }

    fn activated<F: Format>() -> Active<F::L> {
        Active::activate(F::load(), prepare(RATE, BLOCK, FloatWidth::F32))
            .unwrap_or_else(|(_, why)| panic!("{}: activates: {why:?}", F::NAME))
    }

    fn a_write_to_an_undeclared_parameter_is_one_refused_write<F: Format, R: Render>(
        a: &mut R,
        lost: &dyn Fn() -> u64,
    ) {
        let points = tutti_plugin_contract::undeclared_and_level_points();
        let counted = reported(a, lost, &ProcessContext::new().params(&points), |o| {
            o.params_refused()
        });
        assert_eq!(counted, 1, "{}: the queue of the undeclared id", F::NAME);
    }

    fn the_notes_of_other_groups_are_refused_inputs<F: Format, R: Render>(
        a: &mut R,
        lost: &dyn Fn() -> u64,
    ) {
        let notes = tutti_plugin_contract::notes_of_three_groups();
        let counted = reported(a, lost, &ProcessContext::new().midi(&notes), |o| {
            o.input_refused()
        });
        assert_eq!(counted, 2, "{}: the notes of Groups 1 and 2", F::NAME);
    }

    macro_rules! hostings {
        ($($name:ident: $case:ident, $format:ty, $path:expr;)*) => {$(
            mod $name {
                use super::*;

                #[test]
                fn hosted_in_process() {
                    $case::<$format, _>(&mut super::activated::<$format>(), &|| 0);
                }

                #[test]
                fn hosted_served() {
                    let mut a = served::<$format>($path).0;
                    let dropped = a.controller().bridge().audio().dropped_midi_cell();
                    $case::<$format, _>(&mut a, &|| dropped.get());
                }
            }
        )*};
    }

    hostings! {
        clap_undeclared_write: a_write_to_an_undeclared_parameter_is_one_refused_write, Clap, clap_path();
        vst3_undeclared_write: a_write_to_an_undeclared_parameter_is_one_refused_write, Vst3, bundle_of(&vst3_module());
        vst3_cpp_undeclared_write: a_write_to_an_undeclared_parameter_is_one_refused_write, Vst3Cpp, bundle_of(&vst3_cpp_module());
        clap_other_groups: the_notes_of_other_groups_are_refused_inputs, Clap, clap_path();
        vst3_other_groups: the_notes_of_other_groups_are_refused_inputs, Vst3, bundle_of(&vst3_module());
        vst3_cpp_other_groups: the_notes_of_other_groups_are_refused_inputs, Vst3Cpp, bundle_of(&vst3_cpp_module());
    }
}

/// A fault the plugin's host raises is logged by the node in the first block it
/// appears in, once while it stays, and again after a block without it; the
/// plugin hosted in this process and hosted in a server alike. The shared
/// plugin refuses nothing by itself: the block carries the notes of Groups 1
/// and 2, which no format's host takes (`spec`'s two refused inputs).
mod faults {
    use super::*;
    use tutti_graph_node::{Event, IntoNode, LogFilter, Node, RtLevel, RtTarget, RtValue};
    use tutti_node_contract::Direct;

    /// Blocks with nothing to refuse, enough for a served reply to the last
    /// refused block to have come back before the refusals return.
    const GAP: usize = 8;
    /// Refused blocks after the first record, over which it stays one.
    const STUCK: usize = 6;

    /// The node, and whether the chunk it has in flight is answered (always,
    /// for a plugin hosted in this process).
    type Hosted = (Direct<dyn Node>, Box<dyn Fn() -> bool>);

    fn the_notes_of_other_groups_are_logged_when_they_start(
        (mut unit, answered): Hosted,
        name: &str,
    ) {
        let port = unit.node.shape().event_input(0).expect("an event input");
        let notes: Vec<Event> = tutti_plugin_contract::notes_of_three_groups()
            .into_iter()
            .map(|(at, ump)| Event::midi(at, ump))
            .collect();
        let guard = HangGuard::new();
        // One block, then until the server has answered it: a reply that came
        // after the next block's collect would be read with that one's, and a
        // clean block among refused ones would not be seen.
        let block = |unit: &mut Direct<dyn Node>, refused: bool| {
            if refused {
                unit.events(port, &notes);
            }
            unit.block();
            while !answered() {
                guard.check("the server never answered the block");
                std::thread::yield_now();
            }
        };
        while unit.logged().is_empty() {
            guard.check("no block logged the refusal");
            block(&mut unit, true);
        }
        let record = &unit.logged()[0];
        assert_eq!(record.message(), spec::INPUT_REFUSED_RECORD, "{name}");
        assert_eq!(record.level(), RtLevel::Warn, "{name}");
        assert_eq!(record.target(), RtTarget::Plugin, "{name}");
        let [("count", RtValue::U64(n))] = record.fields() else {
            panic!("{name}: the count, got {:?}", record.fields());
        };
        assert!(*n >= 2 && n % 2 == 0, "{name}: Groups 1 and 2, got {n}");

        for _ in 0..STUCK {
            block(&mut unit, true);
        }
        assert_eq!(unit.logged().len(), 1, "{name}: stuck is one record");

        // A served reply can still reach the node a block late, so a clean
        // block may be read with a refused one: the gap is tried again until
        // one is seen.
        while unit.logged().len() < 2 {
            guard.check("the refusal returned and was not logged again");
            for _ in 0..GAP {
                block(&mut unit, false);
            }
            for _ in 0..STUCK {
                block(&mut unit, true);
            }
        }
        for _ in 0..STUCK {
            block(&mut unit, true);
        }
        assert_eq!(unit.logged().len(), 2, "{name}: logged again after a gap");
        assert_eq!(unit.log_lost(), 0, "{name}");
    }

    fn in_process<F: Format>(path: PathBuf) -> Hosted
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        let (client, _handle) = load_in_process::<F>(path);
        let unit = Direct::boxed(
            Box::new(client.bind(tutti_fixtures::tempo())) as Box<dyn Node>,
            SampleRate::SR_48K,
            BLOCK,
        )
        .log(LogFilter::new(None, Some(RtLevel::Warn)));
        (unit, Box::new(|| true))
    }

    fn through_a_server<F: Format>(path: PathBuf) -> Hosted {
        // SAFETY: set before any thread of this test reads it.
        unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
        let client = PluginClient::new(
            IpcConfig::new(),
            tutti_fixtures::executor(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(path)),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
        let bound = client.bind(tutti_fixtures::tempo());
        let controls = bound.controls();
        let unit = Direct::boxed(bound.into_node().0, SampleRate::SR_48K, BLOCK)
            .log(LogFilter::new(None, Some(RtLevel::Warn)));
        (unit, Box::new(move || controls.chunk_in_flight_answered()))
    }

    macro_rules! hostings {
        ($($name:ident: $format:ty, $path:expr;)*) => {$(
            mod $name {
                use super::*;

                #[test]
                fn hosted_in_process() {
                    the_notes_of_other_groups_are_logged_when_they_start(
                        in_process::<$format>($path),
                        <$format as Format>::NAME,
                    );
                }

                #[test]
                fn hosted_served() {
                    the_notes_of_other_groups_are_logged_when_they_start(
                        through_a_server::<$format>($path),
                        <$format as Format>::NAME,
                    );
                }
            }
        )*};
    }

    hostings! {
        clap: Clap, clap_path();
        vst3: Vst3, bundle_of(&vst3_module());
        vst3_cpp: Vst3Cpp, bundle_of(&vst3_cpp_module());
    }
}

/// A line the plugin writes in `process` reaches the node's log with its text
/// and its mapped level, and a line the host had no room for is counted; the
/// plugin hosted in this process and hosted in a server alike. The shared plugin
/// writes `LOG_LINE` at the format's warning severity, as many times in every
/// `process` call as its state says.
mod lines {
    use super::*;
    use tutti_graph_node::{IntoNode, LogFilter, Node, RtLevel, RtRecord, RtTarget};
    use tutti_node_contract::Direct;
    use tutti_plugin_contract::patch_lines;
    use tutti_plugin_host::PluginHandle;

    /// The ring between the plugin and its Processor holds 64 lines and a block
    /// carries 4 of them out; the 15 lines a block writes at most fill it within
    /// a few blocks.
    const RING: u64 = 64;
    const CARRIED: u64 = 4;

    /// The node, its plugin's handle, whether the chunk it has in flight is
    /// answered (always, for a plugin hosted in this process), and whether it is
    /// served.
    struct Hosted {
        unit: Direct<dyn Node>,
        handle: PluginHandle,
        answered: Box<dyn Fn() -> bool>,
        served: bool,
    }

    fn with_lines<F: Format>(handle: &PluginHandle, lines: u32) {
        let state = saved(handle).bytes;
        let blob = patch_lines(F::extract_blob(&state), lines);
        assert_eq!(
            block_on(
                handle
                    .load_state(&F::embed_blob(&state, &blob))
                    .expect("sent")
            ),
            Some(Ok(())),
            "takes the lines"
        );
    }

    fn in_process<F: Format>(path: PathBuf, lines: u32) -> Hosted
    where
        F::L: tutti_plugin_types::InProcess + 'static,
        <F::L as tutti_plugin_types::Loaded>::Processor: 'static,
    {
        let (client, handle) = load_in_process::<F>(path);
        with_lines::<F>(&handle, lines);
        let unit = Direct::boxed(
            Box::new(client.bind(tutti_fixtures::tempo())) as Box<dyn Node>,
            SampleRate::SR_48K,
            BLOCK,
        )
        .log(LogFilter::new(None, Some(RtLevel::Debug)));
        Hosted {
            unit,
            handle,
            answered: Box::new(|| true),
            served: false,
        }
    }

    fn served<F: Format>(path: PathBuf, lines: u32) -> Hosted {
        // SAFETY: set before any thread of this test reads it.
        unsafe { std::env::set_var("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server()) };
        let client = PluginClient::new(
            IpcConfig::new(),
            tutti_fixtures::executor(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(path)),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
        let handle = client.handle();
        with_lines::<F>(&handle, lines);
        let bound = client.bind(tutti_fixtures::tempo());
        let controls = bound.controls();
        let unit = Direct::boxed(bound.into_node().0, SampleRate::SR_48K, BLOCK)
            .log(LogFilter::new(None, Some(RtLevel::Debug)));
        Hosted {
            unit,
            handle,
            answered: Box::new(move || controls.chunk_in_flight_answered()),
            served: true,
        }
    }

    impl Hosted {
        /// `n` blocks, each answered before the next: a served reply that came after
        /// the next block's collect would be read with that one's.
        fn run(&mut self, n: usize, guard: &HangGuard) {
            for _ in 0..n {
                self.unit.block();
                while !(self.answered)() {
                    guard.check("the server never answered the block");
                    std::thread::yield_now();
                }
            }
        }

        /// Blocks the plugin has processed, as it counted them in its state.
        fn processed<F: Format>(&self) -> u64 {
            let state = saved(&self.handle).bytes;
            Transcript::parse(&F::extract_blob(&state)).calls
        }
    }

    fn is_the_line(record: &RtRecord) -> bool {
        record.text() == Some(spec::LOG_LINE)
            && record.level() == RtLevel::Warn
            && record.target() == RtTarget::Plugin
    }

    /// The lines of the plugin's the node logged.
    fn delivered(hosted: &Hosted) -> u64 {
        hosted
            .unit
            .logged()
            .iter()
            .filter(|r| is_the_line(r))
            .count() as u64
    }

    /// **Every line the plugin wrote was logged or counted lost**, whichever
    /// side of the wire lost it. The plugin has written `per_block` lines in each
    /// of `blocks` blocks; it is told to write none, and more blocks run until the
    /// pipeline and the ring have been drained into the node. Then the lines the
    /// node logged, the plugin's loss figure and the node's own log loss add up to
    /// what was written, exactly. A served plugin's count reaches the host with
    /// its server's next tick, so the figure is waited on, not slept for.
    fn every_line_is_logged_or_counted<F: Format>(
        hosted: &mut Hosted,
        per_block: u64,
        blocks: u64,
        guard: &HangGuard,
    ) {
        with_lines::<F>(&hosted.handle, 0);
        // A ring of 64 empties at four a block, and a served reply is read a
        // block late.
        hosted.run(24, guard);
        let written = per_block * blocks;
        let logged = delivered(hosted);
        let lost = |hosted: &Hosted| hosted.handle.log_lines_lost().lost + hosted.unit.log_lost();
        while logged + lost(hosted) < written {
            guard.check("the line loss was not told");
            std::thread::yield_now();
        }
        assert_eq!(
            logged + lost(hosted),
            written,
            "{}: {logged} logged, {} lost, {written} written",
            F::NAME,
            lost(hosted)
        );
    }

    fn a_line_reaches_the_log_with_its_text_and_level<F: Format>(mut hosted: Hosted) {
        const LINES: u64 = 3;
        let guard = HangGuard::new();
        hosted.run(20, &guard);
        let blocks = hosted.processed::<F>();
        assert!(blocks > 0, "{}: the plugin processed", F::NAME);
        if !hosted.served {
            // In this process every block's lines are logged at its block, and
            // nothing else is.
            assert_eq!(delivered(&hosted), LINES * blocks, "{}", F::NAME);
            assert_eq!(hosted.unit.logged().len() as u64, LINES * blocks);
            assert_eq!(hosted.handle.log_lines_lost().lost, 0, "{}", F::NAME);
        }
        every_line_is_logged_or_counted::<F>(&mut hosted, LINES, blocks, &guard);
        assert!(
            delivered(&hosted) > 0,
            "{}: the lines reached the log",
            F::NAME
        );
    }

    fn lines_past_the_ring_are_counted<F: Format>(mut hosted: Hosted) {
        let guard = HangGuard::new();
        hosted.run(20, &guard);
        let blocks = hosted.processed::<F>();
        let written = blocks * u64::from(spec::MAX_LOG_LINES);
        // Each block's call took four out of the ring; what was not taken is in
        // the ring, whose room the block that wrote last left four short, or was
        // counted lost. A served plugin's count reaches the host with the
        // server's next tick.
        let lost = written - blocks * CARRIED - (RING - CARRIED);
        while hosted.handle.log_lines_lost().lost < lost {
            guard.check("the line loss was not told");
            std::thread::yield_now();
        }
        // The ring's loss is the plugin's alone: the node's side adds to it
        // only when its replies are merged, which a served node can do.
        if !hosted.served {
            assert_eq!(hosted.handle.log_lines_lost().lost, lost, "{}", F::NAME);
        }
        every_line_is_logged_or_counted::<F>(
            &mut hosted,
            u64::from(spec::MAX_LOG_LINES),
            blocks,
            &guard,
        );
    }

    macro_rules! hostings {
        ($($name:ident: $format:ty, $path:expr;)*) => {$(
            mod $name {
                use super::*;

                #[test]
                fn a_line_reaches_the_log_hosted_in_process() {
                    a_line_reaches_the_log_with_its_text_and_level::<$format>(
                        in_process::<$format>($path, 3),
                    );
                }

                #[test]
                fn a_line_reaches_the_log_hosted_served() {
                    a_line_reaches_the_log_with_its_text_and_level::<$format>(
                        served::<$format>($path, 3),
                    );
                }

                #[test]
                fn lines_past_the_ring_are_counted_hosted_in_process() {
                    lines_past_the_ring_are_counted::<$format>(in_process::<$format>(
                        $path,
                        spec::MAX_LOG_LINES,
                    ));
                }

                #[test]
                fn lines_past_the_ring_are_counted_hosted_served() {
                    lines_past_the_ring_are_counted::<$format>(served::<$format>(
                        $path,
                        spec::MAX_LOG_LINES,
                    ));
                }
            }
        )*};
    }

    hostings! {
        clap: Clap, clap_path();
    }
}
