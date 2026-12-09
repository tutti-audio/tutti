//! Audio Component discovery over AudioToolbox: the macOS half of
//! [`crate::component`], which re-exports every public item here.

use crate::component::AuComponentInfo;
use crate::error::Result;
use crate::fourcc_to_string;
use coreaudio_sys as sys;
use coreaudio_sys::AudioComponentDescription;
pub use tutti_au_ffi::ComponentKey;
pub use tutti_au_ffi::ComponentRef as AuComponentRef;
use tutti_plugin_types::{AuComponentType, PluginVersion};

impl AuComponentInfo {
    /// Whether this component must be created with `AudioComponentInstantiate`.
    ///
    /// `AuHandle::new` refuses these, so a scanner can report them as needing a
    /// route this host does not have rather than surfacing a load failure. The
    /// system sets the flag for v3 audio units with views.
    pub fn requires_async_instantiation(&self) -> bool {
        self.flags & sys::kAudioComponentFlag_RequiresAsyncInstantiation != 0
    }

    /// Whether the system registered this component as a version 3 Audio Unit.
    ///
    /// Not the same question as
    /// [`requires_async_instantiation`](Self::requires_async_instantiation): a
    /// v3 unit without a view is still v3 and can be created synchronously.
    pub fn is_v3(&self) -> bool {
        self.flags & sys::kAudioComponentFlag_IsV3AudioUnit != 0
    }
}

fn enumerate_with_desc(desc: AudioComponentDescription) -> Vec<AuComponentInfo> {
    AuComponentRef::all_matching(&desc)
        .into_iter()
        .filter_map(component_info)
        .collect()
}

/// Enumerates every Audio Unit registered with AudioToolbox.
///
/// The wildcard description matches every AudioComponent, and AudioToolbox
/// registers its codecs as components too (encoders, decoders, the Dolby
/// transcoders); those are not Audio Units, so a component whose type is no
/// [`AuComponentType`] is left out. A scan that listed them offered a decoder as a
/// plugin, and instantiating one as a unit fails, or on some systems traps.
pub fn enumerate_components() -> Vec<AuComponentInfo> {
    enumerate_with_desc(AudioComponentDescription::default())
        .into_iter()
        .filter(|c| !matches!(c.component_type, AuComponentType::Unknown(_)))
        .collect()
}

/// Enumerates only Audio Units of a given [`AuComponentType`].
pub fn enumerate_components_of_type(au_type: AuComponentType) -> Vec<AuComponentInfo> {
    enumerate_with_desc(AudioComponentDescription {
        componentType: au_type.code(),
        ..Default::default()
    })
}

/// Looks up the component with exactly this [`ComponentKey`]: type, subtype and
/// manufacturer, all set, so at most one component matches. A search over a
/// type or a manufacturer is [`enumerate_components_of_type`], filtered by the
/// caller.
///
/// # Errors
/// [`AuError::ComponentNotRegistered`](crate::AuError::ComponentNotRegistered) when no installed Audio Unit has the key.
pub fn find_component(key: ComponentKey) -> Result<AuComponentRef> {
    Ok(AuComponentRef::find(key)?)
}

pub(crate) fn component_info(component: AuComponentRef) -> Option<AuComponentInfo> {
    let name = component
        .name()
        .unwrap_or_else(|| String::from("<unknown>"));
    let comp_desc = component.description().ok()?;

    Some(AuComponentInfo {
        name,
        flags: comp_desc.componentFlags,
        manufacturer: fourcc_to_string(comp_desc.componentManufacturer),
        manufacturer_code: comp_desc.componentManufacturer,
        sub_type: comp_desc.componentSubType,
        component_type: AuComponentType::from_code(comp_desc.componentType),
        version: component_version(component),
        component,
    })
}

/// Decodes `AudioComponentGetVersion`, `0xMMMMmmdd` (a 16-bit major, an 8-bit minor and an
/// 8-bit dot, as `AudioComponent.h` documents), into a [`PluginVersion`].
///
/// [`PluginVersion::Absent`] when the component refuses the call. Every AU registered on
/// macOS 15.6 answers (measured: 0 of ~130 fail), so this is the unmeasured third-party
/// case rather than a path the corpus exercises.
///
/// The minor/dot split is measured: `0x00020202` / `0x00050006` / `0x00040004` for TDR Nova,
/// TAL-NoiseMaker and TAL-Reverb-4, whose bundles declare `2.2.2`, `5.0.6` and `4.0.4` in
/// `CFBundleShortVersionString`.
fn component_version(component: AuComponentRef) -> PluginVersion {
    component
        .version()
        .map_or(PluginVersion::Absent, PluginVersion::from_au)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plugin-types mapping agrees with CoreAudio's own constants.
    #[test]
    fn each_component_type_code_is_its_coreaudio_constant() {
        let table = [
            (AuComponentType::Effect, sys::kAudioUnitType_Effect),
            (AuComponentType::Instrument, sys::kAudioUnitType_MusicDevice),
            (AuComponentType::Generator, sys::kAudioUnitType_Generator),
            (
                AuComponentType::MusicEffect,
                sys::kAudioUnitType_MusicEffect,
            ),
            (AuComponentType::Mixer, sys::kAudioUnitType_Mixer),
            (
                AuComponentType::Converter,
                sys::kAudioUnitType_FormatConverter,
            ),
            (AuComponentType::Output, sys::kAudioUnitType_Output),
            (
                AuComponentType::MidiProcessor,
                sys::kAudioUnitType_MIDIProcessor,
            ),
        ];
        for (ty, constant) in table {
            assert_eq!(ty.code(), constant, "{ty:?}");
            assert_eq!(AuComponentType::from_code(constant), ty, "{ty:?}");
        }
    }

    #[test]
    fn test_enumerate_components() {
        let components = enumerate_components();
        assert!(
            !components.is_empty(),
            "Expected at least one Audio Unit on the system"
        );
    }

    /// Only Audio Units: the codecs AudioToolbox registers as components (an
    /// AAC decoder, ships with macOS) are not listed.
    #[test]
    fn enumeration_lists_no_codec() {
        let components = enumerate_components();
        let odd: Vec<_> = components
            .iter()
            .filter(|c| matches!(c.component_type, AuComponentType::Unknown(_)))
            .map(|c| c.name.as_str())
            .collect();
        assert!(odd.is_empty(), "listed as Audio Units: {odd:?}");
        assert!(
            !components.iter().any(|c| c.name.contains("AAC Decoder")),
            "a codec is listed as an Audio Unit"
        );
    }

    #[test]
    fn test_enumerate_effects() {
        let effects = enumerate_components_of_type(AuComponentType::Effect);
        assert!(!effects.is_empty(), "Expected at least one Effect AU");
        for c in &effects {
            assert_eq!(c.component_type, AuComponentType::Effect);
        }
    }

    #[test]
    fn test_find_apple_au_delay() {
        let desc = ComponentKey::new(
            sys::kAudioUnitType_Effect,
            u32::from_be_bytes(*b"dely"),
            u32::from_be_bytes(*b"appl"),
        )
        .expect("an exact key");
        assert!(find_component(desc).is_ok());
    }
}
