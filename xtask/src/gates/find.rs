//! `find <words..>`: every item of the workspace about a concept, so a new type,
//! function or macro is written only when none exists.
//!
//! Backs the local `find` recipe; it is not a gate. `crates/*/src` and
//! `testing/*/src` are read with comments and literals blanked (doc comments
//! kept); a test item, the files a `#[cfg(test)] mod x;` declares and a generated
//! file are skipped. Each declaration is one [`Item`]: `fn`, `struct`, `enum`,
//! `union`, `trait`, `type`, `const`, `static`, `mod`, `macro_rules!`, an `impl`
//! block, and a module-level macro invocation (`ranged!(..)`) with its arguments,
//! since it declares items the scan cannot see. A method carries its owner type; a
//! method of a trait impl is not listed (the trait declares it) and an item inside
//! a function body is local.
//!
//! A query is words, split like names (`OffMainWait` is off, main, wait) and
//! stemmed. An item matches on its name, its owner's name and its doc's first
//! paragraph, and ranks by whether the name holds every word, some, or only the doc. A type definition (struct, enum, trait, type, macro) whose name holds a
//! word prints first, then the rest, then `impl` blocks; within a group a better
//! rank, more words in the item's own name, a macro before its invocations, public
//! before private, then crate and place. A method name that more than three
//! fns share is listed once.

use super::Tree;
use super::lex::{blank_keeping_docs, is_test_file, line_of, matching, skipped, test_ranges, word};
use super::public_items::scan::{in_test_module, module_home, test_modules};
use super::public_scan::impl_owner;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// One declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    krate: String,
    file: String,
    line: usize,
    /// `pub`, `pub(crate)`, `priv`, or `-` for an impl block or a macro call.
    vis: String,
    /// The declaring keyword, `macro` for `macro_rules!`, `call` for a macro invocation.
    kind: &'static str,
    name: String,
    /// The type or trait a method or associated const belongs to.
    owner: Option<String>,
    /// An fn's signature, or a macro call's arguments.
    sig: Option<String>,
    /// The first paragraph of the doc, on one line.
    doc: String,
}

/// The `--kind` values.
const KINDS: &[&str] = &["type", "fn", "trait", "macro", "impl"];

/// A query: its stemmed words and its filters.
#[derive(Debug, Default, PartialEq, Eq)]
struct Query {
    words: Vec<String>,
    kind: Option<String>,
    krate: Option<String>,
    all: bool,
}

impl Query {
    /// `<words..> [--kind type|fn|trait|macro|impl] [--crate <name>] [--all]`.
    fn parse(args: &[String]) -> Result<Query, String> {
        let mut q = Query::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let (flag, inline) = a
                .split_once('=')
                .filter(|(f, _)| f.starts_with("--"))
                .map_or((a.as_str(), None), |(f, v)| (f, Some(v.to_owned())));
            match flag {
                "--all" => q.all = true,
                "--kind" | "--crate" => {
                    let v = inline
                        .or_else(|| it.next().cloned())
                        .ok_or_else(|| format!("`{flag}` takes a value"))?;
                    if flag == "--crate" {
                        q.krate = Some(v);
                    } else if KINDS.contains(&v.as_str()) {
                        q.kind = Some(v);
                    } else {
                        return Err(format!("`--kind {v}`: one of {}", KINDS.join(", ")));
                    }
                }
                f if f.starts_with("--") => return Err(format!("unknown option `{f}`")),
                _ => q.words.extend(tokens(a)),
            }
        }
        if q.words.is_empty() {
            return Err("`find` takes words: `cargo xtask find deadline timeout`".to_owned());
        }
        Ok(q)
    }

    /// Whether the filters admit `item`.
    fn admits(&self, item: &Item) -> bool {
        let kind = match (self.kind.as_deref(), item.kind) {
            (None, _) => true,
            (Some("type"), k) => matches!(k, "struct" | "enum" | "type" | "call"),
            (Some("macro"), k) => matches!(k, "macro" | "call"),
            (Some(want), k) => want == k,
        };
        kind && self
            .krate
            .as_deref()
            .is_none_or(|c| c == item.krate || format!("tutti-{c}") == item.krate)
    }
}

