//! `find <words..>`: every item of the workspace about a concept, so a new type,
//! function or macro is written only when none exists.
//!
//! Backs the local `find` recipe; it is not a gate. `crates/*/src/**/*.rs` and
//! `testing/*/src/**/*.rs` are read with comments and literals blanked (doc
//! comments kept), a `#[cfg(test)]` item and a generated file (`bindings.rs`,
//! `@generated`) are skipped, and each declaration is one [`Item`]: `fn`,
//! `struct`, `enum`, `union`, `trait`, `type`, `const`, `static`, `mod`,
//! `macro_rules!` and `impl` blocks, and a module-level macro invocation (`ranged!(..)`,
//! `midi_set! { .. }`) with its arguments, since it declares items the scan cannot
//! see. A method carries its owner type; a method of a trait impl is not listed (the
//! trait declares it), an item inside a function or macro body is local and not
//! listed, and a file a `#[cfg(test)] mod x;` declares is skipped.
//!
//! A query is words, split like names: `OffMainWait` is off, main, wait and
//! `recv_timeout` is recv, timeout, each stemmed (a trailing `ies`, `ing`, `ed`,
//! `es` or `s` goes). An item matches on its name, its owner's name and the first
//! paragraph of its doc. A match ranks by whether the name holds every query word,
//! some of them, or only the doc does. Within a rank a definition (type, trait,
//! macro) comes before a method, then more matched words (name, doc and the file's
//! `//!` doc) before fewer, more in the item's own name, public before private, then
//! crate and place.

use super::Tree;
use super::lex::{blank_keeping_docs, is_test_file, skipped, test_ranges, word};
use std::collections::BTreeSet;

/// What a declaration is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Fn,
    Struct,
    Enum,
    Trait,
    Alias,
    Const,
    Static,
    Mod,
    Macro,
    /// A macro invocation that declares items (`ranged!(..)`).
    Call,
    Impl,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Fn => "fn",
            Kind::Struct => "struct",
            Kind::Enum => "enum",
            Kind::Trait => "trait",
            Kind::Alias => "type",
            Kind::Const => "const",
            Kind::Static => "static",
            Kind::Mod => "mod",
            Kind::Macro => "macro",
            Kind::Call => "call",
            Kind::Impl => "impl",
        }
    }
}

/// One declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Item {
    pub(super) krate: String,
    pub(super) file: String,
    pub(super) line: usize,
    /// `pub`, `pub(crate)`, `priv`, or `-` for an impl block.
    pub(super) vis: String,
    pub(super) kind: Kind,
    pub(super) name: String,
    /// The type (or trait) a method or associated const belongs to.
    pub(super) owner: Option<String>,
    /// An fn's signature on one line.
    pub(super) sig: Option<String>,
    /// The first paragraph of the doc, on one line.
    pub(super) doc: String,
    /// The first paragraph of the file's `//!` doc: what the neighbours are about.
    pub(super) file_doc: std::rc::Rc<str>,
}

impl Item {
    fn public(&self) -> bool {
        self.vis == "pub"
    }
}

/// A query: its stemmed words and its filters.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Query {
    pub(super) words: Vec<String>,
    pub(super) kind: Option<KindFilter>,
    pub(super) krate: Option<String>,
    pub(super) all: bool,
}

/// What `--kind` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum KindFilter {
    Type,
    Fn,
    Trait,
    Macro,
    Impl,
}

impl KindFilter {
    fn admits(self, k: Kind) -> bool {
        match self {
            // A macro invocation often declares the types (`midi_set!`, `ranged!`).
            KindFilter::Type => matches!(k, Kind::Struct | Kind::Enum | Kind::Alias | Kind::Call),
            KindFilter::Fn => k == Kind::Fn,
            KindFilter::Trait => k == Kind::Trait,
            KindFilter::Macro => matches!(k, Kind::Macro | Kind::Call),
            KindFilter::Impl => k == Kind::Impl,
        }
    }
}

impl Query {
    /// `<words..> [--kind type|fn|trait|macro|impl] [--crate <name>] [--all]`.
    pub(super) fn parse(args: &[String]) -> Result<Query, String> {
        let mut q = Query::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
                _ => (a.as_str(), None),
            };
            match flag {
                "--all" => q.all = true,
                "--kind" | "--crate" => {
                    let v = inline
                        .or_else(|| it.next().cloned())
                        .ok_or_else(|| format!("`{flag}` takes a value"))?;
                    if flag == "--crate" {
                        q.krate = Some(v);
                    } else {
                        q.kind = Some(match v.as_str() {
                            "type" => KindFilter::Type,
                            "fn" => KindFilter::Fn,
                            "trait" => KindFilter::Trait,
                            "macro" => KindFilter::Macro,
                            "impl" => KindFilter::Impl,
                            _ => {
                                return Err(format!(
                                    "`--kind {v}`: one of type, fn, trait, macro, impl"
                                ));
                            }
                        });
                    }
                }
                f if f.starts_with("--") => return Err(format!("unknown option `{f}`")),
                _ => {
                    for t in tokens(a) {
                        if !q.words.contains(&t) {
                            q.words.push(t);
                        }
                    }
                }
            }
        }
        if q.words.is_empty() {
            return Err("`find` takes words: `cargo xtask find deadline timeout`".to_owned());
        }
        Ok(q)
    }

    fn in_crate(&self, krate: &str) -> bool {
        self.krate
            .as_deref()
            .is_none_or(|c| c == krate || format!("tutti-{c}") == krate)
    }
}

