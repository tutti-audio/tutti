# Architecture

How tutti fits together: where code runs, how state crosses between threads and
processes, and which type owns each concept. The rules are in
[`CLAUDE.md`](../CLAUDE.md); each item's behaviour is in its rustdoc.

## 1. What tutti is

tutti is a real-time audio engine for building DAWs in Rust. An app builds a graph of
nodes, drives it with a session, and the engine renders it block by block to a sound
card, a file or a buffer.

Code runs in three places:

- **The control side.** App threads, and the session's one `Executor` (`tutti-platform`)
  with its tasks: take pumps, plugin round trips, device polling, scans. It may
  allocate, lock and wait. The app calls `Session::update` on it once per frame.
- **The audio thread.** The device callback, or the engine's timer thread, or a caller's
  manual call. It runs `Engine::process`, which renders the graph. It never allocates,
  frees, locks or waits.
- **Out of process.** `plugin-server` children, one per served plugin, and the
  short-lived `plugin-probe` the scanner spawns. The host talks to them over a socket
  and a shared-memory slab.

## 2. The layers

Dependencies point strictly down the list in `CLAUDE.md`'s Workspace section
(`cargo xtask check-layout` holds it). What each layer adds:

0. `tutti-platform`: everything that differs by OS: clock, named threads and priority,
   the `Executor`, `MainThreadMarker`, denormal control, `Asset` and `Staged` byte edges.
1. `tutti-units`, `tutti-plugin-ipc-ffi`: the unit and range-checked vocabulary
   (`ranged!`, `Samples`, `ParamId`); the process edge's `unsafe` (mapping, spawn, waits).
2. `tutti-music`, `tutti-buffers`: meter and the frame clock; sample formats, borrowed
   views, `Source`/`Sink`.
3. `tutti-ump`, `tutti-tempo`: the Universal MIDI Packet; the immutable `TempoMap`.
4. The MIDI OS-call crates (`tutti-alsa-ffi`, `tutti-coremidi-ffi`, `tutti-winmm-ffi`,
   `tutti-winmidi2-ffi`), `tutti-midi-protocol`, `tutti-midi-ci`, `tutti-curve`:
   protocol translation, MIDI-CI, easing and automation curves.
5. `tutti-rt`, `tutti-midi-device`: every lock-free structure; the pure device table.
6. `tutti-graph` and the pure engines over it: `tutti-dsp`, `tutti-modulation`,
   `tutti-voicing`, `tutti-sf2`, `tutti-midi-network`.
7. `tutti-timeline`, `tutti-plugin-types`, `tutti-measure`, `tutti-codec`: the transport,
   the plugin vocabulary, analysis, audio file codecs.
8. `tutti-engine` (the block renderer), `tutti-nodes`, `tutti-midi-runtime`,
   `tutti-midi-file`, the four plugin `-ffi` crates, `tutti-plugin-db`,
   `tutti-plugin-ipc`.
9. Instruments, edges and format hosts: `tutti-cpal`, `tutti-export`, `tutti-sampler`,
   `tutti-polysynth`, `tutti-soundfont`, `tutti-midi-hardware`, the four `-host` crates,
   `tutti-plugin-host`.
10. `tutti-plugin` (the served-or-in-process plugin value), `tutti-plugin-probe`.
11. `tutti-session` (the control-side API) and `tutti-plugin-server` (the child binary).
12. `tutti`: the umbrella; it re-exports and holds no logic.

## 3. The audio thread

**What runs there.** `Engine::process` walks the newest compiled plan: each node's
`Node::process`, the edge ops (taps, inlets, meters), the timed transport commands on
their frame, and the fold to the device width. A block may be spread over a `WorkerPool`'s
helper threads; the result is bit-identical to the serial render.

**What it may not do.** Allocate, free, lock, wait, or call `tracing`, `log` or a print.
A full queue is counted, never waited on. What the audio thread learns, it reports as a
count or reading, or as a record through `Io::log` that the control side drains. Debug
builds mark the block with `RtScope` so a `tutti_rt` lock panics if taken inside it, and
`ControlDrop` panics if a value that must be freed on the control side is dropped there.

**How state reaches the audio thread** (all in `tutti-rt` unless noted):

