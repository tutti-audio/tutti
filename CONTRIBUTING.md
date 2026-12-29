# Contributing to tutti

Bug reports, failing tests and pull requests are all welcome.
Everyone taking part follows the [code of conduct](CODE_OF_CONDUCT.md).

## Setup

```bash
git clone https://github.com/tutti-audio/tutti
```

The toolchain is pinned in `rust-toolchain.toml`, and rustup picks it up. A change to a part of the
engine goes to that part's repository; the [README](README.md) lists them.

## Building and testing

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked
cargo check --workspace --target wasm32-unknown-unknown --locked
cargo deny check
ci/check-revisions.sh Cargo.lock
python3 -I ci/check-serde-reach.py
```

On Linux, `--all-features` needs the headers of ALSA and PipeWire, and libclang: `libasound2-dev`,
`libpipewire-0.3-dev` and `libclang-dev` on Debian and Ubuntu.

## The rules

[`CLAUDE.md`](CLAUDE.md) holds the rules every change follows, and
[`docs/style-guide.md`](docs/style-guide.md) the library style. In short:

- A test asserts a spec property, an analytic figure or an invariant, and it
  can fail. A failing test is fixed at its cause, never weakened.
- Nothing allocates, locks or waits on the audio thread.
- Nothing here has `unsafe` code.
- A comment states what the code does and the invariant it holds, in the
  present tense.

## Pull requests

Make one change per pull request, and title it as a
[Conventional Commit](https://www.conventionalcommits.org/): `fix(graph): …`,
or `feat(session)!: …` for a breaking change. The description says what
changed and, for a breaking change, how to migrate.

### Review

A pull request is reviewed by someone other than its author before it is merged.
The reviewer reads the diff, this checklist and the plan it builds, not the author's
summary of it. How much review a change gets follows its risk:

- **No review:** a docs-only change, a rename or move the compiler checks,
  or a dependency bump with no code change. CI covers
  it.
- **One review:** every other pull request.
- **A second review** that reads only real-time safety: a change to what runs on the audio
  thread.

The reviewer reads what tools do not check. A fix for a blocking finding goes
back to the same reviewer; a fix for a nit or a follow-up is not reviewed again.
After two rounds, a finding that is not a correctness or soundness defect becomes a
follow-up. Keep a pull request under about 1,500 changed lines where you can.

The review is written in the description's "Review" section: the tier, who reviewed,
the commit they read, each finding marked blocking, follow-up or nit, and how it was
resolved. Once the review is recorded, CI is green and no blocking finding is open,
the author may merge the pull request; the maintainer can still stop or revert it.
The reviewer checks:

1. **Correctness.** The change does what it says; each new behaviour has a test that
   can fail, a bug fix has a test that failed before it, and no test was weakened.
2. **Soundness.** No `unsafe`. What needs it belongs in the crate below.
3. **Real time.** Nothing on the audio thread allocates, frees, locks or waits; a full
   queue is counted, never waited on, and a test covers the new path.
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
   where they apply and an example for an entry point.
7. **Dependencies.** Justified in the description, at the latest stable release, pure
   Rust, `cargo deny check` clean, features additive.
8. **Performance.** A change on a hot path carries before-and-after numbers.
9. **Platforms.** A platform difference is in one `cfg`-selected module where it can be.
10. **Scope.** One concern; the CLAUDE.md lines it makes false are updated in it; a
    change of the agreed plan is raised before merge, not after.
11. **Coherence.** One concept has one name and one type across the workspace (the
    units, the buffer views such as `Interleaved`, `Samples` for a count of frames,
    `Source` for audio, not events). The change adds no second way to do what an
    existing item does and duplicates no helper. It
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

Once the review is recorded, CI is green and no blocking finding is open, the author (or
a maintainer) merges the pull request with `gh pr merge <number> --squash`. It lands as
one commit whose message is the title, and CI runs once more on `main`. Merge `main` into
the branch first only if the two conflict, or if `main` changed something the pull request
uses.

## License

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in tutti by you, as defined in the Apache-2.0 license, shall be
dual licensed under MIT or Apache-2.0, without any additional terms or
conditions.
