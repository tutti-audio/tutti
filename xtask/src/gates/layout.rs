//! `check-layout`: the repo layout and the crate layering, read from the
//! workspace's manifests (no build, no `cargo metadata`, no `cargo tree`).
//!
//! Layout:
//! - every workspace member under `crates/` is directly `crates/<package-name>`,
//!   a nested directory is refused, and so is a directory under `crates/` or
//!   `testing/` that is not a member;
//! - every member under `testing/` is directly `testing/<dir>`;
//! - no member lives anywhere else but `xtask`, whose manifest has no dependency
//!   at all (std only) and which nothing depends on;
//! - nothing under `crates/` has a normal or build dependency on `testing/`;
//! - no member's manifest names a dependency called `bevy` or `bevy_*`/`bevy-*`, in
//!   any dependency table (normal, build, dev, target-specific).
//!
//! Layering (CLAUDE.md, "Workspace"): a normal or build dependency between
//! workspace crates points strictly down [`LAYERS`]; a crate missing from the
//! table is an error, because placing it is the point. Cargo already refuses a
//! cycle; it does not refuse a dependency that points sideways or up. On top of
//! that [`ONLY`] fixes the whole dependency set of the crates whose purity is
//! the point (a layer alone would let a layer-1 crate depend on any layer-0
//! one), and a few named bans follow in [`check`].
//!
//! The codec libraries are `tutti-codec`'s alone, the WinRT runtime libraries are
//! `tutti-winmidi2-ffi`'s alone, `coreaudio_sys` is named in
//! [`COREAUDIO_HOMES`]'s library code alone, and `winnow` is named in
//! [`WINNOW_HOMES`]'s parser modules alone, the browser bindings (`web-sys`, `js-sys`,
//! `wasm-bindgen`) are named in [`WEB_HOMES`]'s one module alone; in `tutti-codec`'s manifest a
//! `decode-*` feature enables no encoder library and an `encode-*` feature no
//! `symphonia`.
//!
//! [`NAME_BANS`] holds a crate's source to a list of banned words (`tutti-units`
//! allocates nothing and shares no state: no `alloc`, `Vec`, `String`, `Box`,
//! `Arc`, `atomic` or `Atomic*` outside `#[cfg(test)]` items, `tests` directories
//! and `tests.rs` files; `check-no-std` refuses `alloc` but not
//! `core::sync::atomic`).
//!
//! A rule the layers already state is not stated twice: the layer-0 crates
//! (`tutti-platform`, `tutti-derive`) depend on no workspace crate because
//! nothing sits below layer 0. `tutti-units` depends on `tutti-derive` alone, for its
//! derive: a layer 1 to layer 0 edge.

use super::lex::{blank, ident_at, is_test_file, line_of, skipped, test_ranges};
use super::toml::{Kind, Toml, strings};
use super::{Report, Tree};
use std::collections::{BTreeMap, BTreeSet};

/// Directories under `crates/` or `testing/` that hold data, not a package: the
/// spec inventories `check-conformance` reads.
const DATA_DIRS: &[&str] = &["testing/conformance"];

/// Lowest first. A normal or build dependency must land in a strictly lower layer.
pub(super) const LAYERS: &[&[&str]] = &[
    &["tutti-platform", "tutti-derive"],
    &["tutti-units"],
    &["tutti-music", "tutti-buffers"],
    &["tutti-ump", "tutti-tempo"],
    &[
        "tutti-alsa-ffi",
        "tutti-coremidi-ffi",
        "tutti-winmm-ffi",
        "tutti-winmidi2-ffi",
        "tutti-midi-protocol",
        "tutti-midi-ci",
        "tutti-curve",
    ],
    &["tutti-rt", "tutti-midi-device"],
    &[
        "tutti-midi-network",
        "tutti-plugin-ipc-ffi",
        "tutti-graph-node",
        "tutti-dsp",
        "tutti-modulation",
        "tutti-voicing",
        "tutti-sf2",
    ],
    &[
        "tutti-graph",
        "tutti-timeline",
        "tutti-plugin-types",
        "tutti-measure",
        "tutti-codec",
    ],
    &[
        "tutti-engine",
        "tutti-nodes",
        "tutti-midi-runtime",
        "tutti-midi-file",
        "tutti-clap-ffi",
        "tutti-vst3-ffi",
        "tutti-au-ffi",
        "tutti-vst2-ffi",
        "tutti-plugin-db",
        "tutti-plugin-ipc",
    ],
    &[
        "tutti-cpal",
        "tutti-au-host",
        "tutti-export",
        "tutti-sampler",
        "tutti-polysynth",
        "tutti-soundfont",
        "tutti-midi-hardware",
        "tutti-clap-host",
        "tutti-vst3-host",
        "tutti-vst2-host",
        "tutti-plugin-host",
    ],
    &["tutti-plugin", "tutti-plugin-probe"],
    &["tutti-plugin-server", "tutti-session"],
    &["tutti"],
];

