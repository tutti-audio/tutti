//! Catalog identity for a discovered plugin: the static, scan-time data a
//! plugin catalog persists and a host reads for browsing and deduplication.
//!
//! Distinct from [`PluginWiring`](crate::PluginWiring), which carries the
//! runtime wiring data (bus widths, latency) produced at *load* time and never
//! persisted.

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::{ClapFeature, PluginRole, PluginVersion, Vst3SubCategories, Widths};

/// The catalog identity of a discovered plugin.
///
/// This is the static, scan-time data a plugin catalog persists and a host
/// reads for its browser listing and deduplication.
/// Distinct from [`PluginWiring`](crate::PluginWiring), which carries the
/// runtime engine-wiring data (bus widths, latency) produced at *load* time and
/// never persisted.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PluginDescriptor {
    /// Display name.
    pub name: String,
    /// Vendor / author string; `None` when the plugin gave none.
    pub vendor: Option<String>,
    /// The version the plugin declares, in its format's own shape.
    pub version: PluginVersion,
    /// The plugin's native classification, carried verbatim from its format.
    ///
    /// [`PluginClass::role`] derives a cross-format [`PluginRole`] from it.
    pub class: PluginClass,
    /// Whether the plugin reports an editor / GUI.
    ///
    /// Persisted in the catalog and read at **browse time, before any load**,
    /// so the app can show a GUI badge without instantiating the plugin. The
    /// post-load authoritative copy is `PluginWiring.features` /
    /// [`Features::EDITOR`](crate::Features); the loader sets both.
    ///
    /// Three-valued because the scan path cannot answer it: AU and VST3 probe
    /// without instantiating, and an editor is a property of an instance.
    /// Persisting `false` from such a path is what a badge reads as "no GUI" —
    /// for a plugin that may well have one. See [`EditorPresence`].
    ///
    /// A persisted record without this field deserializes as
    /// [`EditorPresence::Unknown`].
    // `serde(default)` keeps catalogs written before this field existed
    // loadable; without it the whole JSON file fails to parse and is
    // quarantined. `Unknown` because such a record never examined the plugin.
    #[cfg_attr(feature = "serde", serde(default))]
    pub editor: EditorPresence,
    /// What `plugin-probe --measure` found of the plugin's tail and latency, if
    /// a measuring probe has looked. `None` is "nobody
    /// measured it", never "it measured nothing".
    ///
    /// Rides the descriptor's row in the catalog, so a file whose modification
    /// time changes loses it with the rest of the row. A persisted record
    /// without this field reads as `None`.
    // `serde(default)` for the same reason as `editor`: a catalog written before
    // the field existed must stay loadable. (The probe's result file is postcard,
    // which has no defaults: its magic carries the version.)
    #[cfg_attr(feature = "serde", serde(default))]
    pub measured: Option<crate::Measured>,
    /// The audio widths the plugin processes, as a probe read them from a load
    /// of it, so a browser shows them before the plugin is loaded. `None` is
    /// "nobody read them": a path that does not load the plugin, or a plugin
    /// that would not load, never "32-bit only".
    ///
    /// The same [`Widths`] a load reports through
    /// [`Loaded::widths`](crate::Loaded::widths), so an app compares one with
    /// the other.
    pub widths: Option<Widths>,
}

/// One plugin a file holds, as a scan read it: the id the format names it by,
/// and its descriptor.
///
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Described {
    /// The format's own id for the plugin.
    pub id: crate::PluginId,
    /// What the scan read of it.
    pub descriptor: PluginDescriptor,
}

impl Described {
    /// The plugin `id` with its `descriptor`.
    #[must_use]
    pub fn new(id: crate::PluginId, descriptor: PluginDescriptor) -> Self {
        Self { id, descriptor }
    }
}

/// Whether a plugin has an editor, and whether anyone has actually looked.
///
/// [`Unknown`](Self::Unknown) is not a hedge: a probe reads the plugin's static
/// registry entry without instantiating it, and an editor is a property of an
/// instance. Reporting `false` there is a guess that gets *persisted* to the
/// catalog and then read at browse time as though it were an answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum EditorPresence {
    /// Nobody has instantiated the plugin to find out.
    ///
    /// The default, so a descriptor built by struct-update or `..Default` claims
    /// nothing rather than claiming absence.
    #[default]
    Unknown,
    /// The plugin was asked and reports no editor.
    Absent,
    /// The plugin was asked and reports an editor.
    Present,
}

