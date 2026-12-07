//! The repo's static gates (they began as `scripts/check-*.sh`).
//!
//! A gate is a pure function from the repo's files to a [`Report`]. The files
//! come through [`Tree`] (and `git`'s answers through [`Git`]), so a test hands
//! a gate an in-memory tree and asserts the exact findings; the runner (in
//! `main.rs`) reads the real tree, prints [`Report::out`] and exits with the
//! status the script had. Std only, so the matching each script did with
//! `grep -E` or a Python regex is plain string code, written to the same
//! language the pattern accepted (each gate's docs say how).

mod affected;
mod alloc_binaries;
mod buffers;
mod buffers_loops;
mod building;
mod canonical_paths;
mod carry;
mod clap_sys;
mod comments;
mod conformance;
mod conformance_site;
mod decode_boundary;
mod errors;
mod external_types;
mod ffi;
// Backs the local `find` recipe: not a gate.
mod find;
mod guards;
mod hosting;
mod junit;
mod layout;
mod lex;
mod lints;
mod logging;
mod midi_spec;
mod passive_tests;
mod platform;
mod platform_seam;
mod pointers;
mod prose;
mod prose_names;
mod public_api_counts;
mod public_items;
mod public_scan;
mod range_types;
mod ratchet;
mod recipe_lists;
mod session;
mod session_api;
mod sf2_spec;
mod spec_text;
mod submodule_pins;
mod test_paths;
mod test_time;
mod toml;
mod tutti_spec;
mod umbrella;
// Backs the local `umbrella-api` recipe (it needs the docs nightly): not a gate.
mod umbrella_api;
// Backs the local `unused-public` recipe (it needs rust-analyzer): not a gate.
mod scip;
mod unused_public;
// Read by `check-umbrella`.
mod umbrella_collisions;
// Run beside `umbrella` by `check-umbrella`.
mod umbrella_root;
mod use_tree;
mod value_traits;
mod values;
mod vst3_sdk;
mod webmidi_spec;
mod width;

pub(crate) use public_api_counts::{
    count as count_api, skipped as skipped_in_counts, table as count_table,
};
pub(crate) use recipe_lists::Listed;
pub(crate) use umbrella_api::collect;
pub(crate) use unused_public::app_report as unused_public_app;
pub(crate) use unused_public::report as unused_public;

use std::fs;
use std::path::{Path, PathBuf};
use std::process;

/// What a gate reads of the repo. Paths are repo-relative with `/`.
pub(crate) trait Tree {
    /// Every file under `dir`, recursively and sorted, not following links;
    /// a directory whose name `skip_dir` accepts is not entered. Empty when
    /// `dir` does not exist.
    fn files(&self, dir: &str, skip_dir: &dyn Fn(&str) -> bool) -> Vec<String>;
    /// The file's text (invalid UTF-8 is replaced), or `None` when absent.
    fn read(&self, path: &str) -> Option<String>;
}

/// What a gate asks of `git`.
pub(crate) trait Git {
    /// The stdout of `git submodule status -- <path>` with trailing newlines
    /// removed, or `None` when it is empty (or git failed).
    fn submodule_status(&self, path: &str) -> Option<String>;
}

/// What a gate asks of `cargo`.
pub(crate) trait Cargo {
    /// The stdout of `cargo tree --locked <args>`, or its stderr when cargo
    /// fails (a package that is not in the tree is a failure).
    fn tree(&self, args: &[&str]) -> Result<String, String>;
}

/// A gate's result: everything it prints, and the part that is a violation.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// The script's stdout, line by line.
    pub(crate) out: Vec<String>,
    /// The lines of `out` that report a violation; empty means the gate passed.
    pub(crate) findings: Vec<String>,
}

impl Report {
    fn say(&mut self, line: impl Into<String>) {
        self.out.push(line.into());
    }

    fn fail(&mut self, line: impl Into<String>) {
        let line = line.into();
        self.findings.push(line.clone());
        self.out.push(line);
    }

    /// Adds what `other` said and found.
    fn absorb(&mut self, other: Report) {
        self.out.extend(other.out);
        self.findings.extend(other.findings);
    }

    pub(crate) fn passed(&self) -> bool {
        self.findings.is_empty()
    }
}

