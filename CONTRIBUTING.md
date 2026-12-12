# Contributing to tutti

Bug reports, failing tests and pull requests are all welcome.
Everyone taking part follows the [code of conduct](CODE_OF_CONDUCT.md).

## Setup

```bash
git clone --recursive https://github.com/tutti-audio/tutti
```

The VST3 SDK is a submodule. In an existing clone, run
`git submodule update --init --recursive`. On Linux, install the ALSA headers
(`libasound2-dev pkg-config`). The toolchain is pinned in `rust-toolchain.toml`,
and rustup picks it up.

## Building and testing

```bash
cargo build -p tutti-plugin-server -p tutti-plugin-probe   # the suites spawn these
cargo nextest run --workspace
cargo test --doc --workspace                               # nextest skips doctests
cargo xtask ci                                             # everything CI runs
```

`cargo xtask help` lists the other recipes: the static gates, the
feature-gated suites, the Windows lints and the benches.

## The rules

[`CLAUDE.md`](CLAUDE.md) holds the rules every change follows: the graph and
audio-thread rules, unit types, unsafe code, layering and the test policy. The
library style is in [`docs/style-guide.md`](docs/style-guide.md), and the
reasons behind the rules are in
[`docs/engineering-notes.md`](docs/engineering-notes.md). In short:

- A test asserts a spec property, an analytic figure or an invariant, and it
  can fail. A failing test is fixed at its cause, never weakened.
- Nothing allocates, locks or waits on the audio thread.
- `unsafe` lives only in the `-ffi` crates, `tutti-rt`, `tutti-platform` and the few
  others `xtask/src/gates/ffi.rs` lists (`tutti-plugin-types`, and `tutti-fixtures` for
  tests). Every other crate forbids it.
- A comment states what the code does and the invariant it holds, in the
  present tense.

## Pull requests

Make one change per pull request, and title it as a
[Conventional Commit](https://www.conventionalcommits.org/): `fix(graph): …`,
or `feat(session)!: …` for a breaking change. The description says what
changed and, for a breaking change, how to migrate.

### Review

A pull request is reviewed by someone other than its author before it is queued.
The reviewer reads the diff, this checklist and the plan it builds, not the author's
summary of it. How much review a change gets follows its risk:

- **No review:** a docs-only change, a rename or move the compiler checks, a gate
  baseline or allow-list edit, or a dependency bump with no code change. CI covers
  it.
- **One review:** every other pull request.
- **A second review** that reads only soundness and real-time safety: a change to
  `unsafe` code, FFI, `tutti-rt` or another lock-free structure, or the audio
  thread's no-allocation path.

The reviewer reads what tools do not check: rustfmt, clippy, the gates, rustdoc,
`cargo xtask deny` and `check-layout` run in CI. A fix for a blocking finding goes
back to the same reviewer; a fix for a nit or a follow-up is not reviewed again.
After two rounds, a finding that is not a correctness or soundness defect becomes a
follow-up. Keep a pull request under about 1,500 changed lines where you can.

The review is written in the description's "Review" section: the tier, who reviewed,
the commit they read, each finding marked blocking, follow-up or nit, and how it was
resolved. Once the review is recorded, CI is green and no blocking finding is open,
the author may queue the pull request; the maintainer can still stop or revert it.
The reviewer checks:

1. **Correctness.** The change does what it says; each new behaviour has a test that
   can fail, a bug fix has a test that failed before it, and no test was weakened.
2. **Soundness.** `unsafe` only in the crates CLAUDE.md allows; every `unsafe` block
   has a `// SAFETY:` comment naming its invariant and every `unsafe fn` a `# Safety`
   section; a lock-free structure lives in `tutti-rt` with a loom model of the shipped
   code.
3. **Real time.** Nothing on the audio thread allocates, frees, locks or waits; a full
   queue is counted, never waited on; the area's `tutti_fixtures::RtAllocCheck` test covers the new
   path.
4. **Public API.** The
   [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/):
   naming (`as_`/`to_`/`into_` by cost, no `get_` prefix, `try_` for a fallible twin),
   the common traits (`Debug`, `Clone`, `PartialEq`, `Default` where they make sense;
   `From`/`TryFrom` over ad-hoc converters), `#[must_use]` where dropping loses
   something, `#[non_exhaustive]` on what will grow, `Send` and `Sync` stated. By
   tutti's own rules, an error type implements `std::error::Error` (`thiserror` or by
   hand), and a call never hands out a lower crate's object that skips the checks the
   call makes, so there is one way in. A method documented as answering `None`,
   `false` or "ignored" for one kind of its receiver, or an `unreachable!` that says
   two tags agree, is worth the two questions of the style guide's T19 before the tag
   or a split is accepted.
5. **Breaking changes.** Marked `!` in the title, the migration in "Breaking changes and
   migration", and the old shape deleted in the same pull request: no alias, shim or
   `#[deprecated]` twin. A rename or removal whose callers wait is recorded with its
   callers for one later bulk update.
6. **Documentation.** Every public item documented, with `# Errors` and `# Panics`
   where they apply and an example for an entry point; CHANGELOG.md has the change a
   user sees.
7. **Dependencies.** Justified in the description, at the latest stable release, pure
   Rust, `cargo xtask deny` clean, features additive, and `cargo xtask check-layout`
   holding.
8. **Performance.** A change on a hot path (the executor, a node's `process`, a DSP
   kernel) carries before-and-after numbers from the crate's benches.
9. **Platforms.** `cargo xtask check-windows` for shared code, macOS for AU and
   CoreMIDI, and a platform difference in one `cfg`-selected module where it can be.
10. **Scope.** One concern; the CLAUDE.md lines it makes false are updated in it; a
    change of the agreed plan is raised before merge, not after.
11. **Coherence.** One concept has one name and one type across the workspace (the
    units, the buffer views such as `Interleaved`, `Samples` for a count of frames,
    `Source` for audio, not events). The change adds no second way to do what an
    existing item does and duplicates no helper (`cargo xtask find` lists what exists). It
    uses the crate's constructor, error and module shapes. A new pattern replaces the
    old one everywhere by the end of its series. For each new trait method, hook, phase,
    setter or handle field, the reviewer names the fact it carries and finds every other
    entry that already delivers that fact; a second entry is a finding, even when it
    carries the fact to another place, time or thread.
12. **Idiomatic Rust.** `rustfmt` and `clippy -D warnings` clean; `?`, iterators and
    borrowing where they fit; generics and `impl Trait` as the guidelines advise; no
    `unwrap` or `expect` in library code except on a stated invariant; no `as` cast
    that can truncate or wrap silently; types that make a wrong state unwritable; a
    lint silenced only with `#[expect(.., reason = "..")]`, bar a test crate's or test
    suite's root `#![allow(.., reason = "..")]`.

### Landing

Pull requests land through a merge queue: once the review is recorded, CI is green and
no blocking finding is open, its author (or a maintainer) queues it with
`gh pr merge <number> --squash --auto`.
CI runs once more on the pull request merged with the latest `main`, and if that
passes it lands as one commit whose message is the title. There is no need to merge
`main` into a branch just to rerun CI.

## License

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in tutti by you, as defined in the Apache-2.0 license, shall be
dual licensed under MIT or Apache-2.0, without any additional terms or
conditions.
