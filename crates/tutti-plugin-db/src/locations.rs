//! [`StandardLocations`]: the folders the plugin formats install into.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The folders the plugin formats name for their plugins on this platform, and
/// the entries of `CLAP_PATH`.
///
/// A value an app reads and may hand to
/// [`CatalogConfig::scan_dirs`](crate::CatalogConfig); a scan reads only
/// `scan_dirs`, so the host looks where the app says and nowhere else. A folder
/// that is absent on disk is skipped by the scan.
///
/// The folders come from CLAP's `entry.h` (its search paths and the `CLAP_PATH`
/// variable), from the VST3 SDK's hosting code (`module_linux.cpp`,
/// `module_win32.cpp`, `module_mac.mm`) and, for Audio Units, from Apple's Audio
/// Unit documentation (the component folders of the system and the user
/// library). The folder of the host application itself, which the VST3 SDK also
/// scans, is the app's to name. VST2 has no field: its headers (`aeffect.h`,
/// `aeffectx.h`) name no location.
///
/// A folder built from an environment variable that is unset is left out, and
/// there is no guessed fallback path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandardLocations {
    /// CLAP's folders, then the `CLAP_PATH` entries not already listed.
    pub clap: Vec<PathBuf>,
    /// VST3's folders.
    pub vst3: Vec<PathBuf>,
    /// The Audio Unit folders (macOS only; empty elsewhere).
    pub audio_unit: Vec<PathBuf>,
}

impl StandardLocations {
    /// The locations for this platform, read from the process environment
    /// (`HOME`, `LOCALAPPDATA`, `COMMONPROGRAMFILES`, `CLAP_PATH`) once.
    #[must_use]
    pub fn from_environment() -> Self {
        let (os, env) = platform::read();
        tables(os, &env)
    }