/// What a gate reads when it runs: the checkout's files and its root.
pub(crate) struct Run<'a> {
    tree: RealTree,
    root: &'a Path,
    /// The recipe's own arguments (`check-paths <crate> <module>...`).
    args: &'a [String],
}

/// A gate that reads only files (and git), as a recipe names it.
pub(crate) struct GateDef {
    /// The recipe's name; the row's key.
    pub(crate) recipe: &'static str,
    /// The name `--dry-run` shows after `gate`.
    shown: &'static str,
    /// Whether the `gates` recipe runs it (`check-conformance` needs the spec
    /// sources and is a step of `ci` alone).
    pub(crate) local: bool,
    run: fn(&Run) -> Report,
}

const fn gate(recipe: &'static str, local: bool, run: fn(&Run) -> Report) -> GateDef {
    GateDef {
        recipe,
        shown: recipe,
        local,
        run,
    }
}

/// Every gate, in the order the `gates` recipe runs them.
pub(crate) const GATES: &[GateDef] = &[
    GateDef {
        shown: "check-canonical-paths",
        ..gate("check-paths", true, |r| {
            canonical_paths::check(&r.tree, r.args)
        })
    },
    gate("check-session", true, |r| {
        session::check(&r.tree, &RealCargo(r.root.to_path_buf()))
    }),
    gate("check-guards", true, |r| {
        guards::check(&r.tree, guards::MIN_SEEN)
    }),
    gate("check-ffi", true, |r| ffi::check(&r.tree)),
    gate("check-errors", true, |r| {
        errors::check(&r.tree, errors::ALLOW)
    }),
    gate("check-layout", true, |r| {
        let mut report = layout::check(&r.tree);
        let lists = recipe_lists::check(&r.tree, &crate::recipes::listed());
        report.out.extend(lists.out);
        report.findings.extend(lists.findings);
        report
    }),
    gate("check-range-types", true, |r| {
        range_types::check(&r.tree, range_types::EXCEPTIONS)
    }),
    gate("check-hosting", true, |r| hosting::check(&r.tree)),
    gate("check-lints", true, |r| lints::check(&r.tree)),
    gate("check-value-traits", true, |r| {
        value_traits::check(&r.tree, value_traits::MIN_FILES)
    }),
    gate("check-submodule-pins", true, |r| {
        submodule_pins::check(&RealGit(r.root.to_path_buf()), submodule_pins::PINS)
    }),
    gate("check-pointers", true, |r| pointers::check(&r.tree)),
    gate("check-comments", true, |r| comments::check(&r.tree)),
    gate("check-platform-seam", true, |r| {
        platform_seam::check(&r.tree, platform_seam::ALLOW)
    }),
    gate("check-platform", true, |r| {
        platform::check(&r.tree, platform::MIN_FILES)
    }),
    gate("check-prose-names", true, |r| prose_names::check(&r.tree)),
    gate("check-passive-tests", true, |r| {
        passive_tests::check(&r.tree)
    }),
    gate("check-alloc-binaries", true, |r| {
        alloc_binaries::check(&r.tree, alloc_binaries::EXEMPT)
    }),
    gate("check-buffers", true, |r| {
        let mut report = buffers::check(&r.tree, buffers::MIN_FILES);
        let loops = buffers_loops::check(&r.tree, buffers_loops::MIN_FILES);
        report.out.extend(loops.out);
        report.findings.extend(loops.findings);
        report
    }),
    gate("check-external-types", true, |r| {
        external_types::check(&r.tree, external_types::MIN_FILES)
    }),
    gate("check-building", true, |r| {
        building::check(&r.tree, building::ALLOW, building::MIN_SITES)
    }),
    gate("check-public-items", true, |r| {
        public_items::check(&r.tree, public_items::MIN_ITEMS)
    }),
    gate("check-umbrella", true, |r| {
        let mut report = umbrella::check(&r.tree);
        report.absorb(umbrella_root::check(&r.tree));
        report
    }),
    gate("check-logging", true, |r| {
        logging::check(&r.tree, logging::ALLOW)
    }),
    gate("check-test-time", true, |r| test_time::check(&r.tree)),
    gate("check-session-api", true, |r| {
        session_api::check(&r.tree, session_api::MIN_FILES)
    }),
    gate("check-values", true, |r| {
        values::check(&r.tree, values::MIN_FILES, values::MIN_UNITS)
    }),
    gate("check-width", true, |r| {
        width::check(&r.tree, width::EDGES, width::MIN_FILES)
    }),
    gate("check-conformance", false, |r| {
        let sys = clap_sys_tree(&r.tree);
        let require =
            conformance::Require::parse(std::env::var("TUTTI_CONFORMANCE").ok().as_deref());
        conformance::check(
            &r.tree,
            sys.as_ref().map(|t| t as &dyn Tree).map_err(Clone::clone),
            &midi_spec_text,
            &sf2_spec_text,
            &webmidi_spec_text,
            require,
        )
    }),
];

