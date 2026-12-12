//! The lexical reading of `pub use` items that the umbrella gates share.
//!
//! A file is lexed (comments and literals blanked, so prose is not code) and each
//! `pub use .. ;` is read as a use tree into its leaves: the item a leaf names (the
//! path it comes from and its own name), the name it exports (the alias when there
//! is an `as`) and whether it re-exports a crate or module whole. `pub(crate) use`
//! is not a re-export.
//!
//! One walker serves every reader: the statements of `pub use` ([`statements`]) and the
//! exported items `umbrella-api` reads ([`uses`]).

use super::lex::{blank, find_word_from, matching, word};

/// `(::|\w+|[{},*])` tokens of a `use` body.
fn tokens(body: &str) -> Vec<&str> {
    let b = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b':' && b.get(i + 1) == Some(&b':') {
            out.push(&body[i..i + 2]);
            i += 2;
        } else if word(b[i]) {
            let s = i;
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            out.push(&body[s..i]);
        } else if matches!(b[i], b'{' | b'}' | b',' | b'*') {
            out.push(&body[i..=i]);
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

/// `pub use` statements of lexed `code`, as `(start, end of the ';')`.
fn pub_uses(code: &str) -> Vec<(usize, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("pub") {
        if at > 0 && (word(b[at - 1]) || b[at - 1] == b')') {
            continue;
        }
        let rest = &code[at + 3..];
        let after = rest.trim_start();
        if after.len() == rest.len() {
            continue;
        }
        let Some(kw) = after.strip_prefix("use") else {
            continue;
        };
        if kw.bytes().next().is_some_and(word) {
            continue;
        }
        let body = code.len() - kw.len();
        if let Some(semi) = code[body..].find(';') {
            out.push((at, body + semi));
        }
    }
    out
}

/// One leaf of a `pub use` tree.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Leaf {
    /// The name the leaf exports; `*` for a glob.
    pub(super) name: String,
    /// The path the item comes from, crate first, and its own name before an `as`.
    pub(super) path: Vec<String>,
    pub(super) source: String,
    pub(super) kind: Kind,
}

/// What a leaf of a `pub use` tree names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// An item or a module by name.
    Item,
    /// A glob (`m::*`); `source` and `name` are the `*` token.
    Glob,
    /// A bare `tutti_` crate (`tutti_x`, `tutti_x as y`).
    Crate,
    /// `self` of a group under a `tutti_` crate (`tutti_x::m::{self}`):
    /// `source` is then the group's own name and `path` what precedes it.
    SelfOf,
}

impl Leaf {
    /// Whether the leaf re-exports a crate or module whole: anything but an item.
    pub(super) fn is_whole(&self) -> bool {
        self.kind != Kind::Item
    }

    /// The crate the item comes from; empty for a bare name.
    pub(super) fn krate(&self) -> &str {
        self.path.first().map_or("", String::as_str)
    }
}

/// The leaves of the use tree in `t` at `*k` under the prefix `pre`.
fn leaves(t: &[&str], k: &mut usize, pre: &[String], out: &mut Vec<Leaf>) {
    let mut path = pre.to_vec();
    if t.get(*k) == Some(&"::") {
        *k += 1;
    }
    while *k < t.len() {
        let tok = t[*k];
        if tok == "{" {
            *k += 1;
            while *k < t.len() && t[*k] != "}" {
                leaves(t, k, &path, out);
                if t.get(*k) == Some(&",") {
                    *k += 1;
                }
            }
            *k += 1;
            return;
        }
        let glob = tok == "*";
        if !glob && !tok.bytes().all(word) {
            *k += 1;
            return;
        }
        *k += 1;
        if !glob && t.get(*k) == Some(&"::") {
            path.push(tok.to_owned());
            *k += 1;
            continue;
        }
        let alias = if t.get(*k) == Some(&"as") {
            *k += 2;
            t.get(*k - 1).copied()
        } else {
            None
        };
        let self_leaf = tok == "self";
        let (source, path) = match (self_leaf, path.split_last()) {
            (true, Some((last, rest))) => (last.clone(), rest.to_vec()),
            _ => (tok.to_owned(), path),
        };
        let tutti = path.first().is_some_and(|p| p.starts_with("tutti_"));
        let crate_whole = tutti || (path.is_empty() && source.starts_with("tutti_"));
        let kind = if glob {
            Kind::Glob
        } else if self_leaf && crate_whole {
            Kind::SelfOf
        } else if path.is_empty() && source.starts_with("tutti_") {
            Kind::Crate
        } else {
            Kind::Item
        };
        out.push(Leaf {
            name: alias.unwrap_or(&source).to_owned(),
            path,
            source,
            kind,
        });
        return;
    }
}

