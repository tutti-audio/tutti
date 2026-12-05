//! A mock `plugin-server` for tests of a served plugin: a doubling plugin that
//! echoes each chunk's MIDI as its MIDI-out, records the audio-path frames it
//! is sent as the raw bytes of the wire, and the helpers that build the generic
//! node over [`Ipc`] and a handle over its [`tutti_plugin_ipc::IpcController`] against it. A rig
//! built on the public API; it holds no door on a production type.

// Test support, not API: it panics where a test's rig fails, and starts the
// threads a served plugin's two ends run on.
#![allow(
    clippy::missing_panics_doc,
    clippy::missing_errors_doc,
    clippy::disallowed_methods,
    reason = "a test rig: a failure of the rig is the test's, and the mock server runs on threads of its own"
)]

use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tutti_rt::Mutex;

use tutti_buffers::FloatWidth;
use tutti_graph::Offset;
use tutti_graph::contract::Direct;
use tutti_plugin_host::{PluginHandle, client_over};
use tutti_plugin_ipc::{
    AttachedRequest, AudioReply, AudioRequest, AudioSlab, ControlFrame, ControlReply,
    ControlRequest, Framed, Ipc, IpcParts, IpcThread, News, PluginBridge, ProcessAudioData,
    ProcessGuard, RING_SLOTS, Request, SlabLayout, SlabWriter,
};
use tutti_plugin_types::{
    ChannelLayout, EditorPresence, Features, MaxBlock, ParameterChanges, ParameterInfo, PluginBus,
    PluginClass, PluginDescriptor, PluginTail, PluginWiring, Prepare, PresetId,
};
use tutti_timeline::TempoReader;
use tutti_units::ParamId;
use tutti_units::{Normalized, SampleRate, Samples};

/// The executor the mock's bridge watches its server on: one for the process, as
/// the bridge holds only a weak handle to it.
fn executor() -> &'static tutti_platform::Executor {
    static EXECUTOR: OnceLock<tutti_platform::Executor> = OnceLock::new();
    EXECUTOR.get_or_init(tutti_platform::Executor::new)
}

/// The rate the mock's bridge and the nodes over it run at.
pub const SR: SampleRate = SampleRate::SR_48K;
/// The slab's chunk ceiling, and the block the graph is prepared for: the
/// pipeline's chunk is this, as no quantum is given.
pub const CHUNK: usize = 128;
/// The tempo map's step, in beats, and the frame it lands on at 120 BPM.
pub const STEP_BEAT: f64 = 4.01;
/// The frame the tempo map's step lands on at 120 BPM, at 48 kHz.
pub const STEP_FRAME: u64 = 240;
/// Beats per frame at 120 BPM and at 90 BPM, at 48 kHz.
pub const BEATS_PER_FRAME_120: f64 = 2.0 / 48_000.0;
/// Beats per frame at 90 BPM, at 48 kHz.
pub const BEATS_PER_FRAME_90: f64 = 1.5 / 48_000.0;

/// The playhead at stream frame `frame`, rolling from beat 4: at the map's
/// tempo, so a block starting where the last ended continues the stretch (a
/// playhead that did not is a seek, which the out-of-process node reports at the call
/// and this node, reading each piece apart, does not).
pub fn beat_at(frame: u64) -> f64 {
    if frame <= STEP_FRAME {
        4.0 + frame as f64 * BEATS_PER_FRAME_120
    } else {
        STEP_BEAT + (frame - STEP_FRAME) as f64 * BEATS_PER_FRAME_90
    }
}

/// The parameter ids the mock plugin lists.
pub const PARAMS: [u32; 2] = [7, 9];
/// The preset the mock plugin reports as loaded, and the state it saves.
pub const PRESET: i32 = 42;
/// The state the mock plugin saves while none is held.
pub const STATE: [u8; 3] = [3, 1, 4];

/// The bytes of every audio-path frame the mock server was sent.
pub type Record = Arc<Mutex<Vec<Said>>>;

/// A request the server was sent that a test reads back, on either connection.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // a test record, built once
pub enum Said {
    /// A request on the audio connection.
    Audio(AudioRequest),
    /// A request on the control connection.
    Control(ControlRequest),
}

