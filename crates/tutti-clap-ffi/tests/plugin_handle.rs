//! The FFI crate's safe handles against the reference CLAP plugin
//! (`tutti-clap-test-plugin`).
//!
//! These pin what the wrappers promise that no host test sees from outside:
//! which half of an instance can do what, that a retired audio half calls
//! nothing, and that the callbacks reach the embedder.
//!
//! The plugin's switches (render mode, rescan requests) are process-globals of
//! its cdylib, so every test holds [`PLUGIN_LOCK`] across configure, load,
//! drive and assert.
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tutti_fixtures::main_thread;
use tutti_rt::Mutex;

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_value,
};
use tutti_buffers::FloatWidth;
use tutti_buffers::MaxBlock;
use tutti_buffers::{Planes, PlanesMut};
use tutti_clap_ffi::{
    ActivateError, Bundle, CallError, EventRef, EventSink, EventSource, Host, HostCallbacks,
    InputStream, OutputStream, Planar, Plugin, PluginEvent, PortScratch, ProcessCall, ProcessError,
    ThreadRoles, header_size,
};
use tutti_clap_test_plugin::{PLUGIN_ID, REPORTED_LATENCY_SAMPLES, probe_tag};
use tutti_graph_node::Helpers;
use tutti_units::{SampleRate, Samples};

fn probe_path() -> &'static str {
    use std::sync::OnceLock;
    static RESOLVED: OnceLock<String> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin")
                .to_string_lossy()
                .into_owned()
        })
        .as_str()
}

static PLUGIN_LOCK: Mutex<()> = Mutex::new(());

/// `RenderMode::TagOnly`: every output sample is a nonzero per-slot tag.
const RENDER_TAG_ONLY: u32 = 2;

/// The reference cdylib, held open for the whole process: its switches are
/// statics of the loaded image, so dropping the last handle between a switch
/// and a load would reset them.
fn library() -> &'static libloading::Library {
    use std::sync::OnceLock;
    static LIB: OnceLock<libloading::Library> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: loading the reference plugin runs its initialisers, which
        // are the test plugin's own.
        unsafe { libloading::Library::new(probe_path()) }.expect("open reference plugin")
    })
}

/// Sets the reference plugin's render mode through its exported switch.
fn set_render_mode(mode: u32) {
    // SAFETY: calling the cdylib's exported `extern "C"` switch with its
    // documented signature.
    unsafe {
        let set: libloading::Symbol<unsafe extern "C" fn(u32)> = library()
            .get(b"tutti_test_plugin_set_render_mode\0")
            .expect("render-mode switch");
        set(mode);
    }
}

/// Counts the callbacks the reference plugin makes.
#[derive(Default)]
struct Recorder {
    restarts: AtomicU32,
    rescans: AtomicU32,
}

impl HostCallbacks for Recorder {
    fn off_context_call(&self) {}

    fn is_main_thread(&self) -> bool {
        true
    }

    fn is_audio_thread(&self) -> bool {
        false
    }

    fn request_restart(&self) {
        self.restarts.fetch_add(1, Ordering::SeqCst);
    }

    fn audio_ports_rescan(&self, flags: tutti_clap_ffi::AudioPortsRescanFlags) {
        self.rescans.store(flags.bits(), Ordering::SeqCst);
    }
}

fn load(callbacks: Arc<Recorder>) -> Plugin {
    load_with(callbacks, &tutti_fixtures::detached_work())
}

/// [`load`], with the collector the plugin hands an off-thread drop to.
fn load_with(callbacks: Arc<Recorder>, work: &tutti_plugin_types::MainWorkHandle) -> Plugin {
    library();
    let bundle = Bundle::open(Path::new(probe_path()), None).expect("opens");
    let index = bundle
        .select(Some(PLUGIN_ID.to_str().unwrap()))
        .expect("selects");
    let host = Host::new(callbacks, tutti_fixtures::panic_tally());
    bundle
        .instantiate(index, host, Arc::new(ThreadRoles::new(main_thread())), work)
        .expect("instantiates")
}

/// No events in.
struct NoEvents;

impl EventSource for NoEvents {
    fn len(&self) -> usize {
        0
    }

    fn get(&self, _index: usize) -> Option<EventRef<'_>> {
        None
    }
}

/// One parameter value in.
struct OneValue(clap_event_param_value);

impl EventSource for OneValue {
    fn len(&self) -> usize {
        1
    }

    fn get(&self, index: usize) -> Option<EventRef<'_>> {
        (index == 0).then_some(EventRef::ParamValue(&self.0))
    }
}

/// Drops what the plugin emits, counting it.
#[derive(Default)]
struct Count(usize);

impl EventSink for Count {
    fn push(&mut self, _event: PluginEvent<'_>) -> bool {
        self.0 += 1;
        true
    }
}

fn param_value(param_id: u32, value: f64) -> clap_event_param_value {
    clap_event_param_value {
        header: clap_event_header {
            size: header_size::<clap_event_param_value>(),
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_PARAM_VALUE,
            flags: 0,
        },
        param_id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    }
}

const FRAMES: usize = 64;