/// Words too common to say what an item is about.
const STOP: &[&str] = &[
    "the", "an", "of", "to", "in", "is", "and", "or", "for", "on", "it", "as", "by", "be", "with",
    "that", "this", "at", "from", "are", "its", "if", "not", "no", "when", "which",
];

/// The stem of a lowercase word: a trailing `ies`, `ing`, `ed`, `es` or `s` is
/// removed (`ies` becomes `y`; a doubled final consonant after `ing`/`ed` goes).
pub(super) fn stem(w: &str) -> String {
    let n = w.len();
    let undouble = |s: &str| {
        let b = s.as_bytes();
        match b {
            [.., x, y] if x == y && !matches!(x, b'l' | b's' | b'z' | b'a' | b'e' | b'o') => {
                s[..s.len() - 1].to_owned()
            }
            _ => s.to_owned(),
        }
    };
    if n > 4
        && let Some(r) = w.strip_suffix("ies")
    {
        format!("{r}y")
    } else if n > 5
        && let Some(r) = w.strip_suffix("ing")
    {
        undouble(r)
    } else if n > 4
        && let Some(r) = w.strip_suffix("ed")
    {
        undouble(r)
    } else if n > 4 && w.ends_with("es") && w[..n - 2].ends_with(['s', 'x', 'z', 'h']) {
        w[..n - 2].to_owned()
    } else if n > 3 && w.ends_with('s') && !w.ends_with("ss") {
        w[..n - 1].to_owned()
    } else {
        w.to_owned()
    }
}

/// The stemmed lowercase words of a name or a sentence: split at anything that is
/// not a letter or digit and at a case change (`MIDIChannel` is midi, channel).
pub(super) fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for run in text.split(|c: char| !c.is_alphanumeric()) {
        let c: Vec<char> = run.chars().collect();
        let mut start = 0;
        for i in 1..=c.len() {
            let cut = i == c.len()
                || (c[i].is_uppercase()
                    && (c[i - 1].is_lowercase()
                        || c[i - 1].is_ascii_digit()
                        || (c[i - 1].is_uppercase()
                            && c.get(i + 1).is_some_and(|n| n.is_lowercase()))));
            if cut {
                let w: String = c[start..i].iter().collect::<String>().to_lowercase();
                if w.len() >= 2 && !STOP.contains(&w.as_str()) {
                    out.push(stem(&w));
                }
                start = i;
            }
        }
    }
    out
}

/// The first sentence of a doc paragraph, at most 110 characters.
pub(super) fn first_sentence(doc: &str) -> String {
    let doc = doc.trim();
    let mut end = doc.len();
    for (i, _) in doc.match_indices(". ") {
        let head = &doc[..i];
        if head.ends_with("e.g") || head.ends_with("i.e") || head.ends_with("etc") {
            continue;
        }
        end = i + 1;
        break;
    }
    let s = &doc[..end];
    if s.chars().count() > 110 {
        let cut: String = s.chars().take(107).collect();
        format!("{}...", cut.trim_end())
    } else {
        s.to_owned()
    }
}

/// What a frame of enclosing braces makes of the items inside it.
#[derive(Debug, Clone)]
enum FrameKind {
    /// A function, macro or type body: nothing in it is listed.
    Skip,
    /// An `impl Trait for Type` body: its methods belong to the trait.
    TraitImpl,
    /// An inherent impl or a trait body: its fns and consts have this owner.
    Owner { name: String, vis: String },
    /// An inline module.
    Module,
}

struct Frame {
    inside: usize,
    kind: FrameKind,
}

fn first_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let n = s.bytes().take_while(|&b| word(b)).count();
    (&s[..n], &s[n..])
}

/// `pub`, `pub(crate)` or `priv`, and the text after it.
fn split_vis(s: &str) -> (String, &str) {
    let Some(rest) = s.strip_prefix("pub") else {
        return ("priv".to_owned(), s);
    };
    if rest.starts_with('(') {
        if let Some(close) = rest.find(')') {
            let vis: String = format!("pub{}", &rest[..=close])
                .split_whitespace()
                .collect();
            return (vis, rest[close + 1..].trim_start());
        }
    } else if rest.starts_with(char::is_whitespace) {
        return ("pub".to_owned(), rest.trim_start());
    }
    ("priv".to_owned(), s)
}