/// The stem of a lowercase word: a trailing `ies`, `ing`, `ed`, `es` or `s` is
/// removed (`ies` becomes `y`; a doubled final consonant after `ing`/`ed` goes).
fn stem(w: &str) -> String {
    let n = w.len();
    let undouble = |s: &str| match s.as_bytes() {
        [.., x, y] if x == y && !b"lszaeo".contains(x) => s[..s.len() - 1].to_owned(),
        _ => s.to_owned(),
    };
    if n > 4 && w.ends_with("ies") {
        format!("{}y", &w[..n - 3])
    } else if n > 5 && w.ends_with("ing") {
        undouble(&w[..n - 3])
    } else if n > 4 && w.ends_with("ed") {
        undouble(&w[..n - 2])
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
fn tokens(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut flush = |word: &mut String| {
        let w = std::mem::take(word).to_lowercase();
        if w.len() >= 2 {
            out.push(stem(&w));
        }
    };
    for (i, &ch) in c.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| c[j]);
        let case_change = ch.is_uppercase()
            && prev.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && c.get(i + 1).is_some_and(|n| n.is_lowercase()))
            });
        if !ch.is_alphanumeric() || case_change {
            flush(&mut word);
        }
        if ch.is_alphanumeric() {
            word.push(ch);
        }
    }
    flush(&mut word);
    out
}

/// `s` cut to `n` characters, with `...` for what is left.
fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let head: String = s.chars().take(n - 3).collect();
    format!("{}...", head.trim_end())
}

/// The first sentence of a doc paragraph, at most 110 characters.
fn first_sentence(doc: &str) -> String {
    let doc = doc.trim();
    let end = doc
        .match_indices(". ")
        .find(|(i, _)| !["e.g", "i.e", "etc"].iter().any(|a| doc[..*i].ends_with(a)))
        .map_or(doc.len(), |(i, _)| i + 1);
    cut(&doc[..end], 110)
}

/// The first paragraph of `lines` on one line.
fn paragraph<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let lines: Vec<&str> = lines.skip_while(|l| l.is_empty()).collect();
    let end = lines
        .iter()
        .position(|l| l.is_empty())
        .unwrap_or(lines.len());
    lines[..end].join(" ")
}

/// The first paragraph of a file's leading `//!` doc.
fn inner_doc(text: &str) -> String {
    let head = text
        .lines()
        .map(str::trim)
        .take_while(|t| t.is_empty() || t.starts_with("//") || t.starts_with("#!"));
    paragraph(head.filter_map(|t| t.strip_prefix("//!")).map(str::trim))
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
    match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
        Some((inner, after)) => (format!("pub({})", inner.trim()), after.trim_start()),
        None if rest.starts_with(char::is_whitespace) => ("pub".to_owned(), rest.trim_start()),
        None => ("priv".to_owned(), s),
    }
}

/// `s` without its leading `async`, `unsafe`, `default`, `extern "abi"` and the
/// `const` of a `const fn`.
fn strip_modifiers(mut s: &str) -> &str {
    loop {
        let (w, after) = first_word(s);
        let after = after.trim_start();
        s = match w {
            "async" | "unsafe" | "default" => after,
            "extern" => after
                .strip_prefix('"')
                .and_then(|a| a.split_once('"'))
                .map_or(after, |(_, r)| r.trim_start()),
            "const" if matches!(first_word(after).0, "fn" | "async" | "unsafe" | "extern") => after,
            _ => return s,
        };
    }
}

