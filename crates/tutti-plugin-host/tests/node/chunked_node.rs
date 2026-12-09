//! The generic plugin node over a Processor that renders in chunks
//! (`Processor::chunk`): where it cuts a
//! block, the transport each piece reads, `reset`, the loss reports in
//! `ProcessOutput`, harmony, and that the audio path stays allocation-free.
//!
//! The plugin is a recording format of this file's own (`Rec`): it copies its
//! input to its output and writes down what each `process` call was handed.
//! `Rec` is `InProcess` only to be loaded through `load_client`; the thread
//! that loads it passes its `Rig` in a thread-local.

use arrayvec::ArrayVec;
use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use tutti_buffers::MaxBlock;

use tutti_buffers::{ByWidth, Float, InputOutput};
use tutti_fixtures::main_thread;
use tutti_graph_node::{
    Env, Event, Harmony, LogFilter, Node, Offset, ParamEvent, ParamRamp, PlayClock, RtLevel,
    RtTarget, RtValue, TransportChanges, TransportPosition,
};
use tutti_node_contract::Direct;

use tutti_plugin_host::{InProcessClient, NodeControls, PluginNode, load_client};
use tutti_plugin_types::{
    Activation, BusRole, BypassWrite, ChannelLayout, ChannelTopology, ContentScale, Control,
    Controller, Driven, EditPasses, EditorError, EditorWindow, Features, HostGates, InProcess,
    Loaded, MainThreadMarker, MainWorkHandle, ModeAnswer, ParameterInfo, PluginBus, PluginClass,
    PluginDescriptor, PluginError, PluginIo, PluginRef, PluginResult, PluginTail, PluginWiring,
    Prepare, ProcessContext, ProcessOutput, Processor, Refused, RenderModeSupport, RestartRules,
    Samples, Speaker, Stuck, Widths, WindowHandle, Wraps, Writes, write_bypass_parameter,
};
use tutti_tempo::{TempoMap, TempoPoint, Transition};
use tutti_timeline::TempoReader;
use tutti_ump::{Message, MidiChannel, MidiGroup, NoteNumber, NoteVelocity, U7, Voice2};
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::{Beat, Blocks, Bpm, Frame, Losses, SampleRate};

const SR: SampleRate = SampleRate::SR_48K;
/// Quarter notes per frame at 120 BPM and 48 kHz.
const BEATS_PER_FRAME: f64 = 2.0 / 48_000.0;
const PARAM: ParamId = ParamId::new(7);
/// What the log says of two refused parameter writes, and of chords the chunk
/// had no room for.
const PARAMS_REFUSED: &str = "the plugin refused a parameter write";
const HARMONY_LOST: &str = "chord or scale past the chunk's room";
/// The reason the rig's plugin gives for a block it fails.
const FAILURE: &str = "scripted failure";

/// The most entries one call's record holds: inline, so recording a block
/// allocates nothing; a call with more panics loudly.
const SEEN_MAX: usize = 256;

/// What one `process` call was handed.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    frames: usize,
    quarters: f64,
    tempo: f64,
    /// `(frame, tempo)` of each transport change in the call.
    changes: ArrayVec<(u32, f64), SEEN_MAX>,
    /// `(frame, playing, quarters)` of the same changes.
    moves: ArrayVec<(u32, bool, f64), SEEN_MAX>,
    /// The transport's `tempo_inc`.
    inc: f64,
    midi: ArrayVec<u32, SEEN_MAX>,
    /// Chord offsets, `None` when no sequencer context was attached.
    chords: Option<ArrayVec<i32, SEEN_MAX>>,
}

/// The gates of a plugin sent the transport and nothing else.
fn transport() -> HostGates {
    HostGates {
        transport: true,
        ..HostGates::default()
    }
}

/// The plugin's script and its record, shared with the test.
struct Rig {
    chunk: Option<NonZeroUsize>,
    /// The room of the Processor's event input (`Processor::event_input`).
    event_room: AtomicU32,
    gates: HostGates,
    features: Features,
    record: bool,
    seen: tutti_fixtures::Shared<Vec<Seen>>,
    resets: AtomicUsize,
    /// MIDI events reported lost when a chunk completes.
    lose: AtomicUsize,
    /// Report the completed chunk's parameter changes as unsent.
    unsent: AtomicBool,
    /// Declare a second input bus (one placed channel) beside the stereo main.
    key_bus: AtomicBool,
    /// Fail every `process` call.
    fail: AtomicBool,
    /// Refuse two parameter writes in every `process` call.
    refuse: AtomicBool,
    /// Chords the chunk had no room for, said in every `process` call.
    harmony_lost: AtomicUsize,
    /// Input pulls the host refused, said in every `process` call.
    pulls_refused: AtomicUsize,
    /// Log lines each `process` call carries.
    lines: AtomicUsize,
    /// MIDI events each `process` call sends out.
    emit: AtomicUsize,
    /// Write a NaN in the first output channel of every `process` call.
    poison: AtomicBool,
    /// Panic in the control side's idle flush.
    panic_in_flush: AtomicBool,
    /// The `process` calls so far.
    calls: AtomicUsize,
    /// Fail the second `process` call.
    fail_second: AtomicBool,
    /// After the first `process` call, tell a writer thread to go (`go`) and
    /// wait until it is `done`: a write between two pieces of one block.
    hold_for_writer: AtomicBool,
    go: AtomicBool,
    done: AtomicBool,
}

impl Rig {
    fn new(chunk: Option<usize>, gates: HostGates) -> Arc<Self> {
        Self::with_features(chunk, gates, Features::empty())
    }

    fn with_features(chunk: Option<usize>, gates: HostGates, features: Features) -> Arc<Self> {
        Arc::new(Self {
            chunk: chunk.and_then(NonZeroUsize::new),
            event_room: AtomicU32::new(tutti_plugin_types::MIDI_STACK_BOUND.get()),
            gates,
            features,
            record: true,
            seen: tutti_fixtures::Shared::new(Vec::with_capacity(4096)),
            resets: AtomicUsize::new(0),
            lose: AtomicUsize::new(0),
            unsent: AtomicBool::new(false),
            key_bus: AtomicBool::new(false),
            fail: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            harmony_lost: AtomicUsize::new(0),
            pulls_refused: AtomicUsize::new(0),
            lines: AtomicUsize::new(0),
            emit: AtomicUsize::new(0),
            poison: AtomicBool::new(false),
            panic_in_flush: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            fail_second: AtomicBool::new(false),
            hold_for_writer: AtomicBool::new(false),
            go: AtomicBool::new(false),
            done: AtomicBool::new(false),
        })
    }

    fn frames(&self) -> Vec<usize> {
        self.seen.lock().unwrap().iter().map(|s| s.frames).collect()
    }
}

thread_local! {
    static ROUTE: RefCell<Option<Arc<Rig>>> = const { RefCell::new(None) };
}

struct Rec {
    rig: Arc<Rig>,
    descriptor: PluginDescriptor,
    origin: PluginRef,
    work: MainWorkHandle,
}

struct RecProcessor {
    rig: Arc<Rig>,
    /// Frames into the chunk, as the plugin itself counts them.
    pos: usize,
}

struct RecController {
    plugin: Rec,
}

impl Driven for Rec {
    fn render_mode_support(&self, _: MainThreadMarker) -> RenderModeSupport {
        RenderModeSupport::OnActivation
    }
    fn wiring(&self, _: MainThreadMarker) -> PluginWiring {
        let stereo = ChannelTopology::new([Speaker::FrontLeft, Speaker::FrontRight]).unwrap();
        let mut wiring = PluginWiring {
            inputs: vec![PluginBus::main(ChannelLayout::STEREO).placed(stereo)],
            outputs: vec![PluginBus::main(ChannelLayout::STEREO).placed(stereo)],
            features: self.rig.features,
            gates: self.rig.gates,
            ..PluginWiring::default()
        };
        if self.rig.key_bus.load(Ordering::Relaxed) {
            wiring.inputs.push(
                PluginBus::new(ChannelLayout::MONO, BusRole::Aux)
                    .placed(ChannelTopology::new([Speaker::FrontCenter]).unwrap()),
            );
        }
        wiring
    }

    fn latency(&self, _: MainThreadMarker) -> Samples {
        Samples::new(0)
    }

    fn tail(&self, _: MainThreadMarker) -> PluginTail {
        PluginTail::None
    }
}

impl EditPasses for Rec {
    fn dropped_reported_edits(&self) -> u64 {
        0
    }
    /// The control side's idle flush, which a test makes panic.
    fn flush_edits(&mut self, _: MainThreadMarker) {
        assert!(
            !self.rig.panic_in_flush.load(Ordering::Relaxed),
            "scripted panic in the idle flush"
        );
    }
}