/// A gate a recipe plans: the row of [`GATES`] it names and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Gate {
    recipe: &'static str,
    args: Vec<String>,
}

impl Gate {
    /// The gate the recipe `name` is, or `None` when it is not a gate.
    pub(crate) fn of(name: &str, args: &[String]) -> Option<Gate> {
        GATES.iter().find(|g| g.recipe == name).map(|g| Gate {
            recipe: g.recipe,
            args: args.to_vec(),
        })
    }

    fn def(&self) -> &'static GateDef {
        GATES
            .iter()
            .find(|g| g.recipe == self.recipe)
            .expect("a Gate is made from a row of GATES")
    }

    pub(crate) fn display(&self) -> String {
        let shown = self.def().shown;
        if self.args.is_empty() {
            format!("gate {shown}")
        } else {
            format!("gate {shown} {}", self.args.join(" "))
        }
    }

    pub(crate) fn run(&self, root: &Path) -> Report {
        (self.def().run)(&Run {
            tree: RealTree {
                root: root.to_path_buf(),
            },
            root,
            args: &self.args,
        })
    }
}

/// The `clap-sys` crate's source in the cargo registry, at the version
/// `Cargo.lock` pins (`CARGO_HOME` defaults to `~/.cargo`); the error names
/// what is missing.
fn clap_sys_tree(repo: &RealTree) -> Result<RealTree, String> {
    let lock = repo.read("Cargo.lock").ok_or("Cargo.lock is missing")?;
    let ver = conformance::pinned_clap_sys(&lock).ok_or("Cargo.lock pins no clap-sys")?;
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
        .ok_or("neither CARGO_HOME nor HOME is set")?;
    let registry = home.join("registry/src");
    let found = fs::read_dir(&registry)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(format!("clap-sys-{ver}")))
        .find(|p| p.is_dir());
    found.map(|root| RealTree { root }).ok_or_else(|| {
        format!(
            "clap-sys {ver} source not found at {}/*/clap-sys-{ver} (cargo fetch --locked)",
            registry.display()
        )
    })
}

/// The text of the spec `doc` names: the `.txt` of it in the
/// `TUTTI_MIDI_SPECS` directory (searched recursively), or else what
/// `pdftotext -layout` makes of the PDF there. The error names what is
/// missing.
fn midi_spec_text(doc: &midi_spec::Doc) -> Result<String, String> {
    spec_text("TUTTI_MIDI_SPECS", doc.source)
}

/// The text of the SoundFont 2.04 spec, from the `TUTTI_SF2_SPEC` directory
/// the same way.
fn sf2_spec_text() -> Result<String, String> {
    spec_text(sf2_spec::ENV, sf2_spec::SOURCE)
}