| Mechanism | Use it for |
| --- | --- |
| `Param<U>` | A scalar control value of unit `U` that a node reads each block. |
| `AtomicCell<T>` | A small multi-field value read as one word (a mode, a rate). |
| `Publisher<T>` / `Reader<T>` / `Loan` | Non-scalar state (a table, a tempo map, a program). Publish on the control side, lend once per block, never keep a `Loan`. `Reclaim` sweeps retired values on a control tick. |
| `ring()` (`RingWriter`/`RingReader`) | An ordered queue of events or boxed values; refuses with `PushError` when full. |
| `PosRing` | Disk-streamed frames indexed by position, with a wait-free claim on the audio side. |
| `SeqWriter`/`SeqReader`, `seq_slots` | A plain-data value overwritten in place, or latest-per-slot values (host parameter writes). |
| `Handoff` / `Rt` | One owned value (a plugin `Processor`) lent to the audio thread and recalled at block boundaries. |
| `Claim` | A value held by one party at a time, with a non-blocking audio-side `try_claim`. |
| `AtomicRequestFlags`, `DirtySet` | "Something happened" bits from any thread to one taker. |
| `AudioThreadCell` | State only the audio thread touches, held by a shared owner. |
| `JobGate`, `TaskGraph`, `SplitMut`/`SplitRw` | Lending one block's work to pool helpers with checked slot claims. |

**How readings leave it:**

| Mechanism | Use it for |
| --- | --- |
| `Gauge<U>` | The latest value (load, playhead). |
| `Counter<U>` | A cumulative saturating count; `Counter<Losses>` for lost events. |
| `Tally<U>` | A count with several writers. |
| `LevelWriter`/`LevelReader` | Meter peaks and energy per lane. |
| `FaultLatch` | A producer's terminal fault, raised before its ring is drained last. |
| Taps (`TapReader`, `EventTapReader`) | A copy of audio or events out of the graph. |
| `Bell` / `Listener` (from `Bells`) | Waking a future from the audio thread. |
| `parker()` (`Unparker`/`Parker`) | Waking a parked thread. |
| `Wake` (`tutti-graph`) | Telling the executor from any thread that a parked node needs a block. |
| `Io::log` + `RtLogReaders` | Audio-thread log records, formatted by the control side. |

Copies in are inlets (`InletRing`, `EventInletWriter`); `tutti-graph` owns every edge
type that crosses threads, and other crates use them rather than hand-rolling a ring.

## 4. One block, and one control action

**A block.** The device driver (`StreamDriver`; `tutti-cpal` for a sound card, the timer or
manual driver otherwise) calls one `OutputBlock::render` per callback. The engine:

1. enters the no-denormals scope and the `RtScope`;
2. lends the published readers it needs once (output folds, stage targets, the
   `TempoReader`), splitting the block at a transport command's frame;
3. applies timed `TransportAudio` commands on their frame and advances the clock;
4. has the graph `Executor` install any commit waiting in its queue, then run the plan's
   ops over the arena, alone or with pool helpers, sending everything a commit replaced
   back through the return ring;
5. folds the main output to the device width, applies the stage gain and writes the
   device buffer;
6. writes load, clock and fault readings (`Gauge`, `Counter`, `StreamFaults`).

A panic in a render is caught and latches silence; it is recorded, not propagated.

**A control action.** `Session::update` runs `Phase`s in the order of `PHASES`: `Collect`,
`Plugins`, `RenderMode`, `Modulation`, `Commit`, `MidiOut`, `Poll`, `Reclaim`. Every
action lands in one of them:

- **Set a param.** `set` on a node's key writes the node's `Param<U>`. The audio thread
  reads it at its next block; no phase is involved. A modulated target instead has a
  `ControlProgram` compiled and published in `Phase::Modulation`.
- **Connect a wire.** `Graph::connect` edits the session's graph value. `Phase::Commit`
  compiles it to a `Plan`, and the `Editor` sends a commit box over a ring to the
  `Executor`, which installs it at the start of a block with a declick fade. The box
  returns holding the old plan and units, and `Phase::Collect` frees them on the control
  side. A full queue refuses the commit with `CommitError::Backpressure`.
- **Load a plugin.** `Session::load_plugin` returns a handle whose result arrives as a
  future; the load runs on the session's executor (a served load goes through
  `tutti-plugin`). The arrival is read in `Phase::Plugins`, which inserts the node (a
  `PluginNode` or its bound client) with `Graph::add`; the next `Commit` brings it to the
  audio thread, and `Lifecycle` lends the plugin's `Processor` to the node with `Hand`.