impl Writes for Rec {
    fn set_bypassed(&mut self, main: MainThreadMarker, bypassed: bool) -> BypassWrite {
        write_bypass_parameter(&self.parameters(main), self, main, bypassed)
            .unwrap_or(BypassWrite::NoOwnBypass)
    }

    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        Vec::new()
    }
    fn set_parameter(
        &mut self,
        _: MainThreadMarker,
        _: ParamId,
        _: Normalized,
    ) -> Result<(), tutti_plugin_types::ParamWriteError> {
        Ok(())
    }
    fn load_state(
        &mut self,
        _: MainThreadMarker,
        _: &[u8],
        _: tutti_plugin_types::StateUse,
    ) -> PluginResult<()> {
        Ok(())
    }
}

impl Control for Rec {
    /// A count that never moves: The fake refuses no write at the drain.
    fn refused_edits(&self) -> tutti_rt::Tally<u64> {
        tutti_rt::tally()
    }

    fn info(&self) -> &PluginDescriptor {
        &self.descriptor
    }
    fn parameters(&self, _: MainThreadMarker) -> Vec<ParameterInfo> {
        vec![ParameterInfo::new(PARAM, "p")]
    }
    fn parameter(&self, _: MainThreadMarker, _: ParamId) -> Option<Normalized> {
        None
    }
    fn parameter_plain(&self, _: MainThreadMarker, _: ParamId, _: Normalized) -> Option<f64> {
        None
    }
    fn parameter_normalized(&self, _: MainThreadMarker, _: ParamId, _: f64) -> Option<Normalized> {
        None
    }
    fn save_state(
        &mut self,
        _: MainThreadMarker,
        _: tutti_plugin_types::StateUse,
    ) -> PluginResult<Vec<u8>> {
        Ok(Vec::new())
    }
    fn off_context_calls(&self) -> tutti_units::Calls {
        tutti_units::Calls::ZERO
    }
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        tutti_units::Calls::ZERO
    }
    fn log_lines_lost(&self) -> tutti_units::Losses {
        tutti_units::Losses::NONE
    }
}
impl EditorWindow for Rec {
    fn has_editor(&self, _: MainThreadMarker) -> bool {
        false
    }
    fn open_editor(
        &mut self,
        _: MainThreadMarker,
        _: WindowHandle,
        _: ContentScale,
    ) -> PluginResult<tutti_plugin_types::EditorOpened<dpi::Size>> {
        Err(PluginError::Editor(EditorError::PluginError("none".into())))
    }
    fn close_editor(&mut self, _: MainThreadMarker) {}
    fn editor_idle(&mut self, _: MainThreadMarker) {}

    /// The default capabilities: this surface reports no resize support.
    fn editor_capabilities(
        &mut self,
        _main: tutti_plugin_types::MainThreadMarker,
    ) -> tutti_plugin_types::EditorCapabilities {
        tutti_plugin_types::EditorCapabilities::default()
    }

    /// Not supported here.
    fn set_editor_size(
        &mut self,
        _main: tutti_plugin_types::MainThreadMarker,
        _requested: dpi::Size,
    ) -> tutti_plugin_types::PluginResult<dpi::Size> {
        Err(tutti_plugin_types::PluginError::Editor(
            tutti_plugin_types::EditorError::PluginError("set_editor_size not supported".into()),
        ))
    }

    /// Nothing asked: this surface never queues a resize request.
    fn poll_editor_resize_request(
        &mut self,
        _main: tutti_plugin_types::MainThreadMarker,
    ) -> Option<dpi::Size> {
        None
    }
}

impl Loaded for Rec {
    type Processor = RecProcessor;
    type Controller = RecController;
    type Later = std::convert::Infallible;
    const RESTARTS: RestartRules = RestartRules::CLAP;

    fn widths(&mut self, _: MainThreadMarker) -> Widths {
        Widths::BOTH
    }

    fn activate(self, _: MainThreadMarker, _: Prepare) -> Result<Activation<Self>, Refused<Self>> {
        Ok(Activation {
            processor: RecProcessor {
                rig: self.rig.clone(),
                pos: 0,
            },
            controller: RecController { plugin: self },
            mode: Ok(ModeAnswer::Took),
        })
    }

    fn deactivate(
        _: MainThreadMarker,
        processor: RecProcessor,
        controller: RecController,
    ) -> Result<Self, Stuck<RecProcessor, RecController>> {
        let _ = processor;
        Ok(controller.plugin)
    }
}

impl Wraps for RecController {
    type Plugin = Rec;

    fn plugin(&self) -> &Rec {
        &self.plugin
    }

    fn plugin_mut(&mut self) -> &mut Rec {
        &mut self.plugin
    }

    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        Vec::new()
    }
}

impl Controller for RecController {
    type Loaded = Rec;
    type Processor = RecProcessor;

    fn driven(&mut self) -> &mut dyn Driven {
        self.plugin_mut()
    }
}

impl InProcess for Rec {
    fn load_in_process(
        _: MainThreadMarker,
        work: &MainWorkHandle,
        plugin: &PluginRef,
    ) -> PluginResult<Self> {
        let rig = ROUTE.with(|r| r.borrow_mut().take()).expect("a rig routed");
        Ok(Rec {
            rig,
            descriptor: PluginDescriptor::new("Rec", PluginClass::Unknown),
            origin: plugin.clone(),
            work: work.clone(),
        })
    }
    fn origin(&self) -> &PluginRef {
        &self.origin
    }
    fn main_work(&self) -> &MainWorkHandle {
        &self.work
    }
}

impl Processor for RecProcessor {
    fn event_input(&self) -> std::num::NonZeroU32 {
        std::num::NonZeroU32::new(self.rig.event_room.load(Ordering::Relaxed))
            .expect("a room is set non-zero")
    }

    fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
        let PluginIo { buffer, ctx, out } = io;
        match buffer.by_width() {
            ByWidth::F32(buffer) => self.render(buffer, ctx, out),
            ByWidth::F64(_) => unreachable!("the graph is f32"),
        }
    }

    fn stop(&mut self) {}

    fn reset(&mut self) {
        self.pos = 0;
        self.rig.resets.fetch_add(1, Ordering::Relaxed);
    }

    fn chunk(&self) -> Option<NonZeroUsize> {
        self.rig.chunk
    }
}

impl RecProcessor {
    /// One 32-bit block: the graph's.
    fn render(
        &mut self,
        buffer: &mut InputOutput<'_, f32>,
        ctx: &ProcessContext<'_>,
        out: &mut ProcessOutput,
    ) -> PluginResult<()> {
        let call = self.rig.calls.fetch_add(1, Ordering::Relaxed);
        // Counted before a failure: a renderer's cursor moves when it reads them.
        out.count_input_pulls_refused(self.rig.pulls_refused.load(Ordering::Relaxed));
        if self.rig.fail.load(Ordering::Relaxed)
            || (call == 1 && self.rig.fail_second.load(Ordering::Relaxed))
        {
            return Err(PluginError::Block(FAILURE));
        }
        if self.rig.refuse.load(Ordering::Relaxed) {
            out.count_params_refused(2);
        }
        out.count_harmony_lost(self.rig.harmony_lost.load(Ordering::Relaxed));
        for _ in 0..self.rig.lines.load(Ordering::Relaxed) {
            let line = tutti_graph_node::RtRecord::line(RtLevel::Info, RtTarget::Plugin, LINE);
            assert!(
                out.lines.try_push(line).is_ok(),
                "the rig carries within the room"
            );
        }
        let emitted = self.rig.emit.load(Ordering::Relaxed);
        out.emit_midi((0..emitted).map(|_| tutti_plugin_types::WireMidi {
            offset: 0,
            ump: tutti_ump::Ump([0x2090_3C40, 0, 0, 0]),
        }));
        let frames = buffer.frames().get();
        let (input, mut output) = buffer.split();
        let poison = self.rig.poison.load(Ordering::Relaxed);
        for (i, (mut out, input)) in output.iter_mut().zip(input.iter()).enumerate() {
            out.samples_mut().copy_from_slice(input.samples());
            if poison && i == 0 {
                out.samples_mut()[0] = f32::NAN;
            }
        }
        if self.rig.record {
            let transport = ctx.transport.expect("a transport is attached");
            self.rig.seen.lock().unwrap().push(Seen {
                frames,
                quarters: transport.position.beat.get(),
                tempo: transport.timing.tempo.get(),
                changes: ctx
                    .transport_changes
                    .iter()
                    .map(|c| (c.offset, c.transport.timing.tempo.get()))
                    .collect(),
                moves: ctx
                    .transport_changes
                    .iter()
                    .map(|c| {
                        (
                            c.offset,
                            c.transport.state.playing,
                            c.transport.position.beat.get(),
                        )
                    })
                    .collect(),
                inc: transport.timing.tempo_inc,
                midi: ctx.midi_events.iter().map(|(at, _)| at.get()).collect(),
                chords: ctx.expressive.as_ref().map(|e| {
                    e.chords
                        .map(|c| c.changes.iter().map(|v| v.sample_offset).collect())
                        .unwrap_or_default()
                }),
            });
        }
        if call == 0 && self.rig.hold_for_writer.load(Ordering::Relaxed) {
            self.rig.go.store(true, Ordering::Release);
            // A generous bound that only guards a hang.
            let mut spins = 0u64;
            while !self.rig.done.load(Ordering::Acquire) {
                spins += 1;
                assert!(spins < 10_000_000_000, "the writer never finished");
                std::hint::spin_loop();
            }
        }
        if let Some(chunk) = self.rig.chunk {
            self.pos += frames;
            if self.pos >= chunk.get() {
                self.pos = 0;
                out.count_midi_lost(self.rig.lose.load(Ordering::Relaxed));
                if self.rig.unsent.load(Ordering::Relaxed) {
                    out.set_params_unsent();
                }
            }
        }
        Ok(())
    }
}

