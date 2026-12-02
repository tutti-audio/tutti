//! The statements of tutti's own spec read from `docs/spec`: the numbered
//! statements of `01-fundamentals.md`, `chapters/*.md` and `extensions/*.md`.
//! The extraction is a pure function from the files, read through [`Tree`], to
//! [`Source`]s, so a test feeds it small in-memory trees ([`super::fake::Mem`]).
//! The grammar it reads is `docs/spec/appendix-a.md`.
//!
//! A statement is a numbered list item whose last line ends with its id in
//! backticks, or a table row whose first cell is its id in backticks. Its row
//! id is [`PREFIX`] and the id as the file writes it (`tutti.state.model#1`,
//! `tutti.ext-clap-tuning.model#1`). A statement whose text starts `Retired`
//! has no row: its id stays reserved, so a second statement with it is an
//! error. Rows are kept per file: `tutti-<chapter>.txt` for a chapter (the
//! short name its `Status:` line gives), `tutti-fund.txt` for the
//! fundamentals, `tutti-ext.txt` for every extension.
//!
//! `kind` is the strongest all-capital `MUST`, `SHOULD` or `MAY`; a numbered
//! step with none is `required` (`00-conventions.md` 0.1) and a table row with
//! none has no kind. `neg=1` marks `MUST NOT` and `SHOULD NOT`. `hosting=1`
//! (in process) or `hosting=2` (out of process) is the one hosting the
//! operation block's `tags:` lines name, and is absent when they name none or
//! both. `section` is the nearest heading, and `maturity` the nearest `###`
//! heading's marker (`[draft]`, `[since X]`), else the file's `Status:`.
//!
//! The extraction never returns half a set: a numbered statement with no
//! trailing id and an id used twice are errors naming `file:line`.

use super::Tree;
use super::spec_text::{self, Item};
use std::collections::{BTreeMap, BTreeSet};

/// The id prefix of every row of the inventory.
pub(super) const PREFIX: &str = "tutti.";
/// The directory the statements are read from.
const DIR: &str = "docs/spec";
const FUNDAMENTALS: &str = "docs/spec/01-fundamentals.md";
const CHAPTERS: &str = "docs/spec/chapters";
const EXTENSIONS: &str = "docs/spec/extensions";
/// The file the statements of every extension go to.
const EXTENSIONS_FILE: &str = "tutti-ext.txt";
/// The plugin formats an id may name.
const FORMATS: [&str; 4] = ["clap", "vst3", "au", "vst2"];
/// The spec's conformance words and the kind each gives, strongest first.
const WORDS: [(&str, &str); 3] = [
    ("must", "required"),
    ("should", "recommended"),
    ("may", "permitted"),
];

/// The hosting a statement is conditioned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Hosting {
    InProcess,
    OutOfProcess,
}

impl Hosting {
    /// The hosting a `tags:` condition names (`in-process`, `!out-of-process`).
    fn of_condition(condition: &str) -> Option<Self> {
        match condition {
            "in-process" | "!out-of-process" => Some(Self::InProcess),
            "out-of-process" | "!in-process" => Some(Self::OutOfProcess),
            _ => None,
        }
    }

    /// The facts column's reading of `self`.
    fn fact(self) -> &'static str {
        match self {
            Self::InProcess => "hosting=1",
            Self::OutOfProcess => "hosting=2",
        }
    }

    /// The hosting a facts column names, when it names one.
    pub(super) fn of_facts(facts: &str) -> Option<Self> {
        [Self::InProcess, Self::OutOfProcess]
            .into_iter()
            .find(|h| facts.split_whitespace().any(|f| f == h.fact()))
    }

    /// The hosting a test runs in: the module before the test's own name
    /// (`out_of_process::name`), in process when it has none.
    pub(super) fn of_test(name: &str) -> Self {
        match name.rsplit("::").nth(1) {
            Some("out_of_process") => Self::OutOfProcess,
            _ => Self::InProcess,
        }
    }
}

/// The plugin format a statement id is about (`state.clap#1`,
/// `ext-clap-tuning.model#1`), without [`PREFIX`].
pub(super) fn format_of(id: &str) -> Option<&str> {
    let named = if let Some(rest) = id.strip_prefix("ext-") {
        rest.split('-').next()
    } else {
        let mut parts = id.split('#').next()?.split('.');
        parts.next()?;
        parts.next().filter(|_| parts.next().is_none())
    };
    named.filter(|f| FORMATS.contains(f))
}

/// The side of a format obligation's row.
pub(super) const FORMAT_SIDE: &str = "format";

