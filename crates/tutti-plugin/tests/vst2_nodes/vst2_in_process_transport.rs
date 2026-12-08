//! **The live in-process VST2 node is told the transport its input was
//! rendered at**, read back out of the reference probe
//! (`tutti-vst2-test-plugin`), which records what `audioMasterGetTime`
//! answered on each `process` call.
//!
//! The node reads `Cx::transport_at` at its block's first frame, as the
//! out-of-process plugin node and the VST2 fork do: behind a latent path
//! (a silent source declaring 40 frames of latency feeds both its inputs, as
//! in `clap_transport.rs`), timeline frame `F − 40`, through the executor's
//! transport history; with no latency, the block's own first frame. The
//! scenes cycle through a plain roll, a seek at the block boundary, a tempo
//! change inside the block, a loop that wraps before the frame the next
//! block hears, recording, and a stop.

#![cfg(feature = "vst2")]

use crate::said_at::said_at;
use std::sync::MutexGuard;
use tutti_buffers::MaxBlock;
use tutti_fixtures::main_thread;
use tutti_rt::Mutex;
use tutti_vst2_host::Vst2Loaded;

use tutti_buffers::ChannelLayout;
use tutti_graph::{GraphBuilder, Renderer};
use tutti_graph_node::{
    Env, IntoNode, Offset, Prepare, TransportChanges, TransportPosition, Unforkable,
};
use tutti_music::LoopRange;
use tutti_music::{BeatsPerBar, MeterChange, MeterMap, NoteValue, TimeSignature};
use tutti_node_contract::Latent;
use tutti_plugin_host::PluginHandle;
use tutti_plugin_host::{PluginNode, load_client};
use tutti_timeline::ProjectMeter;
use tutti_units::Latency;
use tutti_units::{Beat, Bpm, SampleRate, Samples};
use tutti_vst2_test_plugin::{CapturedCall, ProcessCapture};

pub(crate) const SAMPLE_RATE: f64 = 48_000.0;
const BLOCK: usize = 64;
/// The latent path's latency: the node's compiled arrival.
const ARRIVAL: usize = 40;

/// `kVstTransportPlaying`.
const PLAYING: i32 = 1 << 1;
/// `kVstTransportCycleActive`.
const CYCLE_ACTIVE: i32 = 1 << 2;
/// `kVstTransportRecording`.
const RECORDING: i32 = 1 << 3;
/// `kVstNanosValid`.
const NANOS_VALID: i32 = 1 << 8;
/// `kVstClockValid`.
const CLOCK_VALID: i32 = 1 << 15;

/// Serializes against the probe's process-global capture.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_probe() -> MutexGuard<'static, ()> {
    PROBE_LOCK.lock()
}

/// Call one of the probe's exports on the image the host loaded, leaking the
/// handle (see `vst2_in_process_fork.rs`'s `probe_call`).
fn probe_call<R>(symbol: &[u8], f: impl FnOnce(*mut std::ffi::c_void) -> R) -> R {
    let path = tutti_fixtures::vst2_probe();
    // SAFETY: the path is the cdylib this crate's dev-dependency built.
    let lib = unsafe { libloading::Library::new(path) }
        .unwrap_or_else(|e| panic!("re-open reference plugin at {path:?}: {e}"));
    // SAFETY: the symbol names are the probe's `#[no_mangle]` exports.
    let sym: libloading::Symbol<*mut std::ffi::c_void> = unsafe { lib.get(symbol) }
        .unwrap_or_else(|e| panic!("probe missing {}: {e}", String::from_utf8_lossy(symbol)));
    let r = f(*sym);
    std::mem::forget(lib);
    r
}

pub(crate) fn reset_probe() {
    for symbol in [
        &b"tutti_vst2_probe_reset_capture\0"[..],
        b"tutti_vst2_probe_reset_switches\0",
    ] {
        probe_call(symbol, |sym| {
            // SAFETY: both are `extern "C" fn()`.
            let f: extern "C" fn() = unsafe { std::mem::transmute(sym) };
            f();
        });
    }
}