/// A map at 120 BPM, with a step to 90 at `to_90` beats when given.
fn tempo(to_90: Option<f64>) -> TempoReader {
    let mut points = vec![TempoPoint {
        beat: Beat::new(0.0),
        tempo: Bpm::of(120.0),
        transition: Transition::Step,
    }];
    if let Some(beat) = to_90 {
        points.push(TempoPoint {
            beat: Beat::new(beat),
            tempo: Bpm::of(90.0),
            transition: Transition::Step,
        });
    }
    TempoReader::fixed(Arc::new(TempoMap::new(points).expect("a map")))
}

/// The node over `rig`, prepared for blocks of up to `block`.
fn node(rig: &Arc<Rig>, block: usize, map: TempoReader) -> (Direct<PluginNode<Rec>>, NodeControls) {
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let (client, _handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
        SR,
    )
    .expect("the recording plugin loads");
    let controls = client.controls();
    (Direct::new(client.bind(map), SR, block), controls)
}

/// The block of `len` frames starting at global frame `frame`, rolling at
/// 120 BPM from beat 4 at frame 0.
fn run_block(unit: &mut Direct<PluginNode<Rec>>, frame: u64, len: usize) {
    run_block_at(
        unit,
        frame,
        len,
        Bpm::of(120.0),
        Beat::new(4.0 + frame as f64 * BEATS_PER_FRAME),
    );
}

/// The block of `len` frames at global frame `frame`, with the transport's own
/// tempo and playhead given: a test with a tempo step needs a playhead that
/// follows the map, or the block after the step is a seek.
fn run_block_at(unit: &mut Direct<PluginNode<Rec>>, frame: u64, len: usize, bpm: Bpm, beat: Beat) {
    run_block_with(unit, frame, len, true, bpm, beat);
}

fn run_block_with(
    unit: &mut Direct<PluginNode<Rec>>,
    frame: u64,
    len: usize,
    playing: bool,
    bpm: Bpm,
    beat: Beat,
) {
    let env = Env {
        frame: Frame::new(frame),
        sample_rate: SR,
        block_len: Samples::new(len),
        transport: TransportPosition::new(playing, bpm, beat, None),
        changes: TransportChanges::NONE,
        play: PlayClock::ZERO,
    };
    for (i, s) in unit
        .inputs_mut()
        .plane_mut(0)
        .samples_mut()
        .iter_mut()
        .enumerate()
        .take(len)
    {
        *s = (frame as usize + i) as f32;
    }
    unit.block_in(&env);
}

fn at(frame: usize, len: usize) -> Offset {
    Offset::of(Samples::new(frame), Samples::new(len))
}

fn note_on(frame: usize, len: usize) -> Event {
    Event::midi(
        at(frame, len),
        Message::midi2(
            MidiChannel::of(1),
            Voice2::note_on(NoteNumber::of(60), NoteVelocity::from(U7::of(100))),
        ),
    )
}

fn note_off(frame: usize, len: usize) -> Event {
    Event::midi(
        at(frame, len),
        Message::midi2(
            MidiChannel::of(1),
            Voice2::note_off(NoteNumber::of(60), NoteVelocity::from(U7::of(0))),
        ),
    )
}

/// **The cut of notes past the Processor's input room is the block's, not a
/// piece's.** The room is 4 notes; the node declares them plus its one
/// parameter's events for the block, so the seven events below fit. A block of 128 over a chunk of 64 carries six note-ons
/// (three in the first piece, three in the second) and a note-off after the
/// bound is spent. The Processor is handed exactly 4 note-ons (3, then the 1
/// the bound has left), and the note-off, and the 2 refused are counted lost
/// once, to the executor. A bound that restarted in each piece would hand it
/// 6 and lose none; a cut that took note-offs would lose the off.
#[test]
fn the_notes_past_the_bound_are_cut_across_the_pieces_of_a_block_and_a_note_off_arrives() {
    const ROOM: u32 = 4;
    let rig = Rig::new(Some(64), transport());
    rig.event_room.store(ROOM, Ordering::Relaxed);
    let (mut unit, _) = node(&rig, 128, tempo(None));
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    let events = [
        note_on(1, 128),
        note_on(2, 128),
        note_on(3, 128),
        note_on(65, 128),
        note_on(66, 128),
        note_on(67, 128),
        note_off(70, 128),
    ];
    let declared = unit
        .node
        .shape()
        .event_input_capacity
        .map_or(0, |n| n.get());
    assert!(
        declared >= events.len() as u32,
        "the declared room takes the block's events"
    );
    unit.events(unit_in, &events);
    run_block(&mut unit, 0, 128);
    let seen = rig.seen.lock().unwrap();
    let midi: Vec<_> = seen.iter().map(|s| s.midi.to_vec()).collect();
    // The second piece's frames are the block's less 64: the note-on at 65 is
    // the last the bound lets through, and the note-off at 70 follows it.
    assert_eq!(midi, [vec![1, 2, 3], vec![1, 6]]);
    assert_eq!(unit.lost(), Losses::lost(2), "the two refused, once");
}

/// **A block is cut at the Processor's chunk edges, counted from `prepare`**,
/// whatever the block's length: blocks of 100 over a chunk of 64 are 64+36,
/// then 28+64+8, then 56+44, then 20+64+16. The audio the pieces carry joins
/// back to the block bit for bit (the plugin copies its input), and **every
/// piece reads the transport at its chunk's first frame** (the contract of
/// `Processor::chunk`: the transport is
/// chunk-level, like the parameters).
#[test]
fn a_block_is_cut_at_the_chunk_edges_and_each_piece_reads_its_chunks_transport() {
    let rig = Rig::new(Some(64), transport());
    let (mut unit, _) = node(&rig, 100, tempo(None));
    let mut heard = Vec::new();
    for k in 0..4 {
        run_block(&mut unit, k * 100, 100);
        heard.extend_from_slice(unit.output().plane(0).samples());
    }
    assert_eq!(
        rig.frames(),
        [64, 36, 28, 64, 8, 56, 44, 20, 64, 16],
        "cut at multiples of 64 from prepare"
    );
    let ramp: Vec<f32> = (0..400).map(|i| i as f32).collect();
    assert_eq!(heard, ramp, "the pieces join to the block, bit for bit");
    let mut start = 0usize;
    for seen in rig.seen.lock().unwrap().iter() {
        let chunk_start = start / 64 * 64;
        let want = 4.0 + chunk_start as f64 * BEATS_PER_FRAME;
        assert!(
            (seen.quarters - want).abs() < 1e-9,
            "a piece of {} frames from frame {start} read beat {}, not its chunk's {want}",
            seen.frames,
            seen.quarters
        );
        assert!(seen.changes.is_empty());
        start += seen.frames;
    }
}

/// **A tempo-map point is a transport change of its chunk, on the chunk's
/// frame, in the piece that holds it and the pieces after it.** The map steps
/// to 90 BPM at frame 80, in the chunk that starts at 64: the change is at
/// chunk frame 16, the piece that holds it (64..100) and the rest of that
/// chunk (100..128) are handed it (the chunk's changes so far), and the chunk's
/// own transport stays the 120 it started at; the chunks before and after have
/// no change and the tempo they stand at.
#[test]
fn a_transport_change_is_the_chunks_on_the_chunks_frame() {
    let rig = Rig::new(Some(64), transport());
    // Frame 80 is 80 / 24000 beats in; half a frame past it, so frame 80 is
    // the first at or after the point.
    let (mut unit, _) = node(&rig, 100, tempo(Some(4.0 + 79.5 * BEATS_PER_FRAME)));
    run_block(&mut unit, 0, 100);
    // The playhead follows the map: 90 BPM from the step, so the second block
    // continues the stretch (a playhead that did not is a seek, below).
    let step = 4.0 + 79.5 * BEATS_PER_FRAME;
    let beat = step + 20.5 * BEATS_PER_FRAME * 0.75;
    run_block_at(&mut unit, 100, 100, Bpm::of(90.0), Beat::new(beat));
    let seen = rig.seen.lock().unwrap();
    let pieces: Vec<_> = seen
        .iter()
        .map(|s| (s.frames, s.changes.to_vec(), s.tempo))
        .collect();
    assert_eq!(
        pieces,
        [
            (64, vec![], 120.0),
            (36, vec![(16, 90.0)], 120.0),
            (28, vec![(16, 90.0)], 120.0),
            (64, vec![], 90.0),
            (8, vec![], 90.0),
        ]
    );
}

