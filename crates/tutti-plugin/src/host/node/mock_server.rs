//! A mock `plugin-server` for `tutti-plugin`'s node tests: a doubling plugin
//! that echoes each chunk's MIDI as its MIDI-out, records the audio-path frames
//! it is sent as the raw bytes of the wire, and the helpers that build the
//! generic node over [`Ipc`] against it.

use std::sync::Arc;
use std::time::Duration;
use tutti_rt::Mutex;

use tutti_buffers::FloatWidth;
use tutti_graph::Offset;
use tutti_graph::contract::Direct;
use tutti_plugin_host::client_over;
use tutti_plugin_ipc::{
    AudioReply, AudioRequest, AudioSlab, ControlFrame, ControlReply, ControlRequest, Framed, Ipc,
    IpcParts, PluginBridge, ProcessAudioData, ProcessGuard, RING_SLOTS, Request, SlabLayout,
    SlabWriter,
};
use tutti_plugin_types::{
    ChannelLayout, EditorPresence, Features, MaxBlock, ParameterChanges, ParameterInfo, PluginBus,
    PluginClass, PluginDescriptor, PluginTail, PluginWiring, Prepare, PresetId,
};
use tutti_tempo::{TempoMap, TempoPoint, Transition};
use tutti_timeline::TempoReader;
use tutti_units::ParamId;
use tutti_units::{Beat, Bpm, SampleRate, Samples};

pub(super) const SR: SampleRate = SampleRate::SR_48K;
/// The slab's chunk ceiling, and the block the graph is prepared for: the
/// pipeline's chunk is this, as no quantum is given.
pub(super) const CHUNK: usize = 128;
/// The tempo map's step, in beats, and the frame it lands on at 120 BPM.
pub(super) const STEP_BEAT: f64 = 4.01;
pub(super) const STEP_FRAME: u64 = 240;
/// Beats per frame at 120 BPM and at 90 BPM, at 48 kHz.
pub(super) const BEATS_PER_FRAME_120: f64 = 2.0 / 48_000.0;
pub(super) const BEATS_PER_FRAME_90: f64 = 1.5 / 48_000.0;

/// The playhead at stream frame `frame`, rolling from beat 4: at the map's
/// tempo, so a block starting where the last ended continues the stretch (a
/// playhead that did not is a seek, which the out-of-process node reports at the call
/// and this node, reading each piece apart, does not).
pub(super) fn beat_at(frame: u64) -> f64 {
    if frame <= STEP_FRAME {
        4.0 + frame as f64 * BEATS_PER_FRAME_120
    } else {
        STEP_BEAT + (frame - STEP_FRAME) as f64 * BEATS_PER_FRAME_90
    }
}
pub(super) const PARAMS: [u32; 2] = [7, 9];
/// The preset the mock plugin reports as loaded, and the state it saves.
pub(super) const PRESET: i32 = 42;
pub(super) const STATE: [u8; 3] = [3, 1, 4];

/// The bytes of every audio-path frame the mock server was sent.
pub(super) type Record = Arc<Mutex<Vec<Said>>>;

/// A request the server was sent that a test reads back, on either connection.
#[allow(clippy::large_enum_variant)] // a test record, built once
pub(super) enum Said {
    Audio(AudioRequest),
    Control(ControlRequest),
}

/// A bridge, its mock server, and what the server was sent.
pub(super) struct Rig {
    pub(super) bridge: Arc<PluginBridge>,
    pub(super) slab: SlabWriter,
    pub(super) replies: tutti_plugin_ipc::Replies,
    pub(super) record: Record,
    /// What the hold tests read: the flushes, saves, preset loads and render
    /// modes the server was sent, which `record`'s readers do not expect.
    pub(super) seen: Record,
    pub(super) descriptor: PluginDescriptor,
    pub(super) loaded: PluginWiring,
    pub(super) threads: Threads,
}

/// The bridge thread and the server thread: the rig lives while they do.
pub(super) struct Threads {
    _bridge: tutti_plugin_ipc::IpcThread,
    _server: std::thread::JoinHandle<()>,
}

fn layout() -> SlabLayout {
    SlabLayout {
        samples_per_channel: CHUNK,
        format: FloatWidth::F32,
        slots: RING_SLOTS as u32,
        inputs: vec![ChannelLayout::STEREO],
        outputs: vec![ChannelLayout::STEREO],
    }
}

