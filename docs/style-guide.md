# Tutti library style guide

What good looks like for a tutti crate: its API, its code, its docs, its tests
and its packaging. It is the ground for a quality audit. A finding cites a rule
here by its id (`T4`, `D2`), and a rule that does not exist here is not a
finding until it is added. Ids of removed rules are not reused.

**Sources, in order of precedence.**
1. [`CLAUDE.md`](../CLAUDE.md): tutti's own rules (units, range-checked values,
   publishing to the audio thread, crate boundaries, the testing policy). This guide does
   not restate them; where the two disagree `CLAUDE.md` wins and this guide is the
   bug.
2. This guide: what a tutti crate adds to normal Rust.
3. Microsoft's [Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/)
   (2026.6; ids like `M-STRONG-TYPES`) are **the checklist an audit runs**. They
   include the Rust library team's
   [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/checklist.html)
   (ids like `C-CASE`): casing, conversions (`as_`/`to_`/`into_`), iterators, word
   order, sealed traits, `#[must_use]`, `Deref`, intra-doc links and doc style are
   theirs and are not restated. Behind both stand the
   [standard library's conventions](https://doc.rust-lang.org/std/), the
   [rustdoc book](https://doc.rust-lang.org/rustdoc/), the
   [Cargo book](https://doc.rust-lang.org/cargo/) (manifest, features, SemVer) and
   Clippy's lint groups. Where tutti departs from one of them on purpose, the
   departure is written in "Departures" below with its reason.

**Scope.** Every crate of the tutti-audio repositories.

---

## N. Naming

- **N1. Casing** (`C-CASE`): acronyms are words: `Ump`, `Vst3Host`, `MidiChannel`,
  never `UMP` or `VST3Host`.
- **N3. Getters** (`C-GETTER`): no `get_` prefix. The one exception is tutti's own:
  a range-checked or unit newtype's raw value is `get()`.
- **N6. Domain names**: the theory or spec name in an algorithm or a spec type, the
  control word in a user-facing node API; a *frame* is one value per channel, a
  *sample* is one value.
- **N8. One name per thing**: a concept has one name across crates (a frame count is
  `Samples` everywhere; a node's key is `NodeKey`). Two names for one thing, or one
  name for two things, is a finding.
- **N9. Vocabulary.** `*Config` is what a thing is built from, `*Options` the extras
  of one call, `*Spec` a declarative description. An event is something that
  happened; something sent is a `*Command`. `finish` consumes and yields a result,
  `close` releases a handle, `stop` halts something running, `reclaim` frees what the
  audio thread retired. "Worker" means render threads only and "pool" the session's
  asset pool (or a std thread pool). An error is named for the call or type it comes
  from. A glossary for naming a new item, not a source of findings on old ones.

## T. Types and API shape

- **T1. Make the wrong thing unwritable** (tutti's first rule; `M-STRONG-TYPES`): a
  value with a range is a range-checked type, a quantity that crosses an API is a
  unit, a state is a typestate or an enum, not a flag plus a doc comment. A runtime
  check or a doc sentence that a type could replace is a finding.
- **T2. Newtypes at API boundaries** (`C-NEWTYPE`): an id, a count, a rate, a channel,
  an index into a foreign table is a newtype in a public signature. A public `usize`
  that means "frames" or "channels" is a finding.
- **T3. No boolean or stringly parameters** (`C-CUSTOM-TYPE`): a `bool` argument
  whose meaning is not obvious at the call site, or a `&str` that selects a mode, is
  an enum. An error is never a `String`.
- **T4. Private fields** (`C-STRUCT-PRIVATE`): a public struct has private fields
  unless it is a plain record with no invariant.
- **T5. Construction.** A configured thing is a struct literal with `Default`,
  `Type::new(required..)` plus options that take `self` and return `Self`, or a
  separate builder with a terminal `build()` where finishing does work or can fail. Where width is a choice it
  is the first argument of `new`, a `ChannelLayout` or `ChannelTopology`, never a
  default. A sample rate or a transport is bound where the description is inserted. A
  `*Node` has no public constructor: the app builds its `*Config` and the node is made
  from it at insertion. A value `new` could refuse is a range-checked type whose own
  `new(raw)` returns `Option` and never clamps.
- **T6. Common traits** (`C-COMMON-TRAITS`): every public type is `Debug`; value types
  derive what is meaningful. `Default` only when the default is a valid and
  unsurprising value.
- **T7. Conversions are traits** (`C-CONV-TRAITS`): `From`/`TryFrom`/`AsRef` where the
  conversion is the type's obvious one; never an infallible `From` that can produce an
  invalid value.
- **T11. Send and Sync** (`C-SEND-SYNC`): a type that must not cross threads
  (`MainThreadMarker`, a `Loan`) is `!Send` by construction, with a test or a
  `static_assertions`-style check.
- **T13. One way in**: one public path per item, one constructor per meaning, no two
  methods that do the same thing, no item kept only for a test or a doc example.
- **T15. Foreign types** (`M-DONT-LEAK-TYPES`): a dependency's type in a public
  signature ties the crate's API to that dependency's versions. Use tutti's own type
  (`DecodeError` over symphonia) unless the crate re-exports that dependency from its
  root and means it.
- **T18. No global state** (`M-AVOID-STATICS`): a `static` holding mutable state is a
  finding unless it is a process-wide fact.
- **T19. A kind is a type; a setting is a value.** Two things that differ in what
  they own, in what they need to be built, or in what they can do are two types
  sharing their common part, never one type with a tag and fields beside it that must
  agree with the tag. An enum is for closed data alternatives consumed whole (spec
  vocabularies, state machines whose states hold their data), never for choosing
  behaviour across methods. The shape follows who holds them: two structs or one
  constructor per kind where the caller knows the kind; an enum whose variants hold
  each kind's own fields where one holder stores either; a generic over a sealed trait
  where the kinds share code. Advice, with these
  tells: a method documented as answering `None`, `false` or "ignored" for one kind;
  an `unreachable!` whose message says two tags agree; a field that is `Some` exactly
  when a flag is set; a `bool` or `Option` that joins two causes (refused and lost),
  which is two variants.
  - **Two questions before a split.** Does a user of the real thing change it while it
    runs? Then it is a setting on one type: a delay's sync is flipped on a running
    delay, so it is a setting and not a second node. Can one owner write every
    transition? A fact another thread writes stays its own fact and is not folded
    into a state enum.
  - **Split along the ownership that exists.** A shape that makes two kinds share an
    owner they do not share is the same mistake from the other side.

## E. Errors and panics

- **E1. Good error types** (`C-GOOD-ERR`): every error implements `std::error::Error`
  and `Display`; `Display` is lowercase, without a trailing period, and says what
  failed in the caller's words; the cause is `source()`, not pasted into the message.
- **E2. One error type per boundary** (`M-ERRORS-CANONICAL-STRUCTS`, adapted: see
  "Departures"): an enum whose variants are the distinct failures a caller can act
  on; failures that do not overlap are separate types; a variant that carries only a
  `String` is a finding unless the text is the only information there is (an OS
  message). A canonical conversion is `From`, so `?` works.
- **E3. Errors carry the refused value** where it helps (`TryFrom`'s error carries the
  raw).
- **E4. No panic in a library path a caller can reach with valid input**
  (`M-PANIC-ON-BUG`). `unwrap`/`expect` in library code states its invariant in the
  `expect` text; a panic a caller can trigger with a bad argument is documented under
  `# Panics` and is either a programming error (`of` on a literal) or replaced by a
  `Result`.
- **E5. Never on the audio thread**: no allocation, lock, panic path or blocking call
  in `Node::process` or what it calls.
- **E6. Destructors** (`C-DTOR-FAIL`, `C-DTOR-BLOCK`): a `Drop` never fails and never
  blocks on another thread without a bound; a teardown that can fail has an explicit
  method.

## D. Documentation

The model is the standard library's own documentation. The reader knows Rust and has used
audio software, but has never seen this code or read a book on signal processing. The first
paragraph of a README is for a reader who may not program at all.

- **D1. Crate page** (`C-CRATE-DOC`), written in `lib.rs`: one sentence saying what the crate
  does, what you can do with it, a complete example, then the main types grouped by what the
  reader wants to do, then details under headings. Someone reads it to the end: what explains
  one type is on that type's page.
- **D2. Every public item is documented** (`missing_docs` warns). The first line is one short
  sentence in everyday words, saying what the thing is or does, not how. A method starts with a
  verb ("Returns", "Creates"). When to use it comes next, and limits, formulas and citations last.
- **D4. Examples** (`C-EXAMPLE`, `C-QUESTION-MARK`) explain, as in std. Every type a user starts
  from has one, and so has every public function that takes arguments, or it links to the one that
  shows it. A sentence ending in a colon introduces it. It asserts a value the reader can work out,
  shows the edge as well as the happy case, and uses `?` where a caller would. An example that
  needs a device, a window or a file is `no_run`, never `ignore`.
- **D6. A comment states what the code does and the invariant it holds**
  (`M-NO-META-DESIGN-DOCUMENTATION`): safety, ordering, real-time, in the present
  tense. Delete history, why something was added, past failures, removed names,
  transitional notes and citations of design docs or audits; Git holds the history. A
  finding on this rule is fixed by deleting the text, never by rewording it.
- **D7. Docs agree with the code** and are updated in the PR that changes the code.
- **D9. Rustdoc is the documentation.** What a reader needs to use or change an item
  lives in its rustdoc: the item's doc, its module's doc, or its crate's doc. A
  comment or doc never points elsewhere for it (a design doc number, a plan item).
- **D10. Air.** A paragraph is one idea in one to three sentences; past 60 words it is split, or
  becomes a list or an example. A sentence names at most two items of code. In std a paragraph
  averages 21 words, and half of all documentation lines are example code.
- **D11. A term is explained where a page first uses it**, in half a sentence: "the tail (how long
  it keeps sounding after the input stops)". House words are not used as if known.
- **D12. Section names are std's**, exactly: `# Examples`, `# Errors`, `# Panics`, `# Safety`,
  `# Platform-specific behavior`. `# Safety` lists what the caller must make true. A rule taken
  from a specification or an operating system is said in plain words, with its section or
  function named after it.
- **D13. README**: what it lets you do, in a sentence anyone can follow; a few bullets; a whole
  program that the doctests compile; for a repository of several crates, a table "Looking for /
  Use". What only a contributor needs is in `CONTRIBUTING.md`.

## C. Code

- **C1. Modules are private** with a re-exported root; a file is one concern. A file
  past ~1,500 lines, or one that holds two unrelated types, is a split candidate; a
  file's tests live in a sibling `tests.rs`.
- **C2. Duplicated logic**: one copy of each algorithm, walk, parser or table. A
  second copy is a review finding even if both are tested.
- **C3. `unsafe` only at a foreign interface or in `tutti-rt`** (`M-UNSAFE`,
  `M-UNSOUND`, `M-FFI-TRANSLATES`), every block with a `// SAFETY:` comment that states
  why the precondition holds here, not what the code does
  (`clippy::undocumented_unsafe_blocks`, denied by the workspace). It is concentrated:
  one wrapper carries the `unsafe impl` and everything around it is safe. A safety
  argument that rests on a property is checked where the property lives, in every
  build (a check that justifies a `Sync` is never debug-only). New non-FFI `unsafe` is
  a design question for `tutti-rt`, with a loom model, after the safe construct was
  measured; FFI `unsafe` is exempt from that, not from the `SAFETY` comment.
- **C4. Lint exceptions are scoped and reasoned** (`M-LINT-OVERRIDE-EXPECT`):
  `#[expect(lint, reason = "...")]` on the smallest item, never a crate-wide `allow`
  for a local need. `dead_code` allowed on library code is a finding: delete it.
- **C8. Casts**: `as` between integer widths only where the range is proven next to
  it; otherwise `try_from` or a named saturating helper.
- **C9. Features are additive** (`M-FEATURES-ADDITIVE`): a feature only adds items,
  never changes behaviour or removes them; no `cfg(not(feature))` arm that refuses at
  runtime.
- **C10. Layering holds**: no new edge that points up, and
  no indirection whose only job is to avoid moving code to the right crate.

## X. Tests

The policy is `CLAUDE.md`'s "Testing": a test asserts a property from a spec, an
analytic figure or an invariant; it can fail; no reference-render comparison, no
migration test, no recorded digest of tutti's own output.

- **X1. A test that cannot fail** (`M-TAUTOLOGICAL-TESTS`: always true, asserts only no
  panic, compares a function with itself) is deleted.
- **X2. Names state the property** (`a_rate_that_is_no_rate_does_not_decode`), and the
  doc comment says which spec or invariant it holds.
- **X3. Layout**: unit tests in sibling files, shared helpers in one `support` module
  or `tutti-test-support`, never copied between binaries.
- **X4. No test-only seams in library code** (`M-TEST-UTIL`): an item that exists only
  for a test is deleted, or is a helper, fake or rig in a `testing` module built on the
  public API.
- **X5. Determinism**: no sleep-based timing where a condition can be waited on; a test that has flaked is fixed at the cause.
- **X6. Feature-gated suites are listed** where CI runs them.

## P. Packaging

- **P1. Manifest metadata** (`C-METADATA`): inherited from the workspace; `publish =
  false` stated, with its reason, on every crate not meant for crates.io.
- **P2. Features** (`C-FEATURE`): named for what they add (`serde`, `clap`,
  `decode-flac`), never `use-*`/`with-*`; `default` minimal; every feature has a
  comment in the manifest saying what it turns on and who needs it; test-only features
  say so in their name (`testing`, `contract`).
- **P3. Dependencies**: from `[workspace.dependencies]` where shared; the fewest crates
  and default features that do the job; no C library where a pure-Rust one exists;
  `cargo deny check` clean.
- **P4. Docs.rs**: a published crate has `[package.metadata.docs.rs]` with its features
  and `--cfg docsrs`, and gated items show their feature (`doc_cfg`).
- **P5. SemVer**: a breaking change is marked `!` in the PR title.
- **P6. Licences** (`C-PERMISSIVE`): `MIT OR Apache-2.0`, both licence files at the
  root; code derived from elsewhere carries its notice and licence file.

## S. Crates that support `no_std`

A crate that runs on a target with no operating system: `#![no_std]` at the root, `extern crate alloc` only where it
allocates; `std` is a feature that adds; errors implement `core::error::Error`; float
maths is `libm`; no spin locks (shared state goes through `tutti-rt`). The build is the
check: CI builds the crate for such a target.

---

## Departures from upstream

Where tutti decided otherwise, on purpose. An audit does not raise these.

- **Error shape** (`M-ERRORS-CANONICAL-STRUCTS`): a tutti error is an enum per
  boundary (E2), with the cause as `source()`, and it captures **no
  backtrace**: some are made on the audio thread, where capturing one
  allocates (E5). The rest of the upstream rule holds.
- **Getters** (`C-GETTER`): a range-checked or unit newtype's raw is `get()`
  (N3).
- **Examples on every item** (`C-EXAMPLE`): a plain getter, a trait implementation and
  a method whose twin is shown beside it need none (D4).
- **Serde everywhere** (`C-SERDE`): only where a consumer persists the value,
  behind a `serde` feature, and never on wire storage (`Ump`).

---

---

## A. Running an audit

**Unit of work.** One crate at a time (or one area of a large crate), read whole,
with its tests, README and rustdoc.

**What to read, in order.** The public surface first (`cargo doc --open`, or the
root's re-exports), then the modules behind it, then the tests, then the manifest and
README.

**A finding** is one line in the crate's audit file:

```text
<rule id> | <severity> | <file:line> | <what is wrong> | <the fix>
```

- **Severity**: `bug` (wrong behaviour reachable today), `api` (a public shape that
  will cost a breaking change later: fix before publishing), `clean` (internal
  quality), `doc` (docs or comments only).
- **The fix is concrete**: "make `x` private and add `fn x()`", not "consider
  improving". A finding whose fix is a judgment call is put as a question for the
  owner with a recommendation.
- **Not a finding**: anything `CLAUDE.md` records as a decision, style rustfmt or
  Clippy already enforces, and a preference this guide does not state.

**Mechanical checks first.** Before reading, run what a machine can count:

| Check | How |
|---|---|
| Lints | `cargo clippy -p <crate> --all-targets --all-features -- -D warnings -W clippy::pedantic` (pedantic is advisory: report, do not gate) |
| Docs | `cargo doc -p <crate> --all-features --no-deps` |
| Size | files over ~1,500 lines (C1), inline `mod tests {` (C1) |
| Lint exceptions | `#[allow(` / `#![allow(` per crate (C4) |
| Bare primitives | public fields and signatures of `usize`, `u32`, `f32`, `f64`, `bool`, `String` (T2, T3) |
| Panics | `unwrap(`, `expect(`, `panic!`, indexing in non-test code (E4) |

**Output.** One file per crate under the audit directory, findings sorted by severity,
then a summary of the whole pass: counts per rule, the `api` findings in one list (they
decide what must happen before a publish), and the proposed PRs, each a coherent change,
ordered `bug`, `api`, `clean`, `doc`.

**Changing this guide.** A rule is added when an audit finds a pattern this guide does
not name and the owner agrees; it gets the next id in its section and never reuses a
retired one.
