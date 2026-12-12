//! The scanning helpers for a file's items, shared by `check-values`, `find` and the
//! `unused-public` recipe: the `impl` and `trait` bodies, an item's end, whitespace-squashed text.

use super::lex::{find_word_from, matching, word};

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
            out.push(Block { open, close, owner });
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