pub(super) fn no_editor(
    _: tutti_plugin_types::MainThreadMarker,
    _: &tutti_plugin_types::MainWorkHandle,
    plugin: &tutti_plugin_types::PluginRef,
    _: tutti_plugin_types::PluginFormat,
) -> tutti_plugin_types::IpcResult<Box<dyn tutti_plugin_types::Editor>> {
    Err(tutti_plugin_types::IpcError::LoadFailed {
        path: Some(plugin.path().to_path_buf()),
        stage: tutti_plugin_types::LoadStage::Opening,
        reason: "no editor in these tests".into(),
    })
}

/// A frame off the socket, whole, with its decoding. `None` at EOF.
pub(super) fn read_frame<T: Framed>(stream: &interprocess::local_socket::Stream) -> Option<T> {
    use std::io::Read;
    let mut stream = stream;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).ok()?;
    let mut bytes = vec![0u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut bytes).ok()?;
    postcard::from_bytes(&bytes).ok()
}

fn send<T: Framed>(stream: &interprocess::local_socket::Stream, message: &T) -> bool {
    let mut stream = stream;
    tutti_plugin_ipc::write_frame(&mut stream, message).is_ok()
}

/// The values the mock plugin holds, by parameter: what blocks and flushes
/// have set. The state it saves is these, read when the save is handled.
pub(super) type Held = Arc<Mutex<Vec<(ParamId, f64)>>>;

/// Sets what `changes` move in `held`, the latest point of each.
fn take_changes(held: &Held, changes: &ParameterChanges) {
    let mut held = held.lock();
    for queue in &changes.queues {
        let Some(last) = queue.points.last() else {
            continue;
        };
        match held.iter_mut().find(|(id, _)| *id == queue.param_id) {
            Some(slot) => slot.1 = last.value.get(),
            None => held.push((queue.param_id, last.value.get())),
        }
    }
}

/// The state the mock saves: each held parameter, id then value bits.
pub(super) fn encode_held(held: &[(ParamId, f64)]) -> Vec<u8> {
    let mut sorted = held.to_vec();
    sorted.sort_by_key(|(id, _)| *id);
    sorted
        .iter()
        .flat_map(|(id, value)| {
            id.get()
                .to_le_bytes()
                .into_iter()
                .chain(value.to_bits().to_le_bytes())
        })
        .collect()
}

/// The parameters a state the mock saved holds.
pub(super) fn decode_held(bytes: &[u8]) -> Vec<(ParamId, f64)> {
    bytes
        .as_chunks::<12>()
        .0
        .iter()
        .map(|chunk| {
            let id = u32::from_le_bytes(chunk[..4].try_into().expect("four bytes"));
            let bits = u64::from_le_bytes(chunk[4..].try_into().expect("eight bytes"));
            (ParamId::new(id), f64::from_bits(bits))
        })
        .collect()
}

/// The audio connection: a block is answered from the slab and logged, as is a
/// reset; the parameter changes a block or a flush carries are `held`.
fn serve_audio(
    stream: &interprocess::local_socket::Stream,
    mut slab: SlabWriter,
    log: &Record,
    seen: &Record,
    held: &Held,
    gate: Option<ReplyGate>,
) {
    let mut scratch = vec![0.0f32; CHUNK];
    while let Some(message) = read_frame::<AudioRequest>(stream) {
        let reply = match message {
            AudioRequest::ProcessAudio(data) => {
                take_changes(held, &data.param_changes);
                log.lock()
                    .push(Said::Audio(AudioRequest::ProcessAudio(data.clone())));
                let reply = answer(&mut slab, &mut scratch, data);
                if let Some(gate) = &gate {
                    let _ = gate.published.send(());
                    let _ = gate.release.recv_timeout(Duration::from_secs(60));
                }
                Some(reply)
            }
            AudioRequest::Reset => {
                log.lock().push(Said::Audio(AudioRequest::Reset));
                None
            }
            AudioRequest::ApplyParameters { id, param_changes } => {
                take_changes(held, &param_changes);
                seen.lock().push(Said::Audio(AudioRequest::ApplyParameters {
                    id,
                    param_changes,
                }));
                Some(AudioReply::ParametersApplied {
                    id,
                    outcome: tutti_plugin_ipc::ApplyOutcome::Applied,
                })
            }
        };
        if let Some(reply) = reply
            && !send(stream, &reply)
        {
            break;
        }
    }
}