/// The text of an item from line `i` up to its first `{` or `;` outside
/// parentheses and brackets, on one line, the line it ends on and that character.
fn header(lines: &[&str], i: usize) -> (String, usize, Option<char>) {
    let mut text = String::new();
    let mut nest = 0usize;
    for (j, line) in lines.iter().enumerate().skip(i).take(60) {
        for c in line.chars() {
            match c {
                '(' | '[' => nest += 1,
                ')' | ']' => nest = nest.saturating_sub(1),
                '{' | ';' if nest == 0 => return (clean(&text), j, Some(c)),
                _ => {}
            }
            text.push(c);
        }
        text.push(' ');
    }
    (clean(&text), i, None)
}

/// `text` with runs of whitespace as one space and no space inside brackets.
fn clean(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(", )", ")")
        .replace(",)", ")")
}

/// The name a type expression starts with: `&mut Item<T>` is `Item`.
fn base_name(ty: &str) -> String {
    let ty = ty.trim().trim_start_matches(['&', '*']);
    let ty = ty
        .strip_prefix("mut ")
        .or_else(|| ty.strip_prefix("const "))
        .unwrap_or(ty);
    let path: String = ty
        .chars()
        .take_while(|&c| c.is_alphanumeric() || c == '_' || c == ':')
        .collect();
    path.rsplit("::").next().unwrap_or_default().to_owned()
}

/// `s` without a leading balanced `<..>` group.
fn skip_generics(s: &str) -> &str {
    let s = s.trim_start();
    if !s.starts_with('<') {
        return s;
    }
    let mut depth = 0;
    let mut prev = ' ';
    for (i, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev != '-' => {
                depth -= 1;
                if depth == 0 {
                    return s[i + 1..].trim_start();
                }
            }
            _ => {}
        }
        prev = c;
    }
    s
}

/// The line after the attribute that starts on line `i`.
fn after_attr(lines: &[&str], i: usize) -> usize {
    let mut depth = 0i32;
    for (j, line) in lines.iter().enumerate().skip(i) {
        for c in line.chars() {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return j + 1;
        }
    }
    lines.len()
}

/// The first paragraph of a file's leading `//!` doc.
fn inner_doc(text: &str) -> String {
    let mut para: Vec<&str> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(d) = t.strip_prefix("//!") {
            if d.trim().is_empty() && !para.is_empty() {
                break;
            }
            if !d.trim().is_empty() {
                para.push(d.trim());
            }
        } else if !(t.is_empty() || t.starts_with("#!") || t.starts_with("//")) {
            break;
        }
    }
    para.join(" ")
}

/// The file a `mod name;` in `file` declares, when the tree has it.
fn module_file(tree: &dyn Tree, file: &str, name: &str) -> Option<(String, String)> {
    let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
    let stem = file
        .rsplit('/')
        .next()
        .unwrap_or(file)
        .trim_end_matches(".rs");
    let base = if matches!(stem, "lib" | "main" | "mod") {
        dir.to_owned()
    } else {
        format!("{dir}/{stem}")
    };
    [format!("{base}/{name}.rs"), format!("{base}/{name}/mod.rs")]
        .into_iter()
        .find_map(|p| tree.read(&p).map(|t| (p, t)))
}

/// A macro invocation at module level (`ranged!(..)`, `midi_set! { .. }`): the
/// macro's name, its arguments on one line (cut at 100 characters), the first
/// paragraph of the docs inside them and the line it ends on. `h` is the header
/// of a line that ends on line `end`.
fn invocation(
    lines: &[&str],
    depth: &[usize],
    end: usize,
    h: &str,
) -> Option<(String, String, String, usize)> {
    let (path, rest) = h.split_at(
        h.find(|c: char| !(word(c as u8) || c == ':'))
            .unwrap_or(h.len()),
    );
    let name = path.rsplit("::").next().filter(|n| !n.is_empty())?;
    let args = rest.strip_prefix('!')?.trim();
    let (body, last) = if args.is_empty() {
        // The first line back at this depth follows the closing brace's line.
        let after = (end + 1..lines.len()).find(|&k| depth[k] <= depth[end])?;
        (lines[end + 1..after - 1].to_vec(), after - 1)
    } else {
        (vec![args], end)
    };
    let docs: Vec<&str> = body
        .iter()
        .filter_map(|l| l.trim_start().strip_prefix("///").map(str::trim))
        .collect();
    let doc = docs
        .split(|l| l.is_empty())
        .next()
        .unwrap_or_default()
        .join(" ");
    let code: Vec<&str> = body
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("///") || t.starts_with('#'))
        })
        .copied()
        .collect();
    let args = clean(&code.join(" "));
    let args = if args.chars().count() > 100 {
        format!(
            "{}...",
            args.chars().take(97).collect::<String>().trim_end()
        )
    } else {
        args
    };
    Some((format!("{name}!"), args, doc, last))
}