/// A bridge, its mock server, and what the server was sent.
#[derive(Debug)]
pub struct Rig {
    /// The client end of both connections.
    pub bridge: Arc<PluginBridge>,
    /// The client's writer of the audio slab.
    pub slab: SlabWriter,
    /// The bridge's replies, which the served plugin reads its answers from.
    pub replies: tutti_plugin_ipc::Replies,
    /// What the server was sent on the audio path and the rate it was told.
    pub record: Record,
    /// What the hold tests read: the flushes, saves, preset loads and render
    /// modes the server was sent, which `record`'s readers do not expect.
    pub seen: Record,
    /// The descriptor the plugin loaded with.
    pub descriptor: PluginDescriptor,
    /// The wiring the plugin loaded with.
    pub loaded: PluginWiring,
    /// The threads that serve it.
    pub threads: Threads,
    /// What a test sets on the server while the plugin is served.
    pub knobs: Knobs,
    /// The server's watch, which the bridge, the process's end and the host's
    /// verdict latch the server's death on: a test declares the cause the
    /// watch would latch (`ServerWatch::declare`) to model the server's end.
    pub watch: Arc<tutti_plugin_ipc::ServerWatch>,
}

/// The server's end of the control connection, and the lock that keeps the
/// frames of a reply and of news whole on it.
#[derive(Debug)]
struct ControlOut {
    stream: interprocess::local_socket::Stream,
    write: Mutex<()>,
}

/// What a test sets on a mock server after the plugin is served (a clone of a
/// [`Rig`]'s, which the served plugin consumes).
#[derive(Clone, Debug)]
pub struct Knobs {
    /// What the plugin lists as its parameters: the table a served plugin's
    /// writes are checked against. A test changes it, then has the server
    /// announce the change ([`announce_titles`](Self::announce_titles)).
    pub listed: Arc<Mutex<Vec<ParameterInfo>>>,
    /// Whether the server answers a request for the parameter list. While it
    /// does not, a list the host asked for stays in flight.
    pub answering_list: Arc<std::sync::atomic::AtomicBool>,
    /// The values the plugin holds, which a read of a parameter answers and
    /// which a block or a flush's changes set.
    pub held: Held,
    /// The server's end of the control connection, which news is sent on.
    news: Arc<ControlOut>,
}

impl Knobs {
    /// The server tells the host the plugin's titles, units or flags changed
    /// (`News::PluginParamTitlesChanged`): the host reads the parameter list
    /// again, and a write is unanswered until it has.
    pub fn announce_titles(&self) {
        let _frame = self.news.write.lock();
        assert!(
            send(
                &self.news.stream,
                &ControlFrame::News(News::PluginParamTitlesChanged)
            ),
            "the host is gone"
        );
    }
}