/// A stereo-out block through `side`, no input, and the channels it wrote.
fn render(
    side: &mut tutti_clap_ffi::AudioSide,
    scratch: &mut PortScratch,
    outputs: &mut [&mut [f32]],
    frames: u32,
) -> Result<tutti_clap_ffi::ProcessStatus, ProcessError> {
    let mut sink = Count::default();
    side.process(ProcessCall {
        scratch,
        audio: Planar::F32 {
            inputs: Planes::default(),
            outputs: PlanesMut::new(outputs).expect("equal channels"),
        },
        input_ports: &[2],
        output_ports: &[2],
        frames,
        steady_time: 0,
        transport: None,
        in_events: &NoEvents,
        out_events: &mut sink,
        helpers: None,
    })
}

/// The bundle lists the plugin it holds, selects it by id, and refuses an id
/// it does not hold rather than loading another plugin.
#[test]
fn a_bundle_selects_by_id_and_refuses_an_unknown_one() {
    let _g = PLUGIN_LOCK.lock();
    let bundle = Bundle::open(Path::new(probe_path()), None).expect("opens");
    assert!(
        bundle
            .descriptors()
            .iter()
            .any(|d| d.id == PLUGIN_ID.to_str().unwrap())
    );
    assert!(bundle.select(Some(PLUGIN_ID.to_str().unwrap())).is_ok());
    let err = bundle.select(Some("no.such.plugin")).unwrap_err();
    assert!(err.to_string().contains("no.such.plugin"), "{err}");
}

/// The main-thread half answers extension reads, and a `Plugin` is not
/// `Sync`.
#[test]
fn the_main_thread_half_reads_the_plugins_extensions() {
    let _g = PLUGIN_LOCK.lock();
    let plugin = load(Arc::default());
    assert_eq!(
        plugin.latency(main_thread()),
        Samples::new(REPORTED_LATENCY_SAMPLES as usize)
    );
    assert!(plugin.param_count(main_thread()) > 0);
    assert!(plugin.audio_port_count(main_thread(), false) > 0);
    assert!(plugin.audio_port_info(main_thread(), 0, false).is_some());
    assert!(
        plugin
            .audio_port_info(main_thread(), u32::MAX, false)
            .is_none()
    );
}

/// Activation hands out one audio half; while it lives the plugin cannot be
/// activated again, and the half belongs to the plugin that made it.
#[test]
fn activation_hands_out_one_audio_half_and_refuses_a_second_activation() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    assert!(plugin.audio_side().is_none(), "inactive: no audio half");
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let side = plugin.audio_side().expect("active: an audio half");
    assert_eq!(plugin.audio_sides(), 1);
    assert!(plugin.owns(&side));
    assert_eq!(
        plugin.activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512))
        ),
        Err(ActivateError::ProcessorStillAlive),
        "the half is still alive: its own error, not a refusal"
    );

    drop(side);
    assert_eq!(plugin.audio_sides(), 0);
    plugin.deactivate(main_thread());
    assert!(!plugin.is_active());
}

/// A block runs the plugin, which writes its tagged output through the
/// channel tables the wrapper bound, and starts processing on the first block.
#[test]
fn a_block_runs_the_plugin_through_the_bound_channels() {
    let _g = PLUGIN_LOCK.lock();
    set_render_mode(RENDER_TAG_ONLY);
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], 512);

    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    assert!(!side.is_processing());
    render(&mut side, &mut scratch, &mut outputs, FRAMES as u32).expect("the block runs");
    assert!(side.is_processing(), "the first block starts processing");
    assert_eq!(left[0], probe_tag(0, 0));
    assert_eq!(right[0], probe_tag(0, 1));
}

/// A channel shorter than the block is refused before the plugin is called:
/// it would write past the end.
#[test]
fn a_short_channel_is_refused_without_calling_the_plugin() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], 512);

    let mut left = vec![0.0f32; FRAMES / 2];
    let mut right = vec![0.0f32; FRAMES / 2];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    assert_eq!(
        render(&mut side, &mut scratch, &mut outputs, FRAMES as u32),
        Err(ProcessError::BufferTooShort)
    );
    assert!(!side.is_processing(), "the plugin was never called");
}

/// A parameter value the host sends in a block's events is applied by the
/// plugin, and `params.flush` on an inactive plugin reaches it too.
/// Spec: clap.ext.params.flush, clap.event.param_value, clap.ext.params.get_value
#[test]
fn an_event_list_reaches_the_plugin_through_flush() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    let info = plugin.param_info(main_thread(), 0).expect("a parameter");
    let target = info.default_value + (info.max_value - info.min_value) * 0.25;
    let mut sink = Count::default();
    assert!(plugin.params_flush(
        main_thread(),
        &OneValue(param_value(info.id, target)),
        &mut sink
    ));
    assert_eq!(plugin.param_value(main_thread(), info.id), Some(target));
}