/// A `pub use` statement of lexed code: where it sits and its leaves.
pub(super) struct Statement {
    pub(super) leaves: Vec<Leaf>,
}

/// The `pub use` statements of `code`, which [`blank`] has lexed.
pub(super) fn statements(code: &str) -> Vec<Statement> {
    pub_uses(code)
        .into_iter()
        .map(|(at, semi)| {
            let body = code[at + 3..semi].trim_start();
            let t = tokens(&body["use".len()..]);
            let mut leaves_ = Vec::new();
            leaves(&t, &mut 0, &[], &mut leaves_);
            Statement { leaves: leaves_ }
        })
        .collect()
}

/// The `pub use` leaves of the source `src`.
pub(super) fn uses(src: &str) -> Vec<Leaf> {
    statements(&blank(src))
        .into_iter()
        .flat_map(|s| s.leaves)
        .collect()
}

/// The inline `mod NAME { .. }` blocks of lexed `code`, as `(name, open, close)`.
pub(super) fn inline_mods(code: &str) -> Vec<(String, usize, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = find_word_from(code, "mod", from) {
        from = at + 3;
        let mut i = from;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while i < b.len() && word(b[i]) {
            i += 1;
        }
        let name = &code[s..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if !name.is_empty()
            && b.get(i) == Some(&b'{')
            && let Some(close) = matching(code, i, b'{', b'}')
        {
            out.push((name.to_owned(), i, close));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(src: &str) -> Vec<(Vec<String>, String, String, Kind)> {
        uses(src)
            .into_iter()
            .map(|l| (l.path, l.source, l.name, l.kind))
            .collect()
    }

    fn leaf(
        path: &[&str],
        source: &str,
        name: &str,
        kind: Kind,
    ) -> (Vec<String>, String, String, Kind) {
        (
            path.iter().map(|p| (*p).to_owned()).collect(),
            source.to_owned(),
            name.to_owned(),
            kind,
        )
    }

    #[test]
    fn a_tree_is_read_into_the_item_each_leaf_names_and_the_name_it_exports() {
        let got =
            items("pub use tutti_x::{A, B as C, m::{D, self as E}};\npub(crate) use tutti_y::Z;\n");
        assert_eq!(
            got,
            [
                leaf(&["tutti_x"], "A", "A", Kind::Item),
                leaf(&["tutti_x"], "B", "C", Kind::Item),
                leaf(&["tutti_x", "m"], "D", "D", Kind::Item),
                leaf(&["tutti_x"], "m", "E", Kind::SelfOf),
            ]
        );
    }

    #[test]
    fn a_crate_a_self_and_a_glob_are_whole() {
        for (src, kind) in [
            ("pub use tutti_x;", Kind::Crate),
            ("pub use ::tutti_x as y;", Kind::Crate),
            ("pub use tutti_x::{self};", Kind::SelfOf),
            ("pub use tutti_x::m::*;", Kind::Glob),
            ("pub use local::*;", Kind::Glob),
        ] {
            assert!(items(src).iter().all(|i| i.3 == kind), "{src}");
        }
        assert_eq!(items("pub use tutti_x::m;")[0].3, Kind::Item);
    }

    #[test]
    fn comments_and_strings_are_not_code() {
        assert!(uses("// pub use a::A;\nconst S: &str = \"pub use b::B;\";\n").is_empty());
    }
}
