# Engineering notes

The reasoning and history behind the rules in [`CLAUDE.md`](../CLAUDE.md).
`CLAUDE.md` keeps the rules short, and this file keeps *why*. Every section
except the command reference was moved here verbatim on 2026-09-24, so where a
section says "this file", it means `CLAUDE.md`. These are dated records: when
the code changes, fix the rule in `CLAUDE.md` and add a note here rather than
rewriting history.

## Origin

Guidance for Claude Code (claude.ai/code) working in the tutti audio engine.

This repo was extracted from the dawai app repo, where the engine lived at
`crates/tutti/` and the Bevy adapter beside it at `crates/bevy-tutti/`. Every
command below used to need a `--manifest-path` to cross that boundary; none do
now. If you find a comment or a doc that still says otherwise, **the comment is
the bug** — see "Extraction residue" at the bottom.

## The Bevy-free floor

The engine must stay usable without Bevy. `bevy` is an optional, **off-by-default**
feature on every engine crate that has one (`default = []`), and `tutti-units` has
no such feature at all. `bevy-tutti` is the only Bevy-mandatory member.

So `--no-default-features` does **not** test this — it drops the codec and midi
features instead. Name the feature:

```bash
cargo check -p tutti-timeline -p tutti-engine
```

## The import-path gate

```bash
cargo xtask check-paths
```

Engine types are imported from a crate's root, never through its
modules. Neither rustc nor clippy has a lint for a redundant path, and doc
comments in ` ```text ` / ` ```ignore ` blocks are never compiled — so this grep
is the only enforcement there is. It searches `*.md` as well as `*.rs` for that
reason.

## The submodule-pin gate

```bash
cargo xtask check-submodule-pins
```

The three VST3 SDK submodules are documented as pinned at `v3.8.0_build_66` in
`.gitmodules`, in this file, and in `tutti-vst3-host/build.rs`. Prose cannot
notice a bump moving the tree out from under it, and a silently changed SDK
surfaces as an unexplained C++ compile error in `audio-probe` rather than as a
version complaint — so this compares those statements against the commits the
superproject actually records. Runs in the `canonical paths` CI job.

**It asserts SHAs, not `git describe`.** The 3.8.0 tag was never fetched into
this clone (a submodule fetch brings the recorded commit, not nearby tags), so
`git describe` falls back to the nearest ancestor and reports
`v3.7.3_build_20-NN-g…`. The content is 3.8.0 — the MIT `LICENSE.txt` is
Copyright (c) 2025, and `docs/reference/vst3-3.8.0-interface-surface.md`
agrees. A describe-based gate would fail on a correct tree, and a gate that
cries wolf gets deleted.

## Submodules

**`git clone` without `--recursive` leaves the VST3 SDK empty.** It is three
Steinberg repos pinned at `v3.8.0_build_66` under
`vendor/vst3-sdk/`. `tutti-vst3-host` compiles its own reference
plugin, `audio-probe`, against them — which is what lets the VST3 suites run on a
bare checkout instead of needing `VST3_SDK_DIR` to point at an external SDK. The
build script asserts with `git submodule update --init --recursive` when they are
missing, and CI passes `submodules: recursive`.

## Linux system deps

`tutti-cpal` needs ALSA headers. Without them every build that reaches
`alsa-sys` dies in its build script, which reads as a cargo failure but is not
one:

```bash
sudo apt-get install -y libasound2-dev pkg-config   # Debian/Ubuntu
sudo dnf install -y alsa-lib-devel pkgconf-pkg-config  # Fedora
```


## Workspace Structure

One workspace, rooted at the repo root. Three roots, all flat: a member is
directly `crates/<package-name>` or `testing/<dir>`, and `cargo xtask check-layout`
refuses anything nested.

```
crates/             everything shipped, directory name = package name
  tutti             # THE BEVY-FREE UMBRELLA. Re-exports only.
  bevy-tutti        # THE BEVY UMBRELLA. Adapter + engine re-exports; the only
                    #   Bevy-mandatory member.
  tutti-session     # Bevy-free API layer: the cross-crate composition both
                    #   umbrellas use (design 015). Not an umbrella itself.
  tutti-units       # The unit newtypes (`Hz`, `Seconds`, `Beat`, ...), `Samples`,
                    #   `Latency`, `Tail`. `no_std`, no alloc, no atomics; no
                    #   workspace dependency; forbids `unsafe`.
  tutti-music       # Notes, meter, loop ranges, the frame clock, `Adsr`. `no_std`
                    #   + alloc; names only tutti-units; forbids `unsafe`.
  tutti-rt          # Real-time-safe shared-memory primitives: the lock-free and
                    #   `unsafe` runtime structure, every loom model, `Publisher`;
                    #   `Param<U>` and the ids.
  tutti-graph       # The graph: `Node` contract, Topology->Plan compiler (PDC),
                    #   executor. Design doc 013.
  tutti-timeline   # Transport: tempo, loop, motion state machine, timed commands
  tutti-engine      # Engine: the per-block graph render over a transport
  tutti-cpal        # Device layer: CPAL stream, RT callback, driver lifecycle
  tutti-codec       # File codecs: the encoders and EncoderSink, the decoder (Wave, FileIn).
  tutti-modulation         # Pure modulation: the route compiler, curves. Audio-free.
  tutti-export      # Offline rendering and export
  tutti-dsp         # Pure algorithms over slices. Names only tutti-units, tutti-buffers and tutti-rt.
  tutti-nodes       # DSP nodes (LFO, dynamics, convolution, automation, VBAP and HRTF panners).
  tutti-sampler     # Sample playback (streaming, audition)
  tutti-polysynth   # Polyphonic subtractive/wavetable synth
  tutti-soundfont   # SoundFont (.sf2) playback: the voice render (derived from rustysynth) under tutti-voicing
  tutti-sf2         # A SoundFont 2 file as data (no synth).
  tutti-midi-runtime / -hardware / -file, tutti-alsa-ffi, tutti-coremidi-ffi, tutti-winmm-ffi,
  tutti-winmidi2-ffi
  tutti-plugin / -types / -server / -ipc / -host / -db / -probe
  tutti-{vst2,vst3,clap,au}-host, tutti-clap-ffi, tutti-vst3-ffi
  tutti-vst2-ffi    # Host half of our fork of the vst crate (all VST2 unsafe)
testing/            never shipped
  tutti-clap-test-plugin, tutti-vst2-test-plugin, tutti-fixtures
  tutti-shared-plugin    # test plugin: core + a shell per format
  tutti-plugin-contract  # the same cases against every format's host
vendor/             third-party code we never edit
  vst3-sdk          # The three Steinberg submodules
```

## Unit Types (MANDATORY)

`tutti_units` defines the engine's measurement vocabulary. **Use
the unit newtype, never the bare float**, for any quantity one covers — in struct
fields, function signatures, `Param<U>`, and return types alike.