/// What `state.save` writes, `state.load` reads back: the streams carry the
/// plugin's bytes both ways.
/// Spec: clap.ext.state.save, clap.ext.state.load, clap.stream.istream.read, clap.stream.ostream.write
#[test]
fn state_round_trips_through_the_streams() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    let mut out = OutputStream::new(tutti_fixtures::panic_tally());
    plugin.state_save(main_thread(), &mut out).expect("saves");
    let bytes = out.into_data();
    assert!(!bytes.is_empty(), "the plugin wrote its state");
    let mut input = InputStream::new(&bytes, tutti_fixtures::panic_tally());
    plugin.state_load(main_thread(), &mut input).expect("loads");
    assert_eq!(input.remaining(), 0, "the plugin read all of it");
}

/// A stream that refused a write for passing the cap answers `StateTooLarge` even when the
/// plugin, ignoring the `-1`, answers `true`: the host's limit is not the plugin's `Failed`.
///
/// Spec: tutti.state.model#4
#[cfg(feature = "testing")]
#[test]
fn a_save_past_the_cap_answers_state_too_large() {
    let _g = PLUGIN_LOCK.lock();
    let plugin = load(Arc::default());
    let mut out = OutputStream::new(tutti_fixtures::panic_tally());
    let dangling = std::ptr::NonNull::<u8>::dangling()
        .as_ptr()
        .cast::<std::ffi::c_void>();
    let mut slot = None;
    let raw = out.raw(&mut slot);
    // SAFETY: `raw` addresses the live stream above; the write passes the cap and is refused
    // before its buffer is read, so the dangling pointer is never dereferenced.
    let refused = unsafe {
        ((*raw).write.unwrap())(
            raw,
            dangling,
            tutti_plugin_types::MAX_STATE_BYTES as u64 + 1,
        )
    };
    assert_eq!(refused, -1);
    assert_eq!(
        plugin.state_save(main_thread(), &mut out),
        Err(CallError::StateTooLarge {
            bytes: tutti_plugin_types::MAX_STATE_BYTES + 1
        })
    );
}

/// An extension the plugin does not implement is reported as missing, not as a
/// refusal.
#[test]
fn a_missing_extension_is_not_a_refusal() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    // The reference plugin has no `preset-load`.
    assert!(!plugin.supports_preset_load());
    assert_eq!(
        plugin.preset_load_file(main_thread(), Path::new("/nowhere.preset")),
        Err(CallError::NoExtension)
    );
}

/// The plugin's calls into the host reach the embedder: an `audio-ports`
/// rescan the plugin makes from `on_main_thread` arrives with its flags.
#[test]
fn a_plugin_callback_reaches_the_embedder() {
    let _g = PLUGIN_LOCK.lock();
    let recorder = Arc::new(Recorder::default());
    let plugin = load(recorder.clone());
    // SAFETY: the reference cdylib's exported switch, documented signature.
    unsafe {
        let rescan: libloading::Symbol<unsafe extern "C" fn(u32)> = library()
            .get(b"tutti_test_plugin_request_ports_rescan\0")
            .unwrap();
        rescan(0b10);
    }
    plugin.on_main_thread(main_thread());
    assert_eq!(recorder.rescans.load(Ordering::SeqCst), 0b10);
}

/// Once the `Plugin` is gone its audio half calls nothing: a block is refused
/// as retired, `reset` and `stop` are no-ops, and nothing is read through a
/// freed instance.
#[test]
fn a_retired_audio_half_calls_nothing() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], 512);
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    render(&mut side, &mut scratch, &mut outputs, FRAMES as u32).expect("runs while alive");
    assert!(side.is_processing());

    drop(plugin);
    assert!(side.is_retired());
    assert_eq!(
        render(&mut side, &mut scratch, &mut outputs, FRAMES as u32),
        Err(ProcessError::Retired)
    );
    side.reset();
    side.stop();
}

/// A block of the wrong width is refused as a format mismatch even on a
/// retired instance: the width is checked before the claim and the retired
/// check, so the answer does not depend on the instance's state.
#[test]
fn a_mismatched_block_is_refused_before_the_retired_check() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();
    drop(plugin);
    assert!(side.is_retired());
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], 512);
    let mut left = vec![0.0f64; FRAMES];
    let mut right = vec![0.0f64; FRAMES];
    let mut outputs: Vec<&mut [f64]> = vec![&mut left, &mut right];
    let mut sink = Count::default();
    assert_eq!(
        side.process(ProcessCall {
            scratch: &mut scratch,
            audio: Planar::F64 {
                inputs: Planes::default(),
                outputs: PlanesMut::new(&mut outputs).expect("equal channels"),
            },
            input_ports: &[2],
            output_ports: &[2],
            frames: FRAMES as u32,
            steady_time: 0,
            transport: None,
            in_events: &NoEvents,
            out_events: &mut sink,
            helpers: None,
        }),
        Err(ProcessError::FormatMismatch)
    );
}

/// A deactivated plugin's audio half is retired too: a block after a rejoin
/// must not start processing on an inactive plugin.
#[test]
fn a_deactivated_plugins_audio_half_is_retired() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();
    plugin.deactivate(main_thread());
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], 512);
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    assert_eq!(
        render(&mut side, &mut scratch, &mut outputs, FRAMES as u32),
        Err(ProcessError::Retired)
    );
    assert!(!side.is_processing());
}