fn keyword(k: &str) -> Option<Kind> {
    Some(match k {
        "fn" => Kind::Fn,
        "struct" | "union" => Kind::Struct,
        "enum" => Kind::Enum,
        "trait" => Kind::Trait,
        "type" => Kind::Alias,
        "const" => Kind::Const,
        "static" => Kind::Static,
        "mod" => Kind::Mod,
        "impl" => Kind::Impl,
        "macro_rules" => Kind::Macro,
        _ => return None,
    })
}

/// The declarations of one file, and the files of the `#[cfg(test)] mod x;` it holds.
pub(super) fn scan(
    tree: &dyn Tree,
    krate: &str,
    file: &str,
    text: &str,
) -> (Vec<Item>, Vec<String>) {
    let mut test_files = Vec::new();
    let file_doc: std::rc::Rc<str> = inner_doc(text).into();
    let code = blank_keeping_docs(text);
    let tests = test_ranges(&code);
    let lines: Vec<&str> = code.lines().collect();
    let mut offset = Vec::with_capacity(lines.len());
    let mut depth = Vec::with_capacity(lines.len());
    let (mut at, mut d) = (0usize, 0usize);
    for l in &lines {
        offset.push(at);
        depth.push(d);
        at += l.len() + 1;
        if !l.trim_start().starts_with("///") {
            for c in l.chars() {
                match c {
                    '{' => d += 1,
                    '}' => d = d.saturating_sub(1),
                    _ => {}
                }
            }
        }
    }
    let mut out = Vec::new();
    if file.ends_with("/lib.rs") {
        out.push(Item {
            krate: krate.to_owned(),
            file: file.to_owned(),
            line: 1,
            vis: "pub".to_owned(),
            kind: Kind::Mod,
            name: krate.to_owned(),
            owner: None,
            sig: None,
            doc: file_doc.to_string(),
            file_doc: file_doc.clone(),
        });
    }
    let mut frames: Vec<Frame> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        while frames.last().is_some_and(|f| depth[i] < f.inside) {
            frames.pop();
        }
        if let Some(d) = t.strip_prefix("///") {
            pending.push(d.trim().to_owned());
            i += 1;
            continue;
        }
        if t.is_empty() {
            pending.clear();
            i += 1;
            continue;
        }
        if t.starts_with("#[") || t.starts_with("#![") {
            i = after_attr(&lines, i);
            continue;
        }
        let doc: String = {
            let mut para = Vec::new();
            for l in std::mem::take(&mut pending) {
                if l.is_empty() && !para.is_empty() {
                    break;
                }
                if !l.is_empty() {
                    para.push(l);
                }
            }
            para.join(" ")
        };
        let at = offset[i] + (lines[i].len() - t.len());
        let in_tests = tests.iter().any(|&(s, e)| s <= at && at <= e);
        if in_tests
            && let Some(name) = t
                .strip_prefix("pub ")
                .unwrap_or(t)
                .strip_prefix("mod ")
                .and_then(|r| r.trim().strip_suffix(';'))
            && let Some((path, _)) = module_file(tree, file, name.trim())
        {
            test_files.push(path);
        }
        let hidden = in_tests
            || frames
                .iter()
                .any(|f| matches!(f.kind, FrameKind::Skip | FrameKind::TraitImpl));
        if hidden {
            i += 1;
            continue;
        }
        let (h, end, term) = header(&lines, i);
        let (vis, mut rest) = split_vis(&h);
        let sig_start = rest;
        loop {
            let (w, after) = first_word(rest);
            match w {
                "async" | "unsafe" | "default" => rest = after.trim_start(),
                "extern" => {
                    let a = after.trim_start();
                    rest = match a.strip_prefix('"').and_then(|r| r.find('"')) {
                        Some(q) => a[q + 2..].trim_start(),
                        None => a,
                    };
                }
                "const" if matches!(first_word(after).0, "fn" | "async" | "unsafe" | "extern") => {
                    rest = after.trim_start();
                }
                _ => break,
            }
        }
        let (kw, after) = first_word(rest);
        let Some(kind) = keyword(kw) else {
            if let Some((name, args, body_doc, last)) = invocation(&lines, &depth, end, &h) {
                out.push(Item {
                    krate: krate.to_owned(),
                    file: file.to_owned(),
                    line: i + 1,
                    vis: "-".to_owned(),
                    kind: Kind::Call,
                    name,
                    owner: None,
                    sig: Some(args),
                    doc: if doc.is_empty() { body_doc } else { doc },
                    file_doc: file_doc.clone(),
                });
                i = last + 1;
            } else {
                i += 1;
            }
            continue;
        };
        let owner_frame = frames.last().and_then(|f| match &f.kind {
            FrameKind::Owner { name, vis } => Some((name.clone(), vis.clone())),
            _ => None,
        });
        let mut after = after.trim_start();
        if kind == Kind::Macro {
            match after.strip_prefix('!') {
                Some(a) => after = a.trim_start(),
                None => {
                    i += 1;
                    continue;
                }
            }
        }
        if matches!(kind, Kind::Static | Kind::Const) {
            after = after.strip_prefix("mut ").unwrap_or(after);
        }
        let (ident, _) = first_word(after);
        let (name, frame) = match kind {
            Kind::Impl => {
                let body = skip_generics(after);
                let body = body.split(" where ").next().unwrap_or(body).trim();
                let (tr, ty) = match body.split_once(" for ") {
                    Some((t, y)) => (Some(t.trim()), y.trim()),
                    None => (None, body),
                };
                let name = tr.map_or_else(|| ty.to_owned(), |t| format!("{t} for {ty}"));
                let kind = if tr.is_some() {
                    FrameKind::TraitImpl
                } else {
                    FrameKind::Owner {
                        name: base_name(ty),
                        vis: "-".to_owned(),
                    }
                };
                (name, kind)
            }
            _ => {
                if ident.is_empty() || (ident == "_" && kind == Kind::Const) {
                    i += 1;
                    continue;
                }
                let frame = match kind {
                    Kind::Trait => FrameKind::Owner {
                        name: ident.to_owned(),
                        vis: vis.clone(),
                    },
                    Kind::Mod => FrameKind::Module,
                    _ => FrameKind::Skip,
                };
                (ident.to_owned(), frame)
            }
        };
        if kind == Kind::Alias && owner_frame.is_some() {
            i = end + 1;
            continue;
        }
        let owned = matches!(kind, Kind::Fn | Kind::Const) && owner_frame.is_some();
        let doc = if kind == Kind::Mod && term == Some(';') && doc.is_empty() {
            module_file(tree, file, &name).map_or_else(String::new, |(_, t)| inner_doc(&t))
        } else {
            doc
        };
        let sig = (kind == Kind::Fn).then(|| {
            let s = sig_start.split(" where ").next().unwrap_or(sig_start);
            s.replace(" \" \"", "")
        });
        out.push(Item {
            krate: krate.to_owned(),
            file: file.to_owned(),
            line: i + 1,
            vis: match (&owner_frame, kind) {
                (Some((_, v)), Kind::Fn | Kind::Const) if vis == "priv" && v != "-" => v.clone(),
                _ if kind == Kind::Impl => "-".to_owned(),
                _ => vis,
            },
            kind,
            name,
            owner: owned.then(|| owner_frame.map(|o| o.0)).flatten(),
            sig,
            doc,
            file_doc: file_doc.clone(),
        });
        if term == Some('{') {
            frames.push(Frame {
                inside: depth[end] + 1,
                kind: frame,
            });
        }
        i = end + 1;
    }
    (out, test_files)
}