/// The bridge thread and the server thread: the rig lives while they do.
#[derive(Debug)]
pub struct Threads {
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

/// An editor loader that refuses every plugin: the mock has no editor.
pub fn no_editor(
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
pub(crate) fn read_frame<T: Framed>(stream: &interprocess::local_socket::Stream) -> Option<T> {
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
pub type Held = Arc<Mutex<Vec<(ParamId, f64)>>>;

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
pub fn encode_held(held: &[(ParamId, f64)]) -> Vec<u8> {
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
pub fn decode_held(bytes: &[u8]) -> Vec<(ParamId, f64)> {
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

/// What the control connection says of the plugin's parameter list.
#[derive(Debug, Clone)]
struct Listing {
    listed: Arc<Mutex<Vec<ParameterInfo>>>,
    answering: Arc<std::sync::atomic::AtomicBool>,
}

/// The control connection: the queries a node makes at load and a rate change.
fn serve_control(
    out: &ControlOut,
    log: &Record,
    seen: &Record,
    held: &Held,
    listing: &Listing,
    hold: Option<std::sync::mpsc::Receiver<()>>,
) {
    let stream = &out.stream;
    while let Some(Request { id, body }) = read_frame::<Request>(stream) {
        // The object a state frame announces is taken before anything is
        // held, so the frames after it stay in step.
        if let ControlRequest::Attached(
            AttachedRequest::LoadState { blob, .. } | AttachedRequest::StageState { blob, .. },
        ) = &body
        {
            tutti_plugin_ipc::take_object(stream, blob.clone())
                .expect("the object follows its state");
        }
        if let Some(hold) = &hold
            && matches!(
                body,
                ControlRequest::GetCurrentPreset
                    | ControlRequest::SaveState { .. }
                    | ControlRequest::Attached(AttachedRequest::LoadState { .. })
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
                // A reply is whole on the stream beside the news a test sends.
                let _frame = out.write.lock();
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
            ControlRequest::GetParameterList => listing
                .answering
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| ControlReply::ParameterList {
                    parameters: listing.listed.lock().clone(),
                }),
            ControlRequest::GetParameter { param_id } => Some(ControlReply::ParameterValue {
                value: held
                    .lock()
                    .iter()
                    .find(|(id, _)| *id == param_id)
                    .and_then(|&(_, value)| Normalized::new(value)),
            }),
            ControlRequest::GetPresetList => Some(ControlReply::PresetList {
                presets: Vec::new(),
            }),
            ControlRequest::GetCurrentPreset => Some(ControlReply::CurrentPreset {
                id: Some(PresetId::Number(PRESET)),
            }),
            ControlRequest::SaveState { .. } => {
                let _frame = out.write.lock();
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
            ControlRequest::Attached(AttachedRequest::LoadState { .. }) => {
                Some(ControlReply::StateLoaded { error: None })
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
        if let Some(reply) = reply {
            let _frame = out.write.lock();
            if !send(stream, &ControlFrame::Reply { id, reply }) {
                break;
            }
        }
    }
}

/// A rig whose server answers every block at once.
pub fn rig() -> Rig {
    rig_gated(None)
}

/// [`rig_control_held`] whose bridge gives up on a request the server has not
/// answered after a few tens of milliseconds, so a held save ends stalled with
/// the link standing.
pub fn rig_control_stalling(release: std::sync::mpsc::Receiver<()>) -> Rig {
    let mut timeouts = tutti_plugin_types::Timeouts::default();
    timeouts.param = Duration::from_millis(50);
    timeouts.state = Duration::from_millis(50);
    build(None, Some(release), timeouts)
}

/// [`rig`] whose control server answers neither the current-preset nor the
/// state request: it holds each until `release` gets a message, which answers
/// it (a save is the parameters the plugin holds then, [`decode_held`]); a
/// `release` that is dropped instead closes the link, losing them.
pub fn rig_control_held(release: std::sync::mpsc::Receiver<()>) -> Rig {
    build(None, Some(release), tutti_plugin_types::Timeouts::default())
}

/// The writes the live mock plugin was last sent in a flush, by parameter.
pub fn flushed_writes(record: &Record) -> Vec<(ParamId, f64)> {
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
pub fn flushes(record: &Record) -> usize {
    record
        .lock()
        .iter()
        .filter(|said| matches!(said, Said::Audio(AudioRequest::ApplyParameters { .. })))
        .count()
}

/// How many writes of `id` the mock server was sent, in a block or a flush:
/// what the plugin saw of the host's writes of it, so a write the host
/// refused at the call is not counted. Reads both the rig's `record` and its
/// `seen`.
pub fn writes_received(records: &[&Record], id: ParamId) -> usize {
    records
        .iter()
        .flat_map(|record| record.lock().iter().map(writes_in).collect::<Vec<_>>())
        .map(|queues| {
            queues
                .iter()
                .filter(|(param, _)| *param == id)
                .map(|&(_, n)| n)
                .sum::<usize>()
        })
        .sum()
}

/// The writes one request carries, by parameter.
fn writes_in(said: &Said) -> Vec<(ParamId, usize)> {
    let changes = match said {
        Said::Audio(AudioRequest::ApplyParameters { param_changes, .. }) => param_changes,
        Said::Audio(AudioRequest::ProcessAudio(data)) => &data.param_changes,
        _ => return Vec::new(),
    };
    changes
        .queues
        .iter()
        .map(|queue| (queue.param_id, queue.points.len()))
        .collect()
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
#[derive(Debug)]
pub struct ReplyGate {
    /// Signalled once a block's audio is in the slab.
    pub published: std::sync::mpsc::Sender<()>,
    /// A message sends the held reply.
    pub release: std::sync::mpsc::Receiver<()>,
}

/// [`rig`] whose server holds each block's reply behind `gate`, if given.
pub fn rig_gated(gate: Option<ReplyGate>) -> Rig {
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
    let watch = Arc::new(tutti_plugin_ipc::ServerWatch::new());
    let (slab, handle) = AudioSlab::create(layout()).unwrap();
    let server_slab = AudioSlab::open(&handle, layout()).unwrap();
    let (bridge, thread, replies) = PluginBridge::new(
        executor(),
        audio_stream,
        control_stream,
        tutti_plugin_types::PluginRef::file("test.vst3"),
        tutti_plugin_types::PluginFormat::Vst3,
        false,
        Some(tutti_plugin_ipc::EditorLoader::new(
            no_editor,
            tutti_plugin_types::MainWork::new().1,
        )),
        SR,
        Arc::clone(&watch),
        timeouts,
    )
    .unwrap();
    let record: Record = Arc::default();
    let log = Arc::clone(&record);
    let seen: Record = Arc::default();
    let held: Held = Arc::default();
    let listing = Listing {
        listed: Arc::new(Mutex::new(listed())),
        answering: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    };
    let news = Arc::new(ControlOut {
        stream: control,
        write: Mutex::new(()),
    });
    std::thread::Builder::new()
        .name("mock-differential-control".into())
        .spawn({
            let log = Arc::clone(&record);
            let seen = Arc::clone(&seen);
            let held = Arc::clone(&held);
            let news = Arc::clone(&news);
            let listing = listing.clone();
            move || serve_control(&news, &log, &seen, &held, &listing, hold)
        })
        .unwrap();
    let audio_seen = Arc::clone(&seen);
    let audio_held = Arc::clone(&held);
    let server = std::thread::Builder::new()
        .name("mock-differential-server".into())
        .spawn(move || {
            serve_audio(&audio, server_slab, &log, &audio_seen, &audio_held, gate);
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
        knobs: Knobs {
            listed: listing.listed,
            answering_list: listing.answering,
            held,
            news,
        },
        watch,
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

/// What the new node reads: the generic node over [`Ipc`], a fork prepared
/// offline.
pub fn new_node(
    rig: Rig,
    tempo: TempoReader,
) -> (Direct<tutti_plugin_host::PluginNode<Ipc>>, Record, Threads) {
    let fork = fork_node(rig, tempo, tutti_graph::RenderMode::Offline);
    (fork.unit, fork.record, fork.threads)
}

/// A served fork node, as `ServedFork` builds one: watched, handed its wait's
/// switch, and prepared in the graph mode `mode`.
#[derive(Debug)]
pub struct ForkNode {
    /// The node, rendered by hand.
    pub unit: Direct<tutti_plugin_host::PluginNode<Ipc>>,
    /// What the server was sent.
    pub record: Record,
    /// The threads that serve it.
    pub threads: Threads,
    /// What the pipeline waits on: armed while the node's graph is offline.
    pub wait: Arc<tutti_plugin_ipc::OfflineWait>,
    /// The surface the app tells the plugin its render mode through.
    pub calls: tutti_plugin_ipc::IpcController,
    /// The handle over the same served plugin ([`served_handle`]).
    pub handle: PluginHandle,
}

/// [`ForkNode`] over `rig`, its transport read from `tempo`.
pub fn fork_node(rig: Rig, tempo: TempoReader, mode: tutti_graph::RenderMode) -> ForkNode {
    let (mut ipc, record, threads) = served(rig);
    let (wait, switch) = ipc.watch();
    let prepare = Prepare::new(SR, MaxBlock::new(Samples::new(CHUNK)).expect("a block"));
    let descriptor = ipc.descriptor().clone();
    let wiring = ipc.loaded().clone();
    let calls = ipc.controller();
    let handle = served_handle(&ipc);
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
        handle,
    }
}

/// The served plugin over the mock server's bridge, not yet activated.
pub fn served(rig: Rig) -> (Ipc, Record, Threads) {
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
        parameters: rig.knobs.listed.lock().clone(),
        presets: Vec::new(),
        timeout: Duration::from_secs(5),
        origin: None,
    });
    (ipc, record, threads)
}

/// The offset `len` frames long that starts `frame` frames in.
pub fn at(frame: usize, len: usize) -> Offset {
    Offset::of(Samples::new(frame), Samples::new(len))
}

/// The lifecycle of a served plugin a test does not announce a render mode to.
#[derive(Debug)]
struct NoLifecycle;

impl tutti_plugin_host::ModeAnnouncer for NoLifecycle {
    fn announce(
        &self,
        _mode: tutti_plugin_types::RenderMode,
        _tell: &dyn Fn(tutti_plugin_types::RenderMode) -> bool,
    ) -> bool {
        false
    }
}

/// The handle over the served plugin `ipc`, as a served plugin's control
/// serves it, with a guard that owns no subprocess and no render mode to
/// announce.
pub fn served_handle(ipc: &Ipc) -> PluginHandle {
    PluginHandle::out_of_process(
        ipc.controller(),
        Arc::new(NoLifecycle),
        ipc.descriptor().clone(),
        ipc.loaded().clone(),
        Default::default(),
    )
    .with_server_pid(std::process::id())
}

/// What a scripted server says for a request: its answer, or news.
#[derive(Debug)]
pub enum Say {
    /// The answer to the request.
    Reply(ControlReply),
    /// An unsolicited notice.
    News(News),
    /// A state: its `StateReady` frame and the object that follows it.
    State(Vec<u8>),
}

impl From<ControlReply> for Say {
    fn from(reply: ControlReply) -> Self {
        Self::Reply(reply)
    }
}

impl From<News> for Say {
    fn from(news: News) -> Self {
        Self::News(news)
    }
}

/// Serves the server's end of the control connection on its own thread with
/// `lane`. The audio connection is read and not answered. The returned handle is
/// the audio lane's, which ends with the host.
fn serve_lanes(
    audio: interprocess::local_socket::Stream,
    control: interprocess::local_socket::Stream,
    lane: impl Fn(&interprocess::local_socket::Stream) + Send + Sync + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mock-plugin-server-control".to_string())
        .spawn(move || lane(&control))
        .unwrap();
    std::thread::Builder::new()
        .name("mock-plugin-server".to_string())
        .spawn(move || while read_frame::<AudioRequest>(&audio).is_some() {})
        .unwrap()
}

/// The wiring the scripted plugin loads with: stereo, an editor, no bypass of
/// its own.
pub fn editor_wiring() -> PluginWiring {
    PluginWiring {
        inputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        outputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        latency_samples: Samples::ZERO,
        tail: PluginTail::Unknown,
        features: Features::EDITOR,
        probed: Features::EDITOR,
        ..PluginWiring::default()
    }
}

/// A handle over a plugin loaded as `loaded` whose server `respond`s to each
/// request with zero or more messages: an answer, news, or a state. Returns the
/// bridge too (a test installs a listener on it) and the bridge's and the
/// server's threads, which the handle lives with.
pub fn handle_with_scripted_server(
    loaded: PluginWiring,
    respond: impl Fn(ControlRequest) -> Vec<Say> + Send + 'static,
) -> (
    PluginHandle,
    Arc<PluginBridge>,
    IpcThread,
    std::thread::JoinHandle<()>,
) {
    let ((audio_stream, audio), (control_stream, control)) = (
        tutti_plugin_ipc::broker_pair(),
        tutti_plugin_ipc::broker_pair(),
    );
    // The test writes no audio: the slab is kept for the served plugin it builds.
    let (slab, _handle) = AudioSlab::create(SlabLayout {
        slots: RING_SLOTS as u32,
        samples_per_channel: 512,
        format: FloatWidth::F32,
        inputs: vec![ChannelLayout::STEREO],
        outputs: vec![ChannelLayout::STEREO],
    })
    .unwrap();
    let (bridge, bridge_thread, replies) = PluginBridge::new(
        executor(),
        audio_stream,
        control_stream,
        tutti_plugin_types::PluginRef::file("test.vst3"),
        tutti_plugin_types::PluginFormat::Vst3,
        false,
        Some(tutti_plugin_ipc::EditorLoader::new(
            no_editor,
            tutti_plugin_types::MainWork::new().1,
        )),
        SR,
        Arc::new(tutti_plugin_ipc::ServerWatch::new()),
        tutti_plugin_types::Timeouts::default(),
    )
    .unwrap();

    let respond = Mutex::new(respond);
    let server_thread = serve_lanes(audio, control, move |stream| {
        while let Some(msg) = read_frame::<Request>(stream) {
            let replies = (respond.lock())(msg.body);
            for said in replies {
                let (frame, object) = match said {
                    Say::Reply(reply) => (ControlFrame::Reply { id: msg.id, reply }, None),
                    Say::News(news) => (ControlFrame::News(news), None),
                    Say::State(bytes) => tutti_plugin_ipc::SavedState {
                        bytes,
                        pending: Vec::new(),
                    }
                    .into_reply(msg.id),
                };
                if tutti_plugin_ipc::send_reply(stream, (frame, object)).is_err() {
                    return;
                }
            }
        }
    });

    let descriptor = PluginDescriptor {
        name: "Test Plugin".into(),
        vendor: String::new(),
        version: tutti_plugin_types::PluginVersion::Absent,
        class: PluginClass::Unknown,
        editor: EditorPresence::Present,
        measured: None,
        widths: None,
    };
    let guard = Arc::new(ProcessGuard::for_test());
    let ipc = Ipc::new(IpcParts {
        bridge: Arc::clone(&bridge),
        guard,
        descriptor,
        loaded,
        format: FloatWidth::F32,
        ceiling: 512,
        slab,
        replies,
        rate: SR,
        parameters: Vec::new(),
        presets: Vec::new(),
        timeout: Duration::from_secs(5),
        origin: None,
    });
    (served_handle(&ipc), bridge, bridge_thread, server_thread)
}