/// Deactivating a processing plugin stops processing first, and dropping one
/// that is processing tears it down: the library loads again afterwards.
#[test]
fn deactivating_a_processing_plugin_stops_it_and_a_drop_tears_it_down() {
    let _g = PLUGIN_LOCK.lock();
    {
        let mut plugin = load(Arc::default());
        plugin
            .activate(
                main_thread(),
                SampleRate::SR_48K,
                MaxBlock::of(Samples::new(512)),
            )
            .expect("activates");
        let mut side = plugin.audio_side().unwrap();
        let mut scratch = PortScratch::new(FloatWidth::F32);
        scratch.resize_for(&[2], &[2], 512);
        let mut left = vec![0.0f32; FRAMES];
        let mut right = vec![0.0f32; FRAMES];
        let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
        render(&mut side, &mut scratch, &mut outputs, FRAMES as u32).expect("runs");
        assert!(side.is_processing());
        plugin.deactivate(main_thread());
        assert!(!side.is_processing(), "deactivate stops processing first");
        assert_eq!(
            plugin.activate(
                main_thread(),
                SampleRate::SR_48K,
                MaxBlock::of(Samples::new(512))
            ),
            Err(ActivateError::ProcessorStillAlive)
        );
        drop(side);
        assert!(
            plugin
                .activate(
                    main_thread(),
                    SampleRate::SR_48K,
                    MaxBlock::of(Samples::new(512))
                )
                .is_ok(),
            "and activates again once gone"
        );
    }
    let plugin = load(Arc::default());
    assert_eq!(
        plugin.latency(main_thread()),
        Samples::new(REPORTED_LATENCY_SAMPLES as usize)
    );
}

/// Calls an exported `extern "C" fn(u32)` switch of the reference plugin.
fn switch_u32(symbol: &[u8], value: u32) {
    // SAFETY: the reference cdylib's exported switch, documented signature.
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(u32)> =
            library().get(symbol).expect("switch symbol");
        f(value);
    }
}

/// Helpers that count the jobs they are given and run them on the caller.
#[derive(Default)]
struct CountingHelpers {
    runs: AtomicU32,
}

impl Helpers for CountingHelpers {
    fn participants(&self) -> usize {
        2
    }

    fn try_run(&self, _wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        self.runs.fetch_add(1, Ordering::SeqCst);
        job(0);
        true
    }
}

/// Calls an exported `extern "C" fn(bool)` switch of the reference plugin.
fn switch_bool(symbol: &[u8], value: bool) {
    // SAFETY: the reference cdylib's exported switch, documented signature.
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(bool)> =
            library().get(symbol).expect("switch symbol");
        f(value);
    }
}

/// Activates `plugin` and returns its audio half and a scratch for it.
fn start(plugin: &mut Plugin, max_frames: u32) -> (tutti_clap_ffi::AudioSide, PortScratch) {
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::new(Samples::new(max_frames as usize)).expect("a block"),
        )
        .expect("activates");
    let mut scratch = PortScratch::new(FloatWidth::F32);
    scratch.resize_for(&[2], &[2], max_frames as usize);
    (plugin.audio_side().unwrap(), scratch)
}

/// A block through `side` lent `helpers`, four tasks requested by the plugin.
fn render_with_helpers(
    side: &mut tutti_clap_ffi::AudioSide,
    scratch: &mut PortScratch,
    helpers: &CountingHelpers,
) {
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    let mut sink = Count::default();
    side.process(ProcessCall {
        scratch,
        audio: Planar::F32 {
            inputs: Planes::default(),
            outputs: PlanesMut::new(&mut outputs).expect("equal channels"),
        },
        input_ports: &[2],
        output_ports: &[2],
        frames: FRAMES as u32,
        steady_time: 0,
        transport: None,
        in_events: &NoEvents,
        out_events: &mut sink,
        helpers: Some(helpers),
    })
    .expect("the block runs");
}

/// A request names the host of the instance it came from, and `process` serves
/// it only for that instance: a plugin that names another instance's host is
/// refused, so `exec` is never called with a `clap_plugin` it does not belong to.
///
/// Spec: tutti.services.pool#2, tutti.ext-clap-thread-pool.amb#2
#[test]
fn a_request_naming_another_instance_is_refused() {
    let _g = PLUGIN_LOCK.lock();
    switch_u32(b"tutti_test_plugin_set_thread_pool_tasks\0", 4);
    let mut a = load(Arc::default());
    let mut b = load(Arc::default());
    let (mut side_a, mut scratch_a) = start(&mut a, 512);
    let (mut side_b, mut scratch_b) = start(&mut b, 512);
    let helpers = CountingHelpers::default();

    render_with_helpers(&mut side_a, &mut scratch_a, &helpers);
    let own = helpers.runs.load(Ordering::SeqCst);
    assert!(own > 0, "A's own request is served");

    switch_bool(b"tutti_test_plugin_set_thread_pool_foreign\0", true);
    render_with_helpers(&mut side_b, &mut scratch_b, &helpers);
    switch_bool(b"tutti_test_plugin_set_thread_pool_foreign\0", false);
    assert_eq!(
        helpers.runs.load(Ordering::SeqCst),
        own,
        "B's request naming A's host is refused"
    );
    switch_u32(b"tutti_test_plugin_set_thread_pool_tasks\0", 0);
}