The roster: `Hz` · `Seconds` · `Db` · `Amplitude` · `Mix` · `Feedback` · `Bipolar` ·
`Drive` · `Spread` · `StereoWidth` · `Bpm` · `Beat` / `BeatDuration` ·
`Semitones` / `Cents` · `Azimuth` / `Elevation` / `ArcDegrees` · `Phase` /
`PhaseIncrement` / `Radians` · `SamplePosition` / `Samples` / `Resyncs` · `SrcRatio` /
`PlaybackRate` / `StretchFactor` · `CompressionRatio` / `Q` / `Resonance` ·
`Confidence` / `Correlation` / `Pan` · `SampleRate`.

`Bpm` is range-checked, not a bare wrapper: `Bpm::new` refuses NaN, the
infinities, zero and negative numbers (no 20 to 999 policy; that is a UI limit),
`Bpm::of` is for literals, and there is no `From<f64>` or `Unit` impl.

The last three are **measurements** — values the engine reports back — as opposed
to the controls above them. That is why `Correlation` and `Pan` are not `Bipolar`
and `Confidence` is not `Mix` despite the coinciding ranges: swapping a reading
for a control is silent, and the compiler should refuse it. Same split `Q` and
`Resonance` make.

**Operators are opt-in per type, and every omission is deliberate.** `Db * 2.0`
squares the amplitude; `Beat + Beat` has no origin; `Azimuth` has no ordering
because a circle has no ends. Before adding an operator, read the omission ledgers
in `value/units/`'s tests (one per family) — if the operator is listed there,
the answer is a named method, not an `impl`.

**An omission must ship with its replacement.** This rule was paid for: `Degrees`
omitted `Ord` and `Add`, named `shortest_arc_to`/`wrap_signed` as the
substitutes, and never wrote them — so call sites escaped to raw `f32` and
shipped two angular bugs. If you remove an operator, write the method that
replaces it in the same change.

**Convert with the named converters**, never by hand: `Db::to_amplitude`,
`Seconds::to_samples` (and `_floor` / `_ceil` — the rounding is in the name
because allocation, measurement and counting want different answers),
`Cents::to_semitones`. Hand-rolling `x.get() / 100.0` on a scalable unit compiles
and returns the *wrong unit's* value.

**Where the types stop** (do not migrate these): C ABI / IPC / WIT boundaries,
and any site whose precision the unit cannot carry. `Seconds` is f64, so SMPTE
timecode and hour-long render durations are `Seconds` too; a kernel that runs
in f32 narrows once at its edge (`Seconds::to_f32`, `narrowed`). When you stop,
say why in a comment.

If no existing type fits a quantity, add one rather than falling back to a float
— but only if it has a distinct range *or* a distinct algebra. Two names for the
same behaviour is not a type.

## Publishing to the Audio Thread (MANDATORY)