/// 120 BPM, then twelve tempo steps 4.5 frames in and every 4 after (at 120),
/// stepping from 100 down by one.
fn twelve_steps() -> TempoReader {
    let mut points = vec![TempoPoint {
        beat: Beat::new(0.0),
        tempo: Bpm::of(120.0),
        transition: Transition::Step,
    }];
    for i in 0..12u32 {
        points.push(TempoPoint {
            beat: Beat::new(4.0 + (4.5 + 4.0 * f64::from(i)) * BEATS_PER_FRAME),
            tempo: Bpm::of(100.0 - f64::from(i)),
            transition: Transition::Step,
        });
    }
    TempoReader::fixed(Arc::new(TempoMap::new(points).expect("a map")))
}

/// **A Processor with no chunk is handed the whole block, with the transport
/// changes inside it at their block frames** (`transport.deliver#1`): a tempo
/// step at beat `4 + 79.5` frames' worth falls first at or after frame 80, so
/// block 0 (frames 0..100) is one call whose transport is 120 and whose one
/// change is 90 BPM at frame 80; block 1 stands at 90 and has none.
#[test]
fn a_processor_without_a_chunk_is_handed_whole_blocks_and_their_changes() {
    let rig = Rig::new(None, transport());
    let step = 4.0 + 79.5 * BEATS_PER_FRAME;
    let (mut unit, controls) = node(&rig, 100, tempo(Some(step)));
    run_block(&mut unit, 0, 100);
    let beat = step + 20.5 * BEATS_PER_FRAME * 0.75;
    run_block_at(&mut unit, 100, 100, Bpm::of(90.0), Beat::new(beat));
    assert_eq!(rig.frames(), [100, 100]);
    let seen = rig.seen.lock().unwrap();
    let blocks: Vec<_> = seen.iter().map(|s| (s.changes.to_vec(), s.tempo)).collect();
    assert_eq!(blocks, [(vec![(80, 90.0)], 120.0), (vec![], 90.0)]);
    assert_eq!(controls.dropped_transport_changes(), 0);
}

/// **A whole block's transport changes past the inline bound are dropped and
/// counted, and the next block's first frame tells their effect**
/// (`transport.deliver#2`, `transport.counter#1`): twelve tempo steps inside
/// one block, the first at frame 5 and the rest about four frames apart; eight kept
/// (`MAX_TRANSPORT_CHANGES`), four counted. The block after starts past the
/// twelfth step, whose tempo (89) its own transport carries.
#[test]
fn a_whole_blocks_changes_past_the_bound_are_counted_and_arrive_with_the_next_block() {
    let rig = Rig::new(None, transport());
    let map = twelve_steps();
    let (mut unit, controls) = node(&rig, 64, map);
    run_block(&mut unit, 0, 64);
    assert_eq!(controls.dropped_transport_changes(), 4);
    run_block_at(
        &mut unit,
        64,
        64,
        Bpm::of(89.0),
        Beat::new(4.0 + 64.0 * BEATS_PER_FRAME),
    );
    let seen = rig.seen.lock().unwrap();
    let kept = &seen[0].changes;
    let tempos: Vec<_> = kept.iter().map(|&(_, tempo)| tempo).collect();
    assert_eq!(
        tempos,
        (0..8).map(|i| 100.0 - f64::from(i)).collect::<Vec<_>>(),
        "the bound, in order"
    );
    // The first step is 4.5 frames in at 120 BPM: frame 5.
    assert_eq!(kept[0].0, 5);
    assert!(kept.windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(controls.dropped_transport_changes(), 4, "counted once");
    assert!(seen[1].changes.is_empty());
    assert_eq!(seen[1].tempo, 89.0, "the dropped steps' effect");
}

/// **`reset` reaches the Processor and starts the chunk count over**: the
/// block after it is cut from its first frame again.
#[test]
fn reset_reaches_the_processor_and_restarts_the_chunks() {
    let rig = Rig::new(Some(64), transport());
    let (mut unit, _) = node(&rig, 100, tempo(None));
    run_block(&mut unit, 0, 100);
    assert_eq!(rig.frames(), [64, 36]);
    unit.node.reset();
    assert_eq!(
        rig.resets.load(Ordering::Relaxed),
        1,
        "the Processor was reset"
    );
    run_block(&mut unit, 100, 100);
    assert_eq!(rig.frames(), [64, 36, 64, 36], "counted from the reset");
}

/// **What a chunked Processor reports lost reaches the node's counters.** The
/// chunk completes in the first piece, which reports three MIDI events lost
/// and its parameter changes unsent: the node counts the three as dropped
/// MIDI and owes the ramp's value to the next chunk (a deferred chunk, nothing
/// sent). The next chunk to complete reports nothing: the owed value is sent.
#[test]
fn the_loss_a_chunked_processor_reports_is_counted() {
    let rig = Rig::new(Some(64), transport());
    let (mut unit, controls) = node(&rig, 100, tempo(None));
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    rig.lose.store(3, Ordering::Relaxed);
    rig.unsent.store(true, Ordering::Relaxed);
    unit.param_events(
        unit_in,
        &[ParamEvent::ramp(
            at(0, 100),
            ParamRamp::by_id(PARAM, 0.5, Samples::new(0)),
        )],
    );
    run_block(&mut unit, 0, 100);
    assert_eq!(controls.dropped_midi_in(), 3);
    let stats = controls.param_delivery();
    assert_eq!(stats.chunks_deferred, 1, "the chunk's values are owed");
    assert_eq!(stats.points_sent, 0);

    rig.lose.store(0, Ordering::Relaxed);
    rig.unsent.store(false, Ordering::Relaxed);
    run_block(&mut unit, 100, 100);
    assert_eq!(controls.dropped_midi_in(), 3, "nothing more was lost");
    let stats = controls.param_delivery();
    assert_eq!(
        stats.points_sent, 1,
        "the owed value went with the next chunk"
    );
    assert_eq!(stats.chunks_deferred, 1);
}

/// **A SysEx cut by the loss a chunked Processor reports stays cut.** The
/// chunk completes in the first block, which reports the three packets of a
/// dump (and no more) lost: the node counts them, and the dump's tail, taken
/// in the next block, is refused (counted) while a note after it is taken, so
/// a message never reaches the Processor with a gap. A loss with no SysEx open
/// cuts nothing.
#[test]
fn a_sysex_cut_by_a_reported_loss_stays_cut() {
    let payload: Vec<u8> = (0..30).collect();
    let dump: Vec<_> = tutti_ump::Sysex7Packets::from_payload(
        MidiGroup::FIRST,
        tutti_ump::Sysex7Payload::try_from(&payload[..]).expect("a 7-bit payload"),
    )
    .collect();
    assert_eq!(dump.len(), 5);
    let packet = |i: usize, frame: usize| Event::midi(at(frame, 64), dump[i]);
    for open in [true, false] {
        let rig = Rig::new(Some(64), transport());
        let (mut unit, controls) = node(&rig, 64, tempo(None));
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        // The first chunk reports three lost; the dump is open in it only when
        // its first packets were taken there.
        rig.lose.store(3, Ordering::Relaxed);
        let first: Vec<Event> = if open {
            vec![packet(0, 0), packet(1, 1), packet(2, 2)]
        } else {
            vec![note_on(0, 64), note_on(1, 64), note_on(2, 64)]
        };
        unit.events(unit_in, &first);
        run_block(&mut unit, 0, 64);
        assert_eq!(controls.dropped_midi_in(), 3);
        rig.lose.store(0, Ordering::Relaxed);
        unit.events(unit_in, &[packet(3, 0), packet(4, 1), note_on(2, 64)]);
        run_block(&mut unit, 64, 64);
        let seen = rig.seen.lock().unwrap();
        let midi: Vec<_> = seen.iter().map(|s| s.midi.to_vec()).collect();
        if open {
            assert_eq!(midi, [vec![0, 1, 2], vec![2]], "the tail is cut");
            assert_eq!(controls.dropped_midi_in(), 3 + 2);
        } else {
            assert_eq!(midi, [vec![0, 1, 2], vec![0, 1, 2]], "nothing was open");
            assert_eq!(controls.dropped_midi_in(), 3);
        }
    }
}

/// **MIDI and chords reach the Processor on the frames of the piece they fall
/// in**, and a chord only for a plugin that declared sequencer context. A note
/// at frame 10 of the second block lands in its first piece (28 frames, the
/// end of a chunk begun in the block before) at 10; a note and a chord at
/// frame 70 of the first block land in its second piece at 6.
#[test]
fn midi_and_harmony_arrive_on_the_frames_of_their_piece() {
    let chord = Event::harmony(at(70, 100), Harmony::chord(0, 0, 0b1001_0001));
    for (declared, want) in [(true, Some(vec![6])), (false, None)] {
        let gates = HostGates {
            sequencer_context: declared,
            ..transport()
        };
        let rig = Rig::new(Some(64), gates);
        let (mut unit, _) = node(&rig, 100, tempo(None));
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        unit.events(unit_in, &[note_on(70, 100), chord]);
        run_block(&mut unit, 0, 100);
        unit.events(unit_in, &[note_on(10, 100)]);
        run_block(&mut unit, 100, 100);
        let seen = rig.seen.lock().unwrap();
        let midi: Vec<_> = seen.iter().map(|s| s.midi.to_vec()).collect();
        assert_eq!(midi, [vec![], vec![6], vec![10], vec![], vec![]]);
        let chords: Vec<_> = seen
            .iter()
            .map(|s| s.chords.as_ref().map(|c| c.to_vec()))
            .collect();
        let empty = declared.then(Vec::new);
        assert_eq!(
            chords,
            [empty.clone(), want, empty.clone(), empty.clone(), empty],
            "declared: {declared}"
        );
    }
}

/// **The MIDI a chunked processor sends past the block's room is counted**, not
/// lost silently: two 64-frame pieces each send 200 events into a block that
/// holds `MIDI_STACK_CAPACITY` (256), so the 144 that do not fit are counted in
/// `midi_out_dropped`, and the 256 that fit leave on the event output.
#[test]
fn chunked_midi_out_past_the_blocks_room_is_counted() {
    let rig = Rig::with_features(Some(64), transport(), Features::MIDI_OUT);
    rig.emit.store(200, Ordering::Relaxed);
    let (mut unit, controls) = node(&rig, 128, tempo(None));
    let unit_out = unit
        .node
        .shape()
        .event_output(0)
        .expect("the node declares an event output");
    run_block(&mut unit, 0, 128);
    let room = tutti_plugin_types::MIDI_STACK_CAPACITY;
    assert_eq!(controls.midi_out_dropped(), (2 * 200 - room) as u64);
    assert_eq!(unit.event_output(unit_out).len(), room);
}

/// **Chords past the capacity of a piece are counted**, in the whole-block path
/// and the chunked one alike: `HARMONY_CAPACITY` fit, each one more is dropped
/// and counted in `harmony_dropped`.
#[test]
fn chords_past_the_capacity_of_a_piece_are_counted() {
    let over = 3;
    let chords: Vec<Event> = (0..tutti_plugin_types::HARMONY_CAPACITY + over)
        .map(|i| Event::harmony(at(i, 64), Harmony::chord(0, 0, 0b1001_0001)))
        .collect();
    for chunk in [None, Some(64)] {
        let rig = Rig::new(
            chunk,
            HostGates {
                sequencer_context: true,
                ..transport()
            },
        );
        let (mut unit, controls) = node(&rig, 64, tempo(None));
        let unit_in = unit
            .node
            .shape()
            .event_input(0)
            .expect("the node declares an event input");
        unit.events(unit_in, &chords);
        run_block(&mut unit, 0, 64);
        assert_eq!(controls.harmony_dropped(), over as u64, "chunk {chunk:?}");
        let seen = rig.seen.lock().unwrap();
        assert_eq!(
            seen[0].chords.as_ref().map(ArrayVec::len),
            Some(tutti_plugin_types::HARMONY_CAPACITY),
            "chunk {chunk:?}"
        );
    }
}

/// **A block the Processor fails is counted as failed** in the node's controls,
/// where an app reads it, and its MIDI is counted lost with the rest.
#[test]
fn a_failed_block_is_counted_in_the_nodes_controls() {
    let rig = Rig::new(None, transport());
    let (mut unit, controls) = node(&rig, 64, tempo(None));
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    unit.events(unit_in, &[note_on(3, 64)]);
    rig.fail.store(true, Ordering::Relaxed);
    run_block(&mut unit, 0, 64);
    rig.fail.store(false, Ordering::Relaxed);
    run_block(&mut unit, 64, 64);
    let losses = controls.block_losses();
    assert_eq!(
        (losses.failed, losses.unlent),
        (tutti_units::Blocks::new(1), tutti_units::Blocks::ZERO)
    );
    assert_eq!(controls.dropped_midi_in(), 1, "the failed block's MIDI");
}

/// **A failed block's cause reaches the plugin log**, whole block and chunked
/// alike: the Processor fails with `PluginError::Block(FAILURE)`, and the
/// driver's log holds one warning on the plugin target whose message is that
/// reason. A block that does not fail adds nothing. A chunked block of two
/// 64-frame pieces that both fail counts two failures but logs **one record**:
/// the node reports the cause once per block.
#[test]
fn a_failed_blocks_cause_reaches_the_plugin_log() {
    for (chunk, failed) in [(None, 1), (Some(64), 2)] {
        let rig = Rig::new(chunk, transport());
        let (unit, controls) = node(&rig, 128, tempo(None));
        let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Warn)));
        rig.fail.store(true, Ordering::Relaxed);
        run_block(&mut unit, 0, 128);
        assert_eq!(
            controls.block_losses().failed,
            tutti_units::Blocks::new(failed),
            "chunk {chunk:?}"
        );
        let [record] = unit.logged() else {
            panic!("chunk {chunk:?}: one record, got {:?}", unit.logged());
        };
        assert_eq!(record.message(), FAILURE, "chunk {chunk:?}");
        assert_eq!(record.target(), RtTarget::Plugin, "chunk {chunk:?}");
        assert_eq!(record.level(), RtLevel::Warn, "chunk {chunk:?}");
        rig.fail.store(false, Ordering::Relaxed);
        run_block(&mut unit, 128, 128);
        assert_eq!(
            unit.logged().len(),
            1,
            "chunk {chunk:?}: a clean block logs nothing"
        );
        assert_eq!(unit.log_lost(), 0, "chunk {chunk:?}");
    }
}