pub(crate) fn read_capture() -> ProcessCapture {
    let mut cap = ProcessCapture::empty();
    probe_call(b"tutti_vst2_probe_capture\0", |sym| {
        // SAFETY: the probe exports this as
        // `unsafe extern "C" fn(*mut ProcessCapture) -> bool`.
        let f: unsafe extern "C" fn(*mut ProcessCapture) -> bool =
            unsafe { std::mem::transmute(sym) };
        unsafe { f(&mut cap) }
    });
    cap
}

fn load() -> (PluginNode<Vst2Loaded>, PluginHandle) {
    load_over(scene_tempo())
}

/// The probe, loaded in process and bound to `tempo`.
pub(crate) fn load_over(
    tempo: tutti_timeline::TempoReader,
) -> (PluginNode<Vst2Loaded>, PluginHandle) {
    let path = tutti_fixtures::vst2_probe();
    let (client, handle) = load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(path),
        SampleRate::of(SAMPLE_RATE),
    )
    .unwrap_or_else(|e| panic!("in-process load of the probe at {path:?}: {e:?}"));
    (client.bind(tempo), handle)
}

/// The project's tempo map behind [`scene`]: 120 BPM, 90 around the tempo
/// scenes' change and 100 around the stopped scenes' beat, so the tempo the
/// plugin is told from the map is the one the scene's transport carries at
/// each frame. (A tempo point is the map's way to say what a transport's
/// own tempo change says.)
fn scene_map(blocks: usize) -> tutti_tempo::TempoMap {
    use tutti_tempo::{TempoMap, TempoPoint, Transition};
    let point = |beat: f64, bpm: f64| TempoPoint {
        beat: Beat::new(beat),
        tempo: Bpm::of(bpm),
        transition: Transition::Step,
    };
    let mut points = vec![point(0.0, 120.0)];
    for b in 0..blocks {
        let base = 4.0 + b as f64;
        match b % 6 {
            2 => points.extend([point(base + 0.4, 90.0), point(base + 0.6, 120.0)]),
            5 => points.extend([point(base - 0.1, 100.0), point(base + 0.1, 120.0)]),
            _ => {}
        }
    }
    TempoMap::new(points).expect("a map")
}

/// A reader of [`scene_map`], for the nodes under test.
fn scene_tempo() -> tutti_timeline::TempoReader {
    tutti_timeline::TempoReader::fixed(std::sync::Arc::new(scene_map(64)))
}

/// The live node fed by a silent source of `arrival` frames' latency on both
/// its inputs, its outputs global.
fn rig<N: IntoNode>(node: N, arrival: usize) -> (Renderer, N::Controls) {
    let stereo = ChannelLayout::from_count(2);
    let mut g = GraphBuilder::new(ChannelLayout::EMPTY, stereo);
    let latent = g.add(Unforkable(Latent::new(Latency::new(Samples::new(arrival)))));
    let (key, controls) = g.add_with_controls(node);
    for port in 0..2 {
        g.connect(latent, 0, key, port);
    }
    g.pipe_output(key);
    let r = g
        .renderer(Prepare::new(
            SampleRate::of(SAMPLE_RATE),
            MaxBlock::of(Samples::new(BLOCK)),
        ))
        .expect("the graph compiles");
    (r, controls)
}