/// Whether a file is machine-written: `bindings.rs` or one that says `@generated`.
fn generated(file: &str, text: &str) -> bool {
    file.ends_with("/bindings.rs")
        || text
            .lines()
            .take(5)
            .any(|l| l.contains("@generated") || l.contains("automatically generated"))
}

/// Every item under `crates/*/src` and `testing/*/src`.
pub(super) fn collect(tree: &dyn Tree) -> Vec<Item> {
    let mut items = Vec::new();
    let mut test_files = BTreeSet::new();
    for root in ["crates", "testing"] {
        for path in tree.files(root, &skipped) {
            let Some((krate, rest)) = path
                .strip_prefix(root)
                .and_then(|p| p.strip_prefix('/'))
                .and_then(|p| p.split_once('/'))
            else {
                continue;
            };
            if !path.ends_with(".rs") || !rest.starts_with("src/") || is_test_file(&path) {
                continue;
            }
            if let Some(text) = tree.read(&path)
                && !generated(&path, &text)
            {
                let (found, tests) = scan(tree, krate, &path, &text);
                items.extend(found);
                test_files.extend(tests);
            }
        }
    }
    // A test module's file, and the files below it, hold no library item.
    let test_dirs: Vec<String> = test_files
        .iter()
        .map(|f| format!("{}/", f.trim_end_matches("/mod.rs").trim_end_matches(".rs")))
        .collect();
    items.retain(|i| {
        !test_files.contains(&i.file) && !test_dirs.iter().any(|d| i.file.starts_with(d))
    });
    items
}

/// One match: the item and how it ranks (lower is better).
#[derive(Debug)]
pub(super) struct Hit<'a> {
    pub(super) item: &'a Item,
    rank: u8,
    own: usize,
    total: usize,
}

impl<'a> Hit<'a> {
    /// The order of hits: rank, a definition before a method, the words matched
    /// anywhere, then those in the item's own name, public before private, and
    /// the crate and place.
    fn key(
        &self,
    ) -> (
        u8,
        u8,
        std::cmp::Reverse<usize>,
        std::cmp::Reverse<usize>,
        bool,
        bool,
        &'a str,
        &'a str,
        usize,
    ) {
        let it = self.item;
        let shape = match it.kind {
            Kind::Struct | Kind::Enum | Kind::Trait | Kind::Alias | Kind::Macro | Kind::Call => 0,
            Kind::Const | Kind::Static => 1,
            Kind::Fn => 2,
            Kind::Mod => 3,
            Kind::Impl => 4,
        };

        (
            self.rank,
            shape,
            std::cmp::Reverse(self.total),
            std::cmp::Reverse(self.own),
            it.kind == Kind::Call,
            !it.public(),
            it.krate.as_str(),
            it.file.as_str(),
            it.line,
        )
    }
}

