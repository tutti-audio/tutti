//! `check-buffers`: a public item names audio with a fixed sample format only
//! as a row of [`LIST`].
//!
//! Audio in a public API is generic over `tutti_buffers::Sample` (or `Float`).
//! The gate lists every public site that is not, so the migration works
//! through the list row by row.
//!
//! **Where it reads.** Every `crates/*/src/**/*.rs`, comments and literals
//! blanked, except the `*-ffi` crates, `tests`, `benches` and `examples`
//! directories, `tests.rs` files and `#[cfg(test)]` items.
//!
//! **What a site is.** A public item whose text names, in its signature (up to
//! the `{` or `;`), a field's type, an enum variant's payload or a type
//! alias's right side:
//!
//! - a raw audio container: `[f64]` or `Vec<f64>` (this covers `&mut [f64]`,
//!   `Vec<Vec<f64>>`, `Box<[f64]>` and `&[&[f64]]`);
//! - a `tutti_buffers` view (`Interleaved`, `InterleavedMut`, `Planes`,
//!   `PlanesMut`, `Mono`, `MonoMut`, `StereoPlanes`) or `Wave` whose last
//!   generic argument is `f64`;
//! - one of those views with no sample argument (`Planes<'_>`, or a bare name
//!   not behind a path other than `tutti_buffers`), which relies on the `f32`
//!   default, inside an item whose own text and enclosing `impl`, `trait`,
//!   `struct` or `enum` header name neither `Sample` nor `Float`.
//!
//! The public items read are `pub fn`, `pub type`, the `pub` fields of a `pub
//! struct`, every variant payload of a `pub enum`, and the methods of a `pub
//! trait`. A `pub(crate)`, `pub(super)` or `pub(in ..)` item is not public.
//! A trait impl's methods are the trait's.
//!
//! **Keys.** `<file>::<item>`: a free item is `crates/a/src/x.rs::name`, a
//! method or trait method is `crates/a/src/x.rs::Owner::name` (`Owner` is the
//! last path segment of the innermost enclosing `impl`'s type, or the trait's
//! name), and a field or variant is `crates/a/src/x.rs::Type.member` (a tuple
//! field's member is its index). No line numbers. Items that share a key (an
//! `impl Foo<f32>` and an `impl Foo<f64>` each with `new`) share one row.
//!
//! An `f32` in a public signature is `check-width`'s (`width-baseline.txt`).
//!
//! **List.** [`LIST`] holds `<key>  <reason>` lines, `#` lines and blank lines
//! aside. The reason is `pending`, `ffi` or `not-audio: <why>`: a fixed sample
//! format on audio stays only where the item is not audio or the type is C
//! ABI, IPC or wire. A free-text `measured:` row is refused.
//! The gate fails on a site with no row, a row with no site, a row whose
//! reason is unknown or empty, and a key listed twice.
//!
//! **Blind spots.** The scan is lexical: it cannot see a type alias or
//! associated type that hides `f32`, a `pub const`/`static` holding samples, a
//! macro-generated item, a re-export, whether a `pub` item is reachable
//! from the crate root, or a raw slice that is not audio (a coefficient
//! table is a site too and is judged `not-audio`).

use super::lex::{find_word_from, matching, skipped_library};
use super::public_scan::{Site, scan_with, split_top, squash};
use super::ratchet;
use super::{Report, Tree};
use std::collections::{BTreeMap, BTreeSet};

/// The list of fixed sites, `<key>  <reason>` per line.
pub(crate) const LIST: &str = "xtask/buffers-fixed.txt";

/// The fewest source files a real run reads; fewer means the walk is broken.
/// It counts files, not sites: the list shrinks to zero as sites are fixed.
pub(super) const MIN_FILES: usize = 500;

const VIEWS: [&str; 7] = [
    "Interleaved",
    "InterleavedMut",
    "Planes",
    "PlanesMut",
    "Mono",
    "MonoMut",
    "StereoPlanes",
];

/// Owned audio buffers that carry no sample parameter yet; only an explicit
/// `f32`/`f64` argument names them fixed.
const OWNED: [&str; 1] = ["Wave"];

const RAW: [&str; 2] = ["[f64]", "Vec<f64>"];