/// The side a statement's row takes when nobody has written one: the format's
/// mapping for a format obligation, else the host.
pub(super) fn side_of(id: &str) -> &'static str {
    if format_of(id.strip_prefix(PREFIX).unwrap_or(id)).is_some() {
        FORMAT_SIDE
    } else {
        "host"
    }
}

/// The statements of one inventory file.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Source {
    /// The file under `testing/conformance`.
    pub(super) file: String,
    pub(super) items: Vec<Item>,
}

/// Every statement of the spec in `tree`, by inventory file. A tree with no
/// spec has none.
pub(super) fn extract(tree: &dyn Tree) -> Result<Vec<Source>, String> {
    let mut reader = Reader::default();
    let mut sources: Vec<Source> = Vec::new();
    if let Some(text) = tree.read(FUNDAMENTALS) {
        sources.push(reader.read(FUNDAMENTALS, "tutti-fund.txt", &text));
    }
    for path in tree.files(CHAPTERS, &|_| false) {
        let Some(text) = tree.read(&path).filter(|_| path.ends_with(".md")) else {
            continue;
        };
        match short_name(&text) {
            Some(short) => sources.push(reader.read(&path, &format!("tutti-{short}.txt"), &text)),
            None => reader.fail(format!("{path}: no `Chapter short name: `<name>`` line")),
        }
    }
    let mut extensions = Source {
        file: EXTENSIONS_FILE.to_owned(),
        items: Vec::new(),
    };
    for path in tree.files(EXTENSIONS, &|_| false) {
        if let Some(text) = tree.read(&path).filter(|_| path.ends_with(".md")) {
            extensions
                .items
                .extend(reader.read(&path, EXTENSIONS_FILE, &text).items);
        }
    }
    sources.push(extensions);
    reader.finish(sources)
}

/// The name in a chapter's `Chapter short name: `x`` line.
fn short_name(text: &str) -> Option<&str> {
    let (_, after) = text.split_once("Chapter short name: `")?;
    after.split_once('`').map(|(name, _)| name)
}

/// The id a text ends with in backticks, and the text before it.
fn trailing_id(text: &str) -> Option<(&str, &str)> {
    let body = text.trim_end().strip_suffix('`')?;
    let (rest, id) = body.rsplit_once('`')?;
    let (item, n) = id.split_once('#')?;
    let ok = !item.is_empty()
        && item
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit());
    ok.then_some((rest.trim_end(), id))
}

/// What follows the number of a numbered list line (up to three spaces of
/// indent, digits, a point and a space).
fn numbered(line: &str) -> Option<&str> {
    let t = line.trim_start_matches(' ');
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    (line.len() - t.len() <= 3 && digits > 0)
        .then(|| t[digits..].strip_prefix(". "))
        .flatten()
}

/// `text` with every word that is not all capitals made a run of `_`: the
/// spec's conformance words are read only in capitals.
fn capitals_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars().chain(Some(' ')) {
        if c.is_ascii_alphabetic() {
            word.push(c);
            continue;
        }
        if word.bytes().all(|b| b.is_ascii_uppercase()) {
            out.push_str(&word);
        } else {
            out.extend(word.chars().map(|_| '_'));
        }
        word.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// `text` as one inventory column holds it: on one line, single spaces, and
/// no column separator.
pub(super) fn column(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "/")
}

/// A heading's text without its `[marker]`, as a column.
fn section_of(heading: &str) -> String {
    column(heading.split('[').next().unwrap_or(heading))
}

/// The reading state across the files: the ids used so far, and the errors.
#[derive(Default)]
struct Reader {
    /// Every id used, with the place that used it.
    seen: BTreeMap<String, String>,
    errs: Vec<String>,
}

/// One file being read.
struct File<'a> {
    path: &'a str,
    /// The file's own `Status:` as a maturity.
    status: &'static str,
    section: String,
    /// The maturity the last `###` heading's marker gives.
    marker: Option<&'static str>,
    /// The hostings the operation block's `tags:` lines name.
    hostings: BTreeSet<Hosting>,
    /// The open numbered statement: its line and its text so far.
    open: Option<(usize, String)>,
    items: Vec<Item>,
}

impl Reader {
    /// Note an error that is not in a statement.
    fn fail(&mut self, error: String) {
        self.errs.push(error);
    }

    /// The `sources` read, or every error found while reading them.
    fn finish(self, sources: Vec<Source>) -> Result<Vec<Source>, String> {
        if self.errs.is_empty() {
            Ok(sources)
        } else {
            Err(format!(
                "the statements of the spec under {DIR} cannot be read:\n{}",
                self.errs.join("\n")
            ))
        }
    }