impl Query {
    /// How `item` matches, or `None` when a filter excludes it or no word matches.
    fn hit<'a>(&self, item: &'a Item) -> Option<Hit<'a>> {
        if !self.in_crate(&item.krate) || self.kind.is_some_and(|k| !k.admits(item.kind)) {
            return None;
        }
        let mut own: BTreeSet<String> = tokens(&item.name).into_iter().collect();
        if item.kind == Kind::Call {
            own.extend(tokens(item.sig.as_deref().unwrap_or_default()));
        }
        let owner: BTreeSet<String> = item
            .owner
            .as_deref()
            .map(tokens)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let doc: BTreeSet<String> = tokens(&item.doc).into_iter().collect();
        let file_doc: BTreeSet<String> = tokens(&item.file_doc).into_iter().collect();
        let n_own = self.words.iter().filter(|w| own.contains(*w)).count();
        let n_name = self
            .words
            .iter()
            .filter(|w| own.contains(*w) || owner.contains(*w))
            .count();
        let n_any = self
            .words
            .iter()
            .filter(|w| own.contains(*w) || owner.contains(*w) || doc.contains(*w))
            .count();
        // The file's own doc breaks ties between items that match alike.
        let n_total = self
            .words
            .iter()
            .filter(|w| {
                own.contains(*w) || owner.contains(*w) || doc.contains(*w) || file_doc.contains(*w)
            })
            .count();
        let rank = if n_name == self.words.len() {
            0
        } else if n_name > 0 {
            1
        } else if n_any > 0 {
            2
        } else {
            return None;
        };
        Some(Hit {
            item,
            rank,
            own: n_own,
            total: n_total,
        })
    }

    /// How many of `n` hits are printed.
    fn shown(&self, n: usize) -> usize {
        if self.all { n } else { n.min(40) }
    }
}

/// The items `q` matches, best first.
pub(super) fn search<'a>(items: &'a [Item], q: &Query) -> Vec<Hit<'a>> {
    let mut hits: Vec<Hit> = items.iter().filter_map(|item| q.hit(item)).collect();
    hits.sort_by_key(Hit::key);
    hits
}

/// The lines `find` prints: up to 40 hits unless `q.all`, and a closing count.
pub(super) fn render(hits: &[Hit], q: &Query) -> String {
    let shown = q.shown(hits.len());
    let mut out = String::new();
    for h in &hits[..shown] {
        let it = h.item;
        let name = it
            .owner
            .as_ref()
            .map_or_else(|| it.name.clone(), |o| format!("{o}::{}", it.name));
        out.push_str(&format!(
            "{}  {}:{}  {} {} {}",
            it.krate,
            it.file,
            it.line,
            it.kind.label(),
            it.vis,
            name
        ));
        if !it.doc.is_empty() {
            out.push_str(&format!("  \u{2014} {}", first_sentence(&it.doc)));
        }
        out.push('\n');
        if let Some(sig) = &it.sig {
            out.push_str(&format!("    {sig}\n"));
        }
    }
    if hits.is_empty() {
        out.push_str("no item matches\n");
    } else if shown < hits.len() {
        out.push_str(&format!(
            "{shown} of {} matches (--all lists them)\n",
            hits.len()
        ));
    } else {
        out.push_str(&format!("{} matches\n", hits.len()));
    }
    out
}

/// `find`'s output for the recipe's arguments.
pub(super) fn run(tree: &dyn Tree, args: &[String]) -> Result<String, String> {
    let q = Query::parse(args)?;
    let items = collect(tree);
    Ok(render(&search(&items, &q), &q))
}

#[cfg(test)]
mod tests {
    use super::super::fake::Mem;
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    fn scanned(src: &str) -> Vec<Item> {
        scan(&Mem::default(), "c", "crates/c/src/a.rs", src).0
    }

    fn names(hits: &[Hit]) -> Vec<String> {
        hits.iter().map(|h| h.item.name.clone()).collect()
    }

    #[test]
    fn identifiers_split_on_case_and_underscores() {
        assert_eq!(tokens("OffMainWait"), s(&["off", "main", "wait"]));
        assert_eq!(tokens("recv_timeout"), s(&["recv", "timeout"]));
        assert_eq!(tokens("MIDIChannelSet"), s(&["midi", "channel", "set"]));
        assert_eq!(tokens("tutti-midi-ci"), s(&["tutti", "midi", "ci"]));
    }

