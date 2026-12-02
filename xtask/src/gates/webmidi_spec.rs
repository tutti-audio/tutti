//! The Web MIDI API requirements read from the spec's HTML. The HTML is never
//! committed; the extraction is a pure function from that text to
//! [`Item`]s, so a test feeds it small in-memory pages.
//!
//! The text is the W3C Working Draft [`VERSION`], and the extraction refuses any
//! other (its `This version` link must be that URL). Only the sections that
//! define what the user agent does are read: 2 (Conformance), 4 (Obtaining
//! Access to MIDI Devices) and 5 (The MIDI API). Section 1 is non-normative,
//! section 3 defines terms, sections 6 and 7 are considerations with no BCP 14
//! keyword, and the rest is the changelog and the references. IDL blocks,
//! notes, examples and the table of contents are not read.
//!
//! A unit is a sentence of a paragraph or definition, or a whole list item (an
//! algorithm step). Its id is `webmidi/<section>[/<name>]#<n>`: `<section>` is
//! the deepest numbered heading (`5.4.2`), `<name>` the attribute, method,
//! member or enum value whose definition holds the unit (`send`), `<n>` the
//! unit's 1-based place under both. `kind` is `required` for the spec's `MUST`
//! and `recommended` for `SHOULD` (the spec reads only the all-capital words as
//! BCP 14 keywords), the negated forms keep the kind and carry the fact
//! `neg=1`, and a unit with neither has none. A list item is a step: it carries
//! the fact `step=1` and, when the paragraph before it ends with a colon and
//! holds a keyword (`MUST run the following steps:`), that keyword's kind.
//! `section` is `WebMIDI §<n>`.
//!
//! The extraction never returns half a set: a page that is not the pinned
//! draft, a missing heading of the sections above, or two units with one id
//! are errors.

use super::spec_text::Item;
use std::collections::{BTreeMap, BTreeSet};

/// The directory variable that points at the spec HTML.
pub(super) const ENV: &str = "TUTTI_WEBMIDI_SPEC";
/// The spec's file name starts with this (a `.html`).
pub(super) const SOURCE: &str = "webmidi";
/// The id prefix of every row of the inventory.
pub(super) const PREFIX: &str = "webmidi/";
/// The one W3C Working Draft the inventory is read from.
pub(super) const VERSION: &str = "https://www.w3.org/TR/2026/WD-webmidi-20261125/";
/// The numbered headings the sections above must have.
pub(super) const HEADINGS: [&str; 14] = [
    "2", "4", "4.3", "4.3.1", "5.1", "5.2", "5.3", "5.4", "5.4.1", "5.4.2", "5.4.3", "5.4.4",
    "5.4.5", "5.5",
];
/// The top-level sections read.
const READ: [&str; 3] = ["2", "4", "5"];

/// Elements whose content is not requirement text.
const SKIPPED: [&str; 8] = [
    "script", "style", "svg", "pre", "button", "nav", "head", "title",
];
/// Classes of the non-normative boxes.
const BOXES: [&str; 5] = ["note", "advisement", "example", "issue", "warning"];
/// Elements that end the text before them and start a new block.
const BLOCKS: [&str; 17] = [
    "p",
    "li",
    "dd",
    "dt",
    "ul",
    "ol",
    "dl",
    "div",
    "section",
    "table",
    "tr",
    "td",
    "th",
    "blockquote",
    "br",
    "h5",
    "h6",
];
const VOID: [&str; 8] = ["br", "img", "meta", "link", "hr", "input", "col", "wbr"];

/// A tag: its lowercase name, its attribute text and whether it closes.
struct Tag<'a> {
    name: String,
    attrs: &'a str,
    closing: bool,
}