/// The control connection: the queries a node makes at load and a rate change.
fn serve_control(
    stream: &interprocess::local_socket::Stream,
    log: &Record,
    seen: &Record,
    held: &Held,
    hold: Option<std::sync::mpsc::Receiver<()>>,
) {
    while let Some(Request { id, body }) = read_frame::<Request>(stream) {
        if let Some(hold) = &hold
            && matches!(
                body,
                ControlRequest::GetCurrentPreset | ControlRequest::SaveState { .. }
            )
        {
            // Unanswered until the test sends a release, which answers it from
            // what the plugin holds now; the link closing unreleased is the
            // request's loss.
            if hold.recv_timeout(Duration::from_secs(60)).is_err() {
                break;
            }
            if matches!(body, ControlRequest::SaveState { .. }) {
                let bytes = encode_held(&held.lock());
                seen.lock().push(Said::Control(ControlRequest::SaveState {
                    state_use: tutti_plugin_types::StateUse::Duplicate,
                }));
                if tutti_plugin_ipc::send_reply(
                    stream,
                    tutti_plugin_ipc::SavedState {
                        bytes,
                        pending: Vec::new(),
                    }
                    .into_reply(id),
                )
                .is_err()
                {
                    break;
                }
                continue;
            }
        }
        let reply = match body {
            ControlRequest::GetParameterList => Some(ControlReply::ParameterList {
                parameters: listed(),
            }),
            ControlRequest::GetPresetList => Some(ControlReply::PresetList {
                presets: Vec::new(),
            }),
            ControlRequest::GetCurrentPreset => Some(ControlReply::CurrentPreset {
                id: Some(PresetId::Number(PRESET)),
            }),
            ControlRequest::SaveState { .. } => {
                if tutti_plugin_ipc::send_reply(
                    stream,
                    tutti_plugin_ipc::SavedState {
                        bytes: STATE.to_vec(),
                        pending: Vec::new(),
                    }
                    .into_reply(id),
                )
                .is_err()
                {
                    break;
                }
                None
            }
            ControlRequest::LoadPreset { id: preset } => {
                seen.lock()
                    .push(Said::Control(ControlRequest::LoadPreset { id: preset }));
                Some(ControlReply::PresetLoaded { result: Ok(()) })
            }
            ControlRequest::SetSampleRate { rate } => {
                log.lock()
                    .push(Said::Control(ControlRequest::SetSampleRate { rate }));
                Some(ControlReply::SampleRateSet {
                    rate,
                    refusal: None,
                })
            }
            ControlRequest::SetRenderMode { mode } => {
                seen.lock()
                    .push(Said::Control(ControlRequest::SetRenderMode { mode }));
                Some(ControlReply::RenderModeSet {
                    mode,
                    outcome: tutti_plugin_ipc::ModeOutcome::Took,
                })
            }
            _ => None,
        };
        if let Some(reply) = reply
            && !send(stream, &ControlFrame::Reply { id, reply })
        {
            break;
        }
    }
}

pub(super) fn rig() -> Rig {
    rig_gated(None)
}

/// [`rig_control_held`] whose bridge gives up on a request the server has not
/// answered after a few tens of milliseconds, so a held save ends stalled with
/// the link standing.
pub(super) fn rig_control_stalling(release: std::sync::mpsc::Receiver<()>) -> Rig {
    let mut timeouts = tutti_plugin_types::Timeouts::default();
    timeouts.param = Duration::from_millis(50);
    timeouts.state = Duration::from_millis(50);
    build(None, Some(release), timeouts)
}

/// [`rig`] whose control server answers neither the current-preset nor the
/// state request: it holds each until `release` gets a message, which answers
/// it (a save is the parameters the plugin holds then, [`decode_held`]); a
/// `release` that is dropped instead closes the link, losing them.
pub(super) fn rig_control_held(release: std::sync::mpsc::Receiver<()>) -> Rig {
    build(None, Some(release), tutti_plugin_types::Timeouts::default())
}

/// The writes the live mock plugin was last sent in a flush, by parameter.
pub(super) fn flushed_writes(record: &Record) -> Vec<(ParamId, f64)> {
    let record = record.lock();
    let Some(Said::Audio(AudioRequest::ApplyParameters { param_changes, .. })) = record
        .iter()
        .rev()
        .find(|said| matches!(said, Said::Audio(AudioRequest::ApplyParameters { .. })))
    else {
        return Vec::new();
    };
    let mut sent: Vec<_> = param_changes
        .queues
        .iter()
        .filter_map(|queue| Some((queue.param_id, queue.points.last()?.value.get())))
        .collect();
    sent.sort_by_key(|(id, _)| *id);
    sent
}