/// A block longer than the plugin was activated for is refused before any
/// call, whoever the caller is.
#[test]
fn a_block_past_the_activated_size_is_refused() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    let (mut side, mut scratch) = start(&mut plugin, FRAMES as u32 / 2);
    scratch.resize_for(&[2], &[2], FRAMES);
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    assert_eq!(
        render(&mut side, &mut scratch, &mut outputs, FRAMES as u32),
        Err(ProcessError::BlockTooLarge)
    );
    assert!(!side.is_processing());
}

/// The entries CLAP gives to `[!active]` are refused while the plugin is
/// active (nothing is called), and reach the plugin when it is not.
#[test]
fn state_gated_entries_are_refused_while_active() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    let request = [tutti_clap_ffi::PortConfigRequest {
        is_input: true,
        port_index: 0,
        channel_count: 2,
    }];
    // Inactive: each reaches the plugin (the reference plugin has none of the
    // extensions, so the answer is `false`, not a state error).
    assert_eq!(
        plugin.select_audio_ports_config(main_thread(), 0),
        Ok(false)
    );
    assert_eq!(
        plugin.can_apply_audio_port_configuration(main_thread(), &request),
        Ok(false)
    );
    assert_eq!(
        plugin.apply_audio_port_configuration(main_thread(), &request),
        Ok(false)
    );

    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    assert_eq!(
        plugin.select_audio_ports_config(main_thread(), 0),
        Err(CallError::WrongState)
    );
    assert_eq!(
        plugin.can_apply_audio_port_configuration(main_thread(), &request),
        Err(CallError::WrongState)
    );
    assert_eq!(
        plugin.apply_audio_port_configuration(main_thread(), &request),
        Err(CallError::WrongState)
    );
}

/// `audio-ports-activation.set_active` on a processing plugin is refused
/// unless the plugin said it can activate a port while processing.
#[test]
fn a_port_cannot_be_activated_while_processing_unless_the_plugin_allows() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    let (mut side, mut scratch) = start(&mut plugin, 512);
    assert_eq!(
        plugin.set_audio_port_active(main_thread(), true, 0, true, 32),
        Ok(false)
    );
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    render(&mut side, &mut scratch, &mut outputs, FRAMES as u32).expect("runs");
    assert!(side.is_processing());
    assert_eq!(
        plugin.set_audio_port_active(main_thread(), true, 0, true, 32),
        Err(CallError::WrongState)
    );
}

/// What the reference plugin's gui recorded.
fn gui_capture() -> tutti_clap_test_plugin::gui::GuiCapture {
    // SAFETY: the reference cdylib's exported capture reader, which fills a
    // `GuiCapture` of the layout this crate shares with it.
    unsafe {
        let f: libloading::Symbol<
            unsafe extern "C" fn(*mut tutti_clap_test_plugin::gui::GuiCapture) -> bool,
        > = library()
            .get(b"tutti_test_plugin_gui_capture\0")
            .expect("capture");
        let mut cap = std::mem::MaybeUninit::zeroed();
        assert!(f(cap.as_mut_ptr()));
        cap.assume_init()
    }
}

fn gui_reset() {
    // SAFETY: the reference cdylib's exported reset.
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn()> = library()
            .get(b"tutti_test_plugin_gui_reset\0")
            .expect("reset");
        f();
    }
}

/// `clap.gui` entries follow `create` and precede `destroy`: before `create`
/// a resize or a close reaches nothing, a second `create` is refused, and
/// `destroy` runs once however often the editor is closed.
#[test]
fn the_editor_is_created_once_and_destroyed_once() {
    let _g = PLUGIN_LOCK.lock();
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 1);
    gui_reset();
    let mut plugin = load(Arc::default());
    let parent = {
        // SAFETY: the reference plugin never dereferences its parent.
        unsafe { tutti_plugin_types::WindowHandle::from_u64(0) }
    };

    assert_eq!(
        plugin.resize_gui(main_thread(), dpi::PhysicalSize::new(10, 10).into()),
        Err(tutti_clap_ffi::GuiError::NotCreated)
    );
    assert!(
        plugin.gui_hints(main_thread()).is_none(),
        "no hints before create"
    );
    plugin.close_gui(main_thread(), false);
    assert_eq!(gui_capture().call_count, 0, "nothing reached the plugin");

    plugin
        .open_embedded(
            main_thread(),
            &parent,
            tutti_plugin_types::ContentScale::IDENTITY,
        )
        .expect("opens");
    assert_eq!(gui_capture().create_balance, 1);
    assert_eq!(
        plugin
            .open_embedded(
                main_thread(),
                &parent,
                tutti_plugin_types::ContentScale::IDENTITY
            )
            .unwrap_err(),
        tutti_clap_ffi::GuiError::AlreadyCreated
    );
    assert_eq!(gui_capture().create_balance, 1, "no second create");

    plugin.close_gui(main_thread(), false);
    plugin.close_gui(main_thread(), false);
    assert_eq!(gui_capture().create_balance, 0, "destroyed exactly once");
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 0);
}