## 5. Plugins, in process and out of process

Every format (CLAP, VST3, AU, VST2) is a `-ffi` crate holding the `unsafe` and a safe
`-host` crate. A host implements the shared traits in `tutti-plugin-types`: a `Loaded`
plugin's `activate` splits it into a realtime `Processor` and a main-thread `Controller`.
Anything that needs the main thread takes a `MainThreadMarker`; calls from other threads
hop there through `MainWork`.

**Where the split sits.** `tutti-plugin-host` is the format-generic node: `PluginNode` over
any in-process format, with `PluginHandle` for main-thread calls and `PluginControls`. For
a served plugin, `tutti-plugin-ipc` implements the same traits: `IpcProcessor` and
`IpcController`, with an `AudioBridge` that runs one lane thread for audio blocks and one
for control requests. `tutti-plugin::Plugin::open` chooses the hosting and returns one
value either way; VST2 always runs in process.

**What is the same.** The node, the handle, the controls, the parameter vocabulary and the
edit paths. Host parameter writes arrive as latest-per-id slots (`edit_slots`); plugin
edits leave as ordered reports; host-callback requests are `AtomicRequestFlags`; a plugin
callback may arrive on any thread, including the audio thread, and only touches those.

**What differs.** The served `Processor` ships each block's audio through the shared-memory
slab (per-slot seqlock, whose header lives in `tutti-plugin-ipc-ffi`) and its MIDI and
parameter changes through a counted block queue to the audio-lane thread, which exchanges
frames with the child's render thread. In the child, `PluginServer` serves the control
connection on the main thread, where the `Controller` lives, and the `Processor` reaches
the render thread by the same `Handoff` lend and recall. A server that ends is detected by
an exit watch; the node stays at its key, silent. `tutti-plugin-db`'s `Scanner` and
`Catalog` find plugins by running `plugin-probe` per file under a deadline, so a crashing
plugin cannot take the host down.

## 6. MIDI in and out

The wire type is the Universal MIDI Packet (`tutti-ump`); `tutti-midi-protocol` translates
between MIDI 1.0 and 2.0. Pure state machines (`tutti-midi-device`, `tutti-midi-ci`,
`tutti-midi-network`) take an `Instant` and return values.

**In.** `tutti-midi-hardware` (`MidiSession`) talks to the OS through one backend per
platform (the `-ffi` crates; Web MIDI on wasm). A driver thread pushes each message into
the input's event inlet through `InputInlets`/`DeviceInput`, stamped with a frame that
`ClockMap` computes from the engine's published block clock. The audio thread converts no
time: a `MidiInputNode` reads the stamped events. `MidiKeys` does the same for an app's
own key events.

**Out.** A `MidiOutNode` writes an event output that an `EventTapReader` copies out;
`Phase::MidiOut` drains it to `MidiOut::queue_timed`, which never blocks and takes whole
messages. `SyncOut` produces Beat Clock, MTC and Machine Control.

**Through the graph.** `MidiClipNode`, `HarmonyNode` and `MpeTransformNode` (all
`tutti-midi-runtime`) are ordinary nodes; their clips and settings arrive by `Publisher`.
`tutti-voicing` allocates voices for `PolySynth`, `SoundFontUnit` and plugin hosts.
`tutti-midi-file` reads and writes Standard MIDI Files and Clip Files.

## 7. Files

- **Decode.** `tutti-codec` reads WAV, FLAC, MP3 and Ogg into a `Wave` (memory) or a
  streaming `FileIn` (a `Source`); formats are cargo features. Bytes come from a
  `tutti-platform` `Asset`. `tutti-sf2` reads SoundFont files the same way.
- **Sampler streaming.** `tutti-sampler` plays a clip from memory (a decoded `Wave`) or from
  disk. A `DiskStreamer` is one future on the session executor: it decodes ahead into a
  `PosRing` the voice reads with a wait-free claim, rings a `Bell` to be woken when the
  ring runs low, and publishes loop and ring control with a `Publisher` it reclaims each
  cycle. A `VoicePool` node holds a track's voices as a published table.