    fn read(&mut self, path: &str, file: &str, text: &str) -> Source {
        let status = match text.split_once("Status: ").map(|(_, s)| s) {
            Some(s) if s.starts_with("draft") => "draft",
            Some(s) if s.starts_with("stable") => "stable",
            _ => "",
        };
        let mut f = File {
            path,
            status,
            section: String::new(),
            marker: None,
            hostings: BTreeSet::new(),
            open: None,
            items: Vec::new(),
        };
        let mut fenced = false;
        for (n, line) in text.lines().enumerate() {
            let at = n + 1;
            let t = line.trim();
            if t.starts_with("```") {
                self.close(&mut f);
                fenced = !fenced;
            } else if fenced {
                if let Some(tag) = t.strip_prefix("tags:") {
                    f.hostings.extend(tag_hosting(tag));
                }
            } else if line.starts_with('#') {
                self.close(&mut f);
                heading(&mut f, t);
            } else if let Some(rest) = numbered(line) {
                self.close(&mut f);
                f.open = Some((at, rest.trim().to_owned()));
            } else if line.starts_with('|') {
                self.close(&mut f);
                self.row(&mut f, at, t);
            } else if line.starts_with(' ')
                && let Some((_, open)) = f.open.as_mut()
            {
                open.push(' ');
                open.push_str(t);
            } else {
                self.close(&mut f);
            }
        }
        self.close(&mut f);
        Source {
            file: file.to_owned(),
            items: f.items,
        }
    }

    /// End the open numbered statement.
    fn close(&mut self, f: &mut File) {
        let Some((at, text)) = f.open.take() else {
            return;
        };
        match trailing_id(&text) {
            Some((sentence, id)) => self.statement(f, at, id, sentence, "required"),
            None => self.errs.push(format!(
                "{}:{at}: a numbered statement does not end with its id in backticks",
                f.path
            )),
        }
    }

    /// A table row whose first cell is an id in backticks.
    fn row(&mut self, f: &mut File, at: usize, line: &str) {
        let mut cells = line.trim_matches('|').split('|').map(str::trim);
        let first = cells.next().unwrap_or("");
        let Some((_, id)) = trailing_id(first).filter(|(rest, _)| rest.is_empty()) else {
            return;
        };
        let rest: Vec<&str> = cells.filter(|c| !c.is_empty()).collect();
        self.statement(f, at, id, &rest.join(" | "), "");
    }

    /// One statement: its row, unless it is retired, and its id reserved.
    fn statement(&mut self, f: &mut File, at: usize, id: &str, text: &str, default: &'static str) {
        let place = format!("{}:{at}", f.path);
        if let Some(first) = self.seen.insert(id.to_owned(), place.clone()) {
            self.errs
                .push(format!("{place}: id `{id}` is already used at {first}"));
            return;
        }
        if text.trim_start_matches('*').starts_with("Retired") {
            return;
        }
        let read = capitals_only(text);
        let (kind, negated) = spec_text::keyword(&read, &WORDS).unwrap_or((default, false));
        let hosting = match f.hostings.iter().collect::<Vec<_>>()[..] {
            [h] => Some(h.fact()),
            _ => None,
        };
        let facts: Vec<&str> = [negated.then_some("neg=1"), hosting]
            .into_iter()
            .flatten()
            .collect();
        f.items.push(Item {
            id: format!("{PREFIX}{id}"),
            maturity: f.marker.unwrap_or(f.status),
            kind,
            section: f.section.clone(),
            facts: facts.join(" "),
            text: text.to_owned(),
        });
    }
}

/// A heading line: the section, and at `###` the maturity marker and the
/// operation block's tags start afresh (at `##` too).
fn heading(f: &mut File, line: &str) {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let text = line[level..].trim();
    f.section = section_of(text);
    if level <= 3 {
        f.hostings.clear();
        f.marker = if text.contains("[draft]") {
            Some("draft")
        } else if text.contains("[since") {
            Some("stable")
        } else {
            None
        };
    }
}