/// One scene per block: the transport at its first frame, and the changes
/// inside it.
fn scene(b: usize) -> (TransportPosition, TransportChanges) {
    let base = 4.0 + b as f64;
    let mut changes = TransportChanges::NONE;
    let rolling = TransportPosition::new(true, Bpm::of(120.0), Beat::new(base), None);
    let t = match b % 6 {
        0 => rolling,
        // A seek at the block boundary, far from where the last block left
        // off.
        1 => TransportPosition::new(true, Bpm::of(120.0), Beat::new(64.0 + base), None),
        // A tempo change inside the block, after the frame the next block
        // hears (frame 24 of this one) and before it.
        2 => {
            let at = Offset::of(Samples::new(10), Samples::new(BLOCK));
            changes
                .push(
                    at,
                    TransportPosition::new(true, Bpm::of(90.0), Beat::new(base + 0.5), None),
                )
                .expect("a change inside the block");
            rolling
        }
        // A loop 16 frames long from here: it wraps at frame 16, before
        // frame 24, which the next block's first frame hears.
        3 => TransportPosition::new(
            true,
            Bpm::of(120.0),
            Beat::new(base),
            Some(
                LoopRange::new(Beat::new(base), Beat::new(base + 16.0 / 24_000.0)).expect("a loop"),
            ),
        ),
        4 => rolling.with_recording(true),
        _ => TransportPosition::new(false, Bpm::of(100.0), Beat::new(base), None),
    };
    (t, changes)
}

/// What the plugin was told on one render call.
#[derive(Debug)]
struct Told {
    /// The call's first frame inside the block.
    start: usize,
    /// The call's frame count.
    frames: usize,
    ppq: f64,
    tempo: f64,
    playing: bool,
    recording: bool,
    cycling: bool,
    flags: i32,
    sample_pos: f64,
    samples_to_next_clock: i32,
    nanoseconds: f64,
}

impl Told {
    fn of(call: &CapturedCall, start: usize) -> Self {
        Self {
            start,
            frames: call.frames as usize,
            ppq: call.ppq_pos,
            tempo: call.tempo,
            playing: call.flags & PLAYING != 0,
            recording: call.flags & RECORDING != 0,
            cycling: call.flags & CYCLE_ACTIVE != 0,
            flags: call.flags,
            sample_pos: call.sample_pos,
            samples_to_next_clock: call.samples_to_next_clock,
            nanoseconds: call.nanoseconds,
        }
    }

    /// Whether this is `t` (the beat to well under a frame).
    fn is(&self, t: &TransportPosition) -> bool {
        (self.ppq - t.beat().get()).abs() < 1e-9
            && self.tempo == t.tempo.get()
            && self.playing == t.playing
            && self.recording == t.recording()
            && self.cycling == t.looping.is_some()
    }
}

/// Render `blocks` scenes through `r`, one block each; return each block's
/// `Env` and what the plugin was told on each call of it, in order. The calls
/// of a block cover its frames once.
fn render_scenes(r: &mut Renderer, blocks: usize) -> Vec<(Env, Vec<Told>)> {
    let mut out = vec![vec![0.0f32; BLOCK]; 2];
    let mut seen = Vec::with_capacity(blocks);
    let mut recorded = read_capture().calls().len();
    for b in 0..blocks {
        let (transport, changes) = scene(b);
        let env = Env {
            frame: r.executor().frame(),
            sample_rate: SampleRate::of(SAMPLE_RATE),
            block_len: Samples::new(BLOCK),
            transport,
            changes,
            play: tutti_graph_node::PlayClock::ZERO,
        };
        let mut outs: Vec<&mut [f32]> = out.iter_mut().map(|c| &mut c[..]).collect();
        r.executor_mut()
            .process_with_changes(BLOCK, &transport, &changes, &[], &mut outs);
        let cap = read_capture();
        assert!(cap.time_info_present, "the plugin was answered");
        let mut start = 0;
        let told: Vec<Told> = cap.calls()[recorded..]
            .iter()
            .map(|call| {
                let told = Told::of(call, start);
                start += told.frames;
                told
            })
            .collect();
        assert_eq!(start, BLOCK, "block {b}: the calls cover the block once");
        recorded = cap.calls().len();
        seen.push((env, told));
    }
    seen
}

/// The calls of block `b` whose transport differs from `said(frame)`, the
/// graph's own transport at the timeline frame each call heard.
fn mistold(seen: &[(Env, Vec<Told>)], b: usize, behind: usize) -> Vec<(&Told, TransportPosition)> {
    seen[b]
        .1
        .iter()
        .map(|told| {
            let heard = (b * BLOCK + told.start)
                .checked_sub(behind)
                .map(|f| f as u64);
            (told, said_at(seen, heard))
        })
        .filter(|(told, want)| !told.is(want))
        .collect()
}