impl EditorPresence {
    /// Builds from a live plugin's answer.
    ///
    /// Never yields [`Unknown`](Self::Unknown); that variant is for paths that
    /// did not ask.
    pub fn measured(has_editor: bool) -> Self {
        if has_editor {
            Self::Present
        } else {
            Self::Absent
        }
    }

    /// Returns `true` only when the plugin was asked and said yes.
    ///
    /// The conservative read, for a caller that must produce a bool: an
    /// unexamined plugin is not claimed to have an editor. A UI that wants to
    /// distinguish "no GUI" from "not yet known" should match on the variant
    /// instead — that is why this is not a `From` impl.
    #[must_use]
    pub(crate) fn is_present(self) -> bool {
        self == Self::Present
    }
}

impl PluginDescriptor {
    /// Returns whether this plugin was asked and reported an editor.
    ///
    /// The normalized read, so a caller deciding whether to draw an "open
    /// editor" button does not have to know that a filename-fallback probe
    /// never asked. A caller that must distinguish "no GUI" from "not yet
    /// examined" — a scanner report, say — matches on
    /// [`editor`](Self::editor) instead.
    #[must_use]
    pub fn has_editor(&self) -> bool {
        self.editor.is_present()
    }

    /// Creates a descriptor with a name and class; the vendor is `None`, the
    /// version is [`PluginVersion::Absent`] and [`editor`](Self::editor) is
    /// [`EditorPresence::Unknown`].
    pub fn new(name: impl Into<String>, class: PluginClass) -> Self {
        Self {
            name: name.into(),
            vendor: None,
            version: PluginVersion::Absent,
            class,
            editor: EditorPresence::Unknown,
            measured: None,
            widths: None,
        }
    }
}

/// A plugin's native classification in its own format's taxonomy.
///
/// Carried verbatim across the IPC wire and into the persisted catalog, so a
/// host can match on the variant for format-specific decisions. For a
/// cross-format answer use [`role`](Self::role).
///
/// The inner types are self-contained mirrors rather than the format host
/// crates' own enums, so a value deserializes regardless of which format
/// features the reading side enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum PluginClass {
    /// Classification unavailable — the plugin couldn't be probed (e.g. a
    /// blacklisted record) or came from a filename-only fallback.
    Unknown,
    /// VST2 plugin category (`effFlagsIsSynth` / `getPlugCategory`).
    Vst2 {
        /// The single category VST2 reports; that format has no facet list.
        category: crate::Vst2Category,
    },
    /// VST3 `PClassInfo2::subCategories`, e.g. `"Fx|Reverb"`,
    /// `"Instrument|Synth"`, parsed into its `|`-delimited facets.
    Vst3 {
        /// The parsed facet set, retaining every facet the string carried.
        category: Vst3SubCategories,
    },
    /// CLAP feature tags, e.g. `["instrument", "synthesizer"]`,
    /// `["audio-effect"]`.
    Clap {
        /// Every tag the plugin declared, in its own order.
        features: Vec<ClapFeature>,
    },
    /// Apple AudioUnit component type (`aufx`, `aumu`, `aumf`, `aumi`, …).
    Au {
        /// The four-char component type, mirrored so this vocabulary needs no
        /// `tutti-au-host` dependency.
        component_type: AuComponentType,
    },
}

impl PluginClass {
    /// Whether the format defines a host gesture toward a parameter of `role`:
    /// VST3 for a helper parameter (on a controller with
    /// `IEditControllerHostEditing`, which only the plugin can answer), AU's
    /// gesture notifications for every parameter.
    /// CLAP and VST2 define none (`ext/params.h` scenario II; VST2's
    /// `audioMasterBeginEdit` goes from plugin to host).
    #[must_use]
    pub fn host_edit(&self, role: crate::ParamRole) -> crate::EditOutcome {
        match (self, role) {
            (PluginClass::Vst3 { .. }, crate::ParamRole::Helper) | (PluginClass::Au { .. }, _) => {
                crate::EditOutcome::Queued
            }
            (PluginClass::Vst3 { .. }, crate::ParamRole::Other)
            | (PluginClass::Unknown | PluginClass::Vst2 { .. } | PluginClass::Clap { .. }, _) => {
                crate::EditOutcome::NotDefined
            }
        }
    }