/// The hostings one `tags: [caller -> callee, context & condition ..]` line
/// names; anything after the closing bracket is a comment.
fn tag_hosting(tag: &str) -> impl Iterator<Item = Hosting> + '_ {
    let inside = tag
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map_or("", |(inside, _)| inside);
    inside
        .split_once(',')
        .map_or("", |(_, conditions)| conditions)
        .split('&')
        .filter_map(|c| Hosting::of_condition(c.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gates::fake::Mem;

    const STATE: &str = "\
# State

Status: draft. Chapter short name: `state`.

## 1. Model

1. A state is bytes the plugin owns, in an envelope the host versions
   (`fund.state#1`, `#2`) and never reads.
   `state.model#1`
2. A host MUST NOT read them, and SHOULD say so; \"MUST\" is a word here.
   `state.model#2`
3. A host may refuse it. `state.model#3`

| id | what |
|---|---|
| `state.notice#1` | a notice the host raises |
| `state.notice#2` | a host may drop it |

## 2. Operations

### state.save   [draft]
```
tags: [app -> host, control & in-process]   // a comment
```
1. In process it saves. `state.save#1`

### state.load   [since 0.2]
```
tags: [app -> host, control & !in-process]
```
1. Out of process it loads. `state.load#1`

### state.both
```
tags: [app -> host, control & in-process]
tags: [app -> host, control & out-of-process]
```
1. Either way. `state.both#1`

### state.free   [draft]
1. No tag. `state.free#1`
2. *Retired: gone.* `state.free#2`
";

    fn read(files: &[(&str, &str)]) -> Result<Vec<Source>, String> {
        extract(&Mem::with(files))
    }

    fn items(text: &str) -> Vec<Item> {
        let sources = read(&[("docs/spec/chapters/state.md", text)]).unwrap();
        sources.into_iter().flat_map(|s| s.items).collect()
    }

    fn item<'a>(items: &'a [Item], id: &str) -> &'a Item {
        items.iter().find(|i| i.id == id).unwrap()
    }

    #[test]
    fn a_wrapped_statement_takes_its_trailing_id_and_not_the_reference_inside_it() {
        let all = items(STATE);
        let one = item(&all, "tutti.state.model#1");
        assert!(one.text.starts_with("A state is bytes"));
        assert!(one.text.ends_with("and never reads."));
        assert!(!all.iter().any(|i| i.id == "tutti.fund.state#1"));
    }

    #[test]
    fn a_table_row_is_a_statement_with_no_kind_unless_it_has_a_capital_keyword() {
        let all = items(STATE);
        assert_eq!(item(&all, "tutti.state.notice#1").kind, "");
        assert_eq!(
            item(&all, "tutti.state.notice#1").text,
            "a notice the host raises"
        );
        assert_eq!(item(&all, "tutti.state.notice#2").kind, "");
    }

    #[test]
    fn a_step_with_no_keyword_is_required_and_must_not_stays_required_with_neg() {
        let all = items(STATE);
        let (step, neg) = (
            item(&all, "tutti.state.model#1"),
            item(&all, "tutti.state.model#2"),
        );
        assert_eq!((step.kind, step.facts.as_str()), ("required", ""));
        assert_eq!((neg.kind, neg.facts.as_str()), ("required", "neg=1"));
    }

    #[test]
    fn a_quoted_keyword_and_a_lowercase_may_do_not_count() {
        let all = items(STATE);
        let weaker = "# S\n\nStatus: draft. Chapter short name: `state`.\n\n1. Say so; \"MUST\" is a word. `state.q#1`\n2. A SHOULD and a \"MUST\". `state.q#2`\n";
        let w = items(weaker);
        assert_eq!(item(&w, "tutti.state.q#1").kind, "required");
        assert_eq!(item(&w, "tutti.state.q#2").kind, "recommended");
        assert_eq!(item(&all, "tutti.state.model#3").kind, "required");
    }

    #[test]
    fn a_hosting_tag_gives_the_hosting_fact_to_its_block_and_the_next_heading_ends_it() {
        let all = items(STATE);
        assert_eq!(item(&all, "tutti.state.save#1").facts, "hosting=1");
        assert_eq!(item(&all, "tutti.state.load#1").facts, "hosting=2");
        assert_eq!(item(&all, "tutti.state.both#1").facts, "");
        assert_eq!(item(&all, "tutti.state.free#1").facts, "");
        assert_eq!(
            Hosting::of_facts("neg=1 hosting=2"),
            Some(Hosting::OutOfProcess)
        );
        assert_eq!(Hosting::of_facts("neg=1"), None);
    }

    #[test]
    fn maturity_is_the_heading_marker_else_the_file_status_and_section_the_heading() {
        let all = items(STATE);
        let (save, load, model) = (
            item(&all, "tutti.state.save#1"),
            item(&all, "tutti.state.load#1"),
            item(&all, "tutti.state.model#1"),
        );
        assert_eq!(
            (save.maturity, save.section.as_str()),
            ("draft", "state.save")
        );
        assert_eq!(load.maturity, "stable");
        assert_eq!(
            (model.maturity, model.section.as_str()),
            ("draft", "1. Model")
        );
    }

    #[test]
    fn a_retired_statement_has_no_row_and_keeps_its_id_reserved() {
        let all = items(STATE);
        assert!(!all.iter().any(|i| i.id == "tutti.state.free#2"));
        let reused = format!("{STATE}3. Again. `state.free#2`\n");
        let err = read(&[("docs/spec/chapters/state.md", &reused)]).unwrap_err();
        assert!(err.contains("state.md:") && err.contains("`state.free#2` is already used at"));
    }

    #[test]
    fn an_id_used_twice_and_a_statement_with_no_id_are_errors_naming_file_and_line() {
        let twice = "Status: draft. Chapter short name: `state`.\n\n1. One. `state.a#1`\n2. Two. `state.a#1`\n";
        let err = read(&[("docs/spec/chapters/state.md", twice)]).unwrap_err();
        assert!(err.contains("docs/spec/chapters/state.md:4: id `state.a#1` is already used at docs/spec/chapters/state.md:3"), "{err}");
        let bare = "Status: draft. Chapter short name: `state`.\n\n1. One.\n   Two.\n\n2. Three. `state.b#1`\n";
        let err = read(&[("docs/spec/chapters/state.md", bare)]).unwrap_err();
        assert!(
            err.contains(
                "docs/spec/chapters/state.md:3: a numbered statement does not end with its id"
            ),
            "{err}"
        );
        let clash = read(&[
            (
                "docs/spec/chapters/state.md",
                twice.split("2.").next().unwrap(),
            ),
            ("docs/spec/extensions/clap-x.md", "1. Again. `state.a#1`\n"),
        ])
        .unwrap_err();
        assert!(
            clash.contains("clap-x.md:1: id `state.a#1` is already used at"),
            "{clash}"
        );
    }

    #[test]
    fn statements_go_to_their_chapter_file_and_every_extension_to_the_one_extension_file() {
        let sources = read(&[
            (
                "docs/spec/01-fundamentals.md",
                "Status: draft.\n\n1. A. `fund.a#1`\n",
            ),
            ("docs/spec/chapters/state.md", STATE),
            (
                "docs/spec/extensions/clap-tuning.md",
                "1. T. `ext-clap-tuning.model#1`\n",
            ),
            (
                "docs/spec/extensions/vst3-units.md",
                "1. U. `ext-vst3-units.model#1`\n",
            ),
        ])
        .unwrap();
        let files: Vec<(&str, usize)> = sources
            .iter()
            .map(|s| (s.file.as_str(), s.items.len()))
            .collect();
        assert_eq!(
            files,
            [
                ("tutti-fund.txt", 1),
                ("tutti-state.txt", 9),
                ("tutti-ext.txt", 2)
            ]
        );
        let no_name = read(&[("docs/spec/chapters/x.md", "1. A. `x.a#1`\n")]).unwrap_err();
        assert!(no_name.contains("chapters/x.md: no `Chapter short name"));
    }

    #[test]
    fn a_format_obligation_and_an_extension_statement_are_a_format_s_and_the_rest_the_host_s() {
        for id in [
            "state.clap#1",
            "process.au#3",
            "ext-clap-tuning.model#1",
            "ext-vst3-units.vst3#2",
        ] {
            assert_eq!(side_of(&format!("{PREFIX}{id}")), FORMAT_SIDE, "{id}");
        }
        for id in [
            "state.model#1",
            "state.amb#2",
            "fund.hosting#1",
            "params.clap.x#1",
        ] {
            assert_eq!(side_of(&format!("{PREFIX}{id}")), "host", "{id}");
        }
        assert_eq!(format_of("ext-vst3-units.model#1"), Some("vst3"));
        assert_eq!(format_of("state.vst2#1"), Some("vst2"));
    }

    #[test]
    fn a_test_runs_in_the_hosting_its_module_names_and_in_process_without_one() {
        assert_eq!(Hosting::of_test("shared"), Hosting::InProcess);
        assert_eq!(Hosting::of_test("tests::shared"), Hosting::InProcess);
        assert_eq!(
            Hosting::of_test("out_of_process::shared"),
            Hosting::OutOfProcess
        );
        assert_eq!(
            Hosting::of_test("a::out_of_process::shared"),
            Hosting::OutOfProcess
        );
        assert_eq!(
            Hosting::of_test("out_of_process::nested::shared"),
            Hosting::InProcess
        );
    }
}
