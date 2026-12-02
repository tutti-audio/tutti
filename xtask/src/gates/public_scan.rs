//! The walk of a file's public items, shared by the gates that judge a signature
//! (`check-buffers`, `check-width`, `check-external-types`).
//!
//! A gate hands [`scan_with`] a [`Judge`]; it returns the [`Site`]s: each public
//! `fn`, `type`, struct field, enum variant and public-trait method whose text
//! the judge names.

use super::lex::{blank, find_word_from, ident_at, matching, strip_attrs, test_ranges, word};

/// A site: its key and what it names.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Site {
    pub(super) key: String,
    pub(super) why: String,
}

/// Collapses whitespace: a run between two word characters is one space, any
/// other run vanishes (`& mut [ f32 ]` is `&mut [f32]`).
pub(super) fn squash(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending = true;
            continue;
        }
        let last_word = out.as_bytes().last().is_some_and(|&b| word(b));
        if pending && last_word && (c.is_ascii_alphanumeric() || c == '_') {
            out.push(' ');
        }
        pending = false;
        out.push(c);
    }
    out
}

/// The top-level (outside `()`, `[]`, `{}` and `<>`) comma-separated parts.
pub(super) fn split_top(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let (mut depth, mut from) = (0i32, 0);
    let mut parts = Vec::new();
    for i in 0..b.len() {
        match b[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'>' if i == 0 || b[i - 1] != b'-' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&text[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

/// An `impl` or `trait` body: where it is, what owns its items.
pub(super) struct Block {
    pub(super) open: usize,
    pub(super) close: usize,
    pub(super) owner: String,
    generic: bool,
    /// A `pub trait`: its methods are public.
    public_trait: bool,
}

fn names_sample(text: &str) -> bool {
    let t = squash(text);
    find_word_from(&t, "Sample", 0).is_some() || find_word_from(&t, "Float", 0).is_some()
}

/// The last path segment of the type an `impl` header is for.
pub(super) fn impl_owner(header: &str) -> String {
    let mut h = header.trim();
    if h.starts_with('<')
        && let Some(close) = matching(h, 0, b'<', b'>')
    {
        h = h[close + 1..].trim();
    }
    if let Some(w) = find_word_from(h, "where", 0) {
        h = h[..w].trim();
    }
    if let Some(f) = find_word_from(h, "for", 0) {
        h = h[f + 3..].trim();
    }
    let h = h.trim_start_matches(['&', '!']);
    let h = h.strip_prefix("mut ").unwrap_or(h).trim();
    let h = h.strip_prefix("dyn ").unwrap_or(h).trim();
    let path: String = h
        .chars()
        .take_while(|&c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        .collect();
    match path.rsplit("::").next() {
        Some(last) if !last.is_empty() => last.to_owned(),
        _ => "impl".to_owned(),
    }
}

/// The text before `at`, trimmed.
fn before(code: &str, at: usize) -> &str {
    code[..at].trim_end()
}

/// The `impl` and `trait` bodies of a file.
pub(super) fn blocks(code: &str) -> Vec<Block> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    for kw in ["impl", "trait"] {
        let mut from = 0;
        while let Some(at) = find_word_from(code, kw, from) {
            from = at + kw.len();
            let head = before(code, at);
            let head_ok = head.is_empty()
                || head.ends_with(['}', ';', '{', ']'])
                || head.ends_with("unsafe")
                || head.ends_with("default")
                || head.ends_with("auto")
                || head.ends_with("pub");
            if !head_ok {
                continue;
            }
            let mut depth = 0i32;
            let mut open = None;
            for (i, &c) in b.iter().enumerate().skip(from) {
                match c {
                    b'(' | b'[' => depth += 1,
                    b')' | b']' => depth -= 1,
                    b';' if depth == 0 => break,
                    b'{' if depth == 0 => {
                        open = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let Some(open) = open else { continue };
            let Some(close) = matching(code, open, b'{', b'}') else {
                continue;
            };
            let header = &code[from..open];
            let owner = if kw == "impl" {
                impl_owner(header)
            } else {
                header
                    .trim()
                    .chars()
                    .take_while(|&c| c.is_ascii_alphanumeric() || c == '_')
                    .collect()
            };
            let public_trait = kw == "trait"
                && (head.ends_with("pub") || head.ends_with("pub unsafe"))
                && !head.ends_with(')');
            out.push(Block {
                open,
                close,
                owner,
                generic: names_sample(header),
                public_trait,
            });
        }
    }
    out
}

/// The end of a signature or alias: the first `{` or `;` outside `()` and `[]`.
pub(super) fn item_end(code: &str, from: usize) -> usize {
    let mut depth = 0i32;
    for (i, &c) in code.as_bytes().iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' | b';' if depth == 0 => return i,
            _ => {}
        }
    }
    code.len()
}

/// The end of a struct or enum header: the first `{`, `(` or `;` outside `<>`.
pub(super) fn header_end(code: &str, from: usize) -> usize {
    let b = code.as_bytes();
    let mut depth = 0i32;
    for i in from..b.len() {
        match b[i] {
            b'<' => depth += 1,
            b'>' if b[i - 1] != b'-' => depth -= 1,
            b'{' | b'(' | b';' if depth == 0 => return i,
            _ => {}
        }
    }
    b.len()
}

/// How a gate judges a public item's text: what it names, or `None`. The
/// flag is whether the item is generic over a sample.
pub(super) type Judge<'a> = &'a dyn Fn(&str, bool) -> Option<String>;

/// The public items of one file's text that `judge` names, keyed as the list is.
pub(super) fn scan_with(path: &str, src: &str, judge: Judge) -> Vec<Site> {
    let code = blank(src);
    let tests = test_ranges(&code);
    let in_test = |p: usize| tests.iter().any(|&(a, z)| a <= p && p <= z);
    let blocks = blocks(&code);
    let owner_of = |p: usize| {
        blocks
            .iter()
            .filter(|b| b.open < p && p < b.close)
            .max_by_key(|b| b.open)
    };
    let mut sites = Vec::new();
    let mut add = |key: String, why: Option<String>| {
        if let Some(why) = why {
            sites.push(Site {
                key: format!("{path}::{key}"),
                why,
            });
        }
    };
    let fn_site = |p: usize, name_from: usize| {
        let (name, _) = ident_at(&code, name_from);
        let end = item_end(&code, name_from);
        let owner = owner_of(p);
        let generic = names_sample(&code[p..end]) || owner.is_some_and(|b| b.generic);
        let key = match owner {
            Some(b) => format!("{}::{name}", b.owner),
            None => name.to_owned(),
        };
        (key, judge(&code[p..end], generic), end)
    };

    let mut from = 0;
    while let Some(p) = find_word_from(&code, "pub", from) {
        from = p + 3;
        if in_test(p) || code[from..].trim_start().starts_with('(') {
            continue;
        }
        let mut at = from;
        let kind = loop {
            let (w, end) = ident_at(&code, at);
            match w {
                "const" | "async" | "unsafe" | "default" => at = end,
                "extern" => {
                    // The ABI string is blanked to its quotes.
                    let rest = code[end..].trim_start();
                    at = end;
                    if rest.starts_with('"') {
                        let open = code[end..].find('"').map_or(end, |q| end + q);
                        at = code[open + 1..].find('"').map_or(open, |q| open + 1 + q) + 1;
                    }
                }
                _ => break (w, end),
            }
        };
        let (w, end) = kind;
        match w {
            "fn" => {
                let (key, why, stop) = fn_site(p, end);
                add(key, why);
                from = stop;
            }
            "type" => {
                let (name, _) = ident_at(&code, end);
                let stop = item_end(&code, end);
                let generic = names_sample(&code[p..stop]);
                add(name.to_owned(), judge(&code[p..stop], generic));
                from = stop;
            }
            "struct" | "enum" => {
                let (name, name_end) = ident_at(&code, end);
                let hend = header_end(&code, name_end);
                let generic = names_sample(&code[end..hend]);
                let is_enum = w == "enum";
                let (o, c) = match code.as_bytes().get(hend) {
                    Some(b'{') => (b'{', b'}'),
                    Some(b'(') => (b'(', b')'),
                    _ => continue,
                };
                let Some(close) = matching(&code, hend, o, c) else {
                    continue;
                };
                for (i, seg) in split_top(&code[hend + 1..close]).iter().enumerate() {
                    let seg = strip_attrs(seg);
                    if is_enum {
                        let (var, vend) = ident_at(seg, 0);
                        if !var.is_empty() {
                            add(format!("{name}.{var}"), judge(&seg[vend..], generic));
                        }
                        continue;
                    }
                    let Some(rest) = seg.strip_prefix("pub") else {
                        continue;
                    };
                    if rest.trim_start().starts_with('(')
                        || rest.starts_with(|c: char| word(c as u8))
                    {
                        continue;
                    }
                    let (member, ty) = if o == b'{' {
                        match rest.split_once(':') {
                            Some((m, t)) => (m.trim().to_owned(), t),
                            None => continue,
                        }
                    } else {
                        (i.to_string(), rest)
                    };
                    add(format!("{name}.{member}"), judge(ty, generic));
                }
                from = close;
            }
            _ => {}
        }
    }

    for b in blocks.iter().filter(|b| b.public_trait && !in_test(b.open)) {
        let mut depth = 0i32;
        let mut i = b.open + 1;
        while i < b.close {
            match code.as_bytes()[i] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                b'f' if depth == 0 => {
                    let (w, end) = ident_at(&code, i);
                    let named = !ident_at(&code, end).0.is_empty();
                    let starts = i == 0 || !word(code.as_bytes()[i - 1]);
                    if w == "fn" && named && starts {
                        let (name, _) = ident_at(&code, end);
                        let stop = item_end(&code, end);
                        let generic = names_sample(&code[i..stop]) || b.generic;
                        add(
                            format!("{}::{name}", b.owner),
                            judge(&code[i..stop], generic),
                        );
                        i = stop;
                        continue;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    sites
}