/// The tag starting at `html[at..]` (which starts with `<`) and where it ends.
fn tag(html: &str, at: usize) -> Option<(Tag<'_>, usize)> {
    let bytes = html.as_bytes();
    let mut quote = None;
    let mut end = at + 1;
    while end < bytes.len() {
        match (quote, bytes[end]) {
            (None, b'>') => break,
            (None, q @ (b'"' | b'\'')) => quote = Some(q),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
        end += 1;
    }
    if end >= bytes.len() {
        return None;
    }
    let inner = &html[at + 1..end];
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let name_end = inner
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(inner.len());
    let name = inner[..name_end].to_ascii_lowercase();
    (!name.is_empty()).then_some((
        Tag {
            name,
            attrs: &inner[name_end..],
            closing,
        },
        end + 1,
    ))
}

/// The value of attribute `key` in `attrs`.
fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let from = attrs.find(&needle).filter(|&i| {
        i == 0
            || attrs[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
    })? + needle.len();
    attrs[from..].split('"').next()
}

fn has_class(attrs: &str, wanted: &[&str]) -> bool {
    attr(attrs, "class").is_some_and(|c| c.split_whitespace().any(|t| wanted.contains(&t)))
}

fn decode(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(semi) = rest.find(';').filter(|&s| s <= 8) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..semi];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => name
                .strip_prefix('#')
                .and_then(|n| match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => n.parse().ok(),
                })
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `text` with every run of whitespace one space.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split a paragraph at a sentence end: `.`, `?` or `!` (and any closing quote
/// or bracket after it) followed by a space and a capital, an opening quote or
/// bracket and a capital; `e.g.`, `i.e.`, `etc.` and `vs.` do not end one.
fn sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut from) = (Vec::new(), 0);
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '.' | '?' | '!') {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], '"' | ')' | '\u{201d}' | '\u{2019}') {
                j += 1;
            }
            let k = j + 1;
            let starts = chars.get(j).is_some_and(|c| *c == ' ')
                && chars.get(k).is_some_and(|c| {
                    c.is_uppercase()
                        || (matches!(c, '"' | '(' | '\u{201c}')
                            && chars.get(k + 1).is_some_and(|n| n.is_uppercase()))
                });
            let word: String = chars[from..i]
                .iter()
                .rev()
                .take_while(|c| !c.is_whitespace())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let abbreviation = chars[i] == '.'
                && matches!(
                    word.trim_start_matches('(').to_ascii_lowercase().as_str(),
                    "e.g" | "i.e" | "etc" | "vs"
                );
            if starts && !abbreviation {
                out.push(chars[from..j].iter().collect::<String>());
                from = k;
                i = k;
                continue;
            }
        }
        i += 1;
    }
    out.push(chars[from..].iter().collect());
    out.into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| s.chars().any(char::is_alphabetic))
        .collect()
}