/// How many flush requests (`ApplyParameters`) the mock server was sent,
/// whether or not they carried writes.
pub(super) fn flushes(record: &Record) -> usize {
    record
        .lock()
        .iter()
        .filter(|said| matches!(said, Said::Audio(AudioRequest::ApplyParameters { .. })))
        .count()
}

/// The parameters the mock plugin lists.
fn listed() -> Vec<ParameterInfo> {
    PARAMS
        .iter()
        .map(|&id| ParameterInfo::new(ParamId::new(id), "p"))
        .collect()
}

/// What holds a mock server's replies: the server signals `published` once a
/// block's audio is in the slab, then sends the reply only when `release`
/// gets a message. The test owns the other ends.
pub(super) struct ReplyGate {
    pub(super) published: std::sync::mpsc::Sender<()>,
    pub(super) release: std::sync::mpsc::Receiver<()>,
}

/// [`rig`] whose server holds each block's reply behind `gate`, if given.
pub(super) fn rig_gated(gate: Option<ReplyGate>) -> Rig {
    build(gate, None, tutti_plugin_types::Timeouts::default())
}

fn build(
    gate: Option<ReplyGate>,
    hold: Option<std::sync::mpsc::Receiver<()>>,
    timeouts: tutti_plugin_types::Timeouts,
) -> Rig {
    let ((audio_stream, audio), (control_stream, control)) = (
        tutti_plugin_ipc::broker_pair(),
        tutti_plugin_ipc::broker_pair(),
    );
    let (slab, handle) = AudioSlab::create(layout()).unwrap();
    let server_slab = AudioSlab::open(&handle, layout()).unwrap();
    let (bridge, thread, replies) = PluginBridge::new(
        tutti_fixtures::executor(),
        audio_stream,
        control_stream,
        tutti_plugin_types::PluginRef::file("test.vst3"),
        tutti_plugin_types::PluginFormat::Vst3,
        false,
        Some(tutti_plugin_ipc::EditorLoader::new(
            no_editor,
            tutti_fixtures::detached_work(),
        )),
        SR,
        Arc::new(tutti_plugin_ipc::ServerWatch::new()),
        timeouts,
    )
    .unwrap();
    let record: Record = Arc::default();
    let log = Arc::clone(&record);
    let seen: Record = Arc::default();
    let held: Held = Arc::default();
    std::thread::Builder::new()
        .name("mock-differential-control".into())
        .spawn({
            let log = Arc::clone(&record);
            let seen = Arc::clone(&seen);
            let held = Arc::clone(&held);
            move || serve_control(&control, &log, &seen, &held, hold)
        })
        .unwrap();
    let audio_seen = Arc::clone(&seen);
    let server = std::thread::Builder::new()
        .name("mock-differential-server".into())
        .spawn(move || {
            serve_audio(&audio, server_slab, &log, &audio_seen, &held, gate);
        })
        .unwrap();
    Rig {
        bridge,
        slab,
        replies,
        record,
        seen,
        descriptor: PluginDescriptor {
            name: "Test Plugin".into(),
            vendor: String::new(),
            version: tutti_plugin_types::PluginVersion::Absent,
            class: PluginClass::Unknown,
            editor: EditorPresence::Absent,
            measured: None,
            widths: None,
        },
        loaded: PluginWiring {
            inputs: vec![PluginBus::main(ChannelLayout::STEREO)],
            outputs: vec![PluginBus::main(ChannelLayout::STEREO)],
            latency_samples: Samples::ZERO,
            tail: PluginTail::Unknown,
            features: Features::TRANSPORT
                | Features::RENDER_MODE
                | Features::MIDI_OUT
                | Features::PARAM_AUTOMATION
                | Features::SEQUENCER_CONTEXT,
            ..PluginWiring::default()
        },
        threads: Threads {
            _bridge: thread,
            _server: server,
        },
    }
}

