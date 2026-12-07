//! The umbrella's root surface, a part of `check-umbrella`.
//!
//! What an application writes is at the root of `crates/tutti/src/lib.rs`; the rest of the
//! exports sit in the module that groups them. The root names are the exported names of
//! the `pub use` leaves outside every module ([`super::umbrella::exports`]). [`LIST`] holds
//! them, one per line, sorted: a root name with no row fails ("a new root name"), and a row
//! with no root name (a name moved into a module, or deleted) fails as stale, so the list
//! only shrinks. A name that must join the root is justified by a program that writes it.

use super::ratchet;
use super::umbrella::{Export, SRC, exports, file_module};
use super::{Report, Tree};
use std::collections::BTreeSet;

const GATE: &str = "umbrella-root";
pub(crate) const LIST: &str = "xtask/umbrella-root.txt";

/// The names the root exports, as a set.
fn root_names(tree: &dyn Tree) -> BTreeSet<String> {
    exports(tree, SRC)
        .1
        .into_iter()
        .filter(|e| e.module.is_empty() && file_module(&e.path).is_empty())
        .map(|Export { leaf, .. }| leaf)
        .filter(|l| !l.is_whole() && l.name != "_")
        .map(|l| l.name)
        .collect()
}

pub(super) fn check(tree: &dyn Tree) -> Report {
    let mut r = Report::default();
    let rows = match ratchet::read_rows(tree, GATE, LIST, |at, line, errors| {
        if line.split_whitespace().count() != 1 {
            errors.push(format!("{LIST}:{at}: one name per line: {line}"));
            return None;
        }
        Some(line.to_owned())
    }) {
        Ok(rows) => rows,
        Err(report) => return report,
    };
    let found = root_names(tree);
    let listed: BTreeSet<&String> = rows.iter().collect();
    if rows.windows(2).any(|w| w[0] >= w[1]) {
        r.fail(format!(
            "{GATE}: FAIL: {LIST} is not sorted, or repeats a name; sort it"
        ));
    }
    let new: Vec<&String> = found.iter().filter(|n| !listed.contains(n)).collect();
    if !new.is_empty() {
        r.fail(format!(
            "{GATE}: FAIL (a new root name: move it to the module it belongs to, or justify it \
             by a program that names it and add a row to {LIST}):"
        ));
        new.iter().for_each(|n| r.fail(format!("  {n}")));
    }
    let stale: Vec<&&String> = listed.iter().filter(|n| !found.contains(**n)).collect();
    if !stale.is_empty() {
        r.fail(format!(
            "{GATE}: FAIL (a row of {LIST} is no root name; delete it):"
        ));
        stale.iter().for_each(|n| r.fail(format!("  {n}")));
    }
    if r.passed() {
        r.say(format!("{GATE}: ok ({} root names)", found.len()));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::super::fake::Mem;
    use super::*;

    const LIB: &str = "crates/tutti/src/lib.rs";

    fn tree(lib: &str, list: &str) -> Mem {
        Mem::with(&[(LIB, lib), (LIST, list)])
    }

    const SRC_TEXT: &str = "pub use tutti_a::{Hz, Db};\npub mod types { pub use tutti_a::Q; }\n";

    #[test]
    fn the_root_names_with_rows_pass_and_a_module_name_needs_none() {
        let r = check(&tree(SRC_TEXT, "# header\nDb\nHz\n"));
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn a_new_root_name_fails_naming_it() {
        let r = check(&tree(SRC_TEXT, "Db\n"));
        assert_eq!(r.findings.len(), 2, "{:?}", r.findings);
        assert!(r.findings[0].contains("a new root name"));
        assert_eq!(r.findings[1], "  Hz");
    }

    #[test]
    fn a_name_moved_into_a_module_leaves_a_stale_row() {
        let moved = "pub use tutti_a::Hz;\npub mod types { pub use tutti_a::Db; }\n";
        let r = check(&tree(moved, "Db\nHz\n"));
        assert_eq!(r.findings.len(), 2, "{:?}", r.findings);
        assert!(r.findings[0].contains("is no root name"));
        assert_eq!(r.findings[1], "  Db");
        assert!(check(&tree(moved, "Hz\n")).passed());
    }

    #[test]
    fn an_alias_is_the_name_the_root_exports() {
        let r = check(&tree("pub use tutti_a::Error as AError;\n", "AError\n"));
        assert!(r.passed(), "{:?}", r.findings);
        assert!(!check(&tree("pub use tutti_a::Error as AError;\n", "Error\n")).passed());
    }

    #[test]
    fn an_unsorted_or_repeated_list_fails() {
        let r = check(&tree(SRC_TEXT, "Hz\nDb\n"));
        assert!(r.findings[0].contains("not sorted"), "{:?}", r.findings);
        let r = check(&tree(SRC_TEXT, "Db\nDb\nHz\n"));
        assert!(r.findings[0].contains("not sorted"), "{:?}", r.findings);
    }

    #[test]
    fn a_missing_list_or_a_row_of_two_words_fails() {
        let m = Mem::with(&[(LIB, SRC_TEXT)]);
        assert_eq!(
            check(&m).findings[0],
            format!("{GATE}: FAIL: {LIST} is missing")
        );
        let r = check(&tree(SRC_TEXT, "Db Hz\n"));
        assert!(
            r.findings[1].contains("one name per line"),
            "{:?}",
            r.findings
        );
    }
}