/// A 64-bit block through the same call and type as a 32-bit one: the scratch
/// carries its format as a value, one `process` runs either kernel, and a
/// block of the other width is refused before the plugin is called.
#[test]
fn one_process_call_runs_either_width_and_refuses_a_mismatch() {
    let _g = PLUGIN_LOCK.lock();
    set_render_mode(RENDER_TAG_ONLY);
    // Both widths need every port flagged 64-bit before the plugin loads.
    switch_u32(b"tutti_test_plugin_set_ports_64bit\0", 3);
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    let mut side = plugin.audio_side().unwrap();

    let mut wide = PortScratch::new(FloatWidth::F64);
    wide.resize_for(&[2], &[2], 512);
    assert_eq!(wide.format(), FloatWidth::F64);
    let mut left = vec![0.0f64; FRAMES];
    let mut right = vec![0.0f64; FRAMES];
    let mut outputs: Vec<&mut [f64]> = vec![&mut left, &mut right];
    let mut sink = Count::default();
    let mut call = |scratch: &mut PortScratch, audio: Planar<'_, '_>| {
        side.process(ProcessCall {
            scratch,
            audio,
            input_ports: &[2],
            output_ports: &[2],
            frames: FRAMES as u32,
            steady_time: 0,
            transport: None,
            in_events: &NoEvents,
            out_events: &mut sink,
            helpers: None,
        })
    };
    call(
        &mut wide,
        Planar::F64 {
            inputs: Planes::default(),
            outputs: PlanesMut::new(&mut outputs).expect("equal channels"),
        },
    )
    .expect("a 64-bit block runs");
    assert_eq!(outputs[0][0], f64::from(probe_tag(0, 0)));
    assert_eq!(outputs[1][0], f64::from(probe_tag(0, 1)));

    // A 32-bit block into the 64-bit scratch: refused, plugin untouched.
    let mut l32 = vec![0.0f32; FRAMES];
    let mut r32 = vec![0.0f32; FRAMES];
    let mut out32: Vec<&mut [f32]> = vec![&mut l32, &mut r32];
    assert_eq!(
        call(
            &mut wide,
            Planar::F32 {
                inputs: Planes::default(),
                outputs: PlanesMut::new(&mut out32).expect("equal channels"),
            }
        ),
        Err(ProcessError::FormatMismatch)
    );
    assert_eq!(out32[0][0], 0.0, "the plugin wrote nothing");

    // The same call at the other width through a 32-bit scratch.
    let mut narrow = PortScratch::new(FloatWidth::F32);
    narrow.resize_for(&[2], &[2], 512);
    call(
        &mut narrow,
        Planar::F32 {
            inputs: Planes::default(),
            outputs: PlanesMut::new(&mut out32).expect("equal channels"),
        },
    )
    .expect("a 32-bit block runs");
    assert_eq!(l32[0], probe_tag(0, 0));

    // And the other direction: a 64-bit block into the 32-bit scratch.
    outputs[0].fill(-1.0);
    assert_eq!(
        call(
            &mut narrow,
            Planar::F64 {
                inputs: Planes::default(),
                outputs: PlanesMut::new(&mut outputs).expect("equal channels"),
            }
        ),
        Err(ProcessError::FormatMismatch)
    );
    assert_eq!(outputs[0][0], -1.0, "the plugin wrote nothing");
    switch_u32(b"tutti_test_plugin_set_ports_64bit\0", 0);
}

/// An active plugin is not activated again, whether or not its audio half was
/// ever taken (the half's count says nothing then): the plugin would be
/// re-entered while active.
#[test]
fn an_active_plugin_is_not_activated_again_even_with_no_audio_half() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(512)),
        )
        .expect("activates");
    assert_eq!(plugin.audio_sides(), 0, "no half was taken");
    assert_eq!(
        plugin.activate(
            main_thread(),
            SampleRate::SR_44K1,
            MaxBlock::of(Samples::new(256))
        ),
        Err(ActivateError::AlreadyActive)
    );
    plugin.deactivate(main_thread());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_44K1,
            MaxBlock::of(Samples::new(256)),
        )
        .expect("after a deactivation it activates again");
}

/// A block of one frame is the smallest CLAP allows, and activation takes it.
/// Spec: clap.plugin.activate
#[test]
fn a_one_frame_block_is_a_legal_activation() {
    let _g = PLUGIN_LOCK.lock();
    let mut plugin = load(Arc::default());
    plugin
        .activate(
            main_thread(),
            SampleRate::SR_48K,
            MaxBlock::of(Samples::new(1)),
        )
        .expect("a one-frame block is legal");
    assert!(plugin.is_active());
}