/// The text of the Web MIDI API spec: the `.html` of it in the
/// `TUTTI_WEBMIDI_SPEC` directory.
fn webmidi_spec_text() -> Result<String, String> {
    let (dir, all) = spec_dir(webmidi_spec::ENV)?;
    let html = spec_text::pick(&all, webmidi_spec::SOURCE, ".html")?.ok_or_else(|| {
        format!(
            "no {}* .html under {} ({})",
            webmidi_spec::SOURCE,
            dir.display(),
            webmidi_spec::ENV
        )
    })?;
    let bytes = fs::read(dir.join(&html)).map_err(|e| format!("cannot read {html}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The directory the variable `var` names and the files under it.
fn spec_dir(var: &str) -> Result<(PathBuf, Vec<String>), String> {
    let dir = std::env::var_os(var)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{var} is not set"))?;
    let all = RealTree { root: dir.clone() }.files(".", &|_| false);
    Ok((dir, all))
}

/// The `.txt` whose name starts with `source` under the directory the
/// variable `var` names, or else what `pdftotext -layout` makes of the `.pdf`.
fn spec_text(var: &str, source: &str) -> Result<String, String> {
    let (dir, all) = spec_dir(var)?;
    let find = |ext: &str| spec_text::pick(&all, source, ext);
    if let Some(txt) = find(".txt")? {
        let bytes = fs::read(dir.join(&txt)).map_err(|e| format!("cannot read {txt}: {e}"))?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let pdf = find(".pdf")?
        .ok_or_else(|| format!("no {source}* .txt or .pdf under {} ({var})", dir.display()))?;
    let out = process::Command::new("pdftotext")
        .args(["-layout"])
        .arg(dir.join(&pdf))
        .arg("-")
        .output()
        .map_err(|e| format!("cannot run pdftotext on {pdf}: {e}"))?;
    if !out.status.success() {
        return Err(format!("pdftotext failed on {pdf}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The JUnit document for a libtest-style run's output (`test-wasm --junit`).
pub(crate) fn libtest_junit(output: &str, classname: &str, succeeded: bool) -> String {
    junit::from_libtest(output, classname, succeeded)
}

/// `conformance --results <dir> --out <dir>`: the dashboard at `<out>/index.html`,
/// the landing page beside it at `<out>/../index.html` and the badges at `<out>/../badges/<area>-<os>.json`, from the JUnit files
/// `<dir>/<os>.xml` and `<dir>/<os>-<suite>.xml` (an OS with no file has run nothing).
pub(crate) fn conformance_site(root: &Path, results: &Path, out: &Path) -> Result<(), String> {
    let mut texts = Vec::new();
    let entries = fs::read_dir(results).map_err(|e| {
        format!(
            "cannot read the results directory {}: {e}",
            results.display()
        )
    })?;
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    for path in files {
        if path.extension().is_some_and(|x| x == "xml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            let os = conformance_site::Os::from_name(stem.split('-').next().unwrap_or(stem))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let xml =
                fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            texts.push((os, String::from_utf8_lossy(&xml).into_owned()));
        }
    }
    if texts.is_empty() {
        return Err(format!("no <os>.xml JUnit file in {}", results.display()));
    }
    let tree = RealTree {
        root: root.to_path_buf(),
    };
    let report = conformance_site::report(&tree, &texts)?;
    let site = out.parent().unwrap_or(out);
    let badges_dir = site.join("badges");
    let mut files = vec![
        (out.join("index.html"), conformance_site::dashboard(&report)),
        (site.join("index.html"), conformance_site::landing()),
    ];
    for (name, json) in conformance_site::badges(&report) {
        files.push((badges_dir.join(name), json));
    }
    for (path, contents) in files {
        fs::create_dir_all(path.parent().expect("a file path has a parent"))
            .and_then(|()| fs::write(&path, contents))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    for f in &report {
        for os in conformance_site::Os::ALL {
            let name = os.name();
            if !f.has_results(os) {
                println!("{} {name}: no results", f.name);
                continue;
            }
            let (covered, failing, applicable) = f.counts(os);
            println!(
                "{} {name}: {covered}/{applicable} covered, {failing} failing",
                f.name
            );
        }
    }
    Ok(())
}

/// `conformance-inventory <format>`: rewrite the format's inventory file from
/// its spec source, keeping the hand-written columns.
pub(crate) fn conformance_inventory(root: &Path, format: &str) -> Result<(), String> {
    match format {
        "clap" => clap_inventory(root),
        "midi" => midi_inventory(root),
        "sf2" => sf2_inventory(root),
        "vst3" => vst3_inventory(root),
        "webmidi" => webmidi_inventory(root),
        "tutti" => tutti_inventory(root),
        _ => Err(format!(
            "no inventory extractor for `{format}` (`clap`, `vst3`, `midi`, `sf2`, `webmidi` or `tutti`)"
        )),
    }
}

fn vst3_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let items = vst3_sdk::extract(&repo)?;
    let path = "testing/conformance/vst3.txt";
    let (text, added, removed) = conformance::regenerate_vst3(repo.read(path).as_deref(), &items)?;
    let file = root.join(path);
    fs::create_dir_all(file.parent().expect("a file path has a parent"))
        .and_then(|()| fs::write(&file, text))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    println!("wrote {path}: {} rows", items.len());
    for id in &added {
        println!("added {id} (no paraphrase: the gate refuses it until one is written)");
    }
    for id in &removed {
        println!("removed {id}: its row is gone from the file; check its tests' tags");
    }
    Ok(())
}

fn webmidi_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let items = webmidi_spec::extract(&webmidi_spec_text()?)?;
    let path = "testing/conformance/webmidi.txt";
    let regen = conformance::Regen::webmidi(repo.read(path).as_deref(), &items)?;
    let texts = items.iter().map(|i| (i.id.as_str(), i.text.as_str()));
    regen.write(root, path, texts, items.len())
}

fn tutti_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let failures: Vec<String> = tutti_spec::extract(&repo)?
        .iter()
        .filter_map(|source| {
            let path = format!("testing/conformance/{}", source.file);
            let regen = conformance::Regen::tutti(repo.read(&path).as_deref(), source);
            let texts = source
                .items
                .iter()
                .map(|i| (i.id.as_str(), i.text.as_str()));
            regen
                .and_then(|r| r.write(root, &path, texts, source.items.len()))
                .err()
        })
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

fn sf2_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let spec = sf2_spec::extract(&sf2_spec_text()?)?;
    let path = "testing/conformance/sf2.txt";
    let regen = conformance::Regen::sf2(&repo.read(path).unwrap_or_default(), &spec.items)?;
    let texts = spec.items.iter().map(|i| (i.id.as_str(), i.text.as_str()));
    regen.write(root, path, texts, spec.items.len())
}

impl conformance::Regen {
    /// Write a regenerated inventory and say what it did. A row whose sentence
    /// changed under hand columns, and an old row with hand columns that no
    /// sentence claims, are printed with their old words and fail the recipe: the
    /// file is written either way, and the gate refuses it until they are dealt with.
    fn write<'a>(
        self,
        root: &Path,
        path: &str,
        texts: impl Iterator<Item = (&'a str, &'a str)>,
        rows: usize,
    ) -> Result<(), String> {
        let file = root.join(path);
        fs::create_dir_all(file.parent().expect("a file path has a parent"))
            .and_then(|()| fs::write(&file, &self.text))
            .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        println!("wrote {path}: {rows} rows");
        let text_of: std::collections::BTreeMap<&str, &str> = texts.collect();
        for id in &self.added {
            println!(
                "added {id} (side todo, no paraphrase): {}",
                text_of[id.as_str()]
            );
        }
        for id in &self.removed {
            println!("removed {id}: its row is gone from the file; check its tests' tags");
        }
        for (id, old) in &self.changed {
            println!(
                "CHANGED {id}: requirement text changed under hand columns; they are blanked (side changed). New sentence: {}\n  was: side {} | {}",
                text_of[id.as_str()],
                old.side,
                old.paraphrase
            );
        }
        for old in &self.orphans {
            println!(
                "ORPHAN {}: hand columns no sentence claims any more (side {} | {})",
                old.id, old.side, old.paraphrase
            );
        }
        if self.changed.is_empty() && self.orphans.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{path}: {} rows changed under hand columns, {} orphaned; reread them and rewrite their hand columns",
                self.changed.len(),
                self.orphans.len()
            ))
        }
    }
}

fn midi_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let failures: Vec<String> = midi_spec::DOCS
        .iter()
        .filter_map(|doc| midi_doc_inventory(root, &repo, doc).err())
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

fn midi_doc_inventory(root: &Path, repo: &RealTree, doc: &midi_spec::Doc) -> Result<(), String> {
    let items = midi_spec::extract(doc, &midi_spec_text(doc)?)?;
    let path = format!("testing/conformance/{}", doc.file);
    let regen = conformance::Regen::midi(doc, repo.read(&path).as_deref(), &items)?;
    let texts = items.iter().map(|i| (i.id.as_str(), i.text.as_str()));
    regen.write(root, &path, texts, items.len())
}

/// Write `xtask/building-baseline.txt` with its stale rows deleted.
pub(crate) fn prune_building(root: &Path) -> Result<(), String> {
    let tree = RealTree {
        root: root.to_path_buf(),
    };
    let (text, removed) = building::pruned(&tree, building::ALLOW, building::MIN_SITES)?;
    let file = root.join(building::LIST);
    fs::write(&file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    println!("wrote {}: {removed} stale rows deleted", building::LIST);
    Ok(())
}

/// Write `xtask/public-items/<crate>.txt` for every crate from the tree, and delete a list
/// of no crate.
pub(crate) fn write_public_items(root: &Path) -> Result<(), String> {
    let tree = RealTree {
        root: root.to_path_buf(),
    };
    let lists = public_items::lists(&tree);
    let dir = root.join(public_items::DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for old in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let rel = format!(
            "{}/{}",
            public_items::DIR,
            old.file_name().to_string_lossy()
        );
        if !lists.contains_key(&rel) {
            fs::remove_file(old.path()).map_err(|e| format!("cannot delete {rel}: {e}"))?;
        }
    }
    for (path, text) in &lists {
        fs::write(root.join(path), text).map_err(|e| format!("cannot write {path}: {e}"))?;
    }
    println!("wrote {} lists in {}", lists.len(), public_items::DIR);
    Ok(())
}

fn clap_inventory(root: &Path) -> Result<(), String> {
    let repo = RealTree {
        root: root.to_path_buf(),
    };
    let sys = clap_sys_tree(&repo)?;
    let items = clap_sys::extract(&sys)?;
    let path = "testing/conformance/clap.txt";
    let text = conformance::regenerate(repo.read(path).as_deref(), &items)?;
    let file = root.join(path);
    fs::create_dir_all(file.parent().expect("a file path has a parent"))
        .and_then(|()| fs::write(&file, text))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    println!("wrote {path}: {} rows", items.len());
    Ok(())
}

/// `affected <base>`: the selection for the diff `<base>...HEAD` of the checkout
/// at `root` (the one `git` call), as `affected::select` makes it.
pub(crate) fn affected(root: &Path, base: &str) -> Result<String, String> {
    let out = process::Command::new("git")
        .args(["diff", "--name-only", &format!("{base}...HEAD")])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {base}...HEAD failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let changed: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    affected::select(
        &changed,
        &RealTree {
            root: root.to_path_buf(),
        },
    )
}

/// `find <words..>`: the workspace's items about a concept (`gates/find.rs`).
pub(crate) fn find(root: &Path, args: &[String]) -> Result<String, String> {
    find::run(
        &RealTree {
            root: root.to_path_buf(),
        },
        args,
    )
}

/// The checkout on disk.
pub(crate) struct RealTree {
    pub(crate) root: PathBuf,
}

impl Tree for RealTree {
    fn files(&self, dir: &str, skip_dir: &dyn Fn(&str) -> bool) -> Vec<String> {
        fn walk(root: &Path, rel: &str, skip: &dyn Fn(&str) -> bool, out: &mut Vec<String>) {
            let Ok(rd) = fs::read_dir(root.join(rel)) else {
                return;
            };
            for e in rd.flatten() {
                let (Ok(ty), Ok(name)) = (e.file_type(), e.file_name().into_string()) else {
                    continue;
                };
                let path = format!("{rel}/{name}");
                if ty.is_dir() {
                    if !skip(&name) {
                        walk(root, &path, skip, out);
                    }
                } else if ty.is_file() {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, dir, skip_dir, &mut out);
        out.sort();
        out
    }

    fn read(&self, path: &str) -> Option<String> {
        let bytes = fs::read(self.root.join(path)).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// `git` run in the repo root.
pub(crate) struct RealGit(PathBuf);

impl Git for RealGit {
    fn submodule_status(&self, path: &str) -> Option<String> {
        let out = process::Command::new("git")
            .args(["submodule", "status", "--", path])
            .current_dir(&self.0)
            .stderr(process::Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let s = s.trim_end_matches('\n');
        (!s.is_empty()).then(|| s.to_owned())
    }
}

/// `cargo` run in the repo root.
pub(crate) struct RealCargo(PathBuf);

impl Cargo for RealCargo {
    fn tree(&self, args: &[&str]) -> Result<String, String> {
        let out = process::Command::new("cargo")
            .args(["tree", "--locked"])
            .args(args)
            .current_dir(&self.0)
            .output()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }
}

/// Whether `path` has a directory component (not the file name) that `skip`
/// accepts: what `grep --exclude-dir` and `os.walk` pruning look at.
fn under_skipped_dir(path: &str, skip: &dyn Fn(&str) -> bool) -> bool {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    parts.into_iter().any(skip)
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::BTreeMap;

    /// A tree of in-memory files, and a canned `git submodule status`.
    #[derive(Default)]
    pub(crate) struct Mem {
        pub(crate) files: BTreeMap<String, String>,
        pub(crate) status: BTreeMap<String, String>,
    }

    impl Mem {
        pub(crate) fn with(files: &[(&str, &str)]) -> Mem {
            Mem {
                files: files
                    .iter()
                    .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
                    .collect(),
                status: BTreeMap::new(),
            }
        }
    }

    impl Tree for Mem {
        fn files(&self, dir: &str, skip_dir: &dyn Fn(&str) -> bool) -> Vec<String> {
            let prefix = format!("{dir}/");
            self.files
                .keys()
                .filter(|p| p.starts_with(&prefix))
                .filter(|p| !under_skipped_dir(&p[prefix.len()..], skip_dir))
                .cloned()
                .collect()
        }

        fn read(&self, path: &str) -> Option<String> {
            self.files.get(path).cloned()
        }
    }

    /// What `check` reports over the in-memory `files`: the one way a gate's
    /// test builds its tree.
    pub(crate) fn run_gate(
        check: impl FnOnce(&dyn Tree) -> Report,
        files: &[(&str, &str)],
    ) -> Report {
        check(&Mem::with(files))
    }

    /// `files` followed by `extra`.
    pub(crate) fn with_rows<'a>(
        files: &[(&'a str, &'a str)],
        extra: &[(&'a str, &'a str)],
    ) -> Vec<(&'a str, &'a str)> {
        [files, extra].concat()
    }

    /// A `cargo tree` that always answers `Err`.
    pub(crate) struct NoCargo;

    impl Cargo for NoCargo {
        fn tree(&self, _: &[&str]) -> Result<String, String> {
            Err("no cargo here".to_owned())
        }
    }

    /// A `cargo tree` that always prints this text.
    pub(crate) struct TreeText(pub(crate) &'static str);

    impl Cargo for TreeText {
        fn tree(&self, _: &[&str]) -> Result<String, String> {
            Ok(self.0.to_owned())
        }
    }

    impl Git for Mem {
        fn submodule_status(&self, path: &str) -> Option<String> {
            self.status.get(path).cloned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::run_gate;
    use super::*;

    type Check = fn(&dyn Tree) -> Report;

    /// A baseline or row-list gate, with the file it reads.
    fn lists() -> Vec<(&'static str, Check, &'static str)> {
        vec![
            ("check-comments", |t| comments::check(t), comments::BASELINE),
            (
                "check-passive-tests",
                |t| passive_tests::check(t),
                passive_tests::BASELINE,
            ),
            (
                "check-prose-names",
                |t| prose_names::check(t),
                prose_names::BASELINE,
            ),
            (
                "check-test-time",
                |t| test_time::check(t),
                test_time::BASELINE,
            ),
            ("check-buffers", |t| buffers::check(t, 0), buffers::LIST),
            (
                "check-external-types",
                |t| external_types::check(t, 0),
                external_types::LIST,
            ),
            (
                "check-buffers",
                |t| buffers_loops::check(t, 0),
                buffers_loops::LIST,
            ),
            (
                "check-session-api",
                |t| session_api::check(t, 0),
                session_api::ALLOW,
            ),
            ("check-width", |t| width::check(t, &[], 0), width::BASELINE),
            (
                "check-building",
                |t| building::check(t, &[], 0),
                building::LIST,
            ),
            ("check-values", |t| values::check(t, 0, 0), values::LIST),
            (
                "umbrella-collisions",
                |t| umbrella_collisions::check(t),
                umbrella_collisions::BASELINE,
            ),
            (
                "umbrella-collisions",
                |t| umbrella_collisions::check(t),
                umbrella_collisions::ALLOW,
            ),
            (
                "umbrella-root",
                |t| umbrella_root::check(t),
                umbrella_root::LIST,
            ),
        ]
    }

    #[test]
    fn a_gate_with_its_sources_and_no_baseline_file_fails_naming_it() {
        let src = [
            ("crates/a/src/lib.rs", "pub fn f() {}\n"),
            ("crates/tutti/src/lib.rs", "pub use tutti_a::Hz;\n"),
        ];
        for (gate, check, path) in lists() {
            let r = run_gate(check, &src);
            let want = format!("{gate}: FAIL: {path} is missing");
            assert!(r.findings.contains(&want), "{path}: {:?}", r.findings);
        }
    }
}