/// The end of the item header that starts at `from`: its first `{` or `;` outside
/// `()` and `[]`.
fn header_end(code: &str, from: usize, to: usize) -> Option<usize> {
    let mut i = from;
    while i < to {
        match code.as_bytes()[i] {
            b'(' => i = matching(code, i, b'(', b')')?,
            b'[' => i = matching(code, i, b'[', b']')?,
            b'{' | b';' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// The type or trait whose body is being read.
struct Owner {
    name: String,
    vis: String,
}

/// The keywords that declare an item.
const KEYWORDS: &[&str] = &[
    "fn", "struct", "enum", "trait", "type", "const", "static", "mod", "impl",
];

/// One file being read.
struct Source<'a> {
    tree: &'a dyn Tree,
    krate: &'a str,
    path: &'a str,
    code: String,
    tests: Vec<(usize, usize)>,
}

impl Source<'_> {
    fn item(&self, at: usize, vis: &str, kind: &'static str, name: &str, doc: String) -> Item {
        Item {
            krate: self.krate.to_owned(),
            file: self.path.to_owned(),
            line: line_of(&self.code, at),
            vis: vis.to_owned(),
            kind,
            name: name.to_owned(),
            owner: None,
            sig: None,
            doc,
        }
    }

    /// The items of the block `code[from..to]`, in order, and of the blocks below
    /// a module, a trait and an inherent impl.
    fn walk(&self, from: usize, to: usize, owner: Option<&Owner>, out: &mut Vec<Item>) {
        let code = self.code.as_str();
        let mut pending: Vec<&str> = Vec::new();
        let mut p = from;
        while p < to {
            let t = code[p..to].trim_start();
            let at = to - t.len();
            if code[p..at].matches('\n').count() > 1 {
                pending.clear();
            }
            if t.is_empty() {
                break;
            }
            if t.starts_with("//") {
                let end = t.find('\n').map_or(to, |n| at + n);
                if let Some(d) = code[at..end].strip_prefix("///") {
                    pending.push(d.trim());
                }
                p = end;
            } else if let Some(&(_, end)) = self.tests.iter().find(|r| r.0 <= at && at < r.1) {
                pending.clear();
                p = end;
            } else if t.starts_with('#') {
                let open = code[at..].find('[').map_or(to, |o| at + o);
                p = matching(code, open, b'[', b']').map_or(to, |c| c + 1);
            } else {
                let Some(he) = header_end(code, at, to) else {
                    break;
                };
                let body = (code.as_bytes()[he] == b'{')
                    .then(|| (he + 1, matching(code, he, b'{', b'}').unwrap_or(to)));
                let doc = paragraph(std::mem::take(&mut pending).into_iter());
                if let Some(item) = self.declare(at, &code[at..he], body, doc, owner) {
                    let inner = match (item.kind, body) {
                        ("mod", _) => Some(None),
                        ("trait", _) => Some(Some(Owner {
                            name: item.name.clone(),
                            vis: item.vis.clone(),
                        })),
                        ("impl", _) if !item.name.contains(" for ") => Some(Some(Owner {
                            name: impl_owner(&item.name),
                            vis: "-".to_owned(),
                        })),
                        _ => None,
                    };
                    if let (Some(inner), Some((open, close))) = (inner, body) {
                        out.push(item);
                        self.walk(open, close, inner.as_ref(), out);
                    } else {
                        out.push(item);
                    }
                }
                p = body.map_or(he + 1, |(_, close)| close + 1);
            }
        }
    }

    /// The item whose header is `header`, or `None` for a statement that is none.
    fn declare(
        &self,
        at: usize,
        header: &str,
        body: Option<(usize, usize)>,
        doc: String,
        owner: Option<&Owner>,
    ) -> Option<Item> {
        let h = clean(header);
        let (vis, rest) = split_vis(&h);
        let (kw, after) = first_word(strip_modifiers(rest));
        let kind = match kw {
            "union" => "struct",
            "macro_rules" => "macro",
            k => match KEYWORDS.iter().find(|&&x| x == k) {
                Some(x) => x,
                None => return self.invocation(at, &h, body, doc),
            },
        };
        let after = after.trim_start();
        let after = after.strip_prefix('!').unwrap_or(after).trim_start();
        let after = after.strip_prefix("mut ").unwrap_or(after);
        let ident = first_word(after).0;
        let mut item = self.item(at, &vis, kind, ident, doc);
        match kind {
            "impl" => {
                let ty = match after
                    .starts_with('<')
                    .then(|| matching(after, 0, b'<', b'>'))
                {
                    Some(Some(c)) => after[c + 1..].trim_start(),
                    _ => after,
                };
                item.name = ty.split(" where ").next().unwrap_or(ty).trim().to_owned();
                item.vis = "-".to_owned();
            }
            _ if ident.is_empty() || ident == "_" => return None,
            "type" if owner.is_some() => return None,
            "fn" | "const" => {
                if let Some(o) = owner {
                    item.owner = Some(o.name.clone());
                    if vis == "priv" && o.vis != "-" {
                        item.vis.clone_from(&o.vis);
                    }
                }
                if kind == "fn" {
                    let sig = rest.split(" where ").next().unwrap_or(rest);
                    item.sig = Some(sig.replace(" \" \"", ""));
                }
            }
            "mod" if body.is_none() && item.doc.is_empty() => {
                let home = module_home(self.path);
                item.doc = [
                    format!("{home}/{ident}.rs"),
                    format!("{home}/{ident}/mod.rs"),
                ]
                .iter()
                .find_map(|p| self.tree.read(p))
                .map_or_else(String::new, |t| inner_doc(&t));
            }
            _ => {}
        }
        Some(item)
    }

    /// A macro invocation at module level (`ranged!(..)`, `midi_set! { .. }`): the
    /// macro's name, its arguments on one line, and the first paragraph of the docs
    /// inside them when it has none of its own.
    fn invocation(
        &self,
        at: usize,
        h: &str,
        body: Option<(usize, usize)>,
        doc: String,
    ) -> Option<Item> {
        let (path, args) = h.split_once('!')?;
        let name = path
            .rsplit("::")
            .next()
            .filter(|n| n.bytes().all(word) && !n.is_empty())?;
        let args = args.trim();
        let text = match body {
            Some((open, close)) if args.is_empty() => &self.code[open..close],
            _ => args,
        };
        let (docs, code): (Vec<&str>, Vec<&str>) = text
            .lines()
            .map(str::trim_start)
            .filter(|l| !l.starts_with('#'))
            .partition(|l| l.starts_with("///"));
        let mut item = self.item(at, "-", "call", &format!("{name}!"), doc);
        if item.doc.is_empty() {
            item.doc = paragraph(docs.into_iter().map(|l| l[3..].trim()));
        }
        item.sig = Some(cut(&clean(&code.join(" ")), 100));
        Some(item)
    }
}

/// The declarations of one file.
fn scan(tree: &dyn Tree, krate: &str, path: &str, text: &str) -> Vec<Item> {
    let code = blank_keeping_docs(text);
    let src = Source {
        tree,
        krate,
        path,
        tests: test_ranges(&code),
        code,
    };
    let mut out = Vec::new();
    if path.ends_with("/lib.rs") {
        out.push(Item {
            line: 1,
            ..src.item(0, "pub", "mod", krate, inner_doc(text))
        });
    }
    src.walk(0, src.code.len(), None, &mut out);
    out
}

/// Every item under `crates/*/src` and `testing/*/src`.
fn collect(tree: &dyn Tree) -> Vec<Item> {
    let files: Vec<String> = ["crates", "testing"]
        .into_iter()
        .flat_map(|root| tree.files(root, &skipped))
        .filter(|p| p.ends_with(".rs") && p.split('/').nth(2) == Some("src") && !is_test_file(p))
        .collect();
    let test_files = test_modules(tree, &files);
    let mut items = Vec::new();
    for path in files.iter().filter(|p| !in_test_module(&test_files, p)) {
        // A machine-written file (`bindings.rs`, `@generated`) holds no item to reuse.
        if let Some(text) = tree.read(path)
            && !path.ends_with("/bindings.rs")
            && !text.lines().take(5).any(|l| l.contains("generated"))
        {
            items.extend(scan(
                tree,
                path.split('/').nth(1).unwrap_or(""),
                path,
                &text,
            ));
        }
    }
    items
}

/// One match: the item and how it ranks (lower is better).
struct Hit<'a> {
    item: &'a Item,
    rank: u8,
    own: usize,
}