/// The kind of the strongest BCP 14 keyword in `sentence` and whether it is
/// negated (`MUST NOT`). Only the all-capital words are keywords.
fn keyword(sentence: &str) -> Option<(&'static str, bool)> {
    let words: Vec<&str> = sentence
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .collect();
    let mut best: Option<(&'static str, bool)> = None;
    for (n, word) in words.iter().enumerate() {
        let kind = match *word {
            "MUST" => "required",
            "SHOULD" => "recommended",
            _ => continue,
        };
        let negated = words.get(n + 1) == Some(&"NOT");
        if best.is_none_or(|(k, _)| kind == "required" && k != "required") {
            best = Some((kind, negated));
        }
    }
    best
}

/// The id characters of a definition's name: `requestMIDIAccess()` is
/// `requestMIDIAccess`.
fn name_of(dfn: &str) -> String {
    dfn.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect()
}

/// The first number of a heading text (`4.3.1 MIDIOptions` is `4.3.1`); an
/// appendix (`A.`) has none.
fn heading_number(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?.trim_end_matches('.');
    let numeric = !first.is_empty()
        && first
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    numeric.then(|| first.to_owned())
}

/// The reading of one page: the units found so far and where in the page the
/// scanner is.
#[derive(Default)]
struct Reader {
    items: Vec<Item>,
    headings: BTreeSet<String>,
    /// The deepest heading seen, when it is in a section read.
    section: Option<String>,
    /// The definition the text under the heading belongs to.
    scope: String,
    counts: BTreeMap<(String, String), usize>,
    /// The kind a list item takes from the paragraph before it.
    inherited: Option<&'static str>,
    buf: String,
    /// Whether the open block is inside a list item.
    in_item: bool,
    /// The names of the open elements.
    stack: Vec<String>,
    /// The depth at which a skipped element opened, while one is open.
    skipping: Option<usize>,
    /// The text of the heading being read.
    heading: Option<String>,
    /// The text of the first `dfn` of the `dt` being read, and whether it is
    /// still open.
    term: Option<(String, bool)>,
}

impl Reader {
    fn push(&mut self, text: &str, kind: Option<(&'static str, bool)>, step: bool) {
        let Some(section) = self.section.clone() else {
            return;
        };
        let n = self
            .counts
            .entry((section.clone(), self.scope.clone()))
            .or_default();
        *n += 1;
        let scope = if self.scope.is_empty() {
            String::new()
        } else {
            format!("/{}", self.scope)
        };
        let mut facts = Vec::new();
        if step {
            facts.push("step=1");
        }
        if kind.is_some_and(|(_, negated)| negated) {
            facts.push("neg=1");
        }
        self.items.push(Item {
            maturity: "",
            id: format!("{PREFIX}{section}{scope}#{n}"),
            kind: kind.map_or("", |(k, _)| k),
            section: format!("WebMIDI \u{a7}{section}"),
            facts: facts.join(" "),
            text: text.to_owned(),
        });
    }

    /// End the open block: its text becomes units.
    fn flush(&mut self) {
        let text = collapse(&decode(&std::mem::take(&mut self.buf)));
        if text.is_empty() {
            return;
        }
        if self.in_item {
            let kind = keyword(&text).or(self.inherited.map(|k| (k, false)));
            self.push(&text, kind, true);
            return;
        }
        self.inherited = None;
        for sentence in sentences(&text) {
            let kind = keyword(&sentence);
            self.push(&sentence, kind, false);
        }
        if text.ends_with(':') {
            self.inherited = keyword(&text).map(|(k, _)| k);
        }
    }

    fn heading(&mut self, text: &str) {
        let number = heading_number(&collapse(&decode(text)));
        self.scope.clear();
        self.inherited = None;
        self.section = number.filter(|n| {
            self.headings.insert(n.clone());
            READ.contains(&n.split('.').next().unwrap_or(""))
        });
    }

    /// The text between two tags.
    fn text(&mut self, text: &str) {
        if self.skipping.is_some() {
            return;
        }
        if let Some(h) = self.heading.as_mut() {
            h.push_str(text);
            return;
        }
        if let Some((t, true)) = self.term.as_mut() {
            t.push_str(text);
        }
        self.buf.push_str(text);
    }

    fn inside_item(&self) -> bool {
        self.stack.iter().any(|n| n == "li")
    }

    fn close(&mut self, name: &str) {
        if let Some(i) = self.stack.iter().rposition(|n| n == name) {
            self.stack.truncate(i);
        }
        if self.skipping.is_some_and(|d| self.stack.len() < d) {
            self.skipping = None;
        }
        if self.skipping.is_some() {
            return;
        }
        if matches!(name, "h2" | "h3" | "h4")
            && let Some(text) = self.heading.take()
        {
            self.heading(&text);
        } else if name == "dfn"
            && let Some((_, open)) = self.term.as_mut()
        {
            *open = false;
        } else if name == "dt" {
            if let Some((term, _)) = self.term.take() {
                let term = name_of(&term);
                if !term.is_empty() {
                    self.scope = term;
                }
            }
            self.buf.clear();
        } else if BLOCKS.contains(&name) {
            self.flush();
            self.in_item = self.inside_item();
        }
    }

    fn open(&mut self, name: &str, attrs: &str) {
        if !VOID.contains(&name) {
            self.stack.push(name.to_owned());
        }
        if self.skipping.is_none() && (SKIPPED.contains(&name) || has_class(attrs, &BOXES)) {
            self.skipping = Some(self.stack.len());
        }
        if self.skipping.is_some() {
            return;
        }
        if matches!(name, "h2" | "h3" | "h4") {
            self.flush();
            self.heading = Some(String::new());
        } else if name == "dt" {
            self.flush();
            self.term = Some((String::new(), false));
        } else if name == "dfn"
            && let Some((term, open)) = self.term.as_mut()
            && term.is_empty()
        {
            *open = true;
        } else if BLOCKS.contains(&name) {
            self.flush();
            self.in_item = self.inside_item();
        }
    }

    /// The units, once the page is read.
    fn finish(mut self) -> Result<Vec<Item>, String> {
        self.flush();
        let missing: Vec<&str> = HEADINGS
            .iter()
            .copied()
            .filter(|h| !self.headings.contains(*h))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the spec text has no heading {} of the sections it is read from",
                missing.join(", ")
            ));
        }
        let mut seen = BTreeSet::new();
        for item in &self.items {
            if !seen.insert(&item.id) {
                return Err(format!("two units have the id `{}`", item.id));
            }
        }
        Ok(self.items)
    }
}