    #[test]
    fn a_trailing_plural_or_tense_is_stemmed() {
        assert_eq!(stem("sets"), "set");
        assert_eq!(stem("retries"), "retry");
        assert_eq!(stem("waiting"), "wait");
        assert_eq!(stem("setting"), "set");
        assert_eq!(stem("waited"), "wait");
        assert_eq!(stem("boxes"), "box");
        assert_eq!(stem("class"), "class");
        assert_eq!(stem("bus"), "bus");
    }

    #[test]
    fn a_doc_sentence_ends_at_its_first_full_stop() {
        assert_eq!(
            first_sentence("A point in time. It never moves."),
            "A point in time."
        );
        assert_eq!(
            first_sentence("Waits (e.g. on a lock) for a bit."),
            "Waits (e.g. on a lock) for a bit."
        );
        assert_eq!(first_sentence("No stop at the end"), "No stop at the end");
    }

    #[test]
    fn a_doc_comment_attaches_to_its_item_past_attributes() {
        let items = scanned(
            "/// A moment a wait ends.\n///\n/// More.\n#[derive(Debug,\n    Clone)]\npub struct Deadline;\n\npub struct Bare;\n",
        );
        assert_eq!(items[0].name, "Deadline");
        assert_eq!(items[0].doc, "A moment a wait ends.");
        assert_eq!(items[0].line, 6);
        assert_eq!(items[0].vis, "pub");
        assert_eq!(items[1].doc, "");
    }

    #[test]
    fn a_module_takes_the_doc_of_its_file() {
        let mem = Mem::with(&[(
            "crates/c/src/clock.rs",
            "//! Reads the time.\n//!\n//! More.\n",
        )]);
        let items = scan(&mem, "c", "crates/c/src/lib.rs", "mod clock;\n").0;
        assert_eq!(items[1].name, "clock");
        assert_eq!(items[1].doc, "Reads the time.");
    }

