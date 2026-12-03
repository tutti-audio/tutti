# Architecture

How tutti fits together: where code runs, how a block and a control action flow, how
plugins, MIDI and files attach, and, in section 8, which type owns each concept. The
rules are in [`CLAUDE.md`](../CLAUDE.md); each item's behaviour is in its rustdoc.
A backticked type is defined in section 8. The contract between an app and a plugin host
is in [`spec/`](spec/README.md).

## 1. What tutti is

tutti is a real-time audio engine for building DAWs in Rust. An app builds a graph of
nodes, drives it with a session, and the engine renders it block by block to a sound
card, a file or a buffer.

Code runs in three places:

- **The control side.** App threads, and the session's task `Executor` (`tutti-platform`;
  not the graph's `Executor`) with its tasks: take pumps, plugin round trips, device
  polling, scans. It may allocate, lock and wait. The app calls `Session::update` on
  the control side once per frame.
- **The audio thread.** The device callback, or the engine's timer thread, or a caller's
  manual call. It runs `Engine::process`, which renders the graph. It never allocates,
  frees, locks or waits.
- **Out of process.** `plugin-server` children, one per served plugin, and the
  short-lived `plugin-probe` the scanner spawns. The host talks to them over a socket
  and a shared-memory slab.

## 2. The layers

Dependencies point strictly down the list in `CLAUDE.md`'s Workspace section
(`cargo xtask check-layout` holds it). What each layer adds:

0. `tutti-platform`: everything that differs by OS or target: clock, named threads and
   priority, the task `Executor`, `MainThreadMarker`, denormal control, `Asset` and
   `Staged` byte edges; `tutti-derive`: the proc-macro crate (`#[derive(AtomicWord)]`, re-exported by
   `tutti-rt`; `#[derive(Params)]` and `#[derive(Stepped)]`, re-exported by `tutti-graph`),
   which depends on no workspace crate.
1. `tutti-units`, `tutti-plugin-ipc-ffi`: the unit and range-checked vocabulary
   (`ranged!`, `Samples`, `ParamId`); the process edge's `unsafe` (mapping, spawn, waits).
2. `tutti-music`, `tutti-buffers`: meter and the frame clock; sample formats, borrowed
   views, `Source`/`Sink`.
3. `tutti-ump`, `tutti-tempo`: the Universal MIDI Packet; the immutable `TempoMap`.
4. The MIDI OS-call crates (`tutti-alsa-ffi`, `tutti-coremidi-ffi`, `tutti-winmm-ffi`,
   `tutti-winmidi2-ffi`), `tutti-midi-protocol`, `tutti-midi-ci`, `tutti-curve`:
   protocol translation, MIDI-CI, easing and automation curves.
5. `tutti-rt`, `tutti-midi-device`: every lock-free structure the runtime shares; the
   pure device table.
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

`Engine::process` walks the newest compiled plan: each node's `Node::process`, the edge
ops (taps, inlets, meters), the timed transport commands on their frame, and the fold
to the device width. A block may be spread over a `WorkerPool`'s helper threads; the
result is bit-identical to the serial render. Section 4 gives the order.

What the audio thread may not do is in `CLAUDE.md`'s "The audio thread". Debug builds
mark the block with `RtScope`, so a `tutti_rt` lock taken inside it panics, and a
`ControlDrop` dropped inside it panics.

State reaches the audio thread as a scalar `Param<U>` (a switch's step index is the same
cell, typed by `LiveWriter<T>`), a small `AtomicCell`, a
`Publisher` lend for non-scalar state, an ordered `ring()`, a `SeqWriter` or
`seq_slots` latest value, a `Handoff` for one owned value, or a pool lend (`JobGate`,
`TaskGraph`, `SplitMut`). A copy in is a `tutti-graph` inlet. Which one fits is the
index in section 8.

Readings leave it as a `Gauge`, `Counter`, `Tally` or `LevelWriter`; a terminal fault
as a `FaultLatch`; a copy of audio or events out as a `tutti-graph` tap; a log record
through `Io::log`. A `Bell` wakes a future and a `parker()` wakes a thread.