/// **Behind a latent path**, each call of a block is told the transport 40
/// frames before its first frame: the graph's own transport at that frame,
/// across a seek at the boundary, a tempo change, a loop that wrapped before
/// that frame, a record toggle and a stop — not the block's own. A change
/// inside the block cuts it, and each piece is told its own.
#[test]
fn a_live_node_behind_a_latent_path_is_told_its_inputs_transport() {
    let _lock = lock_probe();
    reset_probe();
    let (client, handle) = load();
    let (mut r, _) = rig(client, ARRIVAL);

    const BLOCKS: usize = 24;
    let seen = render_scenes(&mut r, BLOCKS);

    let mut differs = 0;
    for (b, (env, calls)) in seen.iter().enumerate() {
        let wrong = mistold(&seen, b, ARRIVAL);
        assert!(wrong.is_empty(), "block {b}: told {wrong:?}");
        if !calls[0].is(&env.transport) {
            differs += 1;
        }
    }
    // The previous block's transport is not this one's: the test can tell.
    assert!(differs >= BLOCKS - 1, "{differs} blocks could tell");
    // The loop scene's wrap is inside the window: block 4 hears block 3's
    // loop wrapped (8 frames past its start).
    let wrapped = said_at(&seen, Some(4 * BLOCK as u64 - ARRIVAL as u64));
    assert!(wrapped.looping.is_some());
    assert!((wrapped.beat().get() - (7.0 + 8.0 / 24_000.0)).abs() < 1e-12);
    // The seek at block 1's first frame reaches the plugin's input 40 frames
    // in, inside block 1, and is no change of block 1's `Env`: block 1 is told
    // the pre-seek beat, and block 2's first call, which hears the seek, is
    // told a beat past it.
    for told in &seen[1].1 {
        assert!(told.ppq < 64.0, "block 1 is told {}", told.ppq);
    }
    assert!(
        seen[2].1[0].ppq > 64.0,
        "block 2's first call hears the seek, told {}",
        seen[2].1[0].ppq
    );
    drop(handle);
}

/// **With no latency** each call of a block is told the graph's own transport
/// at the call's first frame: the block's head, then each change's.
#[test]
fn a_live_node_with_no_latency_is_told_the_blocks_own_time() {
    let _lock = lock_probe();
    reset_probe();
    let (client, handle) = load();
    let (mut r, _) = rig(client, 0);

    let seen = render_scenes(&mut r, 12);
    for b in 0..seen.len() {
        let wrong = mistold(&seen, b, 0);
        assert!(wrong.is_empty(), "block {b}: told {wrong:?}");
    }
    drop(handle);
}

fn seven_eight() -> ProjectMeter {
    ProjectMeter::new(MeterMap::new([MeterChange::new(
        Beat::new(0.0),
        TimeSignature::new(BeatsPerBar::of(7), NoteValue::EIGHTH),
    )]))
}

/// **The live node's meter** reaches the plugin: a 7/8 meter installed with
/// `set_meter` on the client before it went in; cleared, after it went in,
/// through the controls inserting it handed back (4/4); and installed
/// again through them.
#[test]
fn the_live_node_tells_the_plugin_its_meter() {
    let _lock = lock_probe();
    reset_probe();
    let (client, handle) = load();
    assert!(!client.controls().has_meter());
    client.controls().set_meter(seven_eight());
    assert!(client.controls().has_meter());
    let (mut r, meter) = rig(client, ARRIVAL);
    render_scenes(&mut r, 2);
    let cap = read_capture();
    assert_eq!(cap.time_sig_numerator, 7);
    assert_eq!(cap.time_sig_denominator, 8);

    meter.clear_meter();
    render_scenes(&mut r, 1);
    assert_eq!(read_capture().time_sig_numerator, 4, "no meter is 4/4");

    meter.set_meter(seven_eight());
    render_scenes(&mut r, 1);
    assert_eq!(
        read_capture().time_sig_numerator,
        7,
        "installed after insertion"
    );
    drop(handle);
}

