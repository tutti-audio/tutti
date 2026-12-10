//! Smoke test for the VST2 conformance foundation: that the host loads the
//! in-repo reference plugin and reports its declared metadata, that the
//! process capture round-trips across the dlopen seam, and that the
//! tag-passthrough oracle produces exact samples. The conformance suite
//! proper builds on this rather than living here.

use std::sync::MutexGuard;
use tutti_fixtures::main_thread;
use tutti_rt::Mutex;

use tutti_plugin_types::{Driven, Wraps};
use tutti_vst2_host::{Samples, TransportInfo, Vst2ProcessContext};
// From the probe's rlib, not a hand-written mirror that can drift out of
// layout agreement with the cdylib the host loads.
use tutti_graph_node::Offset;
use tutti_ump::MidiChannel;
use tutti_vst2_test_plugin::{PROBE_UNIQUE_ID, ProcessEntry, channel_tag};

#[path = "support/active.rs"]
mod active;
#[path = "support/probe.rs"]
mod probe;
use probe::{read_capture, reset_probe};

use active::{Active, ActiveExt};
use tutti_fixtures::midi;

const SAMPLE_RATE: f64 = 48_000.0;
const BLOCK: usize = 128;

/// Serializes the whole drive→read sequence, so one test's render cannot
/// overwrite the process-global capture another is about to read.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

fn lock_probe() -> MutexGuard<'static, ()> {
    PROBE_LOCK.lock()
}

/// Load the probe through the real host, capture and switches reset.
fn load_probe() -> Active {
    let path = tutti_fixtures::vst2_probe().to_path_buf();
    reset_probe();

    Active::load(&path, SAMPLE_RATE, BLOCK)
        .unwrap_or_else(|e| panic!("host failed to load reference plugin at {path:?}: {e:?}"))
}

#[test]
fn host_loads_probe_and_reports_declared_metadata() {
    let _guard = lock_probe();
    let instance = load_probe();
    let meta = instance.loaded().metadata();

    // The exact string, not "non-empty": that is what catches a host reading
    // `AEffect::uniqueId` at the wrong offset or with the wrong signedness.
    assert_eq!(meta.id, PROBE_UNIQUE_ID as u32);
    assert_eq!(meta.name, "Tutti VST2 Probe");
    assert_eq!(meta.vendor.as_deref(), Some("Tutti"));
    // The probe's defaults: stereo in, stereo out, four parameters.
    assert_eq!(instance.loaded().pins().0.count(), 2);
    assert_eq!(instance.loaded().pins().1.count(), 2);
    assert_eq!(instance.loaded().parameter_count(), 4);
    assert_eq!(
        instance.plugin().wiring(main_thread()).latency_samples,
        Samples::ZERO
    );
}

/// A silent stereo input block and an output block to render into.
fn silent_stereo_blocks() -> (Vec<Vec<f32>>, Vec<Vec<f32>>) {
    let block = || (0..2).map(|_| vec![0.0f32; BLOCK]).collect();
    (block(), block())
}

#[test]
fn capture_round_trips_what_the_host_sent() {
    let _guard = lock_probe();
    let mut instance = load_probe();

    let (inputs, mut outputs) = silent_stereo_blocks();
    let in_refs: Vec<&[f32]> = inputs.iter().map(|v| v.as_slice()).collect();
    let mut out_refs: Vec<&mut [f32]> = outputs.iter_mut().map(|v| v.as_mut_slice()).collect();

    // Distinct, non-zero offsets are the point: `deltaFrames` must be relative
    // to the current block, and only comparing the values catches a host that
    // forwards an absolute timestamp.
    let midi = vec![
        (
            Offset::of(Samples::new(7), Samples::new(BLOCK)),
            midi::note_on(MidiChannel::FIRST, 60, 100),
        ),
        (
            Offset::of(Samples::new(64), Samples::new(BLOCK)),
            midi::note_off(MidiChannel::FIRST, 60, 0),
        ),
    ];

    let ctx = Vst2ProcessContext::new(tutti_plugin_types::SampleRate::of(SAMPLE_RATE)).midi(&midi);
    instance.process_f32(&in_refs, &mut out_refs, BLOCK, &ctx);

    let cap = read_capture();

    assert_eq!(cap.process_calls, 1, "host rendered more blocks than asked");
    assert_eq!(cap.block_size, BLOCK as i32);
    assert_eq!(cap.input_count, 2);
    assert_eq!(cap.output_count, 2);
    assert_eq!(
        cap.entry,
        ProcessEntry::Replacing,
        "host must use processReplacing, not the deprecated accumulating process"
    );

    // Lifecycle the host ran during `load`.
    assert!(
        cap.initialized,
        "host must dispatch effOpen before rendering"
    );
    assert_eq!(cap.sample_rate, SAMPLE_RATE as f32);
    assert_eq!(cap.max_block_size, BLOCK as i64);
    assert!(cap.resume_count >= 1, "host must resume before rendering");

    // The MIDI the host forwarded, with its offsets intact.
    assert_eq!(cap.event_count, 2);
    assert_eq!(cap.events[0].delta_frames, 7);
    assert_eq!(cap.events[1].delta_frames, 64);
    // Note-on status nibble 0x90 on channel 0, note 60.
    assert_eq!(cap.events[0].midi_data[0] & 0xF0, 0x90);
    assert_eq!(cap.events[0].midi_data[1], 60);
    // Note-off, either a 0x80 status or a 0x90 with zero velocity.
    let off = cap.events[1].midi_data;
    assert!(
        off[0] & 0xF0 == 0x80 || (off[0] & 0xF0 == 0x90 && off[2] == 0),
        "second event should be a note-off, got {off:?}"
    );
}