    /// The format this class is of; `None` for [`Unknown`](Self::Unknown),
    /// which never named one.
    #[must_use]
    pub fn format(&self) -> Option<crate::PluginFormat> {
        match self {
            PluginClass::Unknown => None,
            PluginClass::Vst2 { .. } => Some(crate::PluginFormat::Vst2),
            PluginClass::Vst3 { .. } => Some(crate::PluginFormat::Vst3),
            PluginClass::Clap { .. } => Some(crate::PluginFormat::Clap),
            PluginClass::Au { .. } => Some(crate::PluginFormat::AudioUnit),
        }
    }

    /// Returns the plugin format's short name: `"vst2"`, `"vst3"`, `"clap"`,
    /// `"au"`, or `"unknown"`.
    pub fn format_name(&self) -> &'static str {
        match self {
            PluginClass::Unknown => "unknown",
            PluginClass::Vst2 { .. } => "vst2",
            PluginClass::Vst3 { .. } => "vst3",
            PluginClass::Clap { .. } => "clap",
            PluginClass::Au { .. } => "au",
        }
    }

    /// Returns what this plugin *is*, normalized across the formats.
    ///
    /// The one place the four native taxonomies are collapsed into a shared
    /// vocabulary, so a host bucketing a browser matches once here instead of
    /// per format. The unflattened original stays on the variant.
    ///
    /// Answers from the descriptor alone — all that exists before a load. A
    /// plugin whose format declined to classify it is
    /// [`Unknown`](PluginRole::Unknown), not silently an effect; bus topology
    /// can refine that once the plugin is loaded.
    pub fn role(&self) -> PluginRole {
        match self {
            PluginClass::Unknown => PluginRole::Unknown,
            PluginClass::Vst2 { category } => category.role(),
            PluginClass::Vst3 { category } => category.role(),
            PluginClass::Clap { features } => crate::classification::clap_features_role(features),
            PluginClass::Au { component_type } => component_type.role(),
        }
    }
}

#[cfg(feature = "serde")]
impl From<u32> for AuComponentType {
    fn from(code: u32) -> Self {
        Self::from_code(code)
    }
}

#[cfg(feature = "serde")]
impl From<AuComponentType> for u32 {
    fn from(ty: AuComponentType) -> Self {
        ty.code()
    }
}

impl AuComponentType {
    /// The four-character code of this type (`aufx` for [`Effect`](Self::Effect)).
    #[must_use]
    pub const fn code(self) -> u32 {
        match self {
            Self::Effect => u32::from_be_bytes(*b"aufx"),
            Self::Instrument => u32::from_be_bytes(*b"aumu"),
            Self::Generator => u32::from_be_bytes(*b"augn"),
            Self::MusicEffect => u32::from_be_bytes(*b"aumf"),
            Self::Mixer => u32::from_be_bytes(*b"aumx"),
            Self::Converter => u32::from_be_bytes(*b"aufc"),
            Self::Output => u32::from_be_bytes(*b"auou"),
            Self::MidiProcessor => u32::from_be_bytes(*b"aumi"),
            Self::Unknown(code) => code,
        }
    }

    /// The type a four-character code names, [`Unknown`](Self::Unknown) for a
    /// code this enum does not name.
    #[must_use]
    pub const fn from_code(code: u32) -> Self {
        match code.to_be_bytes() {
            [b'a', b'u', b'f', b'x'] => Self::Effect,
            [b'a', b'u', b'm', b'u'] => Self::Instrument,
            [b'a', b'u', b'g', b'n'] => Self::Generator,
            [b'a', b'u', b'm', b'f'] => Self::MusicEffect,
            [b'a', b'u', b'm', b'x'] => Self::Mixer,
            [b'a', b'u', b'f', b'c'] => Self::Converter,
            [b'a', b'u', b'o', b'u'] => Self::Output,
            [b'a', b'u', b'm', b'i'] => Self::MidiProcessor,
            _ => Self::Unknown(code),
        }
    }