/// `process` is refused, plugin uncalled, for a block outside the activation's
/// `[min_frames, max_frames]` and for port channel counts that are not the
/// plugin's own audio ports: the plugin indexes its buffers by what it
/// declared.
#[test]
fn a_block_outside_the_activation_is_refused_before_the_plugin_is_called() {
    let _g = PLUGIN_LOCK.lock();
    set_render_mode(RENDER_TAG_ONLY);
    let mut plugin = load(Arc::default());
    let (mut side, mut scratch) = start(&mut plugin, 512);
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    assert_eq!(
        render(&mut side, &mut scratch, &mut outputs, 0),
        Err(ProcessError::BlockTooSmall)
    );
    assert!(!side.is_processing(), "the plugin was not called");

    for (inputs, outs) in [
        (&[][..], &[][..]),
        (&[2, 2][..], &[2][..]),
        (&[2][..], &[1][..]),
    ] {
        let result = side.process(ProcessCall {
            scratch: &mut scratch,
            audio: Planar::F32 {
                inputs: Planes::default(),
                outputs: PlanesMut::new(&mut outputs).expect("equal channels"),
            },
            input_ports: inputs,
            output_ports: outs,
            frames: FRAMES as u32,
            steady_time: 0,
            transport: None,
            in_events: &NoEvents,
            out_events: &mut Count::default(),
            helpers: None,
        });
        assert_eq!(
            result,
            Err(ProcessError::PortsMismatch),
            "{inputs:?} {outs:?}"
        );
    }
    assert!(!side.is_processing(), "the plugin was never called");
    render(&mut side, &mut scratch, &mut outputs, FRAMES as u32)
        .expect("the plugin's own layout runs");
}

/// How many times the reference plugin's `reset` ran, through its exported
/// thread capture.
fn reset_visits() -> u32 {
    use tutti_clap_test_plugin::{Site, ThreadCapture};
    let mut capture = ThreadCapture::default();
    // SAFETY: the reference cdylib's exported capture, documented signature,
    // over a valid `ThreadCapture`.
    unsafe {
        let get: libloading::Symbol<unsafe extern "C" fn(*mut ThreadCapture) -> bool> = library()
            .get(b"tutti_test_plugin_thread_capture\0")
            .expect("capture symbol");
        assert!(get(&mut capture));
    }
    capture.sites[Site::Reset as usize].visits
}

/// An event list the plugin asks the size of during `params.flush`, which an
/// active plugin runs under the audio claim: the wrapped closure runs there, on the
/// main thread, while the claim is held, and the list is empty. The closure
/// runs there.
struct AtFlush<F: Fn()>(F);

impl<F: Fn()> EventSource for AtFlush<F> {
    fn len(&self) -> usize {
        (self.0)();
        0
    }

    fn get(&self, _index: usize) -> Option<EventRef<'_>> {
        None
    }
}

/// A block never waits on the main thread. While an active `params.flush`
/// holds the instance, a block is refused `Busy` and the plugin is not called,
/// a `reset` is owed and runs first on the next block, and a `stop` returns
/// without waiting and leaves the plugin processing.
/// `reset` and `stop_processing` are audio-thread entries, serialised with
/// `process`.
/// Spec: clap.plugin.reset, clap.plugin.stop_processing, clap.ext.params.flush
#[test]
fn a_flush_holding_the_instance_refuses_a_block_owes_a_reset_and_does_not_wait_for_a_stop() {
    use std::cell::RefCell;
    let _g = PLUGIN_LOCK.lock();
    set_render_mode(RENDER_TAG_ONLY);
    let mut plugin = load(Arc::default());
    let (side, scratch) = start(&mut plugin, 512);
    let mut left = vec![0.0f32; FRAMES];
    let mut right = vec![0.0f32; FRAMES];
    let mut outputs: Vec<&mut [f32]> = vec![&mut left, &mut right];
    let side = RefCell::new(side);
    let scratch = RefCell::new(scratch);
    let outputs = RefCell::new(&mut outputs);
    let block = || {
        render(
            &mut side.borrow_mut(),
            &mut scratch.borrow_mut(),
            &mut outputs.borrow_mut(),
            FRAMES as u32,
        )
    };
    block().expect("a first block starts processing");
    assert!(side.borrow().is_processing());
    let resets = reset_visits();

    let during_flush = AtFlush(|| {
        assert_eq!(block(), Err(ProcessError::Busy));
        side.borrow_mut().reset();
        side.borrow_mut().stop();
        assert!(
            side.borrow().is_processing(),
            "a stop meanwhile does not wait"
        );
        assert_eq!(reset_visits(), resets, "the reset waits for the claim");
    });
    assert!(plugin.params_flush(main_thread(), &during_flush, &mut Count::default()));

    block().expect("the next block runs");
    assert_eq!(reset_visits(), resets + 1, "the owed reset ran, once");
    assert!(side.borrow().is_processing());
    side.borrow_mut().stop();
    assert!(!side.borrow().is_processing(), "an uncontended stop stops");
}