/// What `text` names that is fixed: a raw `f64` container, a view with `f64`
/// spelled, or (when `generic` is false) a view that takes the default. An
/// `f32` is `check-width`'s, not a site here.
fn fixed(text: &str, generic: bool) -> Option<String> {
    let t = squash(text);
    if let Some(raw) = RAW.iter().find(|r| t.contains(**r)) {
        return Some((*raw).to_owned());
    }
    let b = t.as_bytes();
    for (names, owned) in [(&VIEWS[..], false), (&OWNED[..], true)] {
        for name in names {
            let mut from = 0;
            while let Some(at) = find_word_from(&t, name, from) {
                let end = at + name.len();
                from = end;
                let path = t[..at].strip_suffix("::");
                if path.is_some_and(|p| !p.ends_with("tutti_buffers")) {
                    continue;
                }
                let args = (b.get(end) == Some(&b'<'))
                    .then(|| matching(&t, end, b'<', b'>'))
                    .flatten()
                    .map(|close| &t[end + 1..close]);
                let last = args.and_then(|a| split_top(a).last().copied());
                match last {
                    Some("f64") => return Some(format!("{name}<_, f64>")),
                    Some(a) if !a.starts_with('\'') => {}
                    _ if owned || generic => {}
                    _ => return Some(format!("{name} with the default sample")),
                }
            }
        }
    }
    None
}

/// The public sites of one file's text.
fn scan(path: &str, src: &str) -> Vec<Site> {
    scan_with(path, src, &fixed)
}

/// The files the gate reads.
fn source_files(tree: &dyn Tree) -> Vec<String> {
    tree.files("crates", &skipped_library)
        .into_iter()
        .filter(|p| {
            let parts: Vec<&str> = p.split('/').collect();
            p.ends_with(".rs")
                && parts.get(2) == Some(&"src")
                && !parts[1].ends_with("-ffi")
                && parts.last() != Some(&"tests.rs")
                && !parts.contains(&"tests")
        })
        .collect()
}

/// Why `reason` is refused, or `None` when it is one of `allowed`: a bare kind
/// (`pending`, `ffi`) or `not-audio` with a `: <why>`.
/// The reason kinds that carry a judgement, written `<kind>: <why>` with a
/// non-empty why.
const JUDGED: [&str; 3] = ["not-audio", "not-interleave", "atomic"];