/// `kVstTransportChanged` (bit 0 of `VstTimeInfo::flags`).
const TRANSPORT_CHANGED: i32 = 1;

/// The transport-changed bit is an edge *across blocks*: the snapshot the
/// plugin read last block is what this block is compared with. The builder's
/// own test (`time_info.rs`) hands it the predecessor by hand; this pins that
/// `process_f32` keeps it, through the writer's own copy, from one block to
/// the next.
#[test]
fn the_transport_changed_edge_spans_blocks() {
    let _guard = lock_probe();
    let mut instance = load_probe();

    let (inputs, mut outputs) = silent_stereo_blocks();
    let in_refs: Vec<&[f32]> = inputs.iter().map(|v| v.as_slice()).collect();
    let mut out_refs: Vec<&mut [f32]> = outputs.iter_mut().map(|v| v.as_mut_slice()).collect();

    let stopped = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    let playing = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K).playing(true);
    let mut changed = Vec::new();
    for transport in [&stopped, &playing, &playing, &stopped] {
        let ctx = Vst2ProcessContext::new(tutti_plugin_types::SampleRate::of(SAMPLE_RATE))
            .transport(transport);
        instance.process_f32(&in_refs, &mut out_refs, BLOCK, &ctx);
        let cap = read_capture();
        assert!(cap.time_info_present, "the plugin read no transport");
        changed.push(cap.time_flags & TRANSPORT_CHANGED != 0);
    }
    // The first block has no predecessor; start, steady, stop.
    assert_eq!(changed, [false, true, false, true]);
}

#[test]
fn tag_passthrough_oracle_produces_exact_samples() {
    let _guard = lock_probe();
    let mut instance = load_probe();

    // A distinct ramp per channel, so a host that copies channel 0 into both
    // outputs fails on content as well as tag.
    let inputs: Vec<Vec<f32>> = (0..2)
        .map(|ch| (0..BLOCK).map(|i| ch as f32 + i as f32 * 0.25).collect())
        .collect();
    let mut outputs: Vec<Vec<f32>> = (0..2).map(|_| vec![f32::NAN; BLOCK]).collect();
    let in_refs: Vec<&[f32]> = inputs.iter().map(|v| v.as_slice()).collect();
    let mut out_refs: Vec<&mut [f32]> = outputs.iter_mut().map(|v| v.as_mut_slice()).collect();

    let ctx = Vst2ProcessContext::new(tutti_plugin_types::SampleRate::of(SAMPLE_RATE));
    instance.process_f32(&in_refs, &mut out_refs, BLOCK, &ctx);

    // Confirm the render happened before asserting on its output, or a host
    // that skipped `process` is judged on whatever was left in `outputs`.
    let cap = read_capture();
    assert_eq!(cap.process_calls, 1);

    // Literals, not `channel_tag(ch)` alone: expressing the expectation with
    // the shared function makes it move with any change to that function, so
    // the assertion could never fail. Cross-checked against it just below.
    const EXPECTED_TAGS: [f32; 2] = [1.0, 101.0];
    for (ch, &tag) in EXPECTED_TAGS.iter().enumerate() {
        assert_eq!(
            tag,
            channel_tag(ch),
            "probe's channel_tag no longer matches the value this test pins; \
             the oracle changed and every expectation below is stale"
        );
        for i in 0..BLOCK {
            let expected = inputs[ch][i] + tag;
            assert_eq!(
                outputs[ch][i], expected,
                "channel {ch} sample {i}: host delivered the wrong audio \
                 (got {}, expected in[{ch}][{i}]={} + tag {tag})",
                outputs[ch][i], inputs[ch][i]
            );
        }
    }

    // The oracle only distinguishes channels if the tags differ.
    assert_ne!(
        channel_tag(0),
        channel_tag(1),
        "the routing oracle depends on per-channel tags being distinct"
    );
}