- **Export.** `tutti-export`'s `render` pulls a graph for a fixed length on the caller's
  thread and feeds file, buffer and sink outputs through `tutti-codec`'s `Encoder`.
  Files are written as `Staged` temps and renamed at the end; a `CancelToken` stops a
  render.
- **Recording.** A take is a tap on the graph (or a microphone ring) drained by a
  session-executor pump into an encoder.

## 8. Concepts, owners, crates

| Concept | Owner type | Crate |
| --- | --- | --- |
| Unit quantity, range-checked value | `ranged!` units | `tutti-units` |
| Parameter id | `ParamId` | `tutti-units` |
| Lost-event count | `Counter<Losses>` | `tutti-rt` (`Losses` in `tutti-units`) |
| Time, clock, threads | `Instant`, `Executor` | `tutti-platform` |
| Main-thread proof | `MainThreadMarker` | `tutti-platform` |
| Byte source, staged write | `Asset`, `Staged` | `tutti-platform` |
| Loop | `LoopRange` | `tutti-music` |
| Meter | `TimeSignature`, `MeterMap` | `tutti-music` |
| Frame-to-beat | `FrameClock` | `tutti-music` |
| Tempo | `TempoMap` | `tutti-tempo` |
| Automation curve | `Trajectory<U>` | `tutti-curve` |
| Channels | `ChannelLayout`, `ChannelTopology`, `ChannelSet` | `tutti-buffers` |
| Audio views and edges | `Interleaved`, `Planes`, `Source`, `Sink` | `tutti-buffers` |
| Scalar control cell | `Param<U>` | `tutti-rt` |
| Published non-scalar state | `Publisher`, `Reader`, `Loan` | `tutti-rt` (from `arc-lend`) |
| Readings | `Gauge`, `Counter`, `Tally` | `tutti-rt` |
| Queue | `ring()`, `PushError` | `tutti-rt` |
| Thread wake, future wake | `parker()`, `Bell` | `tutti-rt` |
| Graph, node, compiled plan | `Node`, `GraphSpec`, `Plan` | `tutti-graph` |
| Control/audio graph pair | `Editor`, `Executor` | `tutti-graph` |
| Copy out, copy in | `TapReader`, `InletRing` | `tutti-graph` |
| Per-block render | `Engine`, `OutputBlock` | `tutti-engine` |
| Stream driver | `StreamDriver` | `tutti-engine` (`tutti-cpal` for a device) |
| Transport and tempo to audio | `Transport`, `TempoReader` | `tutti-timeline` |
| Playhead | `Session::playhead()` | `tutti-session` |
| The app's API and update order | `Session`, `Phase` | `tutti-session` |
| Algorithms | `SvfBank`, `Convolver`, FFT | `tutti-dsp` |
| Built-in nodes | `tutti-nodes` adapters | `tutti-nodes` |
| Modulation program | `ControlProgram` | `tutti-modulation` |
| Voice allocation | `VoiceAllocator` | `tutti-voicing` |
| Analysis | meters, `Confidence`, `Correlation` | `tutti-measure` |
| MIDI packet | `Ump`, `Message` | `tutti-ump` |
| MIDI device table | `DeviceTable` | `tutti-midi-device` |
| Live MIDI input | `InputInlets` | `tutti-midi-runtime` |
| OS MIDI | `MidiSession` | `tutti-midi-hardware` |
| Plugin traits, lifecycle, lend | `Loaded`, `Processor`, `Controller`, `Lifecycle`, `Hand` | `tutti-plugin-types` |
| In-process plugin node | `PluginNode`, `PluginHandle` | `tutti-plugin-host` |
| Served or in-process plugin | `Plugin`, `PluginClient` | `tutti-plugin` |
| Served plugin transport | `Ipc`, `IpcProcessor`, `AudioBridge` | `tutti-plugin-ipc` |
| Process-edge `unsafe`, slab header | `SlabHeader` | `tutti-plugin-ipc-ffi` |
| Plugin child | `PluginServer` | `tutti-plugin-server` |
| Plugin table and scan | `Catalog`, `Scanner` | `tutti-plugin-db` |
| Audio decode and encode | `FileIn`, `Wave`, `Encoder` | `tutti-codec`, `tutti-buffers` |
| Clip player | `DiskStreamer`, `VoicePool` | `tutti-sampler` |
| Offline render | `render`, `Job` | `tutti-export` |