Non-scalar state handed from a control thread to the audio thread — a routing
table, a `MeterMap`, a coefficient set — goes through
`tutti_rt::{Publisher, Reader, Loan}`, re-exported from the `arc-lend` crate
(github.com/tutti-audio/arc-lend, <https://docs.rs/arc-lend>). Scalars
keep using `Param<U>`.

**The invariant: the audio thread never holds an owning handle to published
state.** A reading thread lends through a `Reader`, registered on the cell
(`Publisher::reader`) on the control side and kept by the
node or structure that reads. `Reader::lend` returns a `Loan`: a borrow,
`!Send`, lifetime-tied to the reader, with no way to get an owning `Arc` back
out. `publish()` is control-thread only: it frees every retired value no
reader still holds, *there*, and leaves one a reader is holding on a
retirement list for a later publish, a collector's tick or the cell's drop to
free — still on the control side. The `Loan`'s drop only clears its reader's
slot; there is no path from it to a destructor.

This exists because an owning read (`ArcSwap::load_full`) on the audio thread can
leave the callback holding the last reference to a retired value and free its
`Vec`s inside the block. It is not a hypothetical — `ClickSettings::meter` did
it, and the `assert_no_alloc` test meant to catch it was single-threaded and
published outside the gate, so it passed either way. **Don't try to pin this
property with a no-alloc test**; the hazard is a race, and sampling schedules
cannot exhaust one. That is why the guarantee lives in the return type.

Rules:
- **Register on the control side; lend on the reading thread.** Registering
  takes the publisher's lock and may allocate a block of slots, so it happens
  where the node (or the streamer's cycle, or the MIDI drain) is built, and
  the reader is stored beside what it reads. A fork builds its node over a
  new cell and registers there. A `Reader` is not `Clone`: a node that clones
  pairs its reader with the cell's `Publisher` and registers a new reader in a
  hand `Clone`, so a cloned node has its own reader, never a shared slot.
- **Lend once per block, never per sample.** A lend is a `Release` store, a
  `SeqCst` fence, an `Acquire` load and a `Relaxed` store, all on the
  reader's own cache line but the load. Measured at 20-30 ns p50 per block
  from one to 31 readers on a Ryzen 9 9950X, on a 20 ns timer floor
  (arc-swap 30 ns; 20 ns through a `Cache`, which skips the fence while
  the value is unchanged) — `BENCHMARKS.md` in the arc-lend repository.
- **Never park a `Loan`** in a struct field or hold one across blocks. A
  parked loan pins one value per reader, the one it holds. A reader
  preempted mid-lend pins what is retired meanwhile, until the next scan
  after it resumes; that is not bounded by the reader count (the bench
  measured 3 values at peak on dedicated hardware, and 2902 on a shared
  VM, where readers are descheduled more often). Poll `retired_len()` to see it. There is
  no debug-build count check: a node cannot park a `Loan` across blocks,
  since that needs a self-referential borrow of its own `Reader`, and a
  `mem::forget` pins one value per reader (`arc-lend`'s
  `parked_loans_pin_one_value_per_reader`).
- **One reader per nesting level.** A `Reader` lends one `Loan` at a time
  (`lend` takes `&mut self`); a second live loan of one cell on one thread
  needs a second reader.
- **The design's cost is memory, not waiting.** A publish never waits on a
  reader. A value a block holds when a publish replaces it stays retired
  until a scan after the block ends, and a reader preempted between claiming
  its slot and announcing what it loaded pins what is retired while it is
  preempted, freed by the first scan after it announces. `retired_len()`
  reports what is waiting and `reclaim()` frees what it can without
  publishing. Only a publish or a reclaim scans, so a cell published once
  and then left alone (a clip edited once, a meter changed once) kept the
  value a block held across that publish for as long as the cell lived,
  when the only `reclaim` caller was the hardware MIDI port set's owner.
  Every cell is now adopted by its owner's `Collector` where it is built, and
  the owner's control-side tick calls `Collector::tick`, which frees what each
  retired once no block holds it. The session's graph adopts each node's cells
  and published entries as the node goes in through `add` or `replace`
  (`NodeParts::cells` and `NodeParts::published`; `NodeParts::reclaimer` is
  the upkeep beyond freeing, a pool's sends), the engine's output folds as the
  engine is built, the transport's tempo map and project meter, the MIDI
  cells and each hosted plugin's meter; the editor's collector holds its
  range, mode and gain cells; the streamer's holds its rings' controls; a
  plugin instance's holds its controller map. The adopted cell stays in the
  collector after its node leaves, freed on the tick after the last handle
  goes, so a reader that drops last frees nothing on its own thread.
  Derived at each owner rather than registered in a global list: an owner
  with a tick already knows its cells. A tick returns at once when nothing is
  retired, so it costs a lock and a length check per cell.
- **Never `publish` from the audio thread** — it takes the publisher's lock
  *and* frees inside it.
- Nullable hot-swap slots go through `Publisher` as well, as
  `Publisher<Option<Arc<_>>>`. The plugin nodes' meter was one, holding the
  installed meter cell's `Arc`; it was `ArcSwapOption` until a host that
  installed a meter it did not keep, then replaced it mid-block, was shown to
  free the whole cell on the audio thread (the guard-debt hazard below).
  Each plugin node now reads a `TimeSignatureSlot` cell of its own, holding the
  project's `MeterMap` or nothing, and `ProjectMeter::set_meter` publishes
  into every follower. Cells no audio thread reads stay plain: device
  enumeration in `tutti-midi-hardware`, and the per-channel compensation
  table (`PrerollTable`, a lock), which the session writes and only a host
  reads. The hardware MIDI per-block port set,
  which the audio thread does read, goes through a `Publisher`.

**The guarantee is structural.** The cell (then `RtPublish`) used to wrap `ArcSwap`, which made
RT deallocation very unlikely and bounded but not *impossible*: a guard whose
debt a writer settled concurrently degraded into an owning reference, and its
drop could be the last one. It is now an `AtomicPtr`, one slot per registered
reader in a growable, append-only slot list, and a retirement list the audio
thread never touches. A reader stores a generation-tagged claim in its slot,
fences, loads, and announces what it loaded; a publisher swaps, fences, scans
the slots once, and frees only what no slot announces and no outstanding claim
could still load. The soundness argument, in C++20 terms, is in `arc-lend`'s
`docs::design`
(<https://docs.rs/arc-lend/latest/arc_lend/docs/design/index.html>), §5. The `SeqCst` fence
pair is the whole argument, and both halves are load-bearing: the loom model
(arc-lend's `tests/loom.rs`, run against the shipped code by arc-lend's own
CI) fails with either removed, and so does miri on the concurrent stress test. A plain x86 run does not, which is why neither check
can be replaced by more iterations.

### `with_no_denormals`, and why not `no_denormals`

Setting FTZ/DAZ (x86 MXCSR) or FZ (aarch64 FPCR) and running Rust under it
is undefined behavior by the letter: LLVM assumes "subnormals are assumed to
be preserved" (LangRef, *Floating-Point Environment*), and `_mm_setcsr`'s
docs call changing the DAZ, rounding or mask bits "immediate Undefined
Behavior". Every audio host does it anyway, and the cost is confined to
float values; the function's `# Soundness` docs give the quotes and the audit
of what runs inside it. It takes a closure, not a guard: a guard that safe code
could `mem::forget` or drop out of order left the mode set on the thread for
good. The closure removes that leak; it does not remove the LLVM deviation.

We kept our own function rather than adopt `no_denormals` 0.3.0:

- Its only API is `pub unsafe fn no_denormals(f)`. Three of the five
  callers are in `tutti-graph`, which is `#![forbid(unsafe_code)]`, so
  adopting it needs a safe wrapper in `tutti-rt`: the module it was
  meant to delete.
- On aarch64 with `fp16` it also sets FZ16, which ours does not.
- On any architecture but x86, x86_64 and aarch64 it is a
  `compile_error!`; ours just calls the closure.

There is no crate of its own either. A crate offered for this alone, with a
safe constructor, would publish a guarantee Rust does not give; the honest API
for that crate is an `unsafe fn`, which is `no_denormals`. Ours is safe because
the engine owns every caller and the audit above, and it stays a module in
`tutti-rt`. That crate holds the engine's runtime primitives, not this function
alone, and is `publish = false`: it is reachable only by workspace
crates and consumers that take the repository as a git dependency. Publishing
`tutti-rt` would raise the question again.

## Two buffer vocabularies — edges vs graph nodes

The engine has **two** buffer interfaces, and which to use is decided by *what
the buffer is for*, not by whether the width is known at compile time. Nothing in
the engine fixes a channel count in a type any more.

- **`Source` / `Sink`** (`tutti-buffers`, which replaced `AudioIn` / `AudioOut`
  at doc 025 stage 3) — engine **edges**: mic in (`MicIn`), file out (`EncoderSink`),
  a `TapReader`, `FileIn`. Both take a checked **interleaved view** of their
  `Sample` format and report their width as a runtime `ChannelLayout` from `layout()`. **Every count on this
  boundary is denominated in FRAMES** — `Source::pull` answers
  `Pull::Frames(Samples)` (the frame count), `write` receives
  a view whose `len()` is its frame count. That rule is the whole risk surface: a consumer
  compares a returned count against a loop range or a file position, both in
  frames, so leaking samples makes a 6-channel looped clip wrap at a sixth of its
  length and present as "the loop points are wrong".
- **`tutti_graph::Node::process`** — anything that is a node in the graph:
  planar `f32` through `Io`, any block length up to `Prepare::max_block`.

**The const-generic width was a mistake, and its removal is settled — do not
reintroduce it.** `AudioIn<S, const CH: usize>` put the frame width in the type.
A const parameter can only carry a width that is a property of the *code* (a
stereo device, a stereo ring); it cannot carry one that is a property of the
*data*. The sampler hit that wall first: `WaveIn`/`RegionOut` **dropped** their
`AudioIn`/`AudioOut` impls in `50c02cd6` precisely because "those traits fix frame
width as a const parameter, which cannot carry a runtime width", and hand-rolled
the identical slice-plus-stride shape instead. That was evidence *against* the
const, not for it. `tutti-sampler`'s `RegionOut::push_interleaved` /
`RegionReader::read_into` (the FIFO reader #48 replaced) was the proven
convention the traits now generalize —
flat slice in, runtime `channels` field, frames out.

**`RegionOut` has no `AudioOut` impl, and nothing needs one.** It re-adopted
the trait once the width went runtime, but no caller used the ring through it:
the refill needs the landed frame count to advance `file_position`, which `write`
(returning `()`) cannot give, so it calls `push_interleaved`, and the impl was
deleted. `write_interleaved_reversed` / `set_decoder` / `file_position` never had
a trait counterpart: reverse refill is streamer policy, not something every sink
can do. Forcing those through `AudioOut` would produce trait methods whose
meaning depends on which tier you are in, which is the failure that got
`ClipReader` deleted. The sampler is still not an example of a subsystem the
traits cannot reach; it just does not need this one.

**`WaveIn` stays inherent, and the width is no longer the reason.** Its reason
is that it has no verdict to give: `fill_interleaved` always fills the whole
buffer and returns `out.len() / ch` unconditionally, so it never ends and never
waits on a producer. A source that never returns a short count is not answering
the question `Source::pull` exists to ask. The type's docs, in
`streamer/io/wave_io.rs`, say it in a paragraph.

**A sampler *voice* is a graph node and not an edge — the split above decides it,
not the width.** `MemorySource` implements `tutti_graph::Node` (no
inputs, `channels` outputs) and will not grow a `Source` impl. Three
reasons, none about channel count: `pull` has no clock to seat on, and
the placed path needs one because a transport advances once per *block* — it
seats where the playhead is and steps from there until the clock moves
(`MemorySource::seated_position`; re-read the playhead per frame instead and a
placed clip emits DC across the block); `pull` has
no honest verdict, since a placed voice outside its window fills zeros and then
sounds again when the playhead re-enters; and `Source` deliberately carries no
rate/length/seek vocabulary, so `window_position`, `read_rate` / `window_rate`,
loop wrap and `rebind_offline` would all stay outside the trait anyway. It also
renders into the graph's **planar** `Io`, so an interleaved impl would be
de-interleaved right back. The sampler's genuine edge is the streamer ring, and
that is the thing wearing the trait.

Going runtime cost one compile-time guarantee: "a stereo source cannot feed a
6-channel sink" was a type error, because the two `CH`s had to unify. Per the
units rule that **an omission must ship with its replacement in the same
change**, it was replaced by two runtime checks, both landed together: the
pump step of `tutti_session::PumpLoop` carries a `debug_assert_eq!` on the two
layouts, and `tutti_session::PumpLoop::new`
— the one place both endpoints are in scope before a frame moves — returns an
error. Neither is optional bookkeeping; deleting either re-opens the hole.

`Source::pull` answers a `Pull` (`Frames`, `Starved`, `Ended`, `Failed`), which
is **orthogonal to width**. It exists because the trait unifies live and finite
sources, and an empty read means "not yet" for one and "never again" for the
other. (It replaced `const ON_EMPTY: OnEmpty` and `is_failed`: the verdict comes
back from the call, so there is no per-type constant and no second poll.) The
verdict is the *price* of the unification, not a free win — a new impl must say
which it is, and getting it wrong ends a recording milliseconds in with no error
anywhere; `Pull` is `#[must_use]` so a caller cannot ignore it, and a live
source reads its fault flag before its ring (`tutti_rt::FaultLatch`) so a
`Failed` never hides frames.

**Adding a trait, when the type system is the point.** The units rule ("distinct
range *or* distinct algebra; two names for the same behaviour is not a type") has
a trait analogue worth applying: a trait earns its name if you can state its
boundary in one sentence without "and". The plugin hosting split (`Loaded` / `Processor` /
`Controller` / `Control`, and `MainThreadCalls` / `Health` beside them) passes — each
answers a *different* "why is this not just a graph node?", which is why they
are separate doc comments and not one. The failure mode to watch is reaching for a **compile-time** guarantee where
the quantity is genuinely runtime, which is exactly how `AudioIn` ended up with a
vocabulary it could not cover.

## Wiring is declared, not called

`spawn_audio_node` adds an *unwired* node. `PortSources` on a sink names what
feeds each of its input ports; the `MasterSources` resource names what feeds each
main output channel. The rebuild resolves entities → `AudioNode` each frame (a
stored handle goes stale on a rebind), builds a `Topology` value from the
declarations, and writes the declared ports that differ into the editor's spec;
the frame's commit compiles it (doc 013).

Keying on the *sink port* once made fan-in unrepresentable. It no longer does
(doc 013, "Audio fan-in sums"): a `Topology` holds a set of sources per input
port and per output channel, and the graph sums them. The parked adapter's
declaration still names one source per port, and a list per port is the
un-parking migration's job. The old `AudioFeedsTo` edge component is deleted; it
kept a tracked map to know what to disconnect.

`bevy_tutti::graph` owns the `GraphReconcileSystems` set hierarchy —
`Spawn → Params → Despawn → Compensate → Commit` — one file per duty (`schedule`,
`spawn`, `despawn`, `commit`, `wire`, `param`, plus `io`, `metering`, `tap`,
`transport`, `plugin`, `resources`). `AudioGraphRes` is the graph handle, a
`tutti_session::Session` behind it (`graph()` is the session's `Graph`, to
edit, and `graph_ref()` a guard over it, to read; there is no way to the
`Editor` inside and no `Deref` to the session, so the mutate/commit boundary
stays visible), and `AudioConfig` the sample-rate / channel config. Every edit
through it sets the session graph's edit flag (`Graph::has_uncommitted_edits`), which is
what coalesces a frame's edits into one commit (design 015). Node removal is an `On<Remove, AudioNode>` observer, not a
despawn system.

Params are `AudioParam<U, const P: u16>` — one generic component per scalar,
registered with `App::add_audio_param::<U, P>()` and written in the `Params`
phase through the node's `ParamSet` (`NodeParts::params`); a node without the
param takes nothing. `P` is a packed `UnitAddr` (index in the high byte, the
`UnitParam` discriminant in the low), so a node's only param of a kind is the
plain `{ UnitParam::X as u16 }` and a node with several names the others with
`{ UnitAddr::new(UnitParam::X, i).to_u16() }` (doc 013, "Param addresses").
`AudioNode`, the component wrapping a `NodeKey`, is `bevy-tutti`'s; the engine
and `tutti-session` key a node by `NodeKey`, and `tutti-timeline` and
`tutti-engine` have no `bevy` feature.

The session runs a frame as the phases of `tutti_session::PHASES`, and
`bevy-tutti` schedules each in a `SessionPhaseSystems(Phase)` set chained
from that array: `Collect` before `Spawn`, `Commit` inside `Commit`, the rest
between or after. The order is therefore declared once, in the session, and
the adapter's schedule test reads it from there rather than restating it.

**A headless host declares too, without the ECS layer** (design 015 §4.5).
The declaration is the session graph's spec: `Graph::set_source` writes one
port of its `Topology` value, a port never written keeps its value, and
`Session::update()` compiles it iff the graph was edited, so a frame's edits
coalesce into one commit. The ECS layer exists so a *component* can be
re-bound to a new node and re-derive its wires (`Changed<AudioNode>`). A
headless host's handle is the `NodeKey` itself, stable across crossfades,
so it needs none of that. Event feeds are keyed by the sink's `NodeKey`;
`Graph::move_feeds` carries them to a replacement, which is what Bevy's
re-bind calls. There is no whole-`Topology` replace, since it would fight
Bevy's partial declarations when both hosts share one session, and no direct
`Editor` access: `Graph` stays opaque, and `AudioGraphRes` hands out the `Graph`, never the `Session`.

## Testing Policy

- **NEVER simplify, skip, or modify tests to make them pass** — fix the
  underlying bug.
- **Always report failing tests and their root causes** — don't silently remove
  tests.
- **Fix bugs, don't work around them** — tests reveal broken functionality; fix
  the functionality.
- **A test must be able to fail.** Break the thing the test covers once, locally,
  and watch it fail. A test that cannot fail is worse than no test: it claims
  coverage it does not have. When a property genuinely cannot be covered here,
  say so in a comment rather than writing an assertion that always passes.

### Why mutations are no longer recorded in the source (2026-11-11)

Until 2026-11 every new test carried a `Mutation (run): ...` comment, and some
crates grew seams (`tutti-dsp`'s `Flaw`, counters, panic hooks) that existed only
to make a mutation visible. The test audit of 2026-11-11 counted 4,898 such
records (16,081 lines, over half of all tests) and about 35 digests pinning a
render from before a migration. The records went stale as code moved (one named a
function since deleted) and never ran again after the PR that wrote them; the
migration pins held new code to old output, which the spec, not history, should
decide. The owner called both baggage. The rule keeps the useful half: a test
must be able to fail, checked once and said in the PR. A test's history lives in
its PR; its name and doc state the property it guards.

### What guards `plugin-server`'s realtime raise

`real_plugin_pressure` once named its 90% audio floor as the only guard on
`raise_to_realtime`. The floor could not stay there: under bursty load it
failed on correct code, and any floor loose enough to hold under load passes
an unraised server too. It is 70% now, a check on the bridge, and
`plugin_server_audio_thread_is_raised_where_the_os_allows` reads the server's
audio thread (policy, realtime priority, nice) from `/proc` instead, against
a scratch thread that made the same call. That is Linux-only, and it bites
only where the OS grants the raise: GitHub's runners are unprivileged
(`RLIMIT_NICE` 0, no `CAP_SYS_NICE`), so in CI it checks only that the server
stayed where an unraised thread does. Run it as root, or with `CAP_SYS_NICE`,
to cover the call.

### What `cargo xtask rtsan` sees and misses

`RtAllocCheck` sees Rust allocations and `tutti_rt::Mutex` sees our locks; neither
sees a C `malloc`, a pthread lock or file I/O inside a plugin or a dependency.
`cargo xtask rtsan` builds with `RTSAN_ENABLE` and the `tutti-rt/rtsan` feature, so
every `RtScope` also holds LLVM's RealtimeSanitizer region (the `rtsan-standalone`
crate: libc interceptors, no compiler flag, no nightly). It catches those calls,
and a std or `parking_lot` lock only when contended. It misses an uncontended lock
and `thread::sleep`. It is told to ignore two syscalls, both through `scope::sanctioned`: `Unparker`'s wake (a wake never waits, and the doorbells and the worker pool wake from the audio thread by design) and a block wait's yield after its budget without progress (it gives the core to the helper the block waits on). It is a local recipe, never a CI job: the runtime is a
prebuilt download (curl, network on the first build), Linux and macOS only, and
without `RTSAN_ENABLE` the crate's functions are empty and download nothing.

## Check the constraint before designing around it

Before writing anything that *works around* an obstacle, **name the obstacle in
one sentence and then verify it**. Read the `Cargo.toml`, grep for the type, run
the probe — it takes under a minute and has been wrong more often than right.

Two specific traps, both paid for:

- **An existing dependency edge is not evidence it points the right way.**
- **An indirection whose only job is to avoid a change is the finding, not the
  design.** A cache to dodge a signature change, a resolver to dodge a
  dependency, a wrapper crate to dodge an import — make the change instead.

When the constraint *is* real: derive at the point of use rather than mirror and
reconcile. A second owner of a value something else already owns needs
invalidation, and the invalidation always has a case it cannot see.

## Consumers, and the one pin that must stay in step

The engine is consumed as a pinned git dependency — `dawai` is the first such
consumer. One thing must not drift between this repo and a consumer that also
names it directly: **the bevy 0.19 line**, for anything that touches
`bevy-tutti`. It is declared in this repo's `[workspace.dependencies]`.

There used to be a second pin, `audio-automation`'s rev (two revs were two
disjoint copies of `Curve`, and the error surfaced at the *consumer's* seam as
`expected Curve, found Curve`, nowhere near here). The crate is gone from this
repo: the curve laws and the automation point list are
`tutti-curve`'s, a type of the engine's own, so a consumer converts at its own
seam and shares no type.

`Cargo.lock` is committed and every CI and `cargo xtask` cargo command passes
`--locked`, so a drifted lock fails loudly instead of resolving newer
dependencies (an unpinned resolve once brought in a deprecation,
`SystemCondition::and`, that broke a PR's clippy). That protects this repo
only. **A git-dependency consumer ignores our lock** and resolves with its
own, so the pin above still has to be kept in step by hand.
`rust-toolchain.toml` pins the stable every gate runs on, for the same
reason: a new stable's lints otherwise land on whichever PR runs first.
Nightly jobs (miri) name `+nightly`, which overrides the file.

## Platform status, and what it cost to get there

**Windows is the platform to know about.** CI lints every crate for Windows
(`clippy (windows)`, natively) and runs the tests of the two MIDI crates and of
the plugin IPC transport there (`tutti-plugin-ipc-ffi`, and the `transport::`
tests of `tutti-plugin-ipc`); the plugin contract runs in its own job, which is
not a required check. No other suite runs on Windows: the client, the server and
the hostile-peer suites run on Linux, and the macOS tests run after a merge.
Windows had *never been compiled* before the extraction — the app repo's CI ran
from a root that excluded this workspace — so its first run reported 69 failures
that were accumulated reality, not regression. Getting to zero turned up six
causes, and **not one of them announced itself**; each returned a plausible
wrong answer rather than an error, which is why they survived so long. They are worth
knowing because the same shapes recur:

- **`interprocess` refuses a receive timeout on a named pipe** —
  `no_timeouts()`, unconditionally, in its source. Tolerating that left every
  control read blocking inside the syscall while the deadline was only checked
  *between* syscalls, so a budget of any size was unenforceable. The fix is
  `PeekNamedPipe`: ask how many bytes are buffered, and only read when the
  answer is "some". See `tutti-plugin-ipc`'s `transport::control`.
- **The plugin server's connection has no name on unix.** The host makes a socket
  pair and spawns the server with one end as its standard input
  (`Command::stdin(Stdio::from(OwnedFd))`, safe std, no `pre_exec`), so nothing is
  in `argv` or the environment and there is no path to bind, unlink or race. The
  server's first act is `adopt_host_socket`: it duplicates descriptor 0 close-on-exec,
  refuses (by name) a descriptor that is not a stream socket, and puts `/dev/null` on 0, so
  a plugin that reads its standard input reads end of file and no helper a plugin
  starts inherits the connection. A server run by hand fails with that error rather
  than waiting on the terminal. std sets close-on-exec after `socketpair` on macOS,
  not with it, so a static mutex is held across making the pair and spawning; a
  spawn by another part of the process is outside it, the window the slab's
  descriptors have. The audio lane is a second socket pair whose server end rides
  the first connection as a descriptor. Windows has no end to hand a child, so
  it keeps a pipe the host names in `argv`, behind the one `sys` seam.
- **The audio slab is anonymous on unix, and its descriptor is its own message.**
  The plugin process loads untrusted code, so a slab it could open by name, or
  `ftruncate` once opened, would fault the host's audio thread (SIGBUS on the next
  read of an unbacked page). On Linux the slab is a `memfd` sealed against shrinking,
  growing and sealing; the server refuses a descriptor that is not one, or not the
  layout's exact length. On macOS it is a POSIX shared memory object unlinked as soon
  as it is sized; nothing seals it there, so the protection is that XNU refuses a
  second `ftruncate` once the object is allocated, which
  `a_second_ftruncate_is_refused_to_every_holder` pins. The descriptor follows the `SetupSharedMemory` frame as one byte
  carrying it (as ancillary data), read by the exact read that follows the frame: a plain
  `read` across a message with descriptors drops them, so a buffered reader that reads
  ahead would have to `recvmsg` everywhere. Windows keeps a named, delete-on-close
  file whose name travels in the frame.
- **A plugin state is the same kind of object, in either direction.** State is the one
  payload whose size a plugin chooses (up to `MAX_STATE_BYTES`, a gigabyte), so it never
  travels in a frame: `LoadState`, `StageState` and `StateReady` declare its length and
  the bytes follow as a memory object made as the slab is (a sealed `memfd` on Linux, an
  unlinked shared memory object on macOS, a named delete-on-close file on Windows, where
  the transport keeps the last one sent alive until the next). The receiver checks the
  declared length against the cap and the object (exactly, on every platform that keeps
  lengths exact), checks the seals on Linux, copies the bytes out once with `read` and
  closes the descriptor. It reads rather than maps: a read of an object whose holder
  truncates it returns short, where a mapping of an unsealed one (macOS) would fault.
  Nothing needs a byte-count progress deadline any more, because there is no transfer to
  measure: a state request has one deadline (`Timeouts::state`), as a query has.
- **`set_nonblocking` is not the way out, and was tried.** It took Windows from
  37 failures to 47. `PIPE_NOWAIT` makes `ReadFile` report *success with zero
  bytes*, which this transport reads as EOF, so a quiet peer was reported as a
  crashed one. The reasoning is kept at `Wakeup::arm` so nobody spends the round
  trip again. `PeekNamedPipe` is safe where that is not because it answers "is
  there data" rather than "give me data now", and so cannot confuse silence with
  death.
- **`std::getenv` does not see `SetEnvironmentVariableW`.** The MSVC CRT keeps
  its own copy of the environment, built at CRT startup and changed only by
  `_putenv`. A Rust test calling `std::env::set_var` therefore sets a variable
  that a C++ plugin in the same process cannot read. This made twelve
  misbehaviour tests each fail on their own subject rather than on the cause.
  `GetEnvironmentVariableA` reads what Rust wrote.
- **A VST3 UID has two byte layouts.** Windows builds the SDK with
  `COM_COMPATIBLE 1`, laying the first two words out like a COM `GUID`. A
  hardcoded `[u8; 16]` is therefore one platform's spelling of a
  platform-independent id, and passing the wrong one returns `None` — exactly
  what an unmapped id returns. Build UIDs with `inline_uid(l1, l2, l3, l4)`.
- **`$HOME` is a Unix convention**; Windows sets `USERPROFILE`.
- **A `.vst3` bundle on Windows contains more than the module.** MSVC drops
  `.lib`, `.exp`, `.pdb` and `.ilk` beside it, and `read_dir` order is
  arbitrary, so "take the first file" hands the loader an import library and
  reports a healthy plugin as corrupt. See the bundle rule below.

## Check Windows before you push, not after

**You do not need a Windows machine, and both halves work on a stock Linux
box.** This is the single highest-leverage thing in this file: every Windows fix
that was checked this way landed first try, and the one that was not cost a
regression.

```bash
# Rust — typecheck and lint the real Windows cfg paths.
rustup target add x86_64-pc-windows-msvc          # once
cargo clippy -p tutti-plugin --all-targets --target x86_64-pc-windows-msvc -- -D warnings

# C++ — zig ships a complete windows.h, so the probe and any SDK header
# compile for Windows with no MSVC and no mingw.
zig c++ -target x86_64-windows-gnu -std=c++17 -c -o /tmp/o.obj tu.cpp -I <sdk>
```

Neither runs the code, so they catch *compile*-shaped mistakes only — a
semantic claim about the MSVC CRT still needs CI. Check that the branch you
meant was taken: `nm` the object and look for the symbol (`GetEnvironmentVariableA`
rather than `getenv`), because a `#[cfg]` or `#ifdef` that silently excluded your
code also compiles clean.

## One bundle walk, not nine

**`tutti_plugin_types::bundle` is the only place that knows the
`Contents/<arch>/` layout.** Nine near-copies of that walk had drifted apart:
four omitted `aarch64-linux`, all of them omitted the three `arm64*-win`
spellings the production resolver handled, and one omitted Windows entirely.
`subprocess::bundle`'s own doc comment had predicted exactly this — "a test
helper that hardcodes its own copy passes on ARM while production fails" — and
was ignored nine times.

Two entry points, and the difference is deliberate:

- **`native_module_in_bundle`** probes only what *this* target can load. Hosts
  want this: a foreign-arch module fails at `dlopen` anyway, so "no module for
  this architecture" is the more useful answer.
- **`any_module_in_bundle`** probes every arch directory and falls back to
  enumerating, skipping linker by-products. Corpus scans want this, so a
  cross-built fixture "lands in the slower branch instead of a wrong answer".

Do not add a tenth copy. If a bundle layout surprises you, fix it there and
every caller gets it.

## Extraction residue

This tree spent three and a half months inside the dawai app repo with **no
working CI** — the workflow it carried named crates that had been renamed or
deleted (`tutti-midi`, `tutti-units`) and tested a property that was dropped
(`no_std`), so it did not fail, it just stopped testing anything. Expect drift in
comments and docs, and treat it as a bug when you find it:

- **The engine must not reference `dawai` at all.** Every workspace crate
  is clear of it; the parked `bevy-tutti` keeps one mention, in
  `src/plugin_host/live_resize.rs`. What is left sits in
  `docs/`: historical audit records (`archive/fundsp-fork-audit.md`,
  `archive/fundsp-comparison.md`, `archive/unit-adoption-backlog.md`) that surveyed what the app
  workspace reached for, plus a few plugin-hosting plans (all under `docs/archive/`). Those are *dated
  records of an audit*, so rewriting their findings would falsify them; leave the
  findings and fix only what claims to be current.

  When you do clear one: delete the reference or restate the point in engine
  terms ("a host", "a consumer"). Do **not** "update" it to a new app-side path —
  that re-creates the coupling the extraction removed.
- **Dead crate names**: `tutti-units` is `tutti-nodes` (`91bb7540`),
  `tutti-synth` was split into `tutti-polysynth` + `tutti-soundfont`
  (`6bc0e77b`), `tutti-midi` was split into the four `midi/` crates
  (`786a4c24`).
- **There are two umbrellas, and `tutti` holds no code.** A Bevy app depends
  on `bevy-tutti`; a headless consumer depends on `tutti`.

  The history matters, because a `tutti` package was deleted once and the
  reason is easy to misread. The one at `9c75ec54` was the **workspace root
  package** — the root `Cargo.toml` carried both `[workspace]` and
  `[package] name = "tutti"` — and it held real logic: `TuttiEngine` ("a flat
  bundle of owned subsystems returned from the builder"), `TuttiGraph`,
  `TuttiEngineBuilder`, `TuttiDriver`, `audio_io`, `midi_export`, an error
  type and a `no_std` lattice. `0a4adf68` moved that logic into
  `bevy-tutti/src/engine/` and `4b5bd2fd` deleted the package. **The problem
  was two stacked umbrellas where the lower one owned logic the upper one
  needed — not a crate that re-exports other crates.**

  So `crates/tutti` exists again, with one rule: **every item in it is a
  `pub use`.** No builder, no engine bundle, no error aggregation. If
  something wants to live there and has one owner, it belongs in that
  crate; if it composes several, it belongs in `tutti-session` (below).
  (This note used to say "device bootstrap in `tutti-cpal`, graph logic in
  `tutti-core`". Design 015 §3(c) showed the bootstrap needs the sampler's
  streamer, MIDI hardware, the click and plugins, so putting it in
  `tutti-cpal` would make the device layer depend on all of them and pull a
  device into the recorder and the offline path.)
  `crates/tutti/tests/no_logic.rs` enforces this by reading `lib.rs`, and
  `cargo xtask check-umbrella` reads it too: no `pub use` re-exports a
  crate whole, and no item is exported at two paths.

  `bevy-tutti` does **not** depend on `tutti`, deliberately: it would keep
  its direct edges anyway for their `bevy` features, ending with two edges to
  each crate.

  **The composition both umbrellas need lives in `tutti-session`** (design
  015). That is option (a) of its §3: a logic crate *below* both umbrellas,
  which both depend on and which depends on neither. Option (b), logic in
  `tutti` with `bevy-tutti` depending on it, is exactly the failure above:
  `tutti` would become the lower umbrella owning logic `bevy-tutti` needs,
  and it would recreate the double edges. Making it safe would mean `tutti`
  stops being an umbrella and a new facade goes on top, which is (a) with
  the names swapped. Option (c), spreading the API over the owning crates,
  is right for every single-owner piece (design 015 §9.1–§9.3 moved those),
  but cannot hold the composition without inverting an edge. The crate is
  bounded by one sentence: it holds only code that names two or more engine
  crates, or the order they run in. These checks keep it so:
  `cargo xtask check-session` (no Bevy in its closure, no `bevy` feature, and
  no whole-crate re-export in `tutti-session`, which would make it a third
  umbrella), and `scripts/parked/check-bevy-tutti.sh` (the former
  `check-adapter.sh`), which fails if `bevy-tutti/src` names a
  type the session owns (`Editor`, `Executor`, `Modulation`, `TuttiDriver`,
  `AudioCallbackState`, `Engine`, `RenderGraph`).
  It also fails on policy in the adapter: an `Instant::now` that is not the
  argument of a session phase, or a `const NAME: usize|Duration` (a throttle
  and a job limit were the two it found; each is an exception naming the lane
  that moves it into the session).

  **Why `Device` is `!Send` when `TuttiDriver` is `Send`.** `cpal::Stream`
  is `!Send`; `tutti-cpal` wraps it as `Send` with an `unsafe impl` whose
  safety argument is that the stream is created and dropped on the control
  thread (`driver_seam.rs`). That makes `TuttiDriver` `Send` but not
  `Sync`, which is why Bevy held it as a non-send resource. A `Send`
  session that owned the driver would let a host move the stream to another
  thread and drop it there, falsifying the `unsafe impl` with nothing to
  say so. So the builder hands back two halves: a `Send` `Session` and a
  `Device` made `!Send` by a `PhantomData<*const ()>`, which turns that
  safety argument into a type error (a `compile_fail` doctest pins it).

  `bevy_tutti::plugin_host` is a *module* of the adapter, not a package; the
  `tutti-plugin-host` package is the format-generic half of plugin
  hosting (the control handle, the node's controls and the in-process node),
  unrelated to it.

## Playing an instrument live: a frame is on the engine's clock

An `InstrumentDecl` puts an event inlet (`EventInletNode`) before the instrument's event
input and a strip after its main pair (`Instrument::main_outputs`). A send
takes an `At`: `NextBlock` and `Frame` work, `Beat` is refused with a typed
error because a beat is resolved against the transport and a control thread's
send has none. Events leave in due order, and those due together (a late one, a
`NextBlock`, the same frame) in the order they were sent.

**An absolute `At::Frame` is on the engine's clock, which is not a count of
frames rendered.** The executor counts frames at the current rate, and a
re-prepare at another rate moves the clock, and every frame-timed command, to
the same wall-clock time at the new rate (`Executor`, the rate branch of the
commit; `Frame::scaled`). That is intended: a command scheduled before the
change lands at the same moment after it. A sender that counted the frames it
had rendered landed about 21 frames late on `PolySynth` and the plugin after a
48 to 44.1 kHz change (256 x (1 - 0.91875)), and a plugin re-prepared twice 11
frames early. The skew was in the sender, and the missing piece was a way to
read the clock. `InstrumentHandle::clock` is a `Moment`, a frame and the rate it
was counted at; a message sent for a moment (`send_at`) names that wall-clock
instant whatever the rate becomes, including between the read and the send: the
queue rescales what it takes on arrival, and what waits when it is prepared at
another rate, with the executor's own arithmetic. An event whose frame passed
while the node did not run (the re-prepare suspends it) lands on the next
block's first frame. When more events wait than the list holds the latest that
may be lost are dropped and counted, never a note-off or a panic (CC 120, 123)
while anything else can go (a note that began does not hang), and a due event is
never held up by later ones.
`a_rate_change_keeps_the_note_on_its_frame` and the two cases after it pin it.
An event tap's events carry their `Moment` the same way (`TapEvent::at`): the
reader has no rate, so a re-prepare at another rate changes nothing for it and
a consumer converts at its use: the MIDI output path converts each event's
moment once for its placement (to the rate of the clock map, the engine's block
clock) and once for its JR spacing (to the rate of the stream), never one from
the other (`a_48k_event_is_placed_by_a_48k_map_and_spaced_on_a_96k_stream` and
its mirror).

## The plugin process: isolation, and how a server ends

Out-of-process hosting gives **crash and hang isolation**. It is **not a security
boundary**: the server runs as the host's user, so a plugin in it can do what
that user can do, including `ptrace` the host or write its memory (a probe did,
with `ptrace_scope` 0). Anything that needs a boundary needs a sandbox, which is
a separate, opt-in piece.

- **Linux host:** `IpcConfig::protect_host_memory` clears the host's dumpable
  flag (PR_SET_DUMPABLE 0) before its first server is spawned, which closes
  that. It is opt-in because the flag also stops the host dumping core and a
  same-user debugger or crash handler attaching to it; those are the app's to
  give up. It is one call in `tutti-plugin-ipc-ffi`, and a no-op elsewhere.
- **macOS host:** the hardened runtime of the app's signing gives the same
  protection. It is the app's job; tutti does nothing for it.
- **Descriptors a helper inherits:** on unix the server and the probe are spawned
  through `inherit_only_stdio`, which marks every descriptor from 3 up close-on-exec
  between the fork and the exec (`close_range` on Linux, a sweep of `fcntl` calls
  elsewhere and on old kernels), so the helper holds descriptors 0, 1 and 2 only. The
  server cannot do this itself: a pre-main initialiser may own descriptors.
  On Windows the spawn is a hand-written `CreateProcessW` with a
  PROC_THREAD_ATTRIBUTE_HANDLE_LIST of the three standard handles (the host's for
  the server, `NUL` for the probe), each a duplicate or a fresh open made for the
  spawn, so no other handle of the host's reaches the helper whatever its inherit
  flag (std starts a process with `bInheritHandles` true and no list, and
  CommandExt::inherit_handles is unstable, rust-lang/rust#146407). The command
  line and the environment block are built by the spawn itself, so a program with
  no path, a `.bat` or `.cmd`, a NUL, or an `env_clear` is not passed.
- **A server's end:** the guard's drop sends `Shutdown` and waits
  `Timeouts::shutdown` on the OS's exit wake, then kills. The kill is `SIGKILL`
  of the server's process group on unix (a server leads its own group, so the
  helpers a plugin spawned go with it), and a Job Object with
  kill-on-close on Windows (the kernel ends the server when the host does). A
  server that is not told to shut down (a launch that failed) is killed at once.
- **Windows binding:** the server starts suspended and is assigned to the Job
  Object before its main thread runs, so nothing it starts is outside the job. If
  the job cannot be made or the server cannot be assigned to it, the spawn kills
  the server and the launch fails with `ServerNotBound`.
- **The server's own teardown is bounded:** a stopped render thread is given
  3 s, and one still inside the plugin ends the process outright (a plugin that
  never returns from a block cannot be destroyed). A partial audio frame is
  given 2 s past its first byte. A session that leaked a plugin exits with
  `EXIT_PLUGIN_LEAKED`.

## A plugin's state is restored before it is activated

Every format allows a state on a plugin that is open and not yet active (CLAP
`state.load`, VST3 `setState` before `setActive`, VST2 `setChunk` before resume,
AU before initialize), and a plugin may take its mode, its sample set or its
routing from the state when it is activated. The shared test plugin's `Notes`
mode is one. The server's `LoadPlugin` activated at once and the state came
after `PluginLoaded`, so such a plugin kept the default: every first load with
a state, a crash-recovery reload, and a graph fork (four runs in six came up in
the default mode). The state is now staged before the load
(`AttachedRequest::StageState`), the loader restores it between opening the
plugin and activating it, and the `PluginLoaded` reply (buses, latency) is the
state's; a plugin that refuses the state loads at its defaults and the reply
says so. The load declares the state it restores (`LoadPlugin { state: Some(StagedState { len }) }`) and the server refuses one that does not match what it holds; a stage is discarded by any other request. The server says `Working::Restoring` just before the restore, and from then the host waits a flat 60 s (a restore is one opaque call with nothing in it to measure progress by) and blames a failure on the state (`IpcError::StateRestore`, which the session answers by withholding the snapshot); a failure before it, in the library or its init, is a load failure and blames nothing. `PluginClient::new_with_state`, `Plugin::open_served_restoring`, `Plugin::open_in_process_restoring` and
`PluginLoad::run` carry it; the in-process VST2 fork restores the program and
the state before it activates. The AU change mirrors the others and is not
built here (macOS only).

## bevy-tutti is parked

2026-11-10. `crates/bevy-tutti` is out of the workspace (root `exclude`, and its
own `[workspace]` root with the dependency versions and lints copied from the
root). While the engine is still changing, about a third of commits also edited
the adapter, and every local `cargo clippy --workspace` built Bevy. Now no
workspace command and no CI job compiles it; `.github/workflows/parked-bevy.yml`
runs `cargo check --manifest-path crates/bevy-tutti/Cargo.toml --features
full,plugin --all-targets` weekly to measure drift, and gates nothing. Lanes do
not update it. Its `Cargo.lock` is not committed (it is parked, and a lock
there is churn that nothing reads); each build resolves fresh.

What the adapter's tests covered that nothing Bevy-free did was ported first, to
`tutti-session`'s suites (export forks, plugin latency, health and modulation,
device restart, scene renders, modulation lanes, SoundFont, route rules,
compensation), with the same feature gates. The tests that remain only in
`crates/bevy-tutti` assert the ECS adapter (reconciliation, components,
`PortSources`/`MasterSources`, systems order, the prelude, asset loaders).

Two things followed from leaving the workspace. A workspace run no longer turns
on `tutti-session`'s `device` and `record` (it was bevy-tutti's feature edge
that did), so the dark-features job, which turns on every feature of
`tutti-session`, is where those suites run. The adapter's checks 3 and 5 are
`scripts/parked/check-bevy-tutti.sh`, which nothing runs while it is parked, and
`cargo xtask check-layout` lets `crates/bevy-tutti` be a non-member only if it is
its own `[workspace]` root. Un-parking is one migration PR: restore the member, the
inheritance, the CI and xtask lines, port that script to a gate and run it in CI,
and fix what the weekly check has found.