    /// Returns the role this component type describes.
    ///
    /// `MusicEffect` (`aumf`) is an **effect**: it takes MIDI *and* audio, so
    /// it is an insert that happens to want notes. The MIDI half is reported
    /// separately by [`Features::MIDI_IN`](crate::Features::MIDI_IN); folding
    /// it in here would file every vocoder and MIDI-triggered gate as a synth.
    ///
    /// `Generator` (`augn`) produces audio without notes and stays distinct
    /// from `Instrument` (`aumu`), which is note-driven.
    ///
    /// `Mixer`, `Converter` and `Output` are infrastructure rather than
    /// insertable processors, so they decline to answer.
    pub fn role(&self) -> PluginRole {
        match self {
            Self::Instrument => PluginRole::Instrument,
            Self::Generator => PluginRole::Generator,
            Self::Effect | Self::MusicEffect => PluginRole::Effect,
            Self::MidiProcessor => PluginRole::NoteEffect,
            Self::Mixer | Self::Converter | Self::Output | Self::Unknown(_) => PluginRole::Unknown,
        }
    }
}

/// An Audio Unit component type (`aufx`, `aumu`, …).
///
/// The one type the AU host and the wire share, so this crate needs no AU
/// dependency. [`Unknown`](Self::Unknown) carries the raw four-char code of a
/// type this enum does not name.
///
/// With the `serde` feature it is written as its code and read back through
/// [`from_code`](Self::from_code), so a code this enum names always reads as
/// its own variant, never as [`Unknown`](Self::Unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "u32", into = "u32"))]
pub enum AuComponentType {
    /// `aufx` — audio in, audio out.
    Effect,
    /// `aumu` — note-driven audio generator.
    Instrument,
    /// `augn` — audio generator that takes no notes.
    Generator,
    /// `aumf` — audio *and* MIDI in, audio out. An effect that wants notes, not
    /// an instrument; see [`AuComponentType::role`].
    MusicEffect,
    /// `aumx` — summing infrastructure, not an insertable processor.
    Mixer,
    /// `aufc` — format/rate conversion infrastructure.
    Converter,
    /// `auou` — an output device endpoint.
    Output,
    /// `aumi` — MIDI in, MIDI out, no audio.
    MidiProcessor,
    /// A four-char code this enum does not name, kept raw so a future AU type
    /// survives the wire and the persisted catalog rather than collapsing into
    /// a known variant.
    Unknown(u32),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Not asked" and "asked, no editor" are different answers.
    ///
    /// The whole reason the type is three-valued: the AU and VST3 probe paths
    /// cannot instantiate, so a bool would force them to persist `false` — which
    /// a browse-time GUI badge reads as "no GUI".
    #[test]
    fn an_unexamined_plugin_is_not_a_plugin_without_an_editor() {
        assert_ne!(EditorPresence::Unknown, EditorPresence::Absent);
        assert!(!EditorPresence::Unknown.is_present());
        assert!(!EditorPresence::Absent.is_present());
        assert!(EditorPresence::Present.is_present());
    }

    /// `measured` never yields `Unknown` — it is only reachable by a caller that
    /// asked the plugin, so both of its outputs are real answers.
    #[test]
    fn a_measured_answer_is_never_unknown() {
        assert_eq!(EditorPresence::measured(true), EditorPresence::Present);
        assert_eq!(EditorPresence::measured(false), EditorPresence::Absent);
        for b in [true, false] {
            assert_ne!(EditorPresence::measured(b), EditorPresence::Unknown);
        }
    }

    /// A default-constructed descriptor claims nothing.
    ///
    /// `PluginDescriptor` derives `Default` and is built by struct-update in
    /// several places; if the default were `Absent`, every such site would
    /// silently assert "no editor" instead of staying silent.
    #[test]
    fn a_defaulted_descriptor_claims_nothing_about_its_editor() {
        assert_eq!(
            PluginDescriptor::new("", PluginClass::Unknown).editor,
            EditorPresence::Unknown
        );
        assert_eq!(
            PluginDescriptor::new("name", PluginClass::Unknown).editor,
            EditorPresence::Unknown
        );
    }