impl<'a> Hit<'a> {
    /// The order of hits: a type definition named for the query, anything else, then
    /// an impl block; then the rank, the words in the item's own name, a macro before
    /// its calls, public before private, the crate and place.
    fn key(&self) -> (u8, u8, Reverse<usize>, bool, bool, &'a str, &'a str, usize) {
        let it = self.item;
        let group = match it.kind {
            "struct" | "enum" | "trait" | "type" | "macro" | "call" if self.rank < 2 => 0,
            "impl" => 2,
            _ => 1,
        };
        (
            group,
            self.rank,
            Reverse(self.own),
            it.kind == "call",
            it.vis != "pub",
            &it.krate,
            &it.file,
            it.line,
        )
    }
}

impl Query {
    /// How `item` matches, or `None` when a filter excludes it or no word matches.
    fn hit<'a>(&self, item: &'a Item) -> Option<Hit<'a>> {
        if !self.admits(item) {
            return None;
        }
        let call_args = item.sig.as_deref().filter(|_| item.kind == "call");
        let own = tokens(&format!("{} {}", item.name, call_args.unwrap_or_default()));
        let owner = tokens(item.owner.as_deref().unwrap_or_default());
        let doc = tokens(&item.doc);
        let count = |sets: &[&Vec<String>]| {
            self.words
                .iter()
                .filter(|w| sets.iter().any(|s| s.contains(w)))
                .count()
        };
        let named = count(&[&own, &owner]);
        let rank = if named == self.words.len() {
            0
        } else if named > 0 {
            1
        } else if count(&[&doc]) > 0 {
            2
        } else {
            return None;
        };
        Some(Hit {
            item,
            rank,
            own: count(&[&own]),
        })
    }
}

/// The items `q` matches, best first.
fn search<'a>(items: &'a [Item], q: &Query) -> Vec<Hit<'a>> {
    let mut hits: Vec<Hit> = items.iter().filter_map(|item| q.hit(item)).collect();
    hits.sort_by_key(Hit::key);
    hits
}