/// The crates whose normal and build dependencies on workspace crates are exactly these.
const ONLY: &[(&str, &[&str])] = &[
    // The platform's edges name no workspace crate: every other crate may depend on it.
    ("tutti-platform", &[]),
    ("tutti-derive", &[]),
    (
        "tutti-midi-protocol",
        &["tutti-derive", "tutti-ump", "tutti-music", "tutti-units"],
    ),
    (
        "tutti-midi-ci",
        &["tutti-derive", "tutti-ump", "tutti-units", "tutti-platform"],
    ),
    (
        "tutti-midi-device",
        &[
            "tutti-midi-ci",
            "tutti-ump",
            "tutti-units",
            "tutti-platform",
        ],
    ),
    // The OS edges: the UMP types for what the spec defines and the platform's clock, nothing else.
    ("tutti-alsa-ffi", &["tutti-ump", "tutti-platform"]),
    ("tutti-coremidi-ffi", &["tutti-ump", "tutti-platform"]),
    ("tutti-winmm-ffi", &["tutti-ump", "tutti-platform"]),
    ("tutti-winmidi2-ffi", &["tutti-ump", "tutti-platform"]),
    ("tutti-ump", &["tutti-derive", "tutti-units", "tutti-music"]),
    // The unit vocabulary a `Gauge<U>` and a `Param<U>` hold (`GaugeWord` for a `Unit`), the
    // channel layout a position ring is written in and the `Sample` formats the
    // audio-shaped structures are generic over.
    (
        "tutti-rt",
        &[
            "tutti-units",
            "tutti-buffers",
            "tutti-platform",
            "tutti-derive",
        ],
    ),
    // `Mutex`, the lock that refuses a wait inside a render.
    (
        "tutti-midi-network",
        &["tutti-ump", "tutti-units", "tutti-platform", "tutti-rt"],
    ),
    // `Exclusive`, which makes the probe's `Send` reader `Sync` without a lock; `Quantizer`,
    // the encoder's dither.
    (
        "tutti-codec",
        &[
            "tutti-units",
            "tutti-buffers",
            "tutti-platform",
            "tutti-rt",
            "tutti-dsp",
        ],
    ),
    ("tutti-tempo", &["tutti-units", "tutti-music"]),
    (
        "tutti-voicing",
        &[
            "tutti-ump",
            "tutti-units",
            "tutti-music",
            "tutti-midi-protocol",
        ],
    ),
    (
        "tutti-timeline",
        &[
            "tutti-music",
            "tutti-units",
            "tutti-buffers",
            "tutti-rt",
            "tutti-graph-node",
            "tutti-tempo",
        ],
    ),
    // The facade over the hosting: the generic host, the wire, the catalog and
    // the vocabulary, the graph a plugin is a node of, the executor a served
    // plugin's exit watch runs on, and the format hosts an in-process load or an
    // editor needs.
    (
        "tutti-plugin",
        &[
            "tutti-buffers",
            "tutti-graph-node",
            "tutti-platform",
            "tutti-plugin-db",
            "tutti-plugin-host",
            "tutti-plugin-ipc",
            "tutti-plugin-types",
            "tutti-rt",
            "tutti-timeline",
            "tutti-units",
            "tutti-au-host",
            "tutti-clap-host",
            "tutti-vst2-host",
            "tutti-vst3-host",
        ],
    ),
    // The probe client's child guard and its host-pid variable.
    (
        "tutti-plugin-db",
        &[
            "tutti-plugin-types",
            "tutti-rt",
            "tutti-plugin-ipc-ffi",
            "tutti-platform",
        ],
    ),
    (
        "tutti-plugin-ipc",
        &[
            "tutti-music",
            "tutti-units",
            "tutti-buffers",
            "tutti-rt",
            "tutti-ump",
            "tutti-plugin-types",
            "tutti-plugin-ipc-ffi",
            "tutti-platform",
        ],
    ),
    (
        "tutti-plugin-host",
        &[
            "tutti-plugin-types",
            "tutti-derive",
            "tutti-plugin-ipc",
            "tutti-buffers",
            "tutti-graph-node",
            "tutti-timeline",
            "tutti-tempo",
            "tutti-music",
            "tutti-units",
            "tutti-rt",
            "tutti-ump",
            "tutti-midi-protocol",
            "tutti-plugin-ipc-ffi",
            "tutti-platform",
        ],
    ),
    // The server is `Ipc` hosting over the served formats: the wire, the vocabulary and the CLAP, VST3 and AU hosts.
    // Not the facade, not `-host`, not VST2 (not served: editor and audio are
    // one object): the banned ones below hold for a dev-dependency too.
    (
        "tutti-plugin-server",
        &[
            "tutti-buffers",
            "tutti-plugin-ipc",
            "tutti-plugin-ipc-ffi",
            "tutti-plugin-types",
            "tutti-units",
            "tutti-rt",
            "tutti-ump",
            "tutti-graph",
            "tutti-graph-node",
            "tutti-clap-host",
            "tutti-vst3-host",
            "tutti-au-host",
            "tutti-platform",
        ],
    ),
    // The probe reads one file as a format host would: the hosts, the descriptor
    // types, the block view it renders through and the experiment's units; and ends with the host that spawned it
    // (the process edge's watch on a host).
    // No hosting (`tutti-plugin-ipc`, `tutti-plugin-host`, `tutti-plugin`).
    (
        "tutti-plugin-probe",
        &[
            "tutti-buffers",
            "tutti-plugin-types",
            "tutti-plugin-ipc-ffi",
            "tutti-graph-node",
            "tutti-ump",
            "tutti-units",
            "tutti-clap-host",
            "tutti-vst3-host",
            "tutti-vst2-host",
            "tutti-au-host",
            "tutti-platform",
        ],
    ),
    (
        "tutti-dsp",
        &["tutti-units", "tutti-music", "tutti-buffers", "tutti-rt"],
    ),
    ("tutti-curve", &["tutti-units"]),
    ("tutti-buffers", &["tutti-units"]),
    (
        "tutti-modulation",
        &[
            "tutti-units",
            "tutti-music",
            "tutti-curve",
            "tutti-ump",
            "tutti-rt",
        ],
    ),
    (
        "tutti-measure",
        &["tutti-music", "tutti-units", "tutti-buffers", "tutti-dsp"],
    ),
    (
        "tutti-graph-node",
        &[
            "tutti-music",
            "tutti-units",
            "tutti-buffers",
            "tutti-rt",
            "tutti-ump",
            "tutti-curve",
            "tutti-tempo",
            "tutti-derive",
            "tutti-platform",
        ],
    ),
    (
        "tutti-graph",
        &[
            "tutti-graph-node",
            "tutti-music",
            "tutti-units",
            "tutti-buffers",
            "tutti-rt",
            "tutti-ump",
            "tutti-curve",
            "tutti-tempo",
            "tutti-platform",
            "tutti-derive",
        ],
    ),
    // The plugin binding and format-host crates name the node vocabulary
    // (`tutti-graph-node`) and never the executor (`tutti-graph`).
    (
        "tutti-clap-ffi",
        &[
            "tutti-plugin-types",
            "tutti-buffers",
            "tutti-graph-node",
            "tutti-platform",
            "tutti-rt",
            "tutti-music",
            "tutti-units",
        ],
    ),
    (
        "tutti-vst3-ffi",
        &[
            "tutti-derive",
            "tutti-plugin-types",
            "tutti-graph-node",
            "tutti-units",
            "tutti-music",
            "tutti-buffers",
            "tutti-ump",
            "tutti-rt",
            "tutti-plugin-ipc-ffi",
            "tutti-platform",
        ],
    ),
    (
        "tutti-vst2-ffi",
        &[
            "tutti-buffers",
            "tutti-graph-node",
            "tutti-midi-protocol",
            "tutti-plugin-types",
            "tutti-rt",
            "tutti-ump",
        ],
    ),
    (
        "tutti-au-ffi",
        &[
            "tutti-buffers",
            "tutti-units",
            "tutti-ump",
            "tutti-midi-protocol",
            "tutti-rt",
            "tutti-plugin-types",
        ],
    ),
    (
        "tutti-clap-host",
        &[
            "tutti-clap-ffi",
            "tutti-midi-protocol",
            "tutti-plugin-types",
            "tutti-plugin-ipc-ffi",
            "tutti-units",
            "tutti-music",
            "tutti-rt",
            "tutti-ump",
            "tutti-voicing",
            "tutti-graph-node",
            "tutti-buffers",
            "tutti-platform",
        ],
    ),
    (
        "tutti-vst3-host",
        &[
            "tutti-graph-node",
            "tutti-midi-protocol",
            "tutti-plugin-types",
            "tutti-plugin-ipc-ffi",
            "tutti-buffers",
            "tutti-units",
            "tutti-rt",
            "tutti-ump",
            "tutti-voicing",
            "tutti-vst3-ffi",
            "tutti-platform",
        ],
    ),
    (
        "tutti-vst2-host",
        &[
            "tutti-buffers",
            "tutti-graph-node",
            "tutti-plugin-types",
            "tutti-rt",
            "tutti-units",
            "tutti-music",
            "tutti-ump",
            "tutti-vst2-ffi",
        ],
    ),
    (
        "tutti-au-host",
        &[
            "tutti-plugin-types",
            "tutti-graph-node",
            "tutti-ump",
            "tutti-buffers",
            "tutti-units",
            "tutti-rt",
            "tutti-au-ffi",
            "tutti-midi-protocol",
        ],
    ),
];

/// The format hosts: each serves one plugin format and names no hosting.
const FORMAT_HOSTS: &[&str] = &[
    "tutti-clap-host",
    "tutti-vst3-host",
    "tutti-vst2-host",
    "tutti-au-host",
];

