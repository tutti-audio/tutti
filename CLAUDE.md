# CLAUDE.md

Rules and commands for working in tutti. What an item does is in its rustdoc; read the
crate docs of what you touch. The reasoning behind a rule is in
[`docs/engineering-notes.md`](docs/engineering-notes.md); the library style is
[`docs/style-guide.md`](docs/style-guide.md).

Where this file is silent, write normal Rust: the Rust API Guidelines for names and
shapes, `clippy -D warnings` for mechanical style, a dependency used directly (re-export
it only when your public API exposes its types), a newtype where a value crosses an API,
`thiserror` or a hand `Error` impl, a struct with `Default` or a builder for
configuration. A rule below exists because it
protects an invariant the compiler and clippy cannot see.

## Frozen

tutti is frozen: its code takes no change until the owner reopens it for adoption of the
split crates. New work on a split piece goes to its own repository under the `tutti-audio`
GitHub organization:

- `tutti-rt`: the `tutti-rt-*` crates (scope, seqlock, slot, notify, metrics, log, panic,
  request-flags, main-thread, lock); there is no umbrella `tutti_rt`.
- `tutti-units`: `tutti-units`, `tutti-units-derive`, `tutti-music`, `tutti-tempo`,
  `tutti-curve`, `tutti-param` and `tutti-test-support`.
- `tutti-buffers`.
- `tutti-midi-spec` (the spec crates: `tutti-ump`, `tutti-midi1`, `tutti-midi-ci`, ...) and
  `tutti-midi` (the policy and I/O crates).

The rules below name the split crates' paths. tutti's code still has the shapes from before
the split until it adopts them.

## Commands

`cargo xtask <recipe>` wraps everything (`cargo xtask help`; `--dry-run` prints the
commands). `cargo xtask ci` runs what CI runs. `cargo xtask gates` (rustfmt, xtask's tests
and the source gates; seconds, no build) is what CI fails fastest on: run it before a
push, or once per clone `git config core.hooksPath .githooks` to have `.githooks/pre-push`
run it. `cargo xtask find <words..>` lists the workspace's types, fns, traits and macros
about a concept: useful before adding a helper. `deslop-please` and `jscpd` are occasional
reports (`.jscpd.json` configures jscpd): run them by hand when you suspect a module cycle
or a copy; no list of their findings is kept.

```bash
cargo build
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt
cargo nextest run --workspace              # not `cargo test`: nextest isolates each test
cargo nextest run -p tutti-engine -E 'test(name)'
cargo test --doc --workspace               # nextest does not run doctests
cargo xtask test-all                       # every test tier CI runs
cargo xtask doc                            # rustdoc as CI runs it
cargo xtask check-loom                     # clippy under --cfg loom
cargo xtask rtsan                          # RealtimeSanitizer over the FFI/plugin paths; local only, needs curl
cargo xtask check-windows                  # Windows lints from Linux
cargo xtask test-wasm                      # the web suite under node (needs `wasm-bindgen-cli` at Cargo.lock's version)
cargo xtask check-wasm                     # clippy for wasm32-unknown-unknown
cargo xtask deny                           # advisories and bans; needs cargo-deny 0.20.2 (`cargo install --locked`)
```

A static gate (`cargo xtask check-*`) is a pure function from the files, read through
`Tree`, to a `Report`, tested over in-memory trees; xtask is std only. A rule the compiler
or clippy already enforces is not a gate. The gates are `check-guards`, `check-ffi`,
`check-layout`, `check-lints`, `check-range-types`, `check-hosting`, `check-submodule-pins`,
`check-passive-tests`, `check-test-time`, `check-logging`, `check-session-api`,
`check-values` and `check-conformance`; each rule below that one holds names it.

- **Toolchain:** `rust-toolchain.toml` pins it and `Cargo.lock` is committed (`--locked`).
  A bump is its own PR that fixes the new lints.