/// **`Plugin::set_meter` reaches an in-process VST2** (its VST2 arm): the
/// catalog's `Plugin` for the probe is given 7/8 before it goes in, and the
/// plugin is told 7/8.
#[test]
fn plugin_set_meter_reaches_an_in_process_vst2() {
    let _lock = lock_probe();
    reset_probe();
    let plugin = tutti_plugin::catalog::Plugin::open(
        main_thread(),
        tutti_fixtures::executor(),
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_db::Loadable::uncatalogued(tutti_plugin_types::PluginRef::file(
            tutti_fixtures::vst2_probe(),
        )),
        SampleRate::of(SAMPLE_RATE),
    )
    .expect("the probe opens");
    let handle = plugin.handle().clone();
    plugin.node_controls().set_meter(seven_eight());
    let (mut r, _) = rig(plugin.bind(scene_tempo()), 0);
    render_scenes(&mut r, 1);
    assert_eq!(read_capture().time_sig_numerator, 7);
    drop(handle);
}

/// **The plugin is told the project time in samples, the nearest MIDI
/// clock and the host's clock**, each block, analytically: every scene
/// starts a beat on from the last, a jump, so `samplePos` is re-seated to
/// the beat's time at the tempo (`beat × 60 / tempo × 48 000`; that it rolls
/// through a tempo change between jumps is `transport_source`'s unit test),
/// and
/// `samplesToNextClock` the signed distance to the nearest 24-ppq clock at
/// that tempo, both under their scenes' seeks, tempo change, loop and stop;
/// `nanoSeconds` is flagged and never runs backwards.
#[test]
fn a_live_node_is_told_project_time_the_midi_clock_and_the_host_clock() {
    let _lock = lock_probe();
    reset_probe();
    let (client, handle) = load();
    let (mut r, _) = rig(client, 0);

    let seen = render_scenes(&mut r, 12);
    let mut last_ns = f64::NEG_INFINITY;
    for (b, (_, calls)) in seen.iter().enumerate() {
        for told in calls {
            let heard = said_at(&seen, Some((b * BLOCK + told.start) as u64));
            let (beat, tempo) = (told.ppq, told.tempo);
            assert!(told.is(&heard), "block {b}: told {told:?}, said {heard:?}");

            let frames_per_quarter = 60.0 / tempo * SAMPLE_RATE;
            let want_pos = (beat * frames_per_quarter).round();
            assert!(
                (told.sample_pos - want_pos).abs() <= 1.0,
                "block {b}: samplePos {} for beat {beat} at {tempo} BPM, want {want_pos}",
                told.sample_pos
            );

            let clocks = beat * 24.0;
            let want_clock = ((clocks.round() - clocks) / 24.0 * frames_per_quarter).round();
            assert_ne!(told.flags & CLOCK_VALID, 0, "block {b}: clock flagged");
            assert!(
                (f64::from(told.samples_to_next_clock) - want_clock).abs() <= 1.0,
                "block {b}: samplesToNextClock {}, want {want_clock}",
                told.samples_to_next_clock
            );

            assert_ne!(told.flags & NANOS_VALID, 0, "block {b}: host clock flagged");
        }
        // The host clock is read once per block; each later call is told it
        // advanced by the frames before it, and a block's clock never runs
        // back from the block before.
        for pair in calls.windows(2) {
            let step = pair[1].nanoseconds - pair[0].nanoseconds;
            let want = pair[0].frames as f64 / SAMPLE_RATE * 1e9;
            assert!(
                (step - want).abs() < 1.0,
                "block {b}: stepped {step} ns, want {want}"
            );
        }
        assert!(
            calls[0].nanoseconds >= last_ns,
            "block {b}: the clock ran back"
        );
        last_ns = calls[0].nanoseconds;
    }
    drop(handle);
}