/// **A node over a plugin the host activated itself (`client_over`) has no
/// origin to load again**, so its fork is `NoOrigin`, not a load of a made-up
/// path.
#[test]
fn a_node_built_over_an_activated_plugin_has_no_origin_to_fork_from() {
    let rig = Rig::new(None, transport());
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let main = main_thread();
    let loaded = Rec::load_in_process(
        main,
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
    )
    .expect("loads");
    let wiring = loaded.wiring(main);
    let descriptor = loaded.info().clone();
    let prepare = Prepare::new(SR, MaxBlock::new(Samples::new(64)).expect("a block"));
    let Ok(activation) = loaded.activate(main, prepare) else {
        panic!("the recording plugin activates");
    };
    let client = tutti_plugin_host::client_over::<Rec, f32>(
        activation,
        prepare,
        descriptor,
        &wiring,
        [],
        0,
        None,
    )
    .expect("narrow");
    let node = client.bind(tempo(None));
    let err = node
        .fork_instance(main, tutti_graph_node::RenderMode::Realtime)
        .expect_err("no origin, no fork");
    assert!(
        matches!(err, tutti_plugin_types::PluginForkError::NoOrigin),
        "{err:?}"
    );
}

/// **A block the plugin writes a NaN in is counted once** in the node's
/// `block_losses().nonfinite`, per piece on a chunked node (two 64-frame
/// pieces make two), and the NaN does not reach the output.
#[test]
fn a_block_with_a_non_finite_sample_is_counted_in_the_nodes_controls() {
    for (chunk, want) in [(None, 1), (Some(64), 2)] {
        let rig = Rig::new(chunk, transport());
        rig.poison.store(true, Ordering::Relaxed);
        let (mut unit, controls) = node(&rig, 128, tempo(None));
        run_block(&mut unit, 0, 128);
        assert_eq!(
            controls.block_losses().nonfinite,
            tutti_units::Blocks::new(want),
            "chunk {chunk:?}"
        );
        assert!(
            unit.output()
                .plane(0)
                .samples()
                .iter()
                .all(|s| s.is_finite())
        );
    }
}

/// **A plugin with no automation-state channel is refused with `Unsupported`**:
/// the recording plugin keeps `Control`'s default, which tells nothing, so the
/// handle's call answers the refusal and does not pretend it was delivered.
#[test]
fn a_plugin_without_an_automation_channel_is_refused_with_unsupported() {
    use tutti_plugin_types::{AutomationMode, AutomationModeError, MainWork};

    let (collector, work) = MainWork::new();
    let _pump = tutti_fixtures::pump(collector);
    let rig = Rig::new(None, transport());
    ROUTE.with(|r| *r.borrow_mut() = Some(rig));
    let (_client, handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
        main_thread(),
        &work,
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
        SR,
    )
    .expect("the recording plugin loads");
    let refused = handle
        .set_automation_mode(AutomationMode::Writing)
        .expect_err("the plugin has no channel");
    assert!(
        matches!(refused, AutomationModeError::Unsupported { .. }),
        "{refused:?}"
    );
}