    /// Every folder once, CLAP's then VST3's then the Audio Units'. Within CLAP
    /// the defaults come before the `CLAP_PATH` entries.
    pub fn folders(&self) -> impl Iterator<Item = &Path> {
        let mut seen: Vec<&Path> = Vec::new();
        self.clap
            .iter()
            .chain(&self.vst3)
            .chain(&self.audio_unit)
            .map(PathBuf::as_path)
            .filter(move |folder| {
                let fresh = !seen.contains(folder);
                if fresh {
                    seen.push(folder);
                }
                fresh
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Mac,
    Windows,
    Unix,
}

/// The environment the tables read.
#[derive(Debug, Default)]
struct Env {
    home: Option<OsString>,
    local_app_data: Option<OsString>,
    common_program_files: Option<OsString>,
    clap_path: Option<OsString>,
}

/// What a folder is relative to.
#[derive(Debug, Clone, Copy)]
enum Base {
    Absolute,
    Home,
    LocalAppData,
    CommonProgramFiles,
}

type Row = (Os, Base, &'static str);

const CLAP: &[Row] = &[
    (Os::Unix, Base::Home, ".clap"),
    (Os::Unix, Base::Absolute, "/usr/lib/clap"),
    (Os::Windows, Base::CommonProgramFiles, "CLAP"),
    (Os::Windows, Base::LocalAppData, "Programs/Common/CLAP"),
    (Os::Mac, Base::Absolute, "/Library/Audio/Plug-Ins/CLAP"),
    (Os::Mac, Base::Home, "Library/Audio/Plug-Ins/CLAP"),
];

const VST3: &[Row] = &[
    (Os::Unix, Base::Home, ".vst3"),
    (Os::Unix, Base::Absolute, "/usr/lib/vst3"),
    (Os::Unix, Base::Absolute, "/usr/local/lib/vst3"),
    (Os::Windows, Base::LocalAppData, "Programs/Common/VST3"),
    (Os::Windows, Base::CommonProgramFiles, "VST3"),
    (Os::Mac, Base::Home, "Library/Audio/Plug-Ins/VST3"),
    (Os::Mac, Base::Absolute, "/Library/Audio/Plug-Ins/VST3"),
];

const AUDIO_UNIT: &[Row] = &[
    (
        Os::Mac,
        Base::Absolute,
        "/Library/Audio/Plug-Ins/Components",
    ),
    (Os::Mac, Base::Home, "Library/Audio/Plug-Ins/Components"),
];

/// The folders of one format's rows on `os`, a row whose variable is unset
/// dropped.
fn folders_of(rows: &[Row], os: Os, env: &Env) -> Vec<PathBuf> {
    rows.iter()
        .filter(|(row_os, ..)| *row_os == os)
        .filter_map(|&(_, base, suffix)| {
            let root = match base {
                Base::Absolute => return Some(PathBuf::from(suffix)),
                Base::Home => &env.home,
                Base::LocalAppData => &env.local_app_data,
                Base::CommonProgramFiles => &env.common_program_files,
            };
            root.as_ref()
                .filter(|root| !root.is_empty())
                .map(|root| Path::new(root).join(suffix))
        })
        .collect()
}

/// The tables for `os` over `env`.
fn tables(os: Os, env: &Env) -> StandardLocations {
    let mut clap = folders_of(CLAP, os, env);
    let listed = env
        .clap_path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|entry| !entry.as_os_str().is_empty());
    for entry in listed {
        if !clap.contains(&entry) {
            clap.push(entry);
        }
    }
    StandardLocations {
        clap,
        vst3: folders_of(VST3, os, env),
        audio_unit: folders_of(AUDIO_UNIT, os, env),
    }
}

#[cfg(target_os = "macos")]
mod running {
    pub(super) const OS: super::Os = super::Os::Mac;
}

#[cfg(windows)]
mod running {
    pub(super) const OS: super::Os = super::Os::Windows;
}

#[cfg(not(any(target_os = "macos", windows)))]
mod running {
    pub(super) const OS: super::Os = super::Os::Unix;
}

mod platform {
    use super::{Env, Os, running};

    /// The platform and the process environment.
    pub(super) fn read() -> (Os, Env) {
        let var = std::env::var_os;
        let env = Env {
            home: var("HOME"),
            local_app_data: var("LOCALAPPDATA"),
            common_program_files: var("COMMONPROGRAMFILES"),
            clap_path: var("CLAP_PATH"),
        };
        (running::OS, env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            home: Some("/home/u".into()),
            local_app_data: Some("/local".into()),
            common_program_files: Some("/common".into()),
            clap_path: None,
        }
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn unix_folders_are_the_clap_and_vst3_defaults() {
        let found = tables(Os::Unix, &env());
        assert_eq!(found.clap, paths(&["/home/u/.clap", "/usr/lib/clap"]));
        assert_eq!(
            found.vst3,
            paths(&["/home/u/.vst3", "/usr/lib/vst3", "/usr/local/lib/vst3"])
        );
        assert!(found.audio_unit.is_empty(), "AU is macOS only");
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn windows_folders_are_the_clap_and_vst3_defaults() {
        let found = tables(Os::Windows, &env());
        let local = Path::new("/local");
        let common = Path::new("/common");
        assert_eq!(
            found.clap,
            [
                common.join("CLAP"),
                local.join("Programs").join("Common").join("CLAP")
            ]
        );
        assert_eq!(
            found.vst3,
            [
                local.join("Programs").join("Common").join("VST3"),
                common.join("VST3")
            ]
        );
        assert!(found.audio_unit.is_empty(), "AU is macOS only");
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn mac_folders_are_the_clap_vst3_and_component_defaults() {
        let found = tables(Os::Mac, &env());
        assert_eq!(
            found.clap,
            paths(&[
                "/Library/Audio/Plug-Ins/CLAP",
                "/home/u/Library/Audio/Plug-Ins/CLAP"
            ])
        );
        assert_eq!(
            found.vst3,
            paths(&[
                "/home/u/Library/Audio/Plug-Ins/VST3",
                "/Library/Audio/Plug-Ins/VST3"
            ])
        );
        assert_eq!(
            found.audio_unit,
            paths(&[
                "/Library/Audio/Plug-Ins/Components",
                "/home/u/Library/Audio/Plug-Ins/Components"
            ])
        );
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn clap_path_follows_the_defaults_without_empty_entries_or_repeats() {
        let list = std::env::join_paths(["/opt/clap", "", "/usr/lib/clap", "/srv/clap"])
            .expect("no entry holds the separator");
        let env = Env {
            clap_path: Some(list),
            ..env()
        };
        assert_eq!(
            tables(Os::Unix, &env).clap,
            paths(&["/home/u/.clap", "/usr/lib/clap", "/opt/clap", "/srv/clap"])
        );
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn an_unset_variable_drops_exactly_the_folders_it_builds() {
        let no_home = Env {
            home: None,
            ..env()
        };
        let found = tables(Os::Unix, &no_home);
        assert_eq!(found.clap, paths(&["/usr/lib/clap"]));
        assert_eq!(found.vst3, paths(&["/usr/lib/vst3", "/usr/local/lib/vst3"]));

        let no_local = Env {
            local_app_data: None,
            ..env()
        };
        let found = tables(Os::Windows, &no_local);
        assert_eq!(found.clap, [Path::new("/common").join("CLAP")]);
        assert_eq!(found.vst3, [Path::new("/common").join("VST3")]);

        let no_common = Env {
            common_program_files: None,
            ..env()
        };
        let found = tables(Os::Windows, &no_common);
        let local = Path::new("/local");
        assert_eq!(
            found.clap,
            [local.join("Programs").join("Common").join("CLAP")]
        );
        assert_eq!(
            found.vst3,
            [local.join("Programs").join("Common").join("VST3")]
        );
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn an_empty_variable_counts_as_unset() {
        let empty = || Some(OsString::new());
        let no_home = Env {
            home: empty(),
            ..env()
        };
        let found = tables(Os::Unix, &no_home);
        assert_eq!(found.clap, paths(&["/usr/lib/clap"]));
        assert_eq!(found.vst3, paths(&["/usr/lib/vst3", "/usr/local/lib/vst3"]));

        let no_local = Env {
            local_app_data: empty(),
            ..env()
        };
        let found = tables(Os::Windows, &no_local);
        assert_eq!(found.clap, [Path::new("/common").join("CLAP")]);
        assert_eq!(found.vst3, [Path::new("/common").join("VST3")]);

        let no_common = Env {
            common_program_files: empty(),
            ..env()
        };
        let found = tables(Os::Windows, &no_common);
        let local = Path::new("/local");
        assert_eq!(
            found.clap,
            [local.join("Programs").join("Common").join("CLAP")]
        );
        assert_eq!(
            found.vst3,
            [local.join("Programs").join("Common").join("VST3")]
        );
    }

    /// Spec: tutti.load.locations#1
    #[test]
    fn a_folder_two_formats_name_is_yielded_once() {
        let env = Env {
            clap_path: Some("/usr/lib/vst3".into()),
            ..env()
        };
        let found = tables(Os::Unix, &env);
        assert_eq!(
            found.clap.last().map(PathBuf::as_path),
            Some(Path::new("/usr/lib/vst3"))
        );
        let all: Vec<&Path> = found.folders().collect();
        assert_eq!(all.len(), 5);
        assert_eq!(
            all.iter()
                .filter(|p| **p == Path::new("/usr/lib/vst3"))
                .count(),
            1
        );
        assert_eq!(all[2], Path::new("/usr/lib/vst3"), "first occurrence wins");
    }

    #[test]
    fn folders_yield_every_folder_once_in_format_order() {
        let found = tables(Os::Mac, &env());
        let all: Vec<&Path> = found.folders().collect();
        assert_eq!(all.len(), 6);
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 6, "no folder is listed twice");
        assert_eq!(all[0], Path::new("/Library/Audio/Plug-Ins/CLAP"));
        assert_eq!(
            all[5],
            Path::new("/home/u/Library/Audio/Plug-Ins/Components")
        );
    }
}