    /// A record without `editor` reads it as `Unknown`.
    ///
    /// The plugin database is stored in a self-describing format (the app's
    /// choice, JSON here), so a record can lack the key, and `serde(default)`
    /// reads the absent editor as the claim of nothing. `widths` has no such
    /// default: an older shape is refused by the database version and the probe
    /// wire version, never read with widths made up, so the record here names
    /// `widths` itself.
    #[cfg(feature = "serde")]
    #[test]
    fn an_absent_editor_reads_as_unknown() {
        let old = r#"{"name":"AUDelay","vendor":"Apple",
                      "version":{"Text":"1.6.0"},"class":"Unknown","widths":null}"#;
        let d: PluginDescriptor = serde_json::from_str(old)
            .expect("a record without `editor` parses, and reads it as unknown");
        assert_eq!(d.editor, EditorPresence::Unknown);
        assert_eq!(d.name, "AUDelay");
    }

    /// A vendor the plugin gave and one it did not survive the postcard wire
    /// as themselves: an absent vendor never reads back as the empty string.
    ///
    /// Spec: tutti.load.describe#1
    #[cfg(feature = "serde")]
    #[test]
    fn the_vendor_survives_the_postcard_round_trip_as_given() {
        for want in [None, Some("Tutti".to_string())] {
            let d = PluginDescriptor {
                vendor: want.clone(),
                ..PluginDescriptor::new("name", PluginClass::Unknown)
            };
            let bytes = postcard::to_allocvec(&d).expect("serialize");
            let back: PluginDescriptor = postcard::from_bytes(&bytes).expect("deserialize");
            assert_eq!(back.vendor, want);
        }
    }

    /// The variant survives the postcard wire both IPC peers speak.
    ///
    /// It is also persisted to the plugin catalog, so a decode that collapsed
    /// `Unknown` into `Absent` would bake a scan-time guess into the database.
    #[cfg(feature = "serde")]
    #[test]
    fn the_editor_presence_survives_the_postcard_round_trip() {
        for want in [
            EditorPresence::Unknown,
            EditorPresence::Absent,
            EditorPresence::Present,
        ] {
            let mut d = PluginDescriptor::new("name", PluginClass::Unknown);
            d.editor = want;
            let bytes = postcard::to_allocvec(&d).expect("serialize");
            let back: PluginDescriptor = postcard::from_bytes(&bytes).expect("deserialize");
            assert_eq!(back.editor, want);
        }
    }

    /// An AU music effect (`aumf`) is an effect, despite taking MIDI.
    ///
    /// It is an insert that happens to want notes — a vocoder, a MIDI-triggered
    /// gate. Classification and capability are separate axes here: the MIDI
    /// half is reported by `Features::MIDI_IN`, and folding it into the role
    /// would file every one of these as a synth.
    #[test]
    fn an_au_music_effect_is_an_effect_not_an_instrument() {
        assert_eq!(AuComponentType::MusicEffect.role(), PluginRole::Effect);
        assert_eq!(AuComponentType::Effect.role(), PluginRole::Effect);
        assert_eq!(AuComponentType::Instrument.role(), PluginRole::Instrument);
    }

    /// An AU generator makes sound without being played, so it is not an
    /// instrument. A MIDI processor (`aumi`) has no audio role at all.
    #[test]
    fn an_au_generator_and_midi_processor_get_their_own_roles() {
        assert_eq!(AuComponentType::Generator.role(), PluginRole::Generator);
        assert_eq!(
            AuComponentType::MidiProcessor.role(),
            PluginRole::NoteEffect
        );
    }

    /// Infrastructure component types are not insertable processors, so they
    /// decline rather than claiming to be effects.
    #[test]
    fn au_infrastructure_types_decline_to_classify() {
        for t in [
            AuComponentType::Mixer,
            AuComponentType::Converter,
            AuComponentType::Output,
            AuComponentType::Unknown(0),
        ] {
            assert_eq!(t.role(), PluginRole::Unknown, "{t:?} should not classify");
        }
    }

    /// A class nobody could probe reports `Unknown`, not a default role.
    #[test]
    fn an_unprobed_plugin_has_an_unknown_role() {
        assert_eq!(PluginClass::Unknown.role(), PluginRole::Unknown);
        assert_eq!(PluginRole::default(), PluginRole::Unknown);
    }

    /// `PluginClass::role` dispatches to each format's own mapping.
    #[test]
    fn every_format_routes_to_its_own_role_mapping() {
        assert_eq!(
            PluginClass::Vst2 {
                category: crate::Vst2Category::Synth
            }
            .role(),
            PluginRole::Instrument
        );
        assert_eq!(
            PluginClass::Vst3 {
                category: Vst3SubCategories::parse("Instrument|Synth")
            }
            .role(),
            PluginRole::Instrument
        );
        assert_eq!(
            PluginClass::Clap {
                features: vec![ClapFeature::Instrument]
            }
            .role(),
            PluginRole::Instrument
        );
        assert_eq!(
            PluginClass::Au {
                component_type: AuComponentType::Instrument
            }
            .role(),
            PluginRole::Instrument
        );
    }
}