**Faults and losses.** The audio side counts what it loses (`Counter<Losses>`, the
engine's dropped-event and load readings), records a stream's backend faults and
caught panics in the stream's `StreamFaults`, and logs through `Io::log`, which the
control side drains with `RtLogReaders`. The control side learns it from the
`SessionEvent`s that `Session::update` returns (a stream fault comes out of
`Phase::Poll`). A call that names a node or port that does not exist fails at the
call with a named error; nothing is repaired later.

## 4. One block, and one control action

**A block.** The device driver (`StreamDriver`; `tutti-cpal` for a sound card, the timer
or manual driver otherwise) calls one `OutputBlock::render` per callback. In code order:

1. `OutputBlock` runs the render inside a panic `Fuse`: a panic latches silence and is
   recorded in the stream's `StreamFaults`, never propagated.
2. It sizes and zero-fills the mix buffer (a buffer past `MAX_FRAMES` is truncated and
   counted), and `process_audio` calls `Engine::process` inside `with_no_denormals`.
3. `Engine::process_stamped` enters the `RtScope` and takes the graph. If the control
   side holds it, or the device width is not declared, the block is silent.
4. Per segment of the block, `Engine` runs, in order:
   1. `settle`: the graph `Executor` installs the commit waiting in its queue and
      sends the replaced plan and units back, and the segment's length and rate are
      read;
   2. the transport walk: it lends the `TempoReader`'s map, applies the timed
      `TransportAudio` commands on their frame and plans the declick gain, cutting the
      segment where a command needs it;
   3. it lends the output folds and the stage gains;
   4. the render: the plan's ops over the arena, alone or with pool helpers, then the
      main output folds to the device width and the stage gain is applied;
   5. the declick fader is applied, the heard tap is written, and the clock advances.
5. After the last segment, the readings are written: load, dropped events and the
   block counts (`Gauge`, `Counter`). The playhead is published once per call as the
   block clock's `Playhead`.

**A control action.** `Session::update` runs `Phase`s in the order of `PHASES`:
`Collect`, `Plugins`, `RenderMode`, `Modulation`, `Commit`, `MidiOut`, `Poll`,
`Reclaim`. Some actions land in a phase and some do not:

- **Set a value.** `Session::set` over a `Target` is the one write route (see "The
  value system" below). A node's `Param<U>` (or a stepped param's `LiveWriter<T>`) is
  stored at once and the node reads it at its next block; no phase is involved. A
  by-address write (`ParamSet::set`) refuses a value the row's unit refuses, a stepped row
  one that is not a whole step. A node's mode and mix are stored at once and
  reach the editor at the next update. The values staged for the update (the tempo
  map, the meter, the loop, a clip's events, a modulation route's polarity and curve)
  are published together in `Phase::Modulation`, which then applies the patch's
  modulation declarations and publishes a `ControlProgram`.
- **Connect a wire.** `Graph::connect` edits the session's graph value. `Phase::Commit`
  compiles it (see "The compile pipeline"), and the `Editor` sends a commit box over a
  ring to the graph `Executor`, which installs it at the next block's `settle` with a
  declick fade. The box returns holding the old plan and units, and `Phase::Collect`
  frees them on the control side. A full queue refuses the commit with
  `CommitError::Backpressure`.
- **Load a plugin.** `Session::load_plugin(id, catalog)` returns a `LoadPlugin` value
  that the app runs: `run(main)` for an in-process plugin, a `Send` future for a served
  one. Its output is a `LoadedPlugin`, which the app puts in a `PluginDecl` and hands
  to `Session::patch`; that inserts the node. The next `Phase::Commit` brings it to the
  audio thread, where plugin-types' `Lifecycle` lends the `Processor` to the node with
  `Hand`. `Phase::Plugins` then watches the plugin: its health, latency, parameter
  edits and state snapshots.

**The value system.** A value is named by a `Target`, a `Copy` reference taken from a
key (`filter.cutoff()`) that carries its value type. `Session::set` takes assignments
built from targets and `Session::get` takes targets; both are batches that land whole
or not at all, under one control-side value lock the audio thread never takes. Where a
value lands, and when, follows its kind, as above. `Values` is the same pair without
a session. The module is `tutti-session`'s `value`.

**The compile pipeline.** A `GraphSpec` (structure only) is validated into a
`ValidGraph`, and `compile` turns it with the nodes' shapes and the `Prepare` into a
`Plan`. `Plan::verify` checks a plan, and `Plan::verify_fades` checks it against the
previous one. `Editor::commit` runs the chain and sends the result to the graph
`Executor`, which installs it. A commit that cannot go returns a `CommitError`, for
example `Invalid`, `Compile`, `MissingUnit`, `Backpressure`, `NotEditable` (a re-prepare in flight, or a poisoned
editor, which `replace`, `set_latency` and `set_tail` refuse for too, each with its own
error), `Unplaced` or `TooManyOutputs`.

**Offline and realtime.** `RenderMode` rides in `Prepare` and is fixed for a node until
the next prepare. The session prepares `Realtime` for a live graph and `Offline` for an
offline render or a bounce, and `Phase::RenderMode` tells each hosted plugin on a
change (`Offline` while an export is in flight). `tutti-export`'s `render` pulls a
graph for a fixed length on the caller's thread, and an `OfflineSession` is stepped by
`Session::render`. An offline render may block and allocate; a realtime one may not.

## 5. Plugins, in process and out of process

Every format (CLAP, VST3, AU, VST2) is a `-ffi` crate holding the `unsafe` and a safe
`-host` crate. A host implements the shared traits in `tutti-plugin-types`: a `Loaded`
plugin's `activate` splits it into a realtime `Processor` and a main-thread
`Controller`. Anything that needs the main thread takes a `MainThreadMarker`; calls from
other threads hop there through `MainWork`.

**Where the split sits.** `tutti-plugin-host`'s `PluginNode` drives any `Loaded`, in
process or `Ipc`, with `PluginHandle` for main-thread calls and `PluginControls`.
`tutti-plugin-ipc` makes a served plugin a `Loaded`: `Ipc`, whose `IpcProcessor` and
`IpcController` run through an `AudioBridge` with one lane thread for audio blocks and
one for control requests. `PluginClient` is `PluginNode` over `Ipc` plus the controls.
`tutti-plugin::Plugin::open` chooses the hosting and returns one value either way;
VST2 always runs in process.

**What is the same.** The node, the handle, the controls, the parameter vocabulary and
the edit paths. Host parameter writes arrive as latest-per-id slots (`edit_slots`);
plugin edits leave as ordered reports; host-callback requests are
`AtomicRequestFlags`. A plugin callback may arrive on any thread, including the audio
thread, and only touches the request flags and the edit slots.

**What differs.** The served `Processor` ships each block's audio through the
shared-memory slab (per-slot seqlock, whose header lives in `tutti-plugin-ipc-ffi`) and
its MIDI and parameter changes through a counted block queue to the audio-lane thread,
which exchanges frames with the child's render thread. In the child, `PluginServer`
serves the control connection on the main thread, where the `Controller` lives, and the
`Processor` reaches the render thread by the same `Handoff` lend and recall. A server
that ends is detected by an exit watch; the node stays at its key, silent.
`tutti-plugin-db`'s `Scanner` and `Catalog` find plugins by running `plugin-probe` per
file under a deadline, so a crashing plugin cannot take the host down.

`Lifecycle` in this document is `tutti-plugin-types`' typestate enum; `tutti-plugin-ipc`
has a private type of the same name for its audio lane.

## 6. MIDI in and out

The wire type is the Universal MIDI Packet (`tutti-ump`); `tutti-midi-protocol`
translates between MIDI 1.0 and 2.0. Pure state machines (`tutti-midi-device`,
`tutti-midi-ci`, `tutti-midi-network`) take an `Instant` and return values.

**In.** `tutti-midi-hardware` (`MidiSession`) talks to the OS through one backend per
platform (the `-ffi` crates; Web MIDI on wasm). A driver thread pushes each message into
the input's event inlet through `InputInlets`/`DeviceInput`, stamped with a frame that
`ClockMap` computes from the engine's published block clock. The audio thread converts
no time: a `MidiInputNode` reads the stamped events. `MidiKeys` wraps an event inlet's
writer with note-on and note-off helpers for an app's own key events.

**Out.** A `MidiOutNode` writes an event output that an `EventTapReader` copies out;
`Phase::MidiOut` drains it to a sink. A sink is a `MidiOut`, a `tutti-midi-runtime`
trait that the `tutti-midi-hardware` backends implement; its `queue_timed` never blocks
and takes whole messages. `SyncOut` produces Beat Clock, MTC and Machine Control.

**Through the graph.** `MidiClipNode`, `HarmonyNode` and `MpeTransformNode` (all
`tutti-midi-runtime`) are ordinary nodes; their clips and settings arrive by
`Publisher`. `tutti-voicing` allocates voices for `PolySynth`, `SoundFontUnit` and plugin
hosts. `tutti-midi-file` reads and writes Standard MIDI Files and Clip Files.

## 7. Files, the web and tests

- **Decode.** `tutti-codec` reads WAV, FLAC, MP3 and Ogg into a `Wave` (memory) or a
  streaming `FileIn` (a `Source`); formats are cargo features. Bytes come from a
  `tutti-platform` `Asset`. `tutti-sf2` reads SoundFont files the same way.
- **Sampler streaming.** `tutti-sampler` plays a clip from memory (a decoded `Wave`) or
  from disk. A `DiskStreamer` is one future on the session's task executor: it decodes
  ahead into a `PosRing` the voice reads with a wait-free claim. Its commands go over a
  bounded channel whose send rings the streamer's `Bell`; loop and ring control go
  through a `Publisher` whose publish rings it too, and a voice rings it from the audio
  thread when its ring runs low. A `VoicePool` node holds a track's voices as a
  published table.
- **Export.** `tutti-export`'s `render` feeds file, buffer and sink outputs through
  `tutti-codec`'s `Encoder`. Files are written as `Staged` temps and renamed at the
  end; a `CancelToken` stops a render.
- **Recording.** A take is a tap on the graph (or a microphone ring) drained by a
  session-executor pump into an encoder.
- **The web.** `tutti-platform` picks a module per target (`clock`, `executor` and
  `thread` each have a native and a wasm form): on wasm the clock is the browser's,
  nothing blocks, a thread start is `Unsupported`, and the page's own queue drives the
  `Executor` through a `PageDriver`. MIDI is the Web MIDI backend of
  `tutti-midi-hardware`. `testing/tutti-web-test` runs a web session with no tutti
  thread under node (`cargo xtask test-wasm`).
- **Tests.** `testing/` is never shipped. `tutti_fixtures` finds repo files and the
  plugin binaries, holds `RtAllocCheck` and `check_range_contract`, and is a
  dev-dependency only: a helper two crates' tests share goes there. The plugin contract
  (`testing/tutti-plugin-contract`) runs the same cases against every format with the one
  test plugin, `testing/tutti-shared-plugin`, and its C++ VST3 twin.

## 8. Concept index

Before adding a type, find its concept here (and run `cargo xtask find <words>`); a
second owner of a listed concept is a duplicate.

### Units and time

| Concept | Owner | Crate |
| --- | --- | --- |
| Unit quantity | `Seconds`, `Beat`, `Bpm` | `tutti-units` |
| Range-checked value | `ranged!`, `MidiChannel` | `tutti-units`, `tutti-ump` |
| Parameter id | `ParamId` | `tutti-units` |
| Lost-event count | `Counter<Losses>` | `tutti-rt` (`Losses`: `tutti-units`) |
| Id type, id minting | `id!`, `Mint` | `tutti-rt` |
| Clock, instant | `Instant`, `monotonic_ns` | `tutti-platform` |
| Frame clock | `FrameClock` | `tutti-music` |
| Loop | `LoopRange` | `tutti-music` |
| Meter | `TimeSignature`, `MeterMap` | `tutti-music` |
| Tempo | `TempoMap` | `tutti-tempo` |
| Automation curve | `Trajectory<U>` | `tutti-curve` |
| Transport on the audio side | `TransportAudio` | `tutti-timeline` |
| Transport and tempo handles | `Transport`, `TempoReader` | `tutti-timeline` |
| Playhead | `Session::playhead()`, `Playhead` | `tutti-session`, `tutti-engine` |

### Channels and audio views

| Concept | Owner | Crate |
| --- | --- | --- |
| Channels | `ChannelLayout`, `ChannelTopology` | `tutti-buffers` |
| Channel index | `ChannelIndex` | `tutti-buffers` |
| Channel set | `ChannelSet` | `tutti-buffers` |
| Channel fold | `Fold` | `tutti-buffers` |
| Audio views | `Mono`, `Interleaved`, `Planes` | `tutti-buffers` |
| Audio edges | `Source`, `Sink` | `tutti-buffers` |
| Float width | `Float`, `Real::from_unit` | `tutti-buffers`, `tutti-units` |
| Decode, encode | `Wave`, `FileIn`, `Encoder` | `tutti-codec` |

### Thread-crossing state

| Concept | Owner | Crate |
| --- | --- | --- |
| Scalar control value | `Param<U>` | `tutti-rt` |
| Stepped control value (switch, mode) | `Stepped`, `LiveWriter` | `tutti-graph` |
| Multi-field value read whole | `AtomicCell` | `tutti-rt` |
| Non-scalar published state | `Publisher`, `Reader`, `Loan` | `tutti-rt` |
| Retired-value sweep | `Reclaim` | `tutti-rt` |
| Latest value, plain data | `SeqWriter`, `SeqReader` | `tutti-rt` |
| Latest value per slot | `seq_slots` | `tutti-rt` |
| Ordered queue | `ring()`, `PushError` | `tutti-rt` |
| Disk-streamed frames | `PosRing` | `tutti-rt` |
| Owned value lent and recalled | `Handoff`, `Rt` | `tutti-rt` |
| One holder at a time | `Claim` | `tutti-rt` |
| Audio-thread-only state | `AudioThreadCell` | `tutti-rt` |
| Block work lent to a pool | `JobGate`, `TaskGraph`, `SplitMut` | `tutti-rt` |
| Fixed-capacity collections | `CappedVec`, `RtVec` | `tutti-rt` |
| Locks, condvar | `Mutex`, `RwLock`, `Condvar` | `tutti-rt` |
| Panic containment | `Fuse`, `PanicTally` | `tutti-rt` |
| Drop on the control side | `ControlDrop`, `RtScope` | `tutti-rt` |
| Request bits, one taker | `AtomicRequestFlags` | `tutti-rt` |
| Dirty bits per cell | `DirtySet` | `tutti-rt` |

`SeqWriter` is one plain-data value overwritten in place; `seq_slots` is the same per
slot; `AtomicCell` is a small value read as one word; `Publisher` is anything larger.
`AtomicRequestFlags` is "something happened" for one taker; `DirtySet` marks cells to
re-read; `ChannelSet` is a set of channels, not a flag.

### Readings and wake-ups

| Concept | Owner | Crate |
| --- | --- | --- |
| Latest reading | `Gauge<U>` | `tutti-rt` |
| Saturating count | `Counter<U>` | `tutti-rt` |
| Count with many writers | `Tally<U>` | `tutti-rt` |
| Meter levels | `LevelWriter`, `LevelReader` | `tutti-rt` |
| Terminal fault of a producer | `FaultLatch` | `tutti-rt` |
| Stream faults | `StreamFaults` | `tutti-engine` |
| Audio-thread log | `Io::log`, `RtLogReaders` | `tutti-graph` |
| Future wake-up | `Bell`, `Listener`, `Bells` | `tutti-rt` |
| Thread wake-up | `parker()` | `tutti-rt` |
| Parked node needs a block | `Wake` | `tutti-graph` |
| Events and faults to the app | `SessionEvent` | `tutti-session` |
| Copy out of the graph | `TapReader`, `EventTapReader` | `tutti-graph` |
| Copy into the graph | `InletRing`, `EventInletWriter` | `tutti-graph` |

### Graph

| Concept | Owner | Crate |
| --- | --- | --- |
| Node | `Node`, `Shape` | `tutti-graph` |
| Graph structure | `GraphSpec` | `tutti-graph` |
| Compiled plan | `Plan`, `compile` | `tutti-graph` |
| Commit failure | `CommitError` | `tutti-graph` |
| Control and audio halves | `Editor`, `Executor` (graph) | `tutti-graph` |
| Render mode | `RenderMode` | `tutti-graph` |
| Per-block render | `Engine`, `OutputBlock` | `tutti-engine` |
| Stream driver | `StreamDriver` | `tutti-engine` (`tutti-cpal`: device) |
| Algorithms | `SvfBank`, `Convolver` | `tutti-dsp` |
| Built-in nodes | `tutti-nodes` adapters | `tutti-nodes` |
| Modulation program | `ControlProgram` | `tutti-modulation` |
| Voice allocation | `VoiceAllocator` | `tutti-voicing` |
| Analysis | meters, `Confidence` | `tutti-measure` |

### Session

| Concept | Owner | Crate |
| --- | --- | --- |
| The app's API | `Session`, `Key` | `tutti-session` |
| Update order | `Phase`, `PHASES` | `tutti-session` |
| App value writes | `Session::set`, `Target`, `Values` | `tutti-session` |
| Clock of a session | `Offline`, `SystemClock` | `tutti-session` |
| Spawn, timer | `Executor::spawn`, `spawn_dedicated`, `Timer` | `tutti-platform` |
| Offline render | `render`, `CancelToken` | `tutti-export` |

### MIDI

| Concept | Owner | Crate |
| --- | --- | --- |
| MIDI packet | `Ump`, `Message` | `tutti-ump` |
| Device table | `DeviceTable` | `tutti-midi-device` |
| Live input | `InputInlets`, `MidiInputNode` | `tutti-midi-runtime` |
| Key events | `MidiKeys` | `tutti-midi-runtime` |
| Time stamp to frame | `ClockMap` | `tutti-midi-runtime` |
| MIDI out sink | `MidiOut` (trait) | `tutti-midi-runtime` |
| MIDI out backends | `MidiSession` | `tutti-midi-hardware` |
| Sync out | `SyncOut` | `tutti-midi-runtime` |

### Plugins

| Concept | Owner | Crate |
| --- | --- | --- |
| Plugin traits | `Loaded`, `Processor`, `Controller` | `tutti-plugin-types` |
| Lifecycle, lend | `Lifecycle`, `Hand` | `tutti-plugin-types` |
| Main-thread proof | `MainThreadMarker` | `tutti-platform` |
| Main-thread work | `MainWork` | `tutti-plugin-types` |
| Node over any `Loaded` | `PluginNode`, `PluginHandle` | `tutti-plugin-host` |
| Served plugin transport | `Ipc`, `AudioBridge` | `tutti-plugin-ipc` |
| Slab header, process edge | `SlabHeader` | `tutti-plugin-ipc-ffi` |
| Served or in-process value | `Plugin`, `PluginClient` | `tutti-plugin` |
| Plugin load | `LoadPlugin`, `LoadedPlugin` | `tutti-session` |
| Plugin child | `PluginServer` | `tutti-plugin-server` |
| Plugin table and scan | `Catalog`, `Scanner` | `tutti-plugin-db` |

### Files

| Concept | Owner | Crate |
| --- | --- | --- |
| Byte source, staged write | `Asset`, `Staged` | `tutti-platform` |
| Clip player | `DiskStreamer`, `VoicePool` | `tutti-sampler` |

### Testing

| Concept | Owner | Crate |
| --- | --- | --- |
| Test fixtures | `tutti_fixtures` | `testing/tutti-fixtures` |
| Allocation check | `RtAllocCheck` | `testing/tutti-fixtures` |
| Range contract | `check_range_contract` | `testing/tutti-fixtures` |
| Plugin contract | the contract's cases | `testing/tutti-plugin-contract` |
| Test plugin | the shared plugin | `testing/tutti-shared-plugin` |
| Web session | the web suite | `testing/tutti-web-test` |

### Concepts with more than one owner (being merged)

Reuse one of these; do not add another.

| Concept | Types | Crates |
| --- | --- | --- |
| Deadline | `Deadline` | `tutti-midi-ci`, `tutti-plugin-types` |
| Deadline | `Deadline` (thread), `StopDeadline` | `tutti-platform` (private) |
| Deadline | `Deadline` (awaiting) | `tutti-session` (private) |
| Backoff | `Backoff` | `tutti-rt` (private), `tutti-session` |
| Backoff | `Backoff` | `tutti-coremidi-ffi` (private) |
| Opaque `Debug` | `opaque_debug!` | `tutti-plugin-host`, `tutti-session` |
| Opaque `Debug` | `opaque_debug!` | `tutti-vst3-ffi` |