- **Setup:** `git submodule update --init --recursive` (the VST3 SDK under
  `vendor/vst3-sdk/`; `check-submodule-pins` asserts the SHAs). Linux needs ALSA headers
  (`libasound2-dev pkg-config`).
- **Windows:** `cargo xtask check-windows` lints for MSVC from Linux; `ci.yml` lists the
  Windows jobs. A vst3 SDK enum constant is `c_uint` on unix and `c_int` on Windows: cast
  it with `helpers::sdk_enum_i32`. Read the engineering notes before touching
  `tutti-plugin-ipc`'s transport or plugin loading.
- **Review and stacking:** every PR is reviewed by someone other than its author against
  CONTRIBUTING.md's checklist before it is queued; the review is recorded in its
  description. A PR may sit on an open PR's branch (three deep at most; each piece builds,
  passes and stays under the size limit against its parent; auto-merge only once its base
  is main; merge `origin/main` in before queueing and check `git diff origin/main...HEAD`
  shows only its own change; a parent fix is made in the parent and merged up). A breaking
  change is marked `!`.

## Testing

- **Build `plugin-server` and `plugin-probe` first** (`cargo build -p tutti-plugin-server
  -p tutti-plugin-probe`). A suite that spawns one fails when it is missing; it never skips.
- **A test finds a repo file through `tutti_fixtures`** (`asset`, `repo_root`, `cdylib`,
  `plugin_server`, `plugin_probe`), never a relative `..` path. Absence is a failure.
- **A feature-gated suite runs only where its feature is on:** list its crate in CI's dark
  features job and `cargo xtask test-features`, or it never runs. A Windows-only suite
  (`synth-tests`, `services-tests`) runs in its own Windows job.
  `tutti-midi-hardware --features sequencer-tests` needs the kernel's `snd-seq`; CI only
  lints it, so run it locally before changing `backend/alsa`.
- **A test pins an analytic figure, a spec value or an invariant**, never a digest of tutti's
  own output, and never another render. No migration tests; no test-only seams: a `testing`
  module holds helpers, fakes and rigs built on the public API, never a read door into
  production state or a new `pub fn` on a production type.
- **A test must be able to fail.** Delete one that cannot: always true, asserts only that
  nothing panicked, or compares a value with the function that computed it
  (`cargo xtask check-passive-tests`).
- **A test never asserts wall-clock time.** A timing rule (deadline, stall, timeout,
  debounce) is a type whose methods take the `now`, and its test passes constructed
  instants. A real-time limit in a test only guards a hang: generous,
  asserting completion, never speed. A sleep never stands in for waiting on the event. Speed
  is a bench (`cargo xtask check-test-time`).