/// **A panic out of an in-process plugin's call is observed as death**: the
/// handle's status is `Dead` with a `PluginFailure::Panicked` cause, which is
/// what the session turns into `PluginChange::Died`, and the listeners hear
/// `Crashed` once.
#[test]
fn a_panicked_in_process_plugin_reads_dead_with_a_panicked_cause() {
    use std::sync::atomic::AtomicU32;
    use tutti_plugin_host::{PluginSignal, PluginStatus};
    use tutti_plugin_types::{PluginFailure, PluginInvalidation};

    let rig = Rig::new(None, transport());
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let (_client, handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
        SR,
    )
    .expect("the recording plugin loads");
    let crashes = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&crashes);
    let _hearing = handle.subscribe(move |notice| {
        if matches!(
            notice,
            PluginSignal::Invalidate(PluginInvalidation::Crashed {
                cause: PluginFailure::Panicked { .. }
            })
        ) {
            seen.fetch_add(1, Ordering::Relaxed);
        }
    });
    assert!(matches!(handle.status(), PluginStatus::Alive));
    rig.panic_in_flush.store(true, Ordering::Relaxed);
    handle.editor_idle(main_thread());
    assert!(handle.is_crashed());
    assert!(
        matches!(
            handle.status(),
            PluginStatus::Dead {
                cause: PluginFailure::Panicked { .. }
            }
        ),
        "{:?}",
        handle.status()
    );
    handle.editor_idle(main_thread());
    assert_eq!(crashes.load(Ordering::Relaxed), 1, "heard once");
    assert_eq!(
        handle.set_automation_mode(tutti_plugin_types::AutomationMode::Off),
        Err(tutti_plugin_types::AutomationModeError::PluginDead),
        "the advisory to a lost plugin is refused at the call"
    );
    assert!(
        !handle.announce_render_mode(tutti_plugin_types::RenderMode::Offline),
        "and so is the render mode"
    );
}

/// **A write to a lost in-process plugin fails at the call**, and is not counted
/// as a refusal: no node drains a lost plugin's slots, so `Ok` would be a write
/// that goes nowhere.
#[test]
fn a_write_to_a_lost_in_process_plugin_fails_at_the_call() {
    let rig = Rig::new(None, transport());
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let (_client, handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
        SR,
    )
    .expect("the recording plugin loads");
    rig.panic_in_flush.store(true, Ordering::Relaxed);
    handle.editor_idle(main_thread());
    assert!(handle.is_crashed());
    let written = handle.send_parameter(ParamId::new(1), Normalized::of(0.5));
    assert_eq!(
        written,
        Err(tutti_plugin_types::ParamWriteError::Lost(ParamId::new(1)))
    );
    assert_eq!(
        handle.refused_edits(),
        tutti_units::Losses::NONE,
        "a refusal counts only refusals"
    );
}

/// **A rebuilt node of a plugin with controls of its own counts into the same
/// cells, once**: the second node's overflow of MIDI out and chords adds its
/// own to the total, nothing is reset by the rebuild and nothing counted twice.
#[test]
fn a_rebuilt_nodes_overflow_is_counted_once_in_the_shared_controls() {
    let rig = Rig::with_features(
        Some(64),
        HostGates {
            sequencer_context: true,
            ..transport()
        },
        Features::MIDI_OUT,
    );
    rig.emit.store(200, Ordering::Relaxed);
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let main = main_thread();
    let loaded = Rec::load_in_process(
        main,
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
    )
    .expect("loads");
    let wiring = loaded.wiring(main);
    let descriptor = loaded.info().clone();
    let prepare = Prepare::new(SR, MaxBlock::new(Samples::new(128)).expect("a block"));
    let Ok(activation) = loaded.activate(main, prepare) else {
        panic!("the recording plugin activates");
    };
    let (controls, _reports) =
        tutti_plugin_host::PluginControls::new(Samples::new(0), PluginTail::None, SR);
    let client = tutti_plugin_host::client_over::<Rec, f32>(
        activation,
        prepare,
        descriptor,
        &wiring,
        [],
        0,
        Some(controls.clone()),
    )
    .expect("narrow");
    let rebinder = client.rebinder(tempo(None));
    let mut first = Direct::new(client.bind(tempo(None)), SR, 128);
    let first_in = first
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");

    let over = 3;
    let chords: Vec<Event> = (0..tutti_plugin_types::HARMONY_CAPACITY + over)
        .map(|i| Event::harmony(at(i, 128), Harmony::chord(0, 0, 0b1001_0001)))
        .collect();
    let room = tutti_plugin_types::MIDI_STACK_CAPACITY;
    let midi_over = (2 * 200 - room) as u64;
    first.events(first_in, &chords);
    run_block(&mut first, 0, 128);
    assert_eq!(controls.harmony_dropped(), over as u64);
    assert_eq!(controls.midi_out_dropped(), midi_over);

    let (second, pending) = rebinder.prepare().expect("a node");
    pending.commit(main);
    let mut frame = 128;
    while rebinder.settled() == tutti_plugin_host::Settlement::Pending {
        run_block(&mut first, frame, 128);
        rebinder.tick(main);
        frame += 128;
        assert!(frame < 128 * 16, "the Processor never moved");
    }
    let (harmony, midi) = (controls.harmony_dropped(), controls.midi_out_dropped());
    let mut second = Direct::new(second, SR, 128);
    let second_in = second
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    second.events(second_in, &chords);
    run_block(&mut second, frame, 128);
    assert_eq!(controls.harmony_dropped() - harmony, over as u64);
    assert_eq!(controls.midi_out_dropped() - midi, midi_over);
}

/// **The chunked audio path allocates nothing** once warm: blocks of 100 over
/// a chunk of 64, with MIDI, a ramp and the transport walk, under
/// `Direct`'s `RtScope`.
#[test]
fn the_chunked_audio_path_does_not_allocate() {
    let mut rig = Rig::new(Some(64), transport());
    Arc::get_mut(&mut rig).expect("unshared").record = false;
    let (mut unit, _) = node(&rig, 100, tempo(Some(4.0 + 79.5 * BEATS_PER_FRAME)));
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    let mut frame = 0;
    let mut one = |unit: &mut Direct<PluginNode<Rec>>| {
        unit.events(unit_in, &[note_on(5, 100)]);
        unit.param_events(
            unit_in,
            &[ParamEvent::ramp(
                at(50, 100),
                ParamRamp::by_id(PARAM, 0.25, Samples::new(10)),
            )],
        );
        run_block(unit, frame, 100);
        frame += 100;
    };
    for _ in 0..32 {
        one(&mut unit);
    }
    for _ in 0..256 {
        one(&mut unit);
    }
}

/// **What a chunked Processor reports lost reaches the graph's event losses**,
/// the ones the session turns into `SessionEvent::EventsDropped`
/// (`Editor::take_event_losses`, which `Session::report_event_losses` drains).
/// The Processor reports three MIDI events lost when its chunk completes; the
/// graph names three lost, charged to the plugin's node.
#[test]
fn a_chunked_processors_lost_midi_reaches_the_graphs_event_losses() {
    use tutti_graph::Editor;
    use tutti_graph_node::{NodeKey, Prepare};

    let rig = Rig::new(Some(64), transport());
    rig.lose.store(3, Ordering::Relaxed);
    ROUTE.with(|r| *r.borrow_mut() = Some(rig.clone()));
    let (client, _handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(Path::new("rec")),
        SR,
    )
    .expect("the recording plugin loads");
    let (mut editor, mut exec) = Editor::new(Prepare::new(SR, MaxBlock::of(Samples::new(100))));
    let key = NodeKey(1);
    editor.insert(key, "rec", client.bind(tempo(None)));
    editor.commit().expect("commits");
    exec.apply_pending();
    editor.collect();

    exec.process(100, &TransportPosition::default(), &[], &mut []);
    // One chunk completed in the block (64 of its 100 frames).
    assert_eq!(rig.frames(), [64, 36]);
    let lost: Losses = editor
        .take_event_losses()
        .filter(|l| l.node == key)
        .map(|l| l.count)
        .sum();
    assert_eq!(lost, Losses::refused(3));
}

