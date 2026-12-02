use super::Side;
use super::check::{Require, check};
use super::parse::parse_row;
use super::regen::Regen;
use crate::gates::fake::Mem;
use crate::gates::{Report, tutti_spec};

const FUND_PATH: &str = "docs/spec/01-fundamentals.md";
const FUND_ROWS: &str = "testing/conformance/tutti-fund.txt";
const FUND: &str = "\
# 1. Fundamentals

Status: draft.

## 1.1 Parties

1. The host owns the instance. `fund.parties#1`
2. A format mapping binds the host.
   `fund.clap#1`
3. *Retired: the app owns it.* `fund.parties#3`
";

/// The `tutti-fund.txt` the generator writes for `spec`.
fn inventory(spec: &str, old: Option<&str>) -> Regen {
    let tree = Mem::with(&[(FUND_PATH, spec)]);
    let sources = tutti_spec::extract(&tree).unwrap();
    let source = sources.iter().find(|s| s.file == "tutti-fund.txt").unwrap();
    Regen::tutti(old, source).unwrap()
}

fn run(files: &[(&str, &str)]) -> Report {
    check(
        &Mem::with(files),
        Err("absent".to_owned()),
        &|_| Err("no specs".to_owned()),
        &|| Err("no sf2".to_owned()),
        &|| Err("no webmidi".to_owned()),
        Require::default(),
    )
}

fn has(r: &Report, needle: &str) -> bool {
    r.findings.iter().any(|f| f.contains(needle))
}

#[test]
fn the_committed_rows_equal_the_extraction_of_the_spec() {
    let rows = inventory(FUND, None).text;
    let r = run(&[(FUND_PATH, FUND), (FUND_ROWS, &rows)]);
    assert!(r.passed(), "{:?}", r.findings);
    assert_eq!(inventory(FUND, Some(&rows)).text, rows);
}

#[test]
fn a_new_statement_is_a_row_on_its_side_with_its_sentence_for_a_paraphrase() {
    let text = inventory(FUND, None).text;
    let rows: Vec<_> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| parse_row(l).unwrap())
        .collect();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["tutti.fund.parties#1", "tutti.fund.clap#1"]);
    assert_eq!(rows[0].side, Side::Spec("host".to_owned()));
    assert_eq!(rows[0].paraphrase, "The host owns the instance.");
    assert_eq!(rows[1].side, Side::Spec("format".to_owned()));
    assert_eq!(rows[1].maturity, "draft");
}

#[test]
fn a_hand_side_follows_its_sentence_when_the_statement_moves_and_a_reworded_one_fails() {
    let text = inventory(FUND, None).text;
    let handed = text.replace("tutti.fund.parties#1 | host", "tutti.fund.parties#1 | app");
    let moved = FUND.replace(
        "1. The host owns the instance. `fund.parties#1`",
        "1. A first. `fund.parties#1`\n2. The host owns the instance. `fund.parties#2`",
    );
    let regen = inventory(&moved, Some(&handed));
    assert!(regen.changed.is_empty() && regen.orphans.is_empty());
    assert!(regen.text.contains("tutti.fund.parties#2 | app | draft"));
    let reworded = inventory(&FUND.replace("owns", "borrows"), Some(&handed));
    assert_eq!(reworded.changed.len(), 1);
    let r = run(&[(FUND_PATH, FUND), (FUND_ROWS, &reworded.text)]);
    assert!(has(
        &r,
        "requirement text changed under hand columns: row `tutti.fund.parties#1`"
    ));
}

#[test]
fn an_edited_statement_under_its_old_digest_fails_the_gate() {
    let rows = inventory(FUND, None).text;
    let edited = FUND.replace("owns", "borrows");
    let r = run(&[(FUND_PATH, &edited), (FUND_ROWS, &rows)]);
    assert!(has(
        &r,
        "the tutti spec row `tutti.fund.parties#1` stores digest"
    ));
}

#[test]
fn a_deleted_statement_and_a_statement_with_no_row_fail_the_gate() {
    let rows = inventory(FUND, None).text;
    let deleted = FUND.replace("1. The host owns the instance. `fund.parties#1`\n", "");
    let r = run(&[(FUND_PATH, &deleted), (FUND_ROWS, &rows)]);
    assert!(has(&r, "the tutti spec row `tutti.fund.parties#1`"));
    let r = run(&[(FUND_PATH, FUND)]);
    assert!(has(&r, "the tutti spec text gives `tutti.fund.parties#1`"));
}

#[test]
fn a_tag_names_a_statement_row_and_a_retired_or_unknown_id_names_no_row() {
    let rows = inventory(FUND, None).text;
    let tagged = |id: &str| {
        let src = format!("/// Spec: {id}\n#[test]\nfn holds() {{}}\n");
        run(&[
            (FUND_PATH, FUND),
            (FUND_ROWS, &rows),
            ("crates/x/src/lib.rs", &src),
        ])
    };
    let ok = tagged("tutti.fund.parties#1");
    assert!(ok.passed(), "{:?}", ok.findings);
    for id in ["tutti.fund.parties#3", "tutti.x.y#1"] {
        assert!(
            has(
                &tagged(id),
                &format!("the Spec tag names unknown id `{id}`")
            ),
            "{id}"
        );
    }
}