const CODEC_LIBS: &[&str] = &["symphonia", "flacenc", "aifc"];
/// The platform libraries `tutti-platform` alone names, in either spelling.
const PLATFORM_LIBS: &[&str] = &["web-time", "web_time", "thread-priority", "thread_priority"];
/// The WinRT runtime libraries `tutti-winmidi2-ffi` alone names, in either spelling.
const WINRT_LIBS: &[&str] = &[
    "windows-core",
    "windows_core",
    "windows-collections",
    "windows_collections",
];
/// The browser bindings, in either spelling.
const WEB_LIBS: &[&str] = &[
    "web-sys",
    "web_sys",
    "js-sys",
    "js_sys",
    "wasm-bindgen",
    "wasm_bindgen",
];
const ENCODERS: &[&str] = &["flacenc", "aifc", "md-5"];

/// A crate that names `winnow`, and the parser modules that may.
pub(super) const WINNOW_HOMES: &[(&str, &[&str])] = &[
    (
        "tutti-midi-file",
        &[
            "crates/tutti-midi-file/src/smf/read.rs",
            "crates/tutti-midi-file/src/clip_file/read.rs",
        ],
    ),
    (
        "tutti-midi-protocol",
        &[
            "crates/tutti-midi-protocol/src/universal/read.rs",
            "crates/tutti-midi-protocol/src/universal/machine_control/read.rs",
        ],
    ),
    (
        "tutti-midi-ci",
        &[
            "crates/tutti-midi-ci/src/read.rs",
            "crates/tutti-midi-ci/src/pe/json.rs",
        ],
    ),
];

/// A crate that names the browser bindings ([`WEB_LIBS`]), and the directory of its library
/// code that may: Web MIDI's calls into the browser are `tutti-midi-hardware`'s `web` backend.
pub(super) const WEB_HOMES: &[(&str, &str)] = &[(
    "tutti-midi-hardware",
    "crates/tutti-midi-hardware/src/backend/web/",
)];

/// A crate that names `coreaudio_sys`, and the paths of its library code (`src/`;
/// a directory prefix or a file) that may. `tutti-au-ffi` is the binding's own
/// crate and names it anywhere; `tutti-au-host` names it in its macOS module and
/// its unit-code file alone, never in `tests/`.
pub(super) const COREAUDIO_HOMES: &[(&str, &[&str])] = &[
    ("tutti-au-ffi", &["crates/tutti-au-ffi/src/"]),
    (
        "tutti-au-host",
        &[
            "crates/tutti-au-host/src/macos/",
            "crates/tutti-au-host/src/unit_code.rs",
        ],
    ),
];

/// A crate whose code outside tests names none of these words, and why. A word
/// ending in `*` bans every identifier it starts. Comments and literals are
/// not code; a type that merely shares a name is a finding too.
const NAME_BANS: &[(&str, &[&str], &str)] = &[(
    "tutti-units",
    &["alloc", "Vec", "String", "Box", "Arc", "atomic", "Atomic*"],
    "tutti-units has no allocation and no atomics; the name belongs in a crate above it",
)];

pub(super) struct Pkg {
    pub(super) name: String,
    pub(super) dir: String,
    toml: Toml,
    pub(super) deps: Vec<(String, Kind)>,
}

fn layer_of(name: &str) -> Option<usize> {
    LAYERS.iter().position(|l| l.contains(&name))
}

/// The workspace members' manifests, from the root's `members` list.
pub(super) fn packages(tree: &dyn Tree, bad: &mut Vec<String>) -> Vec<Pkg> {
    let root = Toml::parse(&tree.read("Cargo.toml").unwrap_or_default());
    let members = root.workspace_members();
    if members.is_empty() {
        bad.push("Cargo.toml: no workspace members found; the scan is broken".into());
    }
    let mut out = Vec::new();
    for dir in members {
        let Some(text) = tree.read(&format!("{dir}/Cargo.toml")) else {
            bad.push(format!("{dir}: a workspace member with no Cargo.toml"));
            continue;
        };
        let toml = Toml::parse(&text);
        let Some(name) = toml.package_name() else {
            bad.push(format!("{dir}/Cargo.toml: no package name"));
            continue;
        };
        let deps = toml.dependencies();
        out.push(Pkg {
            name,
            dir,
            toml,
            deps,
        });
    }
    out
}