/// **A stop and a seek that land exactly on a block boundary inside a chunk are
/// changes at that chunk frame**, as the served node's walk reported them: a
/// block of 100 and a chunk of 64, so the second block starts at chunk frame 36
/// of the chunk begun at 64. Stopped there, the piece that starts it is handed
/// a change at 36 (not playing) and so is every later piece of the chunk; moved
/// to beat 10 there, the change is at 36 and carries the new playhead. The
/// chunk's own transport is still the one it began with.
#[test]
fn a_stop_and_a_seek_on_a_block_boundary_are_changes_at_their_chunk_frame() {
    for (playing, beat, want) in [
        (false, 4.0 + 100.0 * BEATS_PER_FRAME, (36, false)),
        (true, 10.0, (36, true)),
    ] {
        let rig = Rig::new(Some(64), transport());
        let (mut unit, _) = node(&rig, 100, tempo(None));
        run_block(&mut unit, 0, 100);
        run_block_with(
            &mut unit,
            100,
            100,
            playing,
            Bpm::of(120.0),
            Beat::new(beat),
        );
        let seen = rig.seen.lock().unwrap();
        let moves: Vec<_> = seen.iter().map(|s| s.moves.to_vec()).collect();
        let held = (want.0, want.1, beat);
        assert_eq!(moves[0], []);
        assert_eq!(moves[1], []);
        assert_eq!(moves[2].len(), 1, "playing {playing}: {:?}", moves[2]);
        assert_eq!((moves[2][0].0, moves[2][0].1), want);
        assert!((moves[2][0].2 - held.2).abs() < 1e-9, "{:?}", moves[2]);
        assert!(
            (seen[2].quarters - (4.0 + 64.0 * BEATS_PER_FRAME)).abs() < 1e-9,
            "the chunk's own transport is its first frame's"
        );
    }
}

/// **A tempo ramp across a block boundary inside a chunk gives the chunk's
/// `tempo_inc`, the ramp's own slope.** The map ramps linearly in time from
/// 120 BPM at beat 0 to 90 at beat 100: `D = 120 * 100 / (120 + 90)` seconds
/// long, so the slope is `-30 / D` BPM a second, `-30 / D / 48000` a frame. The
/// chunk 64..128 spans the boundary of the 100-frame blocks, and its transport
/// (final in the piece that completes it) carries that figure.
#[test]
fn a_tempo_ramp_across_a_block_boundary_gives_the_chunks_slope() {
    let rig = Rig::new(Some(64), transport());
    let ramp = TempoReader::fixed(Arc::new(
        TempoMap::new(vec![
            TempoPoint {
                beat: Beat::new(0.0),
                tempo: Bpm::of(120.0),
                transition: Transition::RampTime { end: None },
            },
            TempoPoint {
                beat: Beat::new(100.0),
                tempo: Bpm::of(90.0),
                transition: Transition::Step,
            },
        ])
        .expect("a map"),
    ));
    let (mut unit, _) = node(&rig, 100, ramp);
    // The playhead follows the ramp: beat(t) = (120 t - 0.525 t^2 / 2) / 60.
    let (duration, rate) = (120.0 * 100.0 / 210.0, 48_000.0);
    let k = -30.0 / duration;
    let at = |frame: u64| {
        let t = frame as f64 / rate;
        (
            Beat::new((120.0 * t + k * t * t / 2.0) / 60.0),
            Bpm::of(120.0 + k * t),
        )
    };
    for frame in [0u64, 100] {
        let (beat, bpm) = at(frame);
        run_block_at(&mut unit, frame, 100, bpm, beat);
    }
    let want = k / rate;
    let seen = rig.seen.lock().unwrap();
    // Pieces 64 | 36 28 | 64 8 ...: the chunk 64..128 is pieces 1 and 2, and
    // the piece that completes it holds the final figure.
    assert!((seen[2].inc - want).abs() < 1e-12, "{} {want}", seen[2].inc);
}

/// **The MIDI a chunk holds in flight when the node resets is lost, counted**:
/// a note in the second piece of a chunk that never completes. The reset drops
/// the chunk (the Processor clears its own), so the delivery's dropped-MIDI
/// count has it at once and the block after reports it to the executor
/// (`Io::count_lost`, what an export fails on).
#[test]
fn the_midi_in_flight_at_a_reset_is_lost_and_counted() {
    let rig = Rig::new(Some(64), transport());
    let (mut unit, controls) = node(&rig, 100, tempo(None));
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    unit.events(unit_in, &[note_on(70, 100)]);
    run_block(&mut unit, 0, 100);
    assert_eq!(unit.lost(), Losses::NONE);
    assert_eq!(controls.dropped_midi_in(), 0, "held, not lost");
    unit.node.reset();
    assert_eq!(controls.dropped_midi_in(), 1, "dropped with the chunk");
    run_block(&mut unit, 100, 100);
    assert_eq!(
        unit.lost(),
        Losses::lost(1),
        "reported to the executor with the next block"
    );
    run_block(&mut unit, 200, 100);
    assert_eq!(unit.lost(), Losses::lost(1), "once");
}

/// **A chunk's transport changes past the inline bound are dropped and
/// counted**, in the same counter the served node used
/// (`NodeControls::dropped_transport_changes`): twelve tempo steps inside one
/// chunk, eight kept (`MAX_TRANSPORT_CHANGES`), four counted.
#[test]
fn transport_changes_past_the_bound_are_dropped_and_counted() {
    let rig = Rig::new(Some(64), transport());
    let map = twelve_steps();
    let (mut unit, controls) = node(&rig, 100, map);
    run_block(&mut unit, 0, 64);
    assert_eq!(controls.dropped_transport_changes(), 4);
    let seen = rig.seen.lock().unwrap();
    assert_eq!(seen[0].changes.len(), 8, "the bound");
}

/// The node's shape carries the plugin's buses with their placement: a
/// stereo main on each side and, when the plugin has one, a second input bus
/// after it, whose ports begin after the main's two.
#[test]
fn the_shape_declares_the_plugins_buses_with_their_placement() {
    let shape = |key_bus: bool| {
        let rig = Rig::new(None, HostGates::default());
        rig.key_bus.store(key_bus, Ordering::Relaxed);
        ROUTE.with(|r| *r.borrow_mut() = Some(rig));
        let (client, _handle): (InProcessClient<Rec>, _) = load_client::<Rec, f32>(
            main_thread(),
            &tutti_fixtures::detached_work(),
            &tutti_plugin_types::PluginRef::file(Path::new("rec")),
            SR,
        )
        .expect("the recording plugin loads");
        client.bind(tempo(None)).shape()
    };
    let stereo = [Speaker::FrontLeft, Speaker::FrontRight];

    let plain = shape(false);
    assert_eq!(plain.buses_in().len(), 1);
    assert_eq!(
        plain
            .buses_in()
            .get(0)
            .unwrap()
            .topology
            .positions()
            .unwrap(),
        &stereo
    );
    assert_eq!(
        plain
            .buses_out()
            .get(0)
            .unwrap()
            .topology
            .positions()
            .unwrap(),
        &stereo
    );

    let keyed = shape(true);
    assert_eq!(keyed.audio_in(), ChannelLayout::from(3u16));
    assert_eq!(keyed.buses_in().len(), 2);
    assert_eq!(keyed.buses_in().first_port(1), Some(2));
    assert_eq!(
        keyed
            .buses_in()
            .get(1)
            .unwrap()
            .topology
            .positions()
            .unwrap(),
        &[Speaker::FrontCenter]
    );
}

/// **A fault is logged in the first block it appears in, once while it stays,
/// and again after a block without it**, whole block and chunked alike. The
/// plugin refuses two parameter writes in each call: the count is every
/// block's (two a call, so four over a chunked block's two pieces), the record
/// is one per run, naming the cause and the block's count.
#[test]
fn a_refusal_is_logged_when_it_starts_and_again_after_a_gap() {
    for (chunk, per_block) in [(None, 2), (Some(64), 4)] {
        let rig = Rig::new(chunk, transport());
        let (unit, controls) = node(&rig, 128, tempo(None));
        let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Warn)));
        rig.refuse.store(true, Ordering::Relaxed);
        for block in 0..3 {
            run_block(&mut unit, 128 * block, 128);
        }
        let [record] = unit.logged() else {
            panic!("chunk {chunk:?}: one record, got {:?}", unit.logged());
        };
        assert_eq!(record.message(), PARAMS_REFUSED, "chunk {chunk:?}");
        assert_eq!(record.level(), RtLevel::Warn, "chunk {chunk:?}");
        assert_eq!(record.target(), RtTarget::Plugin, "chunk {chunk:?}");
        assert_eq!(
            record.fields(),
            [("count", RtValue::U64(per_block))],
            "chunk {chunk:?}: the first block's count"
        );
        assert_eq!(
            controls.param_delivery().points_dropped,
            3 * per_block,
            "chunk {chunk:?}: every block is counted"
        );
        rig.refuse.store(false, Ordering::Relaxed);
        run_block(&mut unit, 128 * 3, 128);
        assert_eq!(unit.logged().len(), 1, "chunk {chunk:?}: a clean block");
        rig.refuse.store(true, Ordering::Relaxed);
        run_block(&mut unit, 128 * 4, 128);
        assert_eq!(unit.logged().len(), 2, "chunk {chunk:?}: logged again");
        // The drain allocates nothing, in a block that logs and in one that
        // does not.
        rig.refuse.store(false, Ordering::Relaxed);
        assert_no_alloc::assert_no_alloc(|| run_block(&mut unit, 128 * 5, 128));
        rig.refuse.store(true, Ordering::Relaxed);
        assert_no_alloc::assert_no_alloc(|| run_block(&mut unit, 128 * 6, 128));
        assert_no_alloc::assert_no_alloc(|| run_block(&mut unit, 128 * 7, 128));
        assert_eq!(unit.logged().len(), 3, "chunk {chunk:?}");
        assert_eq!(unit.log_lost(), 0, "chunk {chunk:?}");
    }
}