/// The units the spec HTML `html` gives, in document order.
pub(super) fn extract(html: &str) -> Result<Vec<Item>, String> {
    let pinned = html.find("This version:").is_some_and(|at| {
        html[at..]
            .get(..600)
            .unwrap_or(&html[at..])
            .contains(&format!("href=\"{VERSION}\""))
    });
    if !pinned {
        return Err(format!(
            "the spec text is not the pinned W3C Working Draft {VERSION}"
        ));
    }
    let mut r = Reader::default();
    let mut at = 0;
    while at < html.len() {
        let Some(lt) = html[at..].find('<').map(|i| at + i) else {
            break;
        };
        r.text(&html[at..lt]);
        if html[lt..].starts_with("<!--") {
            at = html[lt..].find("-->").map_or(html.len(), |i| lt + i + 3);
            continue;
        }
        let Some((t, next)) = tag(html, lt) else {
            at = lt + 1;
            r.text("<");
            continue;
        };
        at = next;
        if t.closing {
            r.close(&t.name);
        } else {
            r.open(&t.name, t.attrs);
        }
    }
    r.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> String {
        let mut headings = String::new();
        for h in HEADINGS {
            let level = h.split('.').count() + 1;
            headings.push_str(&format!(
                "<h{level}><bdi class=\"secno\">{h} </bdi> T</h{level}>\n"
            ));
        }
        format!(
            "<dt>This version:</dt><dd><a href=\"{VERSION}\">x</a></dd>\n<nav><h2>Table of Contents</h2></nav>{headings}{body}"
        )
    }

    fn at_section(body: &str) -> String {
        page("").replace(
            "<h2><bdi class=\"secno\">4 </bdi> T</h2>",
            &format!("<h2><bdi class=\"secno\">4 </bdi> T</h2>{body}"),
        )
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn a_page_that_is_not_the_pinned_draft_is_refused() {
        let other = page("").replace("20261125", "20990101");
        assert!(extract(&other).unwrap_err().contains("pinned"));
        assert!(extract("<p>nothing</p>").is_err());
    }

    #[test]
    fn a_missing_heading_is_an_error() {
        let short = page("").replace("5.4.2 ", "5.4.9 ");
        assert!(extract(&short).unwrap_err().contains("5.4.2"));
    }

    #[test]
    fn only_all_capital_must_and_should_are_keywords_and_not_negates() {
        let html = at_section(
            "<p>A UA MUST do it. It should not count. A UA SHOULD do that. A UA MUST NOT stop.</p>",
        );
        let items = extract(&html).unwrap();
        let got: Vec<(&str, &str, &str)> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.facts.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("webmidi/4#1", "required", ""),
                ("webmidi/4#2", "", ""),
                ("webmidi/4#3", "recommended", ""),
                ("webmidi/4#4", "required", "neg=1"),
            ]
        );
        assert_eq!(items[0].section, "WebMIDI §4");
    }

    #[test]
    fn a_step_takes_the_kind_of_the_paragraph_that_opens_its_list() {
        let html = at_section(
            "<p>The UA MUST run the following steps:</p><ol><li>Let <var>a</var> be b.</li><li>Throw if c; the UA SHOULD log it.</li></ol><p>Then rest.</p><ol><li>Loose step.</li></ol>",
        );
        let items = extract(&html).unwrap();
        let got: Vec<(&str, &str, &str)> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.facts.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("webmidi/4#1", "required", ""),
                ("webmidi/4#2", "required", "step=1"),
                ("webmidi/4#3", "recommended", "step=1"),
                ("webmidi/4#4", "", ""),
                ("webmidi/4#5", "", "step=1"),
            ]
        );
    }

    #[test]
    fn notes_idl_and_sections_not_read_give_no_unit() {
        let html = format!(
            "{}<h2><bdi class=\"secno\">6. </bdi> Privacy</h2><p>The UA MUST be unread.</p>",
            at_section(
                "<div class=\"note\"><p>A note MUST be unread.</p></div><pre class=\"idl\">interface X MUST {}</pre><p>Read me.</p>"
            )
        );
        let items = extract(&html).unwrap();
        assert_eq!(ids(&items), ["webmidi/4#1"]);
        assert_eq!(items[0].text, "Read me.");
    }

    #[test]
    fn a_definition_names_the_scope_of_its_text() {
        let html = page("").replace(
            "<h4><bdi class=\"secno\">5.4.2 </bdi> T</h4>",
            "<h4><bdi class=\"secno\">5.4.2 </bdi> T</h4><dl><dt><dfn data-dfn-type=\"method\">send</dfn>()</dt><dd>Enqueues it. Then sends.</dd><dt>sequence&lt;octet&gt; data</dt><dd>Bytes.</dd><dt><dfn>clear</dfn></dt><dd>Clears.</dd></dl>",
        );
        let items = extract(&html).unwrap();
        assert_eq!(
            ids(&items),
            [
                "webmidi/5.4.2/send#1",
                "webmidi/5.4.2/send#2",
                "webmidi/5.4.2/send#3",
                "webmidi/5.4.2/clear#1",
            ]
        );
    }

    #[test]
    fn an_abbreviation_does_not_end_a_sentence() {
        assert_eq!(
            sentences("It opens (e.g. When called). Then it ends. Done? Yes! Next"),
            [
                "It opens (e.g. When called).",
                "Then it ends.",
                "Done?",
                "Yes!",
                "Next"
            ]
        );
        assert_eq!(
            sentences("Calls MIDIPort.open() twice."),
            ["Calls MIDIPort.open() twice."]
        );
    }

    #[test]
    fn entities_decode_and_whitespace_collapses() {
        assert_eq!(
            collapse(&decode("a&lt;b&gt;\n  &amp; &#8220;c&#x201d;")),
            "a<b> & \u{201c}c\u{201d}"
        );
    }
}