pub(super) fn check(tree: &dyn Tree) -> Report {
    let mut bad: Vec<String> = Vec::new();
    let pkgs = packages(tree, &mut bad);
    let by_name: BTreeMap<&str, &Pkg> = pkgs.iter().map(|p| (p.name.as_str(), p)).collect();

    // Layout.
    let mut member_dirs: BTreeSet<&str> = BTreeSet::new();
    for p in &pkgs {
        member_dirs.insert(&p.dir);
        let parts: Vec<&str> = p.dir.split('/').collect();
        match parts[0] {
            "crates" if parts.len() != 2 => bad.push(format!(
                "{}: {} is a nested directory under crates/; members sit directly in crates/",
                p.name, p.dir
            )),
            "crates" if parts[1] != p.name => {
                bad.push(format!("{}: {} must be crates/{}", p.name, p.dir, p.name));
            }
            "testing" if parts.len() != 2 => bad.push(format!(
                "{}: {} is a nested directory under testing/; members sit directly in testing/",
                p.name, p.dir
            )),
            "crates" | "testing" => {}
            _ if p.dir == "xtask" && p.name == "xtask" => {}
            _ => bad.push(format!(
                "{}: {} is outside crates/ and testing/ (vendor/ holds third-party code, never a member; xtask is the one exception)",
                p.name, p.dir
            )),
        }
    }
    for top in ["crates", "testing"] {
        let mut entries: BTreeSet<String> = BTreeSet::new();
        for f in tree.files(top, &skipped) {
            if let Some(e) = f[top.len() + 1..].split_once('/') {
                entries.insert(format!("{top}/{}", e.0));
            }
        }
        for dir in entries {
            if member_dirs.contains(dir.as_str()) || DATA_DIRS.contains(&dir.as_str()) {
                continue;
            }
            bad.push(format!("{dir} is not a workspace member"));
        }
    }

    let internal = |p: &Pkg| -> Vec<(String, Kind)> {
        p.deps
            .iter()
            .filter(|(d, _)| by_name.contains_key(d.as_str()) && *d != p.name)
            .cloned()
            .collect()
    };
    let dir_of = |n: &str| by_name[n].dir.as_str();

    // xtask stands alone.
    match by_name.get("xtask") {
        Some(x) => {
            if !x.deps.is_empty() {
                bad.push("xtask has dependencies; it is std only".into());
            }
            for (dep, kind) in internal(x) {
                bad.push(format!(
                    "xtask: {} dependency on {dep}; xtask depends on no workspace crate",
                    kind.label()
                ));
            }
            for p in &pkgs {
                if p.name != "xtask" && internal(p).iter().any(|(d, _)| d == "xtask") {
                    bad.push(format!(
                        "{} depends on xtask; nothing depends on it",
                        p.name
                    ));
                }
            }
        }
        None => bad.push("xtask is not a workspace member".into()),
    }

    // crates/ never builds on testing/.
    for p in pkgs.iter().filter(|p| p.dir.starts_with("crates/")) {
        for (dep, kind) in internal(p) {
            if kind != Kind::Dev && dir_of(&dep).starts_with("testing/") {
                bad.push(format!(
                    "{}: {} dependency on {dep}; crates/ depends on testing/",
                    p.name,
                    kind.label()
                ));
            }
        }
    }

    // Layering.
    for p in pkgs.iter().filter(|p| p.dir.starts_with("crates/")) {
        let Some(mine) = layer_of(&p.name) else {
            bad.push(format!(
                "{} is not in LAYERS; place it (xtask/src/gates/layout.rs)",
                p.name
            ));
            continue;
        };
        for (dep, kind) in internal(p) {
            let Some(theirs) = layer_of(&dep) else {
                continue;
            };
            if kind != Kind::Dev && theirs >= mine {
                bad.push(format!(
                    "{} -> {dep} ({}) points up or sideways (layer {mine} -> {theirs}); dependencies point down",
                    p.name,
                    kind.label()
                ));
            }
        }
    }

    // The codec libraries stay behind tutti-codec.
    for p in pkgs.iter().filter(|p| p.name != "tutti-codec") {
        for (dep, kind) in &p.deps {
            if CODEC_LIBS.contains(&dep.as_str()) && *kind != Kind::Dev {
                bad.push(format!(
                    "{dep} is a {} dependency of {}; the codec libraries are tutti-codec's alone",
                    kind.label(),
                    p.name
                ));
            }
        }
    }

    // The platform libraries stay behind tutti-platform, for every kind of dependency.
    for p in pkgs.iter().filter(|p| p.name != "tutti-platform") {
        for (dep, kind) in &p.deps {
            if PLATFORM_LIBS.contains(&dep.as_str()) {
                bad.push(format!(
                    "{dep} is a {} dependency of {}; the platform libraries are tutti-platform's alone",
                    kind.label(),
                    p.name
                ));
            }
        }
    }

    // The WinRT runtime libraries stay behind tutti-winmidi2-ffi, for every kind of dependency.
    for p in pkgs.iter().filter(|p| p.name != "tutti-winmidi2-ffi") {
        for (dep, kind) in &p.deps {
            if WINRT_LIBS.contains(&dep.as_str()) {
                bad.push(format!(
                    "{dep} is a {} dependency of {}; the WinRT runtime libraries are tutti-winmidi2-ffi's alone",
                    kind.label(),
                    p.name
                ));
            }
        }
    }

    // `winnow` is a parser module's alone.
    let homes: Vec<&str> = WINNOW_HOMES.iter().map(|(c, _)| *c).collect();
    for p in &pkgs {
        for (dep, kind) in &p.deps {
            if dep == "winnow" && *kind != Kind::Dev && !homes.contains(&p.name.as_str()) {
                bad.push(format!(
                    "winnow is a {} dependency of {}; only {} may name it, in their listed parser modules",
                    kind.label(),
                    p.name,
                    homes.join(", ")
                ));
            }
        }
    }
    for (krate, modules) in WINNOW_HOMES {
        let dir = format!("crates/{krate}/src");
        for path in tree.files(&dir, &skipped) {
            if !path.ends_with(".rs") || modules.contains(&path.as_str()) {
                continue;
            }
            let text = tree.read(&path).unwrap_or_default();
            if blank(&text).contains("winnow") {
                bad.push(format!(
                    "{path} names winnow outside {}",
                    modules.join(", ")
                ));
            }
        }
    }

    // The browser bindings are a web module's alone: a dependency of a home crate only, named
    // in the home's directory only.
    let web_crates: Vec<&str> = WEB_HOMES.iter().map(|(c, _)| *c).collect();
    for p in &pkgs {
        for (dep, kind) in &p.deps {
            if WEB_LIBS.contains(&dep.as_str())
                && *kind != Kind::Dev
                && !web_crates.contains(&p.name.as_str())
            {
                bad.push(format!(
                    "{dep} is a {} dependency of {}; only {} may name the browser bindings, in their listed web module",
                    kind.label(),
                    p.name,
                    web_crates.join(", ")
                ));
            }
        }
    }
    for (krate, dir) in WEB_HOMES {
        for path in tree.files(&format!("crates/{krate}/src"), &skipped) {
            if !path.ends_with(".rs") || path.starts_with(dir) {
                continue;
            }
            let text = blank(&tree.read(&path).unwrap_or_default());
            if WEB_LIBS.iter().any(|lib| text.contains(lib)) {
                bad.push(format!("{path} names the browser bindings outside {dir}"));
            }
        }
    }

    // `coreaudio_sys` is named in its homes' listed library code alone.
    for (krate, paths) in COREAUDIO_HOMES {
        if !by_name.contains_key(krate) {
            bad.push(format!(
                "COREAUDIO_HOMES names {krate}, which is not a workspace member; move the row with the crate"
            ));
            continue;
        }
        let naming: Vec<String> = tree
            .files(&format!("crates/{krate}/src"), &skipped)
            .into_iter()
            .filter(|p| p.ends_with(".rs"))
            .filter(|p| blank(&tree.read(p).unwrap_or_default()).contains("coreaudio_sys"))
            .collect();
        for path in naming
            .iter()
            .filter(|n| !paths.iter().any(|p| n.starts_with(p)))
        {
            bad.push(format!(
                "{path} names coreaudio_sys outside {}",
                paths.join(", ")
            ));
        }
        for path in paths
            .iter()
            .filter(|p| !naming.iter().any(|n| n.starts_with(*p)))
        {
            bad.push(format!(
                "COREAUDIO_HOMES lists {path}, which names coreaudio_sys in no file; remove the row"
            ));
        }
    }

    // A crate's code names none of its banned words.
    for (krate, words, why) in NAME_BANS {
        if !by_name.contains_key(krate) {
            bad.push(format!(
                "NAME_BANS names {krate}, which is not a workspace member; move the row with the crate"
            ));
            continue;
        }
        let mut read = 0;
        for path in tree.files(&format!("crates/{krate}/src"), &skipped) {
            if !path.ends_with(".rs") || is_test_file(&path) {
                continue;
            }
            read += 1;
            let code = blank(&tree.read(&path).unwrap_or_default());
            let ranges = test_ranges(&code);
            let mut at = 0;
            while at < code.len() {
                let (ident, end) = ident_at(&code, at);
                if ident.is_empty() {
                    at += code[at..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                let start = end - ident.len();
                let banned = words.iter().any(|w| match w.strip_suffix('*') {
                    Some(prefix) => ident.starts_with(prefix),
                    None => ident == *w,
                });
                if banned && !ranges.iter().any(|&(s, e)| start >= s && start <= e) {
                    bad.push(format!(
                        "{path}:{}: `{ident}`: {why}",
                        line_of(&code, start)
                    ));
                }
                at = end;
            }
        }
        if read == 0 {
            bad.push(format!(
                "{krate}: no source file under crates/{krate}/src; the scan is broken"
            ));
        }
    }

    // A decoder's features pull no encoder, an encoder's no decoder.
    if let Some(codec) = by_name.get("tutti-codec")
        && let Some(features) = codec.toml.section("features")
    {
        for (feat, value) in &features.entries {
            let names: BTreeSet<String> = strings(value)
                .iter()
                .map(|e| {
                    let head = e.split('/').next().unwrap_or(e);
                    let head = head.strip_prefix("dep:").unwrap_or(head);
                    head.strip_suffix('?').unwrap_or(head).to_owned()
                })
                .collect();
            let hit: Vec<&str> = ENCODERS
                .iter()
                .copied()
                .filter(|e| names.contains(*e))
                .collect();
            if feat.starts_with("decode-") && !hit.is_empty() {
                bad.push(format!(
                    "{feat} enables an encoder library ({hit:?}); a build that reads pulls no encoder"
                ));
            }
            if feat.starts_with("encode-") && names.contains("symphonia") {
                bad.push(format!(
                    "{feat} enables symphonia; a build that writes pulls no decoder"
                ));
            }
        }
    }

    // Whole dependency sets.
    let deps_of = |name: &str, kinds: &[Kind]| -> BTreeSet<String> {
        by_name
            .get(name)
            .map(|p| {
                internal(p)
                    .into_iter()
                    .filter(|(_, k)| kinds.contains(k))
                    .map(|(d, _)| d)
                    .collect()
            })
            .unwrap_or_default()
    };
    let all = [Kind::Normal, Kind::Build, Kind::Dev];
    let built = [Kind::Normal, Kind::Build];
    for (name, allowed) in ONLY.iter().filter(|(n, _)| by_name.contains_key(n)) {
        let extra: BTreeSet<String> = deps_of(name, &built)
            .into_iter()
            .filter(|d| !allowed.contains(&d.as_str()))
            .collect();
        if !extra.is_empty() {
            let mut sorted = allowed.to_vec();
            sorted.sort_unstable();
            bad.push(format!(
                "{name} may depend on {sorted:?} only; it depends on {extra:?}"
            ));
        }
    }
    // The process edge knows the wire's vocabulary and no plugin format, and no
    // format host knows it: a format is served through it, never built on it.
    if by_name.contains_key("tutti-plugin-ipc") {
        for host in FORMAT_HOSTS.iter().filter(|h| by_name.contains_key(*h)) {
            if deps_of(host, &all).contains("tutti-plugin-ipc") {
                bad.push(format!(
                    "{host} depends on tutti-plugin-ipc; a format host knows no hosting"
                ));
            }
        }
    }
    // The format-generic half of hosting names no facade above it, and the probe
    // binary none either, nor does anything depend on it (a binary).
    for (name, banned) in [
        ("tutti-plugin-host", "tutti-plugin"),
        ("tutti-plugin-probe", "tutti-plugin"),
        ("tutti-plugin-server", "tutti-plugin"),
        ("tutti-plugin-server", "tutti-plugin-host"),
        ("tutti-plugin-server", "tutti-vst2-host"),
    ] {
        if deps_of(name, &all).contains(banned) {
            bad.push(format!(
                "{name} depends on {banned}, even as a dev-dependency"
            ));
        }
    }
    for p in &pkgs {
        if deps_of(&p.name, &all).contains("tutti-plugin-probe") {
            bad.push(format!(
                "{} depends on tutti-plugin-probe; nothing does, it is a binary",
                p.name
            ));
        }
        let users: BTreeSet<String> = internal(p).into_iter().map(|(d, _)| d).collect();
        if users.contains("tutti-session") && p.name != "tutti" {
            bad.push(format!(
                "{} depends on tutti-session; only tutti does",
                p.name
            ));
        }
        // A testing crate may read the facade the way an app does (the book's
        // programs), through a dev-dependency; nothing shipped builds on it.
        let reads_facade = internal(p)
            .iter()
            .any(|(d, k)| d == "tutti" && !(*k == Kind::Dev && p.dir.starts_with("testing/")));
        if reads_facade {
            bad.push(format!("{} depends on tutti, the top of the tree", p.name));
        }
        for (d, _) in &p.deps {
            if d == "bevy" || d.starts_with("bevy_") || d.starts_with("bevy-") {
                bad.push(format!(
                    "{} depends on {d}; no workspace crate depends on Bevy (the adapter is its own repository)",
                    p.name
                ));
            }
        }
    }

    super::decode_boundary::check(tree, &mut bad);
    super::test_paths::check(tree, &mut bad);

    let mut r = Report::default();
    if bad.is_empty() {
        let ranked: usize = LAYERS.iter().map(|l| l.len()).sum();
        r.say(format!(
            "check-layout: ok ({} members, {ranked} ranked)",
            pkgs.len()
        ));
        r.say("check-layout: no depth-dependent test paths");
    } else {
        r.fail("check-layout: FAIL");
        for b in bad {
            r.fail(format!("  {b}"));
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::super::fake::Mem;
    use super::*;

    /// A workspace of `(dir, name, manifest body)` members.
    fn ws(members: &[(&str, &str, &str)]) -> Mem {
        let list: Vec<String> = members
            .iter()
            .map(|(d, ..)| format!("    \"{d}\","))
            .collect();
        let mut m = Mem::with(&[(
            "Cargo.toml",
            &format!("[workspace]\nmembers = [\n{}\n]\n", list.join("\n")),
        )]);
        for (dir, name, body) in members {
            m.files.insert(
                format!("{dir}/Cargo.toml"),
                format!("[package]\nname = \"{name}\"\n{body}"),
            );
            // The AU crates name `coreaudio_sys` in their listed homes.
            let named = "use coreaudio_sys as sys;\n";
            let homes: &[&str] = match *name {
                "tutti-au-ffi" => &["lib.rs"],
                "tutti-au-host" => &["unit_code.rs", "macos/types.rs"],
                _ => &[],
            };
            m.files.insert(format!("{dir}/src/lib.rs"), String::new());
            for home in homes {
                m.files
                    .insert(format!("{dir}/src/{home}"), named.to_owned());
            }
        }
        m
    }

    fn base() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            ("xtask", "xtask", "[dependencies]\n"),
            ("crates/tutti-units", "tutti-units", ""),
            ("crates/tutti-ump", "tutti-ump", ""),
            ("crates/tutti-rt", "tutti-rt", ""),
            (
                "crates/tutti-graph",
                "tutti-graph",
                "[dependencies]\ntutti-units.path = \"../tutti-units\"\n",
            ),
            ("testing/tutti-fixtures", "tutti-fixtures", ""),
            ("crates/tutti-au-ffi", "tutti-au-ffi", ""),
            ("crates/tutti-au-host", "tutti-au-host", ""),
        ]
    }

    fn run(members: &[(&str, &str, &str)]) -> Report {
        check(&ws(members))
    }

    fn with(extra: (&'static str, &'static str, &'static str)) -> Report {
        let mut v = base();
        v.retain(|m| m.1 != extra.1);
        v.push(extra);
        run(&v)
    }

    const UNITS_LIB: &str = "crates/tutti-units/src/lib.rs";

    fn units_with(files: &[(&str, &str)]) -> Report {
        let mut m = ws(&base());
        for (path, text) in files {
            m.files.insert((*path).to_owned(), (*text).to_owned());
        }
        check(&m)
    }

    #[test]
    fn a_tutti_units_without_sources_fails_the_scan() {
        let mut m = ws(&base());
        m.files.remove(UNITS_LIB);
        let r = check(&m);
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("tutti-units: no source file under crates/tutti-units/src")),
            "{:?}",
            r.findings
        );
    }

    #[test]
    fn a_name_ban_on_a_crate_that_is_not_a_member_is_a_stale_row() {
        let members: Vec<_> = base()
            .into_iter()
            .filter(|&(_, name, _)| name != "tutti-units")
            .map(|(dir, name, _)| (dir, name, ""))
            .collect();
        let r = run(&members);
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("NAME_BANS names tutti-units, which is not a workspace member")),
            "{:?}",
            r.findings
        );
    }

    #[test]
    fn every_banned_name_in_tutti_units_fails_with_its_line() {
        for (src, name) in [
            ("extern crate alloc;\n", "alloc"),
            ("use alloc::borrow::ToOwned;\n", "alloc"),
            ("fn f(_: Vec<u8>) {}\n", "Vec"),
            ("fn f(_: String) {}\n", "String"),
            ("fn f(_: Box<u8>) {}\n", "Box"),
            ("fn f(_: Arc<u8>) {}\n", "Arc"),
            ("use core::sync::atomic::Ordering;\n", "atomic"),
            ("struct C(core::sync::atomic::AtomicU64);\n", "AtomicU64"),
        ] {
            let r = units_with(&[(UNITS_LIB, &format!("\n{src}"))]);
            assert!(
                r.findings
                    .iter()
                    .any(|l| l.contains(&format!("{UNITS_LIB}:2: `{name}`"))),
                "{src}: {:?}",
                r.findings
            );
        }
    }

    #[test]
    fn prose_literals_tests_longer_names_and_other_crates_pass_in_tutti_units() {
        let src = "/// A `Vec` of `Arc`s in prose.\n\
                   fn f() -> &'static str { \"String Box alloc atomic\" }\n\
                   struct Vector; struct Stringly; struct Allocation; struct Atomically;\n\
                   #[cfg(test)]\nmod tests { fn t(_: Vec<u8>) {} }\n";
        // A name that merely starts with "Atomic" is the one deliberate over-match.
        let r = units_with(&[(UNITS_LIB, src)]);
        assert_eq!(r.findings.len(), 2, "{:?}", r.findings);
        assert!(r.findings[1].contains("`Atomically`"));
        let src = src.replace("struct Atomically;", "");
        let r = units_with(&[
            (UNITS_LIB, &src),
            (
                "crates/tutti-units/src/units/tests.rs",
                "fn t(_: Vec<u8>) {}\n",
            ),
            (
                "crates/tutti-units/src/units/x/tests/a.rs",
                "fn t(_: Vec<u8>) {}\n",
            ),
            ("crates/tutti-ump/src/lib.rs", "fn t(_: Vec<u8>) {}\n"),
        ]);
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn a_layered_workspace_passes() {
        let r = run(&base());
        assert!(r.passed(), "{:?}", r.findings);
        assert_eq!(r.out[0], "check-layout: ok (8 members, 54 ranked)");
    }

    #[test]
    fn a_dependency_that_points_up_or_sideways_fails() {
        let r = with((
            "crates/tutti-units",
            "tutti-units",
            "[dependencies]\ntutti-graph = { path = \"../tutti-graph\" }\n",
        ));
        assert!(r.findings.iter().any(|l| {
            l.contains("tutti-units -> tutti-graph (normal) points up or sideways (layer 1 -> 7)")
        }));
        // A dev-dependency may point anywhere.
        let r = with((
            "crates/tutti-units",
            "tutti-units",
            "[dev-dependencies]\ntutti-graph = { path = \"../tutti-graph\" }\n",
        ));
        assert!(r.passed());
        // A crate held to a list may not name another normal dependency, and its
        // dev-dependencies are free.
        let r = with((
            "crates/tutti-ump",
            "tutti-ump",
            "[dependencies]\ntutti-graph = { path = \"../tutti-graph\" }\n",
        ));
        assert!(r.findings.iter().any(|l| {
            l.contains(
                "tutti-ump may depend on [\"tutti-derive\", \"tutti-music\", \"tutti-units\"] only",
            )
        }));
        let r = with((
            "crates/tutti-ump",
            "tutti-ump",
            "[dependencies]\ntutti-units = { path = \"../tutti-units\" }\n[dev-dependencies]\ntutti-fixtures = { path = \"../../testing/tutti-fixtures\" }\n",
        ));
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn a_crate_not_in_layers_and_a_wrong_directory_fail() {
        let mut v = base();
        v.push(("crates/tutti-new", "tutti-new", ""));
        assert!(run(&v).findings[1].contains("tutti-new is not in LAYERS"));
        let mut v = base();
        v.push(("crates/modx", "tutti-curve", ""));
        assert!(
            run(&v)
                .findings
                .iter()
                .any(|l| l.contains("crates/modx must be crates/tutti-curve"))
        );
        let mut v = base();
        v.push(("crates/nest/tutti-curve", "tutti-curve", ""));
        assert!(
            run(&v)
                .findings
                .iter()
                .any(|l| l.contains("nested directory under crates/"))
        );
    }

    #[test]
    fn a_directory_that_is_not_a_member_fails() {
        let mut m = ws(&base());
        m.files
            .insert("crates/stray/Cargo.toml".into(), String::new());
        assert!(check(&m).findings[1].contains("crates/stray is not a workspace member"));
    }

    #[test]
    fn the_conformance_data_directory_is_not_a_member_and_not_a_stray() {
        let mut m = ws(&base());
        m.files
            .insert("testing/conformance/clap.txt".into(), String::new());
        assert!(check(&m).passed());
        m.files
            .insert("testing/conformance-other/x.txt".into(), String::new());
        assert!(
            check(&m)
                .findings
                .iter()
                .any(|l| l.contains("testing/conformance-other is not a workspace member"))
        );
    }

    #[test]
    fn a_bevy_dependency_in_any_table_fails_and_a_lookalike_passes() {
        for body in [
            "[dependencies]\nbevy_reflect = \"0.19\"\n",
            "[dev-dependencies]\nbevy = { version = \"0.19\" }\n",
            "[build-dependencies]\nbevy-tutti = { path = \"x\" }\n",
            "[target.'cfg(unix)'.dependencies]\nbevy_ecs = \"0.19\"\n",
            "[dependencies.bevy_tasks]\nversion = \"0.19\"\n",
        ] {
            let r = with(("crates/tutti-units", "tutti-units", body));
            assert!(
                r.findings
                    .iter()
                    .any(|l| l.contains("tutti-units depends on bevy")
                        && l.contains("no workspace crate depends on Bevy")),
                "{body}: {:?}",
                r.findings
            );
        }
        let r = with((
            "crates/tutti-units",
            "tutti-units",
            "[dependencies]\nbevyish = \"1\"\nthiserror = \"2\"\n",
        ));
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn crates_do_not_build_on_testing_and_xtask_stands_alone() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[build-dependencies]\ntutti-fixtures = { path = \"../../testing/tutti-fixtures\" }\n",
        ));
        assert!(r.findings.iter().any(|l| {
            l.contains("build dependency on tutti-fixtures; crates/ depends on testing/")
        }));
        let r = with((
            "xtask",
            "xtask",
            "[dependencies]\ntutti-ump = { path = \"../crates/tutti-ump\" }\n",
        ));
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("xtask has dependencies; it is std only"))
        );
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("xtask: normal dependency on tutti-ump"))
        );
        let r = with((
            "crates/tutti-ump",
            "tutti-ump",
            "[dev-dependencies]\nxtask = { path = \"../../xtask\" }\n",
        ));
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("tutti-ump depends on xtask"))
        );
    }

    #[test]
    fn a_crate_held_to_its_set_fails_on_one_more() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dependencies]\ntutti-units.path = \"x\"\ntutti-rt = { path = \"x\" }\ntutti-curve = { path = \"x\" }\n",
        ));
        assert!(
            r.findings.iter().all(|l| !l.contains("may depend on")),
            "{:?}",
            r.findings
        );
        let mut v = base();
        v.push((
            "crates/tutti-curve",
            "tutti-curve",
            "[dependencies]\ntutti-units = { path = \"x\" }\ntutti-ump = { path = \"x\" }\n",
        ));
        let r = run(&v);
        assert!(r.findings.iter().any(|l| l.contains(
            "tutti-curve may depend on [\"tutti-units\"] only; it depends on {\"tutti-ump\"}"
        )));
    }

    #[test]
    fn a_plugin_binding_or_host_names_the_node_vocabulary_and_never_the_executor() {
        let bound = ONLY.iter().filter(|(name, _)| {
            ["clap", "vst3", "vst2", "au"].iter().any(|format| {
                [
                    format!("tutti-{format}-ffi"),
                    format!("tutti-{format}-host"),
                ]
                .iter()
                .any(|n| n == name)
            })
        });
        let mut count = 0;
        for (name, allowed) in bound {
            count += 1;
            let dir = format!("crates/{name}");
            let tree = |dep: &str| {
                let deps = format!("[dependencies]\n{dep} = {{ path = \"x\" }}\n");
                let mut v = base();
                v.retain(|m| m.1 != *name);
                v.push((&dir, name, &deps));
                run(&v)
            };
            let r = tree("tutti-graph");
            assert!(
                r.findings
                    .iter()
                    .any(|l| l.contains(&format!("{name} may depend on ["))
                        && l.contains("it depends on {\"tutti-graph\"}")),
                "{name}: {:?}",
                r.findings
            );
            let r = tree(allowed[0]);
            assert!(
                r.findings.iter().all(|l| !l.contains("may depend on")),
                "{name}: {:?}",
                r.findings
            );
        }
        assert_eq!(count, 8);
    }

    #[test]
    fn an_os_edge_names_the_ump_types_and_the_platform_only() {
        let os = |dir, krate, dep| {
            let mut v = base();
            v.push(("crates/tutti-music", "tutti-music", ""));
            v.push((dir, krate, dep));
            run(&v)
        };
        for (dir, krate) in [
            ("crates/tutti-alsa-ffi", "tutti-alsa-ffi"),
            ("crates/tutti-coremidi-ffi", "tutti-coremidi-ffi"),
            ("crates/tutti-winmidi2-ffi", "tutti-winmidi2-ffi"),
        ] {
            let r = os(
                dir,
                krate,
                "[dependencies]\ntutti-ump = { path = \"x\" }\ntutti-platform = { path = \"x\" }\n",
            );
            assert!(r.passed(), "{:?}", r.findings);
            let r = os(
                dir,
                krate,
                "[dependencies]\ntutti-music = { path = \"x\" }\n",
            );
            assert!(r.findings.iter().any(|l| l.contains(&format!(
                "{krate} may depend on [\"tutti-platform\", \"tutti-ump\"] only; it depends on {{\"tutti-music\"}}"
            ))));
        }
    }

    #[test]
    fn the_runtime_primitives_name_the_units_and_the_sample_formats_only() {
        let r = with((
            "crates/tutti-rt",
            "tutti-rt",
            "[dependencies]\ntutti-units = { path = \"x\" }\ntutti-buffers = { path = \"x\" }\n",
        ));
        assert!(r.passed(), "{:?}", r.findings);
        let r = with((
            "crates/tutti-rt",
            "tutti-rt",
            "[dependencies]\ntutti-units = { path = \"x\" }\ntutti-ump = { path = \"x\" }\n",
        ));
        assert!(r.findings.iter().any(|l| l.contains(
            "tutti-rt may depend on [\"tutti-buffers\", \"tutti-derive\", \"tutti-platform\", \"tutti-units\"] only; it depends on {\"tutti-ump\"}"
        )));
    }

    #[test]
    fn the_platform_libraries_are_the_platform_crates_alone() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dependencies]\nweb-time = \"1\"\n[dev-dependencies]\nthread-priority = \"3\"\n",
        ));
        for lib in ["web-time is a normal", "thread-priority is a dev"] {
            assert!(
                r.findings.iter().any(|l| l.contains(lib)
                    && l.contains("the platform libraries are tutti-platform's alone")),
                "{lib}: {:?}",
                r.findings
            );
        }
        let mut v = base();
        v.push((
            "crates/tutti-platform",
            "tutti-platform",
            "[dependencies]\nweb-time = \"1\"\nthread-priority = \"3\"\n",
        ));
        let r = run(&v);
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn the_winrt_libraries_are_the_winmidi2_crates_alone() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dependencies]\nwindows-core = \"0.62\"\n[dev-dependencies]\nwindows-collections = \"0.3\"\n",
        ));
        for lib in ["windows-core is a normal", "windows-collections is a dev"] {
            assert!(
                r.findings.iter().any(|l| l.contains(lib)
                    && l.contains("the WinRT runtime libraries are tutti-winmidi2-ffi's alone")),
                "{lib}: {:?}",
                r.findings
            );
        }
        let mut v = base();
        v.push((
            "crates/tutti-winmidi2-ffi",
            "tutti-winmidi2-ffi",
            "[dependencies]\nwindows-core = \"0.62\"\nwindows-collections = \"0.3\"\n",
        ));
        let r = run(&v);
        assert!(r.passed(), "{:?}", r.findings);
    }

    #[test]
    fn the_codec_libraries_and_winnow_have_homes() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dependencies]\nsymphonia = \"0.5\"\nwinnow = \"1\"\n",
        ));
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("symphonia is a normal dependency of tutti-graph"))
        );
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("winnow is a normal dependency of tutti-graph"))
        );
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dev-dependencies]\nsymphonia = \"0.5\"\n",
        ));
        assert!(r.passed());
        let mut m = ws(&base());
        m.files.insert(
            "crates/tutti-midi-file/src/lib.rs".into(),
            "// winnow\nuse winnow::Parser;\n".into(),
        );
        assert!(
            check(&m)
                .findings
                .iter()
                .any(|l| l.contains("crates/tutti-midi-file/src/lib.rs names winnow outside"))
        );
        m.files.insert(
            "crates/tutti-midi-file/src/lib.rs".into(),
            "// winnow\n".into(),
        );
        m.files.insert(
            "crates/tutti-midi-file/src/smf/read.rs".into(),
            "use winnow::Parser;\n".into(),
        );
        assert!(check(&m).findings.iter().all(|l| !l.contains("winnow")));
        // The Universal SysEx grammar is the protocol crate's one parser module.
        m.files.insert(
            "crates/tutti-midi-protocol/src/universal/read.rs".into(),
            "use winnow::Parser;\n".into(),
        );
        assert!(check(&m).findings.iter().all(|l| !l.contains("winnow")));
        m.files.insert(
            "crates/tutti-midi-protocol/src/universal.rs".into(),
            "use winnow::Parser;\n".into(),
        );
        assert!(check(&m).findings.iter().any(|l| {
            l.contains("crates/tutti-midi-protocol/src/universal.rs names winnow outside")
        }));
        // The MIDI-CI grammar is the MIDI-CI crate's one parser module.
        m.files.insert(
            "crates/tutti-midi-ci/src/read.rs".into(),
            "use winnow::Parser;\n".into(),
        );
        assert!(
            check(&m)
                .findings
                .iter()
                .all(|l| !l.contains("tutti-midi-ci/src/read.rs"))
        );
        m.files.insert(
            "crates/tutti-midi-ci/src/lib.rs".into(),
            "use winnow::Parser;\n".into(),
        );
        assert!(
            check(&m)
                .findings
                .iter()
                .any(|l| l.contains("crates/tutti-midi-ci/src/lib.rs names winnow outside"))
        );
    }

    #[test]
    fn the_browser_bindings_are_the_web_backends_alone() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dependencies]\nweb-sys = \"0.3\"\njs-sys = \"0.3\"\n",
        ));
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("web-sys is a normal dependency of tutti-graph"))
        );
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dev-dependencies]\njs-sys = \"0.3\"\n",
        ));
        assert!(r.passed());
        let mut m = ws(&base());
        let web = "crates/tutti-midi-hardware/src/backend/web/page.rs";
        m.files
            .insert(web.into(), "use web_sys::MidiAccess;\n".into());
        assert!(check(&m).findings.iter().all(|l| !l.contains("browser")));
        m.files.insert(
            "crates/tutti-midi-hardware/src/backend/web_port/ports.rs".into(),
            "use js_sys::Reflect;\n".into(),
        );
        assert!(check(&m).findings.iter().any(|l| {
            l.contains("backend/web_port/ports.rs names the browser bindings outside")
        }));
        m.files.insert(
            "crates/tutti-midi-hardware/src/backend/web_port/ports.rs".into(),
            "// js_sys is the web module's\n".into(),
        );
        assert!(check(&m).findings.iter().all(|l| !l.contains("browser")));
    }

    #[test]
    fn coreaudio_sys_is_named_only_in_its_homes() {
        let mut m = ws(&base());
        // The AU host's library code names it in its macOS module and its unit-code file.
        m.files.insert(
            "crates/tutti-au-host/src/lib.rs".into(),
            "// coreaudio_sys\n".into(),
        );
        m.files.insert(
            "crates/tutti-au-host/src/macos/types.rs".into(),
            "use coreaudio_sys as sys;\n".into(),
        );
        m.files.insert(
            "crates/tutti-au-host/tests/probe.rs".into(),
            "use coreaudio_sys as sys;\n".into(),
        );
        assert!(check(&m).passed(), "{:?}", check(&m).findings);
        // Anywhere else in its library code, it is a finding; the binding crate may name it anywhere.
        m.files.insert(
            "crates/tutti-au-host/src/lib.rs".into(),
            "use coreaudio_sys as sys;\n".into(),
        );
        m.files.insert(
            "crates/tutti-au-ffi/src/deep/mod.rs".into(),
            "use coreaudio_sys as sys;\n".into(),
        );
        let f = check(&m).findings;
        assert!(
            f.iter()
                .any(|l| l.contains("crates/tutti-au-host/src/lib.rs names coreaudio_sys outside")),
            "{f:?}"
        );
        assert_eq!(f.len(), 2, "{f:?}"); // the header and the one finding
    }

    #[test]
    fn a_coreaudio_home_that_names_nothing_is_a_stale_row() {
        let mut m = ws(&base());
        m.files.insert(
            "crates/tutti-au-host/src/macos/types.rs".into(),
            String::new(),
        );
        m.files.insert(
            "crates/tutti-au-host/src/unit_code.rs".into(),
            String::new(),
        );
        let f = check(&m).findings;
        assert!(
            f.iter().any(|l| l.contains(
                "COREAUDIO_HOMES lists crates/tutti-au-host/src/unit_code.rs, which names coreaudio_sys in no file"
            )),
            "{f:?}"
        );
        // A row whose crate left the workspace is stale too.
        let mut v = base();
        v.retain(|m| m.1 != "tutti-au-host");
        let f = run(&v).findings;
        assert!(
            f.iter().any(|l| l
                .contains("COREAUDIO_HOMES names tutti-au-host, which is not a workspace member")),
            "{f:?}"
        );
    }

    #[test]
    fn codec_features_keep_readers_and_writers_apart() {
        let features = "[features]\ndecode-ogg = [\n  \"dep:symphonia\",\n  \"dep:aifc\",\n]\nencode-wav = [\"symphonia?/wav\"]\nencode-flac = [\"dep:flacenc\"]\n";
        let mut v = base();
        v.push(("crates/tutti-codec", "tutti-codec", features));
        let r = run(&v);
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("decode-ogg enables an encoder library ([\"aifc\"])"))
        );
        assert!(
            r.findings
                .iter()
                .any(|l| l.contains("encode-wav enables symphonia"))
        );
        assert_eq!(
            r.findings.iter().filter(|l| l.contains("enables")).count(),
            2
        );
    }

    #[test]
    fn only_a_testing_crate_may_read_the_facade_and_only_as_a_dev_dependency() {
        let top = |dir: &'static str, name: &'static str, body: &'static str| {
            let mut v = base();
            v.push(("crates/tutti", "tutti", ""));
            v.push((dir, name, body));
            run(&v)
                .findings
                .iter()
                .any(|l| l.contains(&format!("{name} depends on tutti, the top of the tree")))
        };
        let dev = "[dev-dependencies]\ntutti = { path = \"x\" }\n";
        let normal = "[dependencies]\ntutti = { path = \"x\" }\n";
        assert!(!top("testing/tutti-book", "tutti-book", dev));
        assert!(top("testing/tutti-book", "tutti-book", normal));
        assert!(top("crates/tutti-graph", "tutti-graph", dev));
    }

    #[test]
    fn the_session_and_the_top_have_few_users_and_hosts_know_no_hosting() {
        let r = with((
            "crates/tutti-graph",
            "tutti-graph",
            "[dev-dependencies]\ntutti-session = { path = \"x\" }\n",
        ));
        let mut v = base();
        v.push(("crates/tutti-session", "tutti-session", ""));
        v.retain(|m| m.1 != "tutti-graph");
        v.push((
            "crates/tutti-graph",
            "tutti-graph",
            "[dev-dependencies]\ntutti-session = { path = \"x\" }\n",
        ));
        assert!(
            run(&v)
                .findings
                .iter()
                .any(|l| { l.contains("tutti-graph depends on tutti-session; only tutti does") })
        );
        let _ = r;
        for host in FORMAT_HOSTS {
            let mut v = base();
            v.retain(|m| m.1 != *host);
            v.push(("crates/tutti-plugin-ipc", "tutti-plugin-ipc", ""));
            v.push((
                "crates/format-host",
                host,
                "[dev-dependencies]\ntutti-plugin-ipc = { path = \"x\" }\n",
            ));
            assert!(
                run(&v).findings.iter().any(|l| l.contains(&format!(
                    "{host} depends on tutti-plugin-ipc; a format host knows no hosting"
                ))),
                "{host}"
            );
        }
        let mut v = base();
        v.push(("crates/tutti-plugin-ipc", "tutti-plugin-ipc", ""));
        v.push((
            "crates/tutti-plugin-host",
            "tutti-plugin-host",
            "[dependencies]\ntutti-plugin-ipc = { path = \"x\" }\n",
        ));
        assert!(
            !run(&v)
                .findings
                .iter()
                .any(|l| l.contains("a format host knows no hosting")),
            "the hosting handle is no format host"
        );
    }
}