/// **The chords a chunked Processor's chunk had no room for join the node's
/// dropped harmony events and are logged as their cause**: each piece says
/// three, the block of two pieces counts six and logs one record.
#[test]
fn harmony_a_chunk_had_no_room_for_is_counted_and_logged() {
    let rig = Rig::new(Some(64), transport());
    rig.harmony_lost.store(3, Ordering::Relaxed);
    let (unit, controls) = node(&rig, 128, tempo(None));
    let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Warn)));
    run_block(&mut unit, 0, 128);
    assert_eq!(controls.harmony_dropped(), 6);
    let [record] = unit.logged() else {
        panic!("one record, got {:?}", unit.logged());
    };
    assert_eq!(record.message(), HARMONY_LOST);
    assert_eq!(record.fields(), [("count", RtValue::U64(6))]);
}

/// **The input pulls a Processor's host refused are the node's own loss
/// count**, in its units and apart from the refused audio entries: each piece
/// says two, the block of two pieces counts four, and no entry was refused.
#[test]
fn input_pulls_the_host_refused_reach_block_losses_apart_from_entries() {
    let rig = Rig::new(Some(64), transport());
    rig.pulls_refused.store(2, Ordering::Relaxed);
    let (mut unit, controls) = node(&rig, 128, tempo(None));
    run_block(&mut unit, 0, 128);
    let losses = controls.block_losses();
    assert_eq!(losses.input_pulls_refused, Losses::refused(4));
    assert_eq!(losses.entries_refused, Blocks::ZERO);
}

/// **A failed block still reports the pulls its Processor counted before it
/// failed**: the renderer's cursor has moved, so the node's loss count and the
/// logged causes both name them, and the failure is named beside them.
#[test]
fn input_pulls_refused_in_a_failed_block_are_counted_and_named() {
    let rig = Rig::new(None, transport());
    rig.pulls_refused.store(3, Ordering::Relaxed);
    rig.fail.store(true, Ordering::Relaxed);
    let (unit, controls) = node(&rig, 128, tempo(None));
    let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Warn)));
    run_block(&mut unit, 0, 128);
    let losses = controls.block_losses();
    assert_eq!(losses.input_pulls_refused, Losses::refused(3));
    assert_eq!(losses.failed, Blocks::new(1));
    let messages: Vec<_> = unit.logged().iter().map(|r| r.message()).collect();
    assert!(
        messages.contains(&"the host refused an input pull of the plugin"),
        "{messages:?}"
    );
    assert!(messages.contains(&FAILURE), "{messages:?}");
}

/// The text of the rig's log lines.
const LINE: &str = "the rig's line";

/// **A plugin's lines are logged at the start of the piece that carried them**,
/// each with its text and level: one line in each of a chunked block's two
/// pieces is at the block's first frame and 64 frames in, and in a whole block
/// at its first. The drain allocates nothing.
#[test]
fn a_line_is_logged_at_the_start_of_its_piece() {
    for (chunk, offsets) in [(None, vec![0u64]), (Some(64), vec![0, 64])] {
        let rig = Rig::new(chunk, transport());
        rig.lines.store(1, Ordering::Relaxed);
        let (unit, _controls) = node(&rig, 128, tempo(None));
        let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Debug)));
        run_block(&mut unit, 0, 128);
        assert_no_alloc::assert_no_alloc(|| run_block(&mut unit, 128, 128));
        let got: Vec<_> = unit
            .logged()
            .iter()
            .map(|r| (r.text().map(str::to_owned), r.level(), r.frame().get()))
            .collect();
        let want: Vec<_> = [0u64, 128]
            .iter()
            .flat_map(|block| offsets.iter().map(move |o| block + o))
            .map(|frame| (Some(LINE.to_owned()), RtLevel::Info, frame))
            .collect();
        assert_eq!(got, want, "chunk {chunk:?}");
        assert_eq!(unit.log_lost(), 0, "chunk {chunk:?}");
    }
}

/// **Lines past the call's four record slots are counted by the graph, not
/// dropped quietly**: three lines in each of two pieces are six lines for four
/// slots, so four are logged and two are counted lost.
#[test]
fn lines_past_the_slots_are_counted_lost() {
    let rig = Rig::new(Some(64), transport());
    rig.lines.store(3, Ordering::Relaxed);
    let (unit, _controls) = node(&rig, 128, tempo(None));
    let mut unit = unit.log(LogFilter::new(None, Some(RtLevel::Debug)));
    run_block(&mut unit, 0, 128);
    assert_eq!(unit.logged().len(), 4, "the call's four slots");
    assert_eq!(unit.log_lost(), 2, "the other two");
}

/// **A line the node had no room to keep is counted lost by the graph, and one
/// the block's filter would not take is not**: eight pieces of three lines is
/// 24 lines for the node's eight and the call's four slots. With the filter
/// open four are logged and the other twenty are lost; with it above the
/// lines' level none is logged and none is counted.
#[test]
fn lines_the_node_had_no_room_for_are_counted_unless_the_filter_drops_them() {
    for (filter, logged, lost) in [(RtLevel::Debug, 4, 20), (RtLevel::Warn, 0, 0)] {
        let rig = Rig::new(Some(16), transport());
        rig.lines.store(3, Ordering::Relaxed);
        let (unit, _controls) = node(&rig, 128, tempo(None));
        let mut unit = unit.log(LogFilter::new(None, Some(filter)));
        run_block(&mut unit, 0, 128);
        assert_eq!(unit.logged().len(), logged, "filter {filter:?}");
        assert_eq!(unit.log_lost(), lost, "filter {filter:?}");
    }
}

/// **A chunked block publishes the table of the last piece the plugin ran**:
/// the first piece runs over write 1's table, a write lands, and the second
/// piece, which lends write 2's table, fails. The translation reads write 1
/// applied and write 2 pending, and counts the program change of the piece that
/// ran and not the one of the piece that failed.
///
/// Spec: tutti.midimap.set#4, tutti.midimap.counter#1
#[test]
fn a_chunked_block_publishes_the_table_of_the_last_piece_that_ran() {
    use tutti_plugin_types::{MidiAssignment, MidiSource};
    let program = MidiAssignment {
        channel: None,
        source: MidiSource::ProgramChange,
        param: PARAM,
    };
    let controller = MidiAssignment {
        channel: Some(MidiChannel::of(0)),
        source: MidiSource::ControlChange(U7::of(1)),
        param: PARAM,
    };
    let rig = Rig::new(Some(64), transport());
    let (mut unit, controls) = node(&rig, 128, tempo(None));
    let translation = controls.midi_translation().clone();
    translation.install();
    let first = translation.write_app(&[program]);
    rig.fail_second.store(true, Ordering::Relaxed);
    rig.hold_for_writer.store(true, Ordering::Relaxed);
    let port = unit.node.shape().event_input(0).expect("an event input");
    let change = |frame| {
        Event::midi(
            at(frame, 128),
            tutti_fixtures::midi::program_change(MidiChannel::of(0), 5, None),
        )
    };
    unit.events(port, &[change(3), change(70)]);
    let writer = {
        let (rig, translation) = (Arc::clone(&rig), translation.clone());
        tutti_fixtures::executor()
            .spawn_dedicated("midimap-writer", None, async move {
                // A generous bound that only guards a hang.
                let mut spins = 0u64;
                while !rig.go.load(Ordering::Acquire) {
                    spins += 1;
                    assert!(spins < 10_000_000_000, "the block never started");
                    std::thread::yield_now();
                }
                let second = translation.write_app(&[program, controller]);
                rig.done.store(true, Ordering::Release);
                second
            })
            .expect("a thread starts")
    };
    run_block(&mut unit, 0, 128);
    let second = tutti_fixtures::block_on(writer);
    let (reached, entries) = translation.applied();
    assert!(
        reached.has_reached(first),
        "the piece that ran took write 1"
    );
    assert!(
        !reached.has_reached(second),
        "the piece that failed took no table"
    );
    assert_eq!(entries, [program]);
    assert_eq!(
        translation.untranslatable(),
        tutti_units::Messages::new(1),
        "the failed piece's message is not counted"
    );
}