pub(super) fn reason_error(reason: &str, allowed: &[&str]) -> Option<String> {
    let (kind, why) = match reason.split_once(':') {
        Some((k, w)) => (k, Some(w.trim())),
        None => (reason, None),
    };
    let needs_why = JUDGED.contains(&kind);
    let ok = allowed.contains(&kind)
        && if needs_why {
            why.is_some_and(|w| !w.is_empty())
        } else {
            why.is_none()
        };
    if ok {
        return None;
    }
    let allowed = allowed
        .iter()
        .map(|k| {
            if JUDGED.contains(k) {
                format!("`{k}: <why>`")
            } else {
                (*k).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(if kind == "measured" {
        format!(
            "`measured:` is not a reason; a fixed sample format on audio stays only as one of {allowed}"
        )
    } else {
        format!("`{reason}` is not a reason; a reason is one of {allowed}")
    })
}

/// The reasons `LIST` accepts.
const KINDS: [&str; 3] = ["pending", "ffi", "not-audio"];

/// The list's rows, key to reason, read through the ratchet's row list.
fn read(tree: &dyn Tree) -> Result<BTreeMap<String, String>, Report> {
    let mut rows = BTreeMap::new();
    ratchet::read_rows(tree, "check-buffers", LIST, |at, line, errors| {
        let (key, reason) = match line.split_once(char::is_whitespace) {
            Some((k, r)) => (k, r.trim()),
            None => (line, ""),
        };
        if let Some(why) = reason_error(reason, &KINDS) {
            errors.push(format!("  {LIST}:{at}: `{key}`: {why}"));
        }
        if rows.insert(key.to_owned(), reason.to_owned()).is_some() {
            errors.push(format!("  {LIST}:{at}: `{key}` is listed twice"));
        }
        Some(())
    })?;
    Ok(rows)
}

pub(super) fn check(tree: &dyn Tree, min_files: usize) -> Report {
    let mut r = Report::default();
    let rows = match read(tree) {
        Ok(rows) => rows,
        Err(r) => return r,
    };
    let files = source_files(tree);
    if files.len() < min_files {
        r.fail(format!(
            "check-buffers: FAIL: {} source files read, at least {min_files} expected; the walk is broken",
            files.len()
        ));
        return r;
    }
    let mut sites: BTreeMap<String, String> = BTreeMap::new();
    for path in files {
        if let Some(src) = tree.read(&path) {
            for s in scan(&path, &src) {
                sites.entry(s.key).or_insert(s.why);
            }
        }
    }
    let unlisted: Vec<_> = sites.keys().filter(|k| !rows.contains_key(*k)).collect();
    let stale: BTreeSet<_> = rows.keys().filter(|k| !sites.contains_key(*k)).collect();
    if unlisted.is_empty() && stale.is_empty() {
        r.say("check-buffers: OK");
    } else {
        if !unlisted.is_empty() {
            r.fail(format!(
                "check-buffers: FAIL (a public item names audio with a fixed sample format; \
                 make it generic over Sample or Float, or add `<key>  <reason>` to {LIST}):"
            ));
            for k in unlisted {
                r.fail(format!("  {k}: names {}", sites[k]));
            }
        }
        if !stale.is_empty() {
            r.fail(format!(
                "check-buffers: FAIL (a row of {LIST} names no site; delete it):"
            ));
            for k in stale {
                r.fail(format!("  {k}"));
            }
        }
    }
    let mut by_reason: BTreeMap<&str, usize> = BTreeMap::new();
    for reason in rows.values() {
        let class = reason.split(':').next().unwrap_or(reason);
        *by_reason.entry(class).or_default() += 1;
    }
    let counts: Vec<String> = by_reason.iter().map(|(k, n)| format!("{n} {k}")).collect();
    r.say(format!(
        "check-buffers: {} sites, {} rows in {LIST} ({})",
        sites.len(),
        rows.len(),
        counts.join(", ")
    ));
    r
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Mem, run_gate};
    use super::*;

    const F: &str = "crates/a/src/lib.rs";

    fn keys(src: &str) -> Vec<String> {
        scan(F, src).into_iter().map(|s| s.key).collect()
    }

    #[test]
    fn a_site_with_no_row_fails_and_names_what_it_holds() {
        let r = run_gate(
            |t| check(t, 0),
            &[(LIST, ""), (F, "pub fn gain(x: &mut [f64]) {}\n")],
        );
        assert_eq!(
            r.findings[1..],
            ["  crates/a/src/lib.rs::gain: names [f64]"]
        );
    }

    #[test]
    fn a_listed_site_passes_with_its_count() {
        let r = run_gate(
            |t| check(t, 0),
            &[
                (LIST, "crates/a/src/lib.rs::gain  pending\n"),
                (F, "pub fn gain(x: &mut [f64]) {}\n"),
            ],
        );
        assert!(r.passed());
        assert_eq!(
            r.out[1],
            "check-buffers: 1 sites, 1 rows in xtask/buffers-fixed.txt (1 pending)"
        );
    }

    #[test]
    fn a_row_with_no_site_is_stale_and_fails() {
        let r = run_gate(
            |t| check(t, 0),
            &[
                (LIST, "crates/a/src/lib.rs::gone  pending\n"),
                (F, "pub fn f() {}\n"),
            ],
        );
        assert!(!r.passed());
        assert_eq!(r.findings[1..], ["  crates/a/src/lib.rs::gone"]);
    }

    #[test]
    fn a_free_text_measured_an_unknown_or_unreasoned_reason_fails() {
        for reason in [
            "",
            "later",
            "session-f64",
            "measured: the spec fixes f64",
            "measured:",
            "not-audio",
            "not-audio:  ",
            "spec-f32:",
            "pending: soon",
            "ffi: wire",
            "not-audio :x",
        ] {
            let list = format!("crates/a/src/lib.rs::gain  {reason}\n");
            let r = run_gate(
                |t| check(t, 0),
                &[(LIST, &list), (F, "pub fn gain(x: &[f64]) {}\n")],
            );
            assert!(!r.passed(), "reason {reason:?}");
            assert!(r.findings[0].contains("malformed"));
        }
        for reason in ["pending", "ffi", "not-audio: a magnitude spectrum"] {
            let list = format!("crates/a/src/lib.rs::gain  {reason}\n");
            assert!(
                run_gate(
                    |t| check(t, 0),
                    &[(LIST, &list), (F, "pub fn gain(x: &[f64]) {}\n")]
                )
                .passed(),
                "{reason}"
            );
        }
        let r = run_gate(
            |t| check(t, 0),
            &[
                (LIST, "crates/a/src/lib.rs::gain  measured: x\n"),
                (F, "pub fn gain(x: &[f64]) {}\n"),
            ],
        );
        assert!(r.findings[1].contains("not-audio"), "{:?}", r.findings);
    }

    #[test]
    fn a_row_listed_twice_fails() {
        let r = run_gate(
            |t| check(t, 0),
            &[
                (
                    LIST,
                    "crates/a/src/lib.rs::g  ffi\ncrates/a/src/lib.rs::g  pending\n",
                ),
                (F, "pub fn g(x: &[f64]) {}\n"),
            ],
        );
        assert!(r.findings[1].ends_with("is listed twice"));
    }

    #[test]
    fn an_f32_is_width_s_not_a_site() {
        let src = "pub fn a(x: &mut [f32]) {}\npub fn b(x: Interleaved<'_, f32>) {}\n\
                   pub struct S { pub v: Vec<f32> }\npub fn c() -> Wave<f32> { todo!() }\n";
        assert!(keys(src).is_empty());
    }

    #[test]
    fn a_missing_list_fails() {
        assert!(!check(&Mem::with(&[(F, "pub fn f() {}\n")]), 0).passed());
    }

    #[test]
    fn a_walk_that_reads_too_few_files_fails() {
        let r = check(&Mem::with(&[(LIST, ""), (F, "pub fn f() {}\n")]), 2);
        assert!(r.findings[0].contains("the walk is broken"));
    }

    #[test]
    fn a_generic_item_is_not_a_site() {
        let src = "pub fn f<S: Sample>(x: Interleaved<'_, S>) {}\n\
                   pub fn g<S: Float>(x: PlanesMut<'_>) {}\n\
                   pub fn h<S>(x: Mono<'_>) where S: tutti_buffers::Sample {}\n\
                   impl<S: Sample> Foo<S> { pub fn k(&self, x: Planes<'_>) {} }\n\
                   pub struct W<'a, S: Sample> { pub p: Planes<'a> }\n";
        assert!(keys(src).is_empty());
    }

    #[test]
    fn a_view_with_the_sample_spelled_f64_or_f64_is_a_site_even_when_generic() {
        let src = "pub fn a(x: Interleaved<'_, f64>) {}\n\
                   pub fn b<S: Sample>(x: Mono<'a, f64>) {}\n\
                   pub fn c(x: tutti_buffers::Planes<'_, f64>) {}\n\
                   pub fn d() -> Wave<f64> { todo!() }\n";
        assert_eq!(keys(src), ["a", "b", "c", "d"].map(|n| format!("{F}::{n}")));
    }

    #[test]
    fn a_view_with_no_sample_argument_in_a_plain_item_is_a_site() {
        let src = "pub fn a(x: Interleaved<'_>) {}\n\
                   pub fn b(x: &mut StereoPlanes<'_>) {}\n\
                   pub fn c(x: Mono) {}\n\
                   pub fn d(x: Wave) {}\n\
                   pub fn e(x: Planes<'_, S>) {}\n\
                   pub fn f(x: ChannelLayout::Mono) {}\n";
        assert_eq!(keys(src), ["a", "b", "c"].map(|n| format!("{F}::{n}")));
    }

    #[test]
    fn every_raw_audio_container_is_a_site() {
        let src = "pub fn a(x: &[f64]) {}\npub fn b(x: &mut [f64]) {}\n\
                   pub fn c() -> Vec<f64> {}\npub fn d(x: Vec<Vec<f64>>) {}\n\
                   pub fn e(x: &[&[f64]]) {}\npub fn f(x: &mut [&mut [f64]]) {}\n\
                   pub fn g(x: Box<[f64]>) {}\npub fn h(x: &[ f64 ]) {}\n\
                   pub fn i(x: &[u8], y: [f64; 4]) {}\n";
        assert_eq!(
            keys(src),
            ["a", "b", "c", "d", "e", "f", "g", "h"].map(|n| format!("{F}::{n}"))
        );
    }

    #[test]
    fn a_non_public_item_is_not_a_site() {
        let src = "pub(crate) fn a(x: &[f64]) {}\npub(super) fn b(x: &[f64]) {}\n\
                   fn c(x: &[f64]) {}\npub(in crate::m) fn d(x: &[f64]) {}\n\
                   pub struct S { pub(crate) x: Vec<f64>, y: Vec<f64> }\n\
                   pub(crate) trait T { fn t(&self, x: &[f64]); }\n\
                   impl Tr for S { fn p(&self, x: &[f64]) {} }\n";
        assert!(keys(src).is_empty());
    }

    #[test]
    fn a_test_module_and_a_test_file_are_skipped() {
        let mem = Mem::with(&[
            (LIST, ""),
            (
                F,
                "#[cfg(test)]\nmod tests { pub fn t(x: &[f64]) {} }\n#[cfg(test)]\nuse x::*;\n",
            ),
            ("crates/a/src/tests.rs", "pub fn t(x: &[f64]) {}\n"),
            ("crates/a/src/m/tests/x.rs", "pub fn t(x: &[f64]) {}\n"),
            ("crates/a/tests/x.rs", "pub fn t(x: &[f64]) {}\n"),
            ("crates/a/benches/x.rs", "pub fn t(x: &[f64]) {}\n"),
            ("crates/a-ffi/src/lib.rs", "pub fn t(x: &[f64]) {}\n"),
            ("testing/b/src/lib.rs", "pub fn t(x: &[f64]) {}\n"),
        ]);
        assert!(check(&mem, 0).passed());
    }

    #[test]
    fn a_signature_over_several_lines_is_one_site() {
        let src = "pub fn process(\n    &mut self,\n    // the block\n    input: &[f64],\n    out: &mut [f64],\n) -> usize {\n    0\n}\n";
        assert_eq!(keys(src), [format!("{F}::process")]);
    }

    #[test]
    fn a_word_in_a_comment_or_string_is_not_a_site() {
        let src = "/// Takes `&[f64]`.\npub fn f() { let s = \"pub fn g(x: &[f64]) {}\"; }\n";
        assert!(keys(src).is_empty());
    }

    #[test]
    fn a_method_is_keyed_by_its_impl_type_and_a_trait_method_by_its_trait() {
        let src = "impl<T> Engine<T> { pub fn process(&self, x: &[f64]) {} }\n\
                   impl Source for Engine { fn pull(&mut self, x: &mut [f64]) {} }\n\
                   impl dyn Node { pub fn raw(&self, x: &[f64]) {} }\n\
                   pub trait Sink {\n    fn push(&mut self, x: &[f64]);\n    fn ok(&self);\n    \
                   fn dflt(&self, x: &[f64]) { let f: fn(f64) = g; }\n}\n";
        assert_eq!(
            keys(src),
            ["Engine::process", "Node::raw", "Sink::push", "Sink::dflt"]
                .map(|n| format!("{F}::{n}"))
        );
    }

    #[test]
    fn a_public_field_variant_and_alias_are_sites_and_a_private_one_is_not() {
        let src = "pub struct S { pub a: Vec<f64>, b: Vec<f64>, pub c: u8 }\n\
                   pub struct T(pub Vec<f64>, Vec<f64>);\n\
                   pub enum E { A(Vec<f64>), B { x: &'static [f64] }, C }\n\
                   pub type P = Vec<Vec<f64>>;\n\
                   pub type Q = u8;\n";
        assert_eq!(
            keys(src),
            ["S.a", "T.0", "E.A", "E.B", "P"].map(|n| format!("{F}::{n}"))
        );
    }

    #[test]
    fn items_that_share_a_key_share_one_row() {
        let src = "impl Foo<f64> { pub fn new(x: &[f64]) {} }\nimpl Foo<f64> { pub fn new(x: &[f64]) {} }\n";
        let r = run_gate(
            |t| check(t, 0),
            &[(LIST, "crates/a/src/lib.rs::Foo::new  pending\n"), (F, src)],
        );
        assert!(r.passed());
    }
}