/// The plugin: every channel doubled, the chunk's MIDI echoed as its MIDI-out.
fn answer(slab: &mut SlabWriter, scratch: &mut [f32], data: ProcessAudioData) -> AudioReply {
    let n = data.num_samples;
    if slab.has_input(data.seq) {
        for ch in 0..2 {
            let got = slab
                .read_input_into(data.seq, ch, &mut scratch[..n])
                .unwrap_or(0);
            for s in &mut scratch[..got] {
                *s *= 2.0;
            }
            slab.write(data.seq, ch, &scratch[..got]).unwrap();
        }
        slab.publish(data.seq);
    }
    AudioReply::AudioProcessed {
        latency_us: 0,
        seq: data.seq,
        midi_out: data.midi_events,
        status: Default::default(),
        refused: false,
        writes: tutti_plugin_ipc::BlockWrites::Handed,
        refusals: Default::default(),
        lines: Default::default(),
    }
}

/// A map at 120 BPM that steps to 90 at `beat`.
pub(super) fn tempo(beat: f64) -> TempoReader {
    let point = |beat: f64, bpm: f64| TempoPoint {
        beat: Beat::new(beat),
        tempo: Bpm::of(bpm),
        transition: Transition::Step,
    };
    TempoReader::fixed(Arc::new(
        TempoMap::new(vec![point(0.0, 120.0), point(beat, 90.0)]).expect("a map"),
    ))
}

/// What the new node reads: the generic node over [`Ipc`], a fork prepared
/// offline.
pub(super) fn new_node(
    rig: Rig,
    tempo: TempoReader,
) -> (Direct<tutti_plugin_host::PluginNode<Ipc>>, Record, Threads) {
    let fork = fork_node(rig, tempo, tutti_graph::RenderMode::Offline);
    (fork.unit, fork.record, fork.threads)
}

/// A served fork node, as `ServedFork` builds one: watched, handed its wait's
/// switch, and prepared in the graph mode `mode`.
pub(super) struct ForkNode {
    pub(super) unit: Direct<tutti_plugin_host::PluginNode<Ipc>>,
    pub(super) record: Record,
    pub(super) threads: Threads,
    /// What the pipeline waits on: armed while the node's graph is offline.
    pub(super) wait: Arc<tutti_plugin_ipc::OfflineWait>,
    /// The surface the app tells the plugin its render mode through.
    pub(super) calls: tutti_plugin_ipc::IpcController,
}

pub(super) fn fork_node(rig: Rig, tempo: TempoReader, mode: tutti_graph::RenderMode) -> ForkNode {
    let (mut ipc, record, threads) = served(rig);
    let (wait, switch) = ipc.watch();
    let prepare = Prepare::new(SR, MaxBlock::new(Samples::new(CHUNK)).expect("a block"));
    let descriptor = ipc.descriptor().clone();
    let wiring = ipc.loaded().clone();
    let calls = ipc.controller();
    let activation = ipc
        .activate_anywhere(prepare)
        .unwrap_or_else(|_| panic!("the served plugin activates"));
    let mut client = client_over::<Ipc, f32>(
        activation,
        prepare,
        descriptor,
        &wiring,
        PARAMS.iter().map(|&id| ParamId::new(id)),
        ParameterChanges::SPARE_QUEUES,
        None,
    )
    .expect("the wiring is within a block's width");
    client.go_offline();
    client.adopt_wait_switch(switch);
    // The graph's prepare is what makes the served pipeline wait for a chunk.
    let graph = tutti_graph::Prepare::new(SR, MaxBlock::new(Samples::new(CHUNK)).expect("a block"))
        .with_render_mode(mode);
    ForkNode {
        unit: Direct::with_prepare(client.bind(tempo), &graph),
        record,
        threads,
        wait,
        calls,
    }
}

/// The served plugin over the mock server's bridge, not yet activated.
pub(super) fn served(rig: Rig) -> (Ipc, Record, Threads) {
    let guard = Arc::new(ProcessGuard::for_test());
    let record = Arc::clone(&rig.record);
    let threads = rig.threads;
    let ipc = Ipc::new(IpcParts {
        bridge: rig.bridge,
        guard: Arc::clone(&guard),
        descriptor: rig.descriptor,
        loaded: rig.loaded,
        format: FloatWidth::F32,
        ceiling: CHUNK,
        slab: rig.slab,
        replies: rig.replies,
        rate: SR,
        parameters: listed(),
        presets: Vec::new(),
        timeout: Duration::from_secs(5),
        origin: None,
    });
    (ipc, record, threads)
}

pub(super) fn at(frame: usize, len: usize) -> Offset {
    Offset::of(Samples::new(frame), Samples::new(len))
}