/// Dropping a `Plugin` with an open editor destroys the editor first: CLAP
/// requires `gui.destroy` before `plugin.destroy`, and a caller that never
/// closed it has no other chance.
#[test]
fn dropping_a_plugin_destroys_its_open_editor() {
    let _g = PLUGIN_LOCK.lock();
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 1);
    gui_reset();
    let mut plugin = load(Arc::default());
    let parent = {
        // SAFETY: the reference plugin never dereferences its parent.
        unsafe { tutti_plugin_types::WindowHandle::from_u64(0) }
    };
    plugin
        .open_embedded(
            main_thread(),
            &parent,
            tutti_plugin_types::ContentScale::IDENTITY,
        )
        .expect("opens");
    assert_eq!(gui_capture().create_balance, 1);
    drop(plugin);
    assert_eq!(gui_capture().create_balance, 0, "destroyed by the drop");
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 0);
}

/// A drop off the main thread calls nothing in the plugin there, and does not skip the
/// destruction: `gui.destroy` and `destroy` are main-thread entries, so the whole `Plugin` is
/// handed to its owner's collector (`MainWork`) and destroyed at its next run, once, and the
/// drop is counted.
#[test]
fn a_drop_off_the_main_thread_is_destroyed_on_the_main_threads_next_tick() {
    let _g = PLUGIN_LOCK.lock();
    let main = main_thread();
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 1);
    gui_reset();
    let (work, handle) = tutti_plugin_types::MainWork::new();
    let mut plugin = load_with(Arc::default(), &handle);
    let parent = {
        // SAFETY: the reference plugin never dereferences its parent.
        unsafe { tutti_plugin_types::WindowHandle::from_u64(0) }
    };
    plugin
        .open_embedded(main, &parent, tutti_plugin_types::ContentScale::IDENTITY)
        .expect("opens");
    let before = work.deferred_drops();
    std::thread::spawn(move || drop(plugin)).join().unwrap();
    assert_eq!(
        gui_capture().create_balance,
        1,
        "nothing was called on the wrong thread"
    );
    assert_eq!(work.deferred_drops(), before + 1, "counted");
    assert!(work.run(main) >= 1);
    assert_eq!(
        gui_capture().create_balance,
        0,
        "the main thread's tick destroyed the editor and the instance"
    );
    assert_eq!(work.run(main), 0, "once");
    switch_u32(b"tutti_test_plugin_set_gui_mode\0", 0);
}

/// The entry's `(inits, deinits)` the reference image has seen.
fn entry_calls() -> (u32, u32) {
    let (mut inits, mut deinits) = (0u32, 0u32);
    // SAFETY: `tutti_test_plugin_entry_calls` is `#[no_mangle] pub unsafe
    // extern "C" fn(*mut u32, *mut u32)` in the reference plugin; both are
    // valid locals.
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(*mut u32, *mut u32)> = library()
            .get(b"tutti_test_plugin_entry_calls\0")
            .expect("entry counters");
        f(&mut inits, &mut deinits);
    }
    (inits, deinits)
}

/// `entry.h`: `deinit` answers `init` when the library is finished with, and a
/// second `init` is legal only after it. A probe-then-load (open, read the
/// descriptors, drop, open again) must read init, deinit, init, deinit on the
/// plugin's entry, and two overlapping bundles share one pair. The reference
/// image stays mapped through `library()`, so its counters see every call.
/// Spec: clap.entry.init, clap.entry.deinit
#[test]
fn the_entry_is_deinitialised_when_the_last_bundle_closes() {
    let _g = PLUGIN_LOCK.lock();
    library();
    let (i0, d0) = entry_calls();

    let probe = Bundle::open(Path::new(probe_path()), None).expect("opens");
    assert_eq!(entry_calls(), (i0 + 1, d0));
    drop(probe);
    assert_eq!(entry_calls(), (i0 + 1, d0 + 1), "a probe's drop deinits");

    let first = Bundle::open(Path::new(probe_path()), None).expect("opens");
    let second = Bundle::open(Path::new(probe_path()), None).expect("opens");
    assert_eq!(entry_calls(), (i0 + 2, d0 + 1), "one init for both");
    drop(first);
    assert_eq!(entry_calls(), (i0 + 2, d0 + 1), "one bundle still open");
    drop(second);
    assert_eq!(entry_calls(), (i0 + 2, d0 + 2));
}

/// A plugin whose `init` succeeded and whose factory is then missing is
/// deinitialised on the host's error path: `init` is paired with `deinit` on
/// every path out of `open`.
#[test]
fn an_open_that_fails_after_init_deinitialises_the_entry() {
    let _g = PLUGIN_LOCK.lock();
    library();
    let set = |refused: u32| {
        // SAFETY: `tutti_test_plugin_set_factory_refused` is `#[no_mangle] pub
        // unsafe extern "C" fn(u32)` in the reference plugin.
        unsafe {
            let f: libloading::Symbol<unsafe extern "C" fn(u32)> = library()
                .get(b"tutti_test_plugin_set_factory_refused\0")
                .expect("factory switch");
            f(refused);
        }
    };
    let (i0, d0) = entry_calls();

    set(1);
    let opened = Bundle::open(Path::new(probe_path()), None);
    set(0);
    assert!(opened.is_err(), "a missing factory is refused");
    assert_eq!(entry_calls(), (i0 + 1, d0 + 1));
}