/// The lines of `hits`: one entry each, except a method name that more than three
/// fns share, which is one entry naming its owners.
fn entries(hits: &[Hit]) -> Vec<String> {
    let mut fns: BTreeMap<&str, Vec<&Item>> = BTreeMap::new();
    for it in hits.iter().map(|h| h.item).filter(|i| i.kind == "fn") {
        fns.entry(&it.name).or_default().push(it);
    }
    let mut listed = BTreeSet::new();
    let mut out = Vec::new();
    for it in hits.iter().map(|h| h.item) {
        let same = fns
            .get(it.name.as_str())
            .filter(|f| it.kind == "fn" && f.len() > 3);
        if let Some(same) = same {
            if listed.insert(&it.name) {
                let mut owners: Vec<&str> =
                    same.iter().filter_map(|f| f.owner.as_deref()).collect();
                let mut seen = BTreeSet::new();
                owners.retain(|o| seen.insert(*o));
                let more = if owners.len() > 8 { ", ..." } else { "" };
                owners.truncate(8);
                out.push(format!(
                    "fn {}() \u{d7}{} ({}{more})",
                    it.name,
                    same.len(),
                    owners.join(", ")
                ));
            }
            continue;
        }
        let name = it
            .owner
            .as_ref()
            .map_or_else(|| it.name.clone(), |o| format!("{o}::{}", it.name));
        let mut line = format!(
            "{}  {}:{}  {} {} {name}",
            it.krate, it.file, it.line, it.kind, it.vis
        );
        if !it.doc.is_empty() {
            line.push_str(&format!("  \u{2014} {}", first_sentence(&it.doc)));
        }
        if let Some(sig) = &it.sig {
            line.push_str(&format!("\n    {sig}"));
        }
        out.push(line);
    }
    out
}

/// The lines `find` prints: up to 40 entries unless `q.all`, and a closing count.
fn render(hits: &[Hit], q: &Query) -> String {
    let lines = entries(hits);
    let shown = if q.all {
        lines.len()
    } else {
        lines.len().min(40)
    };
    let mut out: String = lines[..shown].iter().map(|l| format!("{l}\n")).collect();
    out.push_str(&match (lines.len(), shown) {
        (0, _) => "no item matches\n".to_owned(),
        (n, s) if s < n => format!("{s} of {n} matches (--all lists them)\n"),
        (n, _) => format!("{n} matches\n"),
    });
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
        scan(&Mem::default(), "c", "crates/c/src/a.rs", src)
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
        let items = scan(&mem, "c", "crates/c/src/lib.rs", "mod clock;\n");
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
                ("trait", None, "Wait"),
                ("fn", Some("Wait"), "wait"),
                ("impl", None, "Wait for Box<T>"),
                ("impl", None, "Deadline"),
                ("fn", Some("Deadline"), "new"),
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
                    "call",
                    "midi_set!",
                    Some("MidiChannelSet of MidiChannel"),
                    2
                ),
                ("call", "ranged!", Some("(Level, f64)"), 5),
                ("fn", "after", Some("fn after()"), 6),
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
        let fns: Vec<_> = hits
            .iter()
            .filter(|h| h.item.kind == "fn")
            .map(|h| (h.rank, h.item.name.as_str()))
            .collect();
        assert_eq!(fns[0], (0, "deadline_timeout"));
        assert!(fns.windows(2).all(|w| w[0].0 <= w[1].0), "{fns:?}");
        assert_eq!(fns.last().copied(), Some((2, "count")));
    }

    #[test]
    fn types_come_first_and_impl_blocks_last() {
        let items = corpus();
        let q = Query::parse(&s(&["deadline", "timeout"])).unwrap();
        let kinds: Vec<_> = search(&items, &q).iter().map(|h| h.item.kind).collect();
        let first_fn = kinds.iter().position(|k| *k == "fn").unwrap();
        assert!(
            kinds[..first_fn].iter().all(|k| *k == "struct"),
            "{kinds:?}"
        );
        assert_eq!(kinds.last().copied(), Some("impl"));
    }

    #[test]
    fn a_method_name_four_fns_share_is_listed_once_with_its_owners() {
        let mut src = String::new();
        for ty in ["A", "B", "C", "D"] {
            src.push_str(&format!(
                "pub struct {ty};\nimpl {ty} {{\n    pub fn deadline(&self) {{}}\n}}\n"
            ));
        }
        src.push_str("pub fn deadline() {}\n");
        let mem = Mem::with(&[("crates/c/src/lib.rs", &src)]);
        let out = run(&mem, &s(&["deadline", "--kind", "fn"])).unwrap();
        assert_eq!(out, "fn deadline() \u{d7}5 (A, B, C, D)\n1 matches\n");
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