    #[test]
    fn items_in_comments_and_strings_are_not_found() {
        let items = scanned(
            "// pub struct Ghost;\n/* pub fn ghost() {} */\nconst S: &str = \"pub struct Fake;\";\n/// pub struct Doc;\nfn real() {}\n",
        );
        let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["S", "real"]);
    }

    #[test]
    fn test_items_and_local_items_are_not_found() {
        let items = scanned(
            "fn outer() {\n    struct Local;\n    fn inner() {}\n}\n#[cfg(test)]\nmod tests {\n    pub struct InTest;\n}\n",
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "outer");
    }

    #[test]
    fn impl_blocks_are_found_and_a_trait_impl_lists_no_methods() {
        let items = scanned(
            "pub trait Wait {\n    fn wait(&self);\n}\nimpl<T: Clone> Wait for Box<T> {\n    fn wait(&self) {}\n}\nimpl Deadline {\n    pub const fn new(at: u64) -> Self { Self }\n}\n",
        );
        let row: Vec<_> = items
            .iter()
            .map(|i| (i.kind, i.owner.as_deref(), i.name.as_str()))
            .collect();
        assert_eq!(
            row,
            [
                (Kind::Trait, None, "Wait"),
                (Kind::Fn, Some("Wait"), "wait"),
                (Kind::Impl, None, "Wait for Box<T>"),
                (Kind::Impl, None, "Deadline"),
                (Kind::Fn, Some("Deadline"), "new"),
            ]
        );
        assert_eq!(
            items[4].sig.as_deref(),
            Some("const fn new(at: u64) -> Self")
        );
        assert_eq!(items[4].vis, "pub");
    }

    #[test]
    fn a_signature_across_lines_is_one_line() {
        let items = scanned(
            "pub fn poll(\n    now: Instant,\n    limit: Option<[u8; 4]>,\n) -> bool\nwhere\n    T: Clone,\n{\n    true\n}\n",
        );
        assert_eq!(
            items[0].sig.as_deref(),
            Some("fn poll(now: Instant, limit: Option<[u8; 4]>) -> bool")
        );
    }

    #[test]
    fn a_macro_invocation_that_declares_items_is_found_with_its_arguments() {
        let items = scanned(
            "/// A subset of the channels.\nmidi_set! {\n    MidiChannelSet of MidiChannel\n}\nranged!(Level, f64);\nfn after() {}\n",
        );
        let row: Vec<_> = items
            .iter()
            .map(|i| (i.kind, i.name.as_str(), i.sig.as_deref(), i.line))
            .collect();
        assert_eq!(
            row,
            [
                (
                    Kind::Call,
                    "midi_set!",
                    Some("MidiChannelSet of MidiChannel"),
                    2
                ),
                (Kind::Call, "ranged!", Some("(Level, f64)"), 5),
                (Kind::Fn, "after", Some("fn after()"), 6),
            ]
        );
        assert_eq!(items[0].doc, "A subset of the channels.");
        let q = Query::parse(&s(&["channel", "set", "--kind", "macro"])).unwrap();
        assert_eq!(search(&items, &q)[0].item.name, "midi_set!");
    }

    #[test]
    fn a_file_a_cfg_test_module_declares_holds_no_item() {
        let mem = Mem::with(&[
            (
                "crates/c/src/lib.rs",
                "pub fn real() {}\n#[cfg(test)]\nmod checks;\n",
            ),
            ("crates/c/src/checks.rs", "pub fn helper() {}\n"),
            ("crates/c/src/checks/more.rs", "pub fn nested() {}\n"),
        ]);
        let found: Vec<_> = collect(&mem).into_iter().map(|i| i.name).collect();
        assert_eq!(found, ["c", "real"]);
    }

    fn corpus() -> Vec<Item> {
        let mem = Mem::with(&[
            (
                "crates/b/src/lib.rs",
                "/// Counts a timeout.\nfn count() {}\npub struct Deadline;\n/// When the wait ends.\npub struct Stamp;\nfn private_deadline() {}\npub fn deadline_timeout() {}\npub fn timeout_only() {}\n",
            ),
            (
                "crates/a/src/lib.rs",
                "pub struct Deadline;\nimpl Deadline {\n    pub fn remaining(&self) {}\n}\n",
            ),
        ]);
        collect(&mem)
    }

    #[test]
    fn a_name_with_every_word_ranks_before_some_before_the_doc() {
        let items = corpus();
        let q = Query::parse(&s(&["deadline", "timeout"])).unwrap();
        let hits = search(&items, &q);
        let got: Vec<_> = hits
            .iter()
            .map(|h| (h.rank, h.item.name.as_str()))
            .collect();
        assert_eq!(got[0], (0, "deadline_timeout"));
        let ranks: Vec<u8> = hits.iter().map(|h| h.rank).collect();
        assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "{got:?}");
        assert_eq!(got.last().copied(), Some((2, "count")));
    }

    #[test]
    fn within_a_rank_public_goes_first_then_crate() {
        let items = corpus();
        let q = Query::parse(&s(&["deadline"])).unwrap();
        let hits = search(&items, &q);
        let got: Vec<_> = hits
            .iter()
            .map(|h| {
                (
                    h.item.krate.as_str(),
                    h.item.vis.as_str(),
                    h.item.name.as_str(),
                )
            })
            .collect();
        assert_eq!(
            &got[..4],
            [
                ("a", "pub", "Deadline"),
                ("b", "pub", "Deadline"),
                ("b", "pub", "deadline_timeout"),
                ("b", "priv", "private_deadline"),
            ]
        );
    }

    #[test]
    fn a_method_matches_on_its_owner_and_a_filter_narrows() {
        let items = corpus();
        let q = Query::parse(&s(&["deadline", "--kind", "fn", "--crate", "a"])).unwrap();
        assert_eq!(names(&search(&items, &q)), ["remaining"]);
        let q = Query::parse(&s(&["wait", "--kind=type"])).unwrap();
        assert_eq!(names(&search(&items, &q)), ["Stamp"]);
    }

    #[test]
    fn the_query_stems_like_the_names() {
        let items = scanned("pub struct BitSet;\npub struct Bits;\n");
        let q = Query::parse(&s(&["bit", "sets"])).unwrap();
        let hits = search(&items, &q);
        assert_eq!(hits[0].item.name, "BitSet");
        assert_eq!(hits[0].rank, 0);
    }

    #[test]
    fn a_bad_query_is_an_error_and_a_long_list_is_cut() {
        assert!(Query::parse(&s(&[])).is_err());
        assert!(Query::parse(&s(&["x", "--kind", "bogus"])).is_err());
        assert!(Query::parse(&s(&["xx", "--nope"])).is_err());
        let mut src = String::new();
        for n in 0..50 {
            let tag = format!("{}{}", (b'a' + n / 26) as char, (b'a' + n % 26) as char);
            src.push_str(&format!(
                "pub fn wait_{tag}() {{}}\npub struct Wait{};\n",
                tag.to_uppercase()
            ));
        }
        let mem = Mem::with(&[("crates/c/src/lib.rs", &src)]);
        let cut = run(&mem, &s(&["wait"])).unwrap();
        assert!(
            cut.contains("40 of 100 matches (--all lists them)"),
            "{cut}"
        );
        assert!(
            run(&mem, &s(&["wait", "--all"]))
                .unwrap()
                .ends_with("100 matches\n")
        );
    }

    #[test]
    fn generated_files_and_other_trees_are_skipped() {
        let mem = Mem::with(&[
            ("crates/c/src/bindings.rs", "pub struct Wait;\n"),
            ("crates/c/src/gen.rs", "// @generated\npub struct Wait;\n"),
            ("crates/c/tests/t.rs", "pub struct Wait;\n"),
            ("vendor/x/src/lib.rs", "pub struct Wait;\n"),
            ("testing/t/src/lib.rs", "pub struct Wait;\n"),
        ]);
        let items = collect(&mem);
        let found: Vec<_> = items
            .iter()
            .filter(|i| i.name == "Wait")
            .map(|i| i.krate.as_str())
            .collect();
        assert_eq!(found, ["t"]);
    }
}