- **Never weaken a test to make it pass.** Fix the bug, or report the failure and its cause.
- **A test depends on nothing outside its own construction:** no uptime or boot clock,
  process name, or device, port or loopback pair another test or package shares. It loads
  only a plugin the repo builds (`tutti-shared-plugin`, its VST3 twin, the module plugin,
  the SDK samples, the probes) or a unit the OS ships (Apple's AUs). A randomized test uses
  a fixed seed and an inline PRNG.
- **Integration tests of an area share one binary** (`tests/<area>/main.rs`, one `mod` per
  file) that installs `tutti_fixtures::RtAllocCheck`: a render prepared `Realtime` (the
  executor, `Direct`, `drive_input`) runs inside a `RealtimeScope`, so an allocation or free
  aborts the test. A render prepared `Offline` may block and allocate. A file is its own
  binary only for a different allocator, `harness = false`, or `cfg(loom)`.
- **A guarantee a doc or comment states has a test that fails when the code stops giving
  it**; a loom model fails when a fence or ordering it relies on is weakened. A rewrite
  keeps the old test's oracle; a test that supersedes others deletes them in the same PR; a
  PR that deletes tests names the test that now covers each.
- **The spec is the oracle.** No spec feature is declined by choice: it is covered (a tagged
  test passed), missing (work to do) or not applicable where the spec rules it out, with the
  citation (`cargo xtask check-conformance`). A cleanup deletes duplication, never a spec
  capability (opcode, extension, interface) that looks unused.

## Code rules

### The graph

- Every node is a `tutti_graph_node::Node`; the crate docs' "Writing a node" is the guide.
- A node is `Node<F>` for any `F`; an f32 graph and an f64 graph never mix. Units are `f64`;
  node data is generic over `F` and crosses with `F::from_unit`/`F::lit`.
- `Shape::tail` is a ceiling: a node whose ring-out follows its params narrows it per block
  with `Io::report_tail`, covering the ring-out and erring long. A finite ceiling past
  `MAX_NODE_TAIL` counts as unbounded; nothing clamps it. Musical delay is not latency:
  report only processing latency.
- A param is smoothed by the graph or by its node, never both. A cheap node declares its
  cost (`Shape::cost`); one that declares none is `Heavy`.
- A node that changes width declares its buses; the graph never guesses a dry path. Summing
  is the graph's: several sources into one port sum, so never add a node to sum.
- `GraphSpec` holds structure only: a node's mode and mix, an edge's gain base, range and
  fade, and a param's range are values the editor holds (`Editor::set_*`).
- A transport command meant for playback takes an `At`. A node reads the transport at a
  frame through `Env::transport_at`; a block is never split for it.
- Nodes communicate only through ports. Two nodes sharing mutable state outside the graph
  are unordered on the parallel executor: share through an edge, or make it one node.
- Op code reaches the arena, event slots, units, rings and outputs only through
  `AudioSlots`/`EventSlots` or a claim, which keeps `tutti-graph` `#![forbid(unsafe_code)]`.
- A render is bit-identical at any participant count; the plan verifier proves schedule
  independence, and one test compares 1 against N participants bit for bit.
- Never make memory safety depend on an exact float result (nodes run inside
  `with_no_denormals`). A node never latches a NaN or an infinity from its input: a block
  that wrote one is passed on and the recursive state resets after it.

### The session

- A node enters through a declaration (`Session::patch` over a `NodeDecl` or `PluginDecl`)
  and keys are typed (`Key<N>`). Wiring is a declared wire over ports taken from keys;
  params are methods of the key.
- The session graph declicks wiring (`connect` fades in unless `.unfaded()`); a test that
  renders a session wire for another reason wires `.unfaded()`. An inlet whose rate is not
  the graph's is refused, never resampled.
- **One failure rule:** a call that names a node or port that does not exist fails at the
  call with a named error, never later and never as a default. A port that goes missing
  after a successful call reads silence, except a tap whose every source was removed: it
  ends (`Pull::Ended`) once drained. Removal returns a `#[must_use] Result`.
- A fact has one reading: one cell, one type. An event about a fact is the change of that
  reading, never a second source.
- An app writes a value one way: `Session::set` (or `Values::set`) over an assignment built
  from a target, and reads it with `get`; a new `pub fn set_*` on the session is refused
  (`cargo xtask check-values`, whose baseline only shrinks).
- A main-thread method takes `MainThreadMarker`. No public type in `tutti-session` holds one,
  no `pub fn` is named `*_blocking` and no borrowing `pub fn run` (a work value's `run(self ..)`
  is the app's call), bar the rows of `xtask/session-api-allow.txt`
  (`cargo xtask check-session-api`).

### The audio thread

- Never allocate, free, lock or wait on the audio thread. A full queue is counted, never
  waited on.
- A collection the audio thread fills has its capacity fixed before the audio thread touches
  it: an inline `arrayvec::ArrayVec<T, N>`, or, where the capacity is known only at run time,
  a crate's private wrapper over a `Vec` allocated to its capacity on the control side and
  pushed only while `len < capacity` (to be replaced by std's `Vec::push_within_capacity` once
  stable). A push past it is refused and counted, and an owned item a full collection refuses
  comes back to the caller. Never a bare `Vec` or `VecDeque` whose room a `with_capacity` or
  `reserve` elsewhere promises.
- Every loop on the audio thread (a search, a peak scan, a drain) has a bound fixed when the
  node is built.
- The audio thread never calls `tracing`, `log` or a print macro: a subscriber may allocate,
  lock or write a file. What it reports is a count an app can act on; what it logs goes only
  through `Io::log`.
- Non-scalar state reaches the audio thread through `arc_lend::{Publisher, Reader, Loan}`;
  scalars use `tutti_param::Param<U>`. Nothing the audio thread reads is an `ArcSwap`. Register a
  `Reader` on the control side where the reader is built and lend once per block; never keep
  a `Loan` across blocks.
- The audio thread never holds an owning handle to published state and never frees it.
  `publish` and `Collector::tick` are control-thread only. A published cell has one adopter,
  its owner's `arc_lend::Collector`; a cell built for one node's reader alone has no owner
  and is dropped on the control side (`ControlDrop`).

### Work off the audio thread

How a crate waits and who starts its threads depends on its layer.

**A pure (sans-IO) crate** (the spec crates, `tutti-network-midi`'s machines):

- It never waits and starts no thread. A machine takes the time it is given and reports its
  next `deadline()`; the caller decides when to call again.

**An I/O crate** (the OS bindings in `tutti-midi-platform`, `tutti-midi-os`,
`tutti-network-midi-udp`) is a synchronous library in std's shape:

- A read never waits (`next_event`, as `try_recv`); `Builder::notify` wakes the caller.
- A call may block only where the OS makes the wait part of the operation (a close that
  waits for the OS's reply, a step the OS refuses until another process finishes), and then
  only up to a bound the caller can set, as `TcpStream::connect_timeout` does. The doc says
  what it waits for, the bound, and the error at the bound. A caller that must not block
  runs the call on a thread of its own, unless the OS ties the call to one thread (the main
  thread), which the doc then says.
- It starts a thread only where the OS or the protocol needs something waiting (a
  descriptor to poll, a run loop, a socket with timers): it owns that thread, names it and
  joins it on `Drop`, and its API has no thread, loop or spawn hook.

**tutti itself** (the session and everything below it in this repository):

- The app runs the work it asks for. A load, an analysis, a scan or a bounce is an inert
  value the app runs (`run(self)`, or `run(self, main)` where the OS needs the main thread).
  A wait for a device's or the plugin server's answer is a std `Future` that tutti's input or
  IPC path fills; a wait that ends only on a time is a value with `poll(.., now)` and
  `deadline()`. tutti offers no blocking call beside these; a blocking call of an I/O crate
  is wrapped in one of them.
- tutti runs only the work that keeps pace with the audio thread or the hardware (the
  streamer, a take's pump, OS edges, sensing, the bells' tick), on the session's own
  executor, which the app never sees. A blocking OS wait or a priority loop is
  `Executor::spawn_dedicated`; a future keeps a `Timer`, never an `Executor`.
- Work runs on the session's executor: `clippy.toml` refuses other `std::thread` starts (a
  start that stays carries an `#[expect]` with its reason; test code allows the lint at its
  root), and an `Executor` is a required argument below the session, which creates the one
  executor.

### Set and applied

A value one side sets and something else carries to where it takes effect (a plugin
parameter, a setting, a staged session value, a request to a device) follows one pattern,
stated where the value is declared:

- **Set** is one record on the writer's side, read without asking the target. A value set and
  not yet applied is **pending**. A read answers the pending value, else the applied one.
- **The carrier follows the value's kind.** A level goes in a latest-per-key carrier
  (`tutti_rt_seqlock::SeqSlotsWriter` and its reader, or a `DirtySet` over cells). A command or a
  timed stream goes in an ordered queue that refuses at the call by name or counts what it
  drops. A carrier never waits.
- **Applied**, where something reads it, is a `tutti_rt_seqlock::Generation` taken at the call and
  compared with `has_reached`. The holder of the reader publishes it after the target's own
  call returns; it is never read off the carrier. A reply that carries a value names the ask
  it answers.
- **A loss is counted where it happens, and named.** A level the carrier lost is owed and
  sent again; a level the target refused is given up with a named notice; a reset ends an
  epoch and nothing from an earlier one is sent again.
- **A read or a save states what is pending** beside its result, and a load replays
  it. It never waits for a carrier: a synchronous entry, a fork or an undriven graph has
  none.

### Unsafe and runtime structure

- A library with no `unsafe` carries `#![forbid(unsafe_code)]` (`cargo xtask check-ffi`);
  every `unsafe` block states its contract in a `// SAFETY:` comment
  (`clippy::undocumented_unsafe_blocks`).
- Plugin FFI `unsafe` lives only in `tutti-clap-ffi`, `tutti-vst3-ffi`, `tutti-au-ffi` and
  `tutti-vst2-ffi`; the process edge's in `tutti-plugin-ipc-ffi`; MIDI's OS calls in
  `tutti-alsa-ffi`, `tutti-coremidi-ffi`, `tutti-winmm-ffi` and `tutti-winmidi2-ffi`; the main
  thread marker's in `tutti-rt-main-thread`. Everything above them forbids `unsafe`. Test-only
  `unsafe` is `tutti-fixtures`'.
- Time is `web_time::Instant`: `clippy.toml` refuses std's `Instant` and `SystemTime::now`,
  and std's `Instant` panics on the web. Thread priority is the `thread-priority` crate and
  denormal control is `flush_denormals::with_no_denormals`.
- New lock-free or `unsafe` runtime structure has a loom model that runs the shipped code. A
  third-party lock-free crate may be named directly by its user.
- A C string or array read out of a foreign struct is bounded by the field's size. Store-load
  pairs use `SeqCst` fences, not `SeqCst` accesses. Memory another thread or process may
  write at the same time is read and written through atomics, never a plain copy.
- Prefer one `cfg`-selected module per platform difference over a `cfg` on each item.

### Shared types

Use the type of the crate that owns the thing; review catches a hand-rolled copy.

- A reading the audio thread writes and any thread reads is a `tutti_rt_metrics::Gauge<U>`
  (latest value) or `Counter<U>` (a cumulative count that saturates); a count with many
  writers is a `SharedCounter<U>`. A count of lost events is a `Counter<Losses>` (`tutti_units::Losses`),
  cumulative, never reset on read.
- A refusable push returns `std::sync::mpsc::TrySendError<T>`: the refused item comes back.
- A thread's wake-up is std's `thread::park` and `Thread::unpark`; a future's wake-up is a
  `tutti_rt_notify::Notifier` from the session's `Notifiers`, awaited with `Listener::notified`. An app
  names neither.
- A value the audio thread must never drop holds a `tutti_rt_scope::ControlDrop`.
- A lock is `tutti_rt_lock::{Mutex, RwLock, Condvar}`: it recovers a poisoned lock and, in a debug
  build, panics on a wait inside a `RealtimeScope`. `clippy.toml` refuses std's; a crate below
  `tutti-rt` or a test plugin allows the lint at its root with the reason.
- A value the audio thread reads whole is an `atomic::Atomic<T>` over a `bytemuck::NoUninit`
  (`#[derive(NoUninit)]`), checked lock-free by `const { assert!(Atomic::<T>::is_lock_free()) }`; a node declares it in `declare_params!`'s `settings` block. An
  atomic float is `atomic_float::AtomicF32`/`AtomicF64`.
- A foreign callback runs in a `tutti_rt_panic::PanicCounter` (it may run again) or a `Fuse`
  (its owner stops after one panic), never a bare `catch_unwind` (`cargo xtask check-guards`).
  A panic's text is `tutti_rt_panic::Payload::message`.
- Beats become frames only through `tutti_units::FramesPerBeat`; nothing writes
  `beat * rate * 60 / bpm`. A span of frames is `Samples`; processing latency is
  `tutti_units::Latency` and a ring-out is `Tail`, never a `Samples` a node means as one.
- A sample's silence is `Sample::SILENCE` (mid-scale for an offset-binary format), never
  `Default` or `0`.
- A file tutti replaces is written to a `tempfile::NamedTempFile` in the target's directory,
  synced and persisted over the target; never `File::create` on the target.

### Unit types and range-checked values

- A public API, a `Param<U>` and a stored quantity use the `tutti_units` unit that covers
  them, not a bare float. Private DSP code and test data may use plain floats where a unit
  adds nothing. No `_f32`/`_f64` twin: code is generic over the graph's `F`.
- A number becomes a unit with `new` and leaves with `get`; convert between units with the
  named converters.
- Types stop at C ABI, IPC and wire boundaries; say why in a comment there. Add a unit only
  for a distinct range or a distinct algebra.
- A range-checked type has the `tutti_midi1::MidiChannel` shape, written with `#[derive(Unit)]`
  and `#[unit(range(..))]` (`tutti-units-derive`): `new(raw) -> Option` (a `const fn`, never
  clamps; a literal is `new(x).unwrap()`, there is no `of`), `get`, `From<Self> for Raw`,
  `TryFrom<Raw>` agreeing with `new`, serde through `try_from`; no public field, no
  infallible `From<Raw>`. Test it with `tutti_test_support::check_range_contract`. A plain quantity with arithmetic
  (`Hz`, `Db`, `Gain`, `Seconds`, `Beat`) has a total `new`, since its arithmetic can make a
  NaN anyway; NaN and infinity are refused where a value enters from outside (serde, parsing,
  a foreign or app-supplied value) through its `finite` constructor, with a test.
  `cargo xtask check-range-types` refuses a plain derived `Deserialize` on a private field.
- Make a wrong value unwritable before adding a runtime check for it.

### Edges and buffers

- `Source`/`Sink` are edges over a `Sample` format: a checked `Interleaved`/`InterleavedMut`
  view, a runtime `ChannelLayout`, every count in frames (`Samples`). Audio in a public API
  is a `tutti_buffers` view. Width is runtime: never a const-generic channel count.
- Every `Source::pull` answers `Starved` (not yet) or `Ended` (never again) correctly, and
  `Failed` only after the frames before it.
- tutti never converts float data on its own: a width change between data is the user's; a
  plugin that cannot take `F` is an error carrying the plugin.
- A copy out of the graph is a tap (`TapReader`, `EventTapReader`), a copy in is an inlet.
  Both count what they lose and never block.

### Plugins

- A main-thread entry takes a `tutti_rt_main_thread::MainThreadMarker`; holding one is the proof.
- A format host is a `Loaded` typestate whose `activate` splits a plugin into a realtime
  `Processor` and a main-thread `Controller`. The plugin-server is one
  `Server<L: OutOfProcess>`; VST2 is not hosted out of process.
- A plugin load, state save or restore, and preset load is a value split by where the plugin
  runs: `InProcess` runs on main (`run(main)`), `OutOfProcess` is a `Send` future the IPC
  reply fills. Both hostings behave the same; a difference the process boundary forces is
  visible in the types, never a doc sentence. A new behaviour gets a parity case that runs in
  both (`cargo xtask check-hosting`).
- A plugin call that can be lost answers its own typed `Lost`; a question its hosting answers
  later is a `tutti_plugin_types::Answer<T>`. `tutti_plugin_types::bundle` is the only code
  that knows a bundle's layout. Build a VST3 UID with `inline_uid`.
- **The plugin contract** (`testing/tutti-plugin-contract`) runs the same cases against every
  format with the one test plugin, `testing/tutti-shared-plugin`, and its C++ VST3 twin.
  Expected figures live in the contract's `spec`; the plugin records what the host sent before
  it orders or repairs anything and is configured only through its state. A case a format
  cannot pass is a `Gap` that must fail with its text; `gaps = N` is a ratchet. Never
  `#[ignore]`.
- Every host callback a plugin can call (an `extern "C" fn`, a COM method, the VST2
  audioMaster) runs its body under the panic guard, and a CLAP `[main-thread]` callback under
  `main_only` or `main_kept`: a panic out of one aborts the host (`cargo xtask check-guards`).

### Style

- Modules are private and a crate's items are named from its root. A crate re-exports a
  dependency only when its public API exposes that dependency's types.
- `tutti` is a facade and holds no logic: a piece with one owner goes to that crate, a piece
  composing several goes to `tutti-session`. A pure algorithm over `tutti_buffers` views goes
  in `tutti-dsp`.
- Crate boundaries: a crate is one concept or one coherent family, never a bag (no `core`,
  `common` or `util` crate). A small crate exists for a concept two families share; a helper
  with one family of users lives in that family. A figure lives with the algorithm that
  designs it and a policy with the algorithm that chooses it (a one-pole coefficient is
  `tutti-dsp-one-pole`'s; an oscillator clamps its own increment to `PhaseIncrement::NYQUIST`).
  A lower crate gets only what is about its own types: `tutti-units` holds quantities, their
  ranges and the conversions between them, `tutti-buffers` the views and a block's shape.
- A crate never works around a lower one. What belongs below (a fact about the lower crate's
  types, a table from a spec or SDK header, a conversion's inverse, a missing method, a call
  sequence every caller repeats) is added there, in its own repository when it lives in one; the
  upper crate takes the new revision and deletes its copy. A workaround above makes the upper
  crate a second owner of the lower one's facts, and the crates go flat.
- A refactor removes the shape it replaces: no alias, shim or `#[deprecated]` twin. A rename
  or removal whose callers are not updated in the same PR is recorded with its callers and
  applied later in one bulk update.
- One entry per fact: a fact something follows (a render mode, a rate, a tempo or loop
  reading, a plan, a value) reaches it through one trait method, hook, setter, phase or
  handle. Before adding another, name the fact and grep for what delivers it.
- A kind is a type and a setting is a value (`docs/style-guide.md` T19): two things that
  differ in what they own or can do are two types, not one type with a tag.
- Look for a helper before writing one, in a test or not (`cargo xtask find`): a helper that
  repeats another is a missing constructor or fixture, so add that.
- Prefer a trait, generic or const table to a `macro_rules!`; a macro stays for what those
  cannot say.
- Persistent types derive `Serialize`/`Deserialize` behind an opt-in `serde` feature and the
  app picks the format and medium. A shipped crate has no `save(path)`/`load(path)`, no file
  format of its own and no format crate (`serde_json`) as a normal dependency.
- Errors implement `std::error::Error` (`thiserror` or by hand); `map_err(|_| ..)` keeps the
  cause.
- A library reports by value what an app could act on: a `Result`, a field beside the result,
  or a count, never a `tracing` or `log` event in its place. Off the audio thread a library may
  emit `tracing` `debug` and `trace` events for diagnostics no app acts on (a best-effort cleanup
  the next run retries, a fallback it took); it never installs a subscriber. A failure inside
  `Drop` is returned by the explicit call (`close`, `teardown`) and the drop itself stays
  silent, as std's `File` does. Nothing prints (`println!`/`eprintln!`) outside a `main`
  (`cargo xtask check-logging`).
- A frame is one value per channel, a sample is one value; an algorithm uses the theory name,
  a spec keeps its own.
- A comment states what the code does and the invariant it holds, in the present tense. No
  history, no design-doc citations.

## Workspace

One workspace at the root; the `members` list is the source of truth. `crates/` is what
ships (directory name = package name, no nesting), `testing/` is never shipped, `xtask/`
holds the development commands (std only, no dependencies, `publish = false`), and
`vendor/` holds the VST3 SDK, which is never edited. No crate depends on Bevy; the Bevy
adapter is [tutti-audio/bevy-tutti](https://github.com/tutti-audio/bevy-tutti).

**Layering.** Normal and build dependencies point strictly down this list
(dev-dependencies may go anywhere); `cargo xtask check-layout` holds it:

0. `tutti-platform`, `tutti-derive`
1. `tutti-units`
2. `tutti-music`, `tutti-buffers`
3. `tutti-ump`, `tutti-tempo`
4. `tutti-alsa-ffi`, `tutti-coremidi-ffi`, `tutti-winmm-ffi`, `tutti-winmidi2-ffi`,
   `tutti-midi-protocol`, `tutti-midi-ci`, `tutti-curve`
5. `tutti-rt`, `tutti-midi-device`
6. `tutti-midi-network`, `tutti-plugin-ipc-ffi`, `tutti-graph-node`, `tutti-dsp`,
   `tutti-modulation`, `tutti-voicing`, `tutti-sf2`
7. `tutti-graph`, `tutti-timeline`, `tutti-plugin-types`, `tutti-measure`, `tutti-codec`
8. `tutti-engine`, `tutti-nodes`, `tutti-midi-runtime`, `tutti-midi-file`, `tutti-clap-ffi`,
   `tutti-vst3-ffi`, `tutti-au-ffi`, `tutti-vst2-ffi`, `tutti-plugin-db`, `tutti-plugin-ipc`
9. `tutti-cpal`, `tutti-au-host`, `tutti-export`, `tutti-sampler`, `tutti-polysynth`,
   `tutti-soundfont`, `tutti-midi-hardware`, `tutti-clap-host`, `tutti-vst3-host`,
   `tutti-vst2-host`, `tutti-plugin-host`
10. `tutti-plugin`, `tutti-plugin-probe`
11. `tutti-plugin-server`, `tutti-session`
12. `tutti`

- Nothing under `crates/` has a normal or build dependency on `testing/`. Only `tutti`
  depends on `tutti-session`, and nothing depends on `tutti` but a `testing/` crate that
  reads it as an app does, through a dev-dependency (`tutti-book`, the book's programs).
- A wrapped library is one crate's: `deny.toml`'s `[bans]` holds `symphonia`, the other codec
  libraries and the platform libraries (`web-time`, `thread-priority`), and `check-layout`
  holds `winnow`, the WinRT runtime libraries and the browser bindings (`web-sys`, `js-sys`,
  `wasm-bindgen`), whose third-party dependents a `[bans]` row cannot list. `check-layout`
  also holds the layering, the dependency sets of the pure crates and the Bevy ban in
  manifests (`deny.toml` bans `bevy` in the closure); `check-lints` that every member takes
  the workspace lints.
- A normal or build dependency on a workspace crate carries `version = "0.0.1"` beside
  `path`; a new crate takes `version.workspace = true`.
- A codec format is a cargo feature (`encode-*`, `decode-*`), none on by default; a decode
  feature pulls no encoder.
- A MIDI OS backend is a cargo feature of `tutti-midi-hardware` (`alsa`, `coremidi`,
  `midi-services`, `winmm`), each a no-op off its OS and forwarded by `tutti-session` and
  `tutti`; the defaults keep every platform's native backend (`winmm` is not one: with it on
  the Windows backend is winmm and not `midi-services`, so only the app turns it on), and
  `default-features = false` is the stub. Web MIDI is no feature: `wasm32-unknown-unknown`
  selects it.
