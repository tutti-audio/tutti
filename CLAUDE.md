# CLAUDE.md

Rules and commands for working in tutti. What an item does is in its rustdoc; read the
crate docs of what you touch. The library style is
[`docs/style-guide.md`](docs/style-guide.md).

Where this file is silent, write normal Rust: the Rust API Guidelines for names and
shapes, `clippy -D warnings` for mechanical style, a dependency used directly, a newtype
where a value crosses an API, `thiserror` or a hand `Error` impl, a struct with `Default`
or a builder for configuration.

## What is here

- `crates/tutti`: the umbrella, only re-exports. A piece with one owner goes to that
  piece's repository; a piece that composes several goes to the session.
- `crates/tutti-session` (not written yet): wires the crates below together and keeps them
  running, so that an app only says what it wants to hear.

Everything else has its own repository under the `tutti-audio` organization; the README
lists them. The engine as it was before the split is under the tag `before-split-cleanup`.
Read it for reference; do not port its session.

## Commands

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked
cargo deny check
ci/check-revisions.sh Cargo.lock      # one revision of each tutti-audio repository
```

`rust-toolchain.toml` pins the toolchain and `Cargo.lock` is committed. A bump is its own PR.
A tutti-audio revision is bumped together with what depends on it, or the types do not unify.

## Testing

- **A test pins an analytic figure, a spec value or an invariant**, never a digest of tutti's
  own output, and never another render. No migration tests; no test-only seams: a `testing`
  module holds helpers, fakes and rigs built on the public API, never a read door into
  production state or a new `pub fn` on a production type.
- **A test must be able to fail.** Delete one that cannot: always true, asserts only that
  nothing panicked, or compares a value with the function that computed it.
- **A test never asserts wall-clock time.** A timing rule (deadline, stall, timeout,
  debounce) is a type whose methods take the `now`, and its test passes constructed
  instants. A real-time limit in a test only guards a hang: generous,
  asserting completion, never speed. A sleep never stands in for waiting on the event. Speed
  is a bench.
- **Never weaken a test to make it pass.** Fix the bug, or report the failure and its cause.
- **A test depends on nothing outside its own construction:** no uptime or boot clock,
  process name, or device, port or loopback pair another test or package shares. A randomized test uses
  a fixed seed and an inline PRNG.
- **A guarantee a doc or comment states has a test that fails when the code stops giving
  it**; a loom model fails when a fence or ordering it relies on is weakened. A rewrite
  keeps the old test's oracle; a test that supersedes others deletes them in the same PR; a
  PR that deletes tests names the test that now covers each.

## Code rules

### The session

- No `async fn` in the public API. What takes time returns a named std future that needs no
  runtime and can also be waited for or asked. Work starts at the call, not at the await.
- A wrong request is an error of the call. What goes wrong later is an error of the future.
- A key knows the type of the node it names. A wrong node, parameter or unit does not compile.
- Nothing here waits on the audio thread, and no lock the audio thread could need exists.
- Undo, project files, tracks and paths are the app's.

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

### Shared types

Use the type of the crate that owns the thing; review catches a hand-rolled copy.

- A reading the audio thread writes and any thread reads is a `tutti_rt_metrics::Gauge<U>`
  (latest value) or `Counter<U>` (a cumulative count that saturates); a count with many
  writers is a `SharedCounter<U>`. A count of lost events is a `Counter<Losses>` (`tutti_units::Losses`),
  cumulative, never reset on read.
- A refusable push returns `std::sync::mpsc::TrySendError<T>`: the refused item comes back.
- A value the audio thread must never drop holds a `tutti_rt_scope::ControlDrop`.
- A foreign callback runs in a `tutti_rt_panic::PanicCounter` (it may run again) or a `Fuse`
  (its owner stops after one panic), never a bare `catch_unwind`.
  A panic's text is `tutti_rt_panic::Payload::message`.
- Beats become frames only through `tutti_units::FramesPerBeat`; nothing writes
  `beat * rate * 60 / bpm`. A span of frames is `Samples`; processing latency is
  `tutti_units::Latency` and a ring-out is `Tail`, never a `Samples` a node means as one.
- A sample's silence is `Sample::SILENCE` (mid-scale for an offset-binary format), never
  `Default` or `0`.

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
- Make a wrong value unwritable before adding a runtime check for it.

### Style

- Modules are private and a crate's items are named from its root. A crate re-exports a
  dependency only when its public API exposes that dependency's types.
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
- Look for a helper before writing one, in a test or not: a helper that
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
  silent, as std's `File` does. Nothing prints (`println!`/`eprintln!`) outside a `main`.
- A frame is one value per channel, a sample is one value; an algorithm uses the theory name,
  a spec keeps its own.
- A comment states what the code does and the invariant it holds, in the present tense. No
  history, no design-doc citations.
