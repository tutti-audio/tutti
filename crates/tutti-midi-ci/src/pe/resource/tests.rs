//! The Property Data of the standard Resources (M2-103 §8, §14; M2-105 to M2-109,
//! M2-112, M2-117). Each test names the property of the spec it holds, and the
//! Property Data of a figure is the figure's.

use std::num::NonZeroU32;
use tutti_platform::Instant;

use tutti_ump::{ControlValue, ManufacturerBytesError, ManufacturerId, MidiChannel, U7};

use super::super::header::{PeEncoding, PePage, PeSetScope};
use super::super::limits::{MediaType, PeTextError, PropertyNameError, ResourceId};
use super::super::partial::PartialUpdate;
use super::super::tree::PeJson;
use super::exchange::{custom, custom_entry, custom_name, initiator_settings};
use super::*;
use crate::Muid;
use crate::testing::{OURS, PEER};

fn json(text: &str) -> PeJson {
    PeJson::try_from(text.as_bytes()).unwrap()
}

fn decode(resource: impl Into<PeResource>, text: &str) -> Result<PeData, PeDataError> {
    PeData::decode(resource, &json(text))
}

fn ok(resource: impl Into<PeResource>, text: &str) -> PeData {
    decode(resource, text).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn fails(resource: impl Into<PeResource>, text: &str) -> PeDataError {
    match decode(resource, text) {
        Err(error) => error,
        Ok(data) => panic!("{text} was read as {data:?}"),
    }
}

/// The data written and read again is the data, and its JSON is `text`'s.
fn round_trips(resource: impl Into<PeResource>, text: &str) -> PeData {
    let resource = resource.into();
    let data = ok(resource.clone(), text);
    assert_eq!(data.to_json(), Some(json(text)), "{text}");
    assert_eq!(
        PeData::decode(resource, &data.to_json().unwrap()),
        Ok(data.clone())
    );
    data
}

fn id(text: &str) -> ResourceId {
    ResourceId::new(text).unwrap()
}

// M2-105 §3.2 Table 6: DeviceInfo, with ids that are the bytes of Discovery.
#[test]
fn device_info_reads_the_ids_of_table_6() {
    let text = r#"{"version":"1.0","manufacturerId":[125,0,0],"manufacturer":"Educational Use",
        "familyId":[0,0],"family":"Test Range","modelId":[48,0],"model":"MIDI-CI Test Workbench",
        "versionId":[0,0,1,0],"links":[{"resource":"X-SystemSettings"},{"resource":"X-LocalOn"}]}"#;
    let PeData::DeviceInfo(info) = ok(StandardResource::DeviceInfo, text) else {
        panic!("not DeviceInfo");
    };
    assert_eq!(info.identity.manufacturer, ManufacturerId::NON_COMMERCIAL);
    assert_eq!(info.identity.family.map(U7::get), [0, 0]);
    assert_eq!(info.identity.model.map(U7::get), [48, 0]);
    assert_eq!(info.identity.revision.get().map(U7::get), [0, 0, 1, 0]);
    assert_eq!(info.manufacturer.as_str(), "Educational Use");
    assert_eq!(info.version.as_str(), "1.0");
    assert_eq!(info.links.len(), 2);
    assert_eq!(info.links[0].resource, custom("X-SystemSettings"));
}

// M2-105 Table 5: the data is written back as the ids and names it holds.
/// Spec: m2-105/3.2#2
#[test]
fn device_info_is_written_with_its_ids_in_bytes() {
    let text = r#"{"manufacturerId":[125,0,0],"manufacturer":"Educational Use","familyId":[0,0],
        "family":"Example Range","modelId":[48,0],"model":"Example Pedal","versionId":[0,0,1,0],
        "version":"1.0","serialNumber":"A1"}"#;
    round_trips(StandardResource::DeviceInfo, text);
}

// M2-105 Table 5 marks the ids and the four names required, and M2-103 §8.3 has a
// required string not empty.
/// Spec: m2-103/8.3#4
#[test]
fn device_info_requires_its_properties() {
    let full = r#"{"manufacturerId":[125,0,0],"manufacturer":"M","familyId":[0,0],"family":"F",
        "modelId":[0,0],"model":"X","versionId":[0,0,0,0],"version":"1"}"#;
    assert!(decode(StandardResource::DeviceInfo, full).is_ok());
    for key in [
        "manufacturerId",
        "manufacturer",
        "familyId",
        "family",
        "modelId",
        "model",
        "versionId",
        "version",
    ] {
        let mut object = json(full);
        if let PeJson::Object(o) = &mut object {
            o.remove(key);
        }
        let error = PeData::decode(StandardResource::DeviceInfo, &object).unwrap_err();
        assert_eq!(error.fault, PeDataFault::Missing, "{key}");
    }
    // A required string is never empty.
    for (key, value) in [
        ("manufacturer", "M"),
        ("family", "F"),
        ("model", "X"),
        ("version", "1"),
    ] {
        let empty = full.replace(&format!(r#""{key}":"{value}""#), &format!(r#""{key}":"""#));
        assert_ne!(empty, full, "{key}");
        assert_eq!(
            fails(StandardResource::DeviceInfo, &empty).fault,
            PeDataFault::Missing,
            "{key}"
        );
    }
    assert_eq!(
        fails(
            StandardResource::ChannelList,
            r#"[{"title":"","channel":1}]"#
        )
        .fault,
        PeDataFault::Missing
    );
}

// M2-105 Table 5: the ids are arrays of data bytes, which are 7-bit, of the length
// Discovery gives them.
#[test]
fn device_info_ids_are_7_bit_arrays_of_the_right_length() {
    let with = |field: &str| {
        format!(
            r#"{{"manufacturerId":[125,0,0],"manufacturer":"M","familyId":[0,0],"family":"F",
            "modelId":[0,0],"model":"X","versionId":[0,0,0,0],"version":"1"{field}}}"#
        )
    };
    assert!(decode(StandardResource::DeviceInfo, &with("")).is_ok());
    for bad in [
        with("").replace("[125,0,0]", "[128,0,0]"),
        with("").replace("[125,0,0]", "[125,0]"),
        with("").replace(r#""familyId":[0,0]"#, r#""familyId":[0,0,0]"#),
        with("").replace("[0,0,0,0]", "[0,0,0,-1]"),
    ] {
        assert!(decode(StandardResource::DeviceInfo, &bad).is_err(), "{bad}");
    }
}

// M2-103 §6.1.4: a property named `x-` is the manufacturer's, kept inside an AMEI
// Resource; an unknown property that is not one is a later version's.
/// Spec: m2-103/6.1.4#2, m2-103/6.1.4#3
#[test]
fn a_manufacturer_property_is_kept_and_written_back() {
    let text = r#"{"manufacturerId":[125,0,0],"manufacturer":"Educational Use","familyId":[0,0],
        "family":"Example Range","modelId":[48,0],"model":"Example Pedal",
        "versionId":[0,0,1,0],"version":"1.0","x-uniqueKey":"myuniquevalue"}"#;
    let PeData::DeviceInfo(info) = round_trips(StandardResource::DeviceInfo, text) else {
        panic!("not DeviceInfo");
    };
    assert_eq!(
        info.extensions.get("x-uniqueKey"),
        Some(&PeJson::String("myuniquevalue".to_owned()))
    );
    let later = text.replace(r#""x-uniqueKey":"myuniquevalue""#, r#""futureProp":1"#);
    assert!(decode(StandardResource::DeviceInfo, &later).is_ok());
    // M2-103 §6.1: a name is alphanumeric and not only digits.
    let bad = text.replace(r#""x-uniqueKey""#, r#""not_a_name""#);
    assert!(matches!(
        fails(StandardResource::DeviceInfo, &bad).fault,
        PeDataFault::NotValid(InvalidValue::PropertyName(PropertyNameError::Text(
            PeTextError::Character { .. }
        )))
    ));
}

// An extension is the manufacturer's when its name starts `x-` (M2-103 §6.1.4).
/// Spec: m2-103/6.1.4#2
#[test]
fn only_a_vendor_name_is_an_extension() {
    let mut extensions = PeExtensions::default();
    let plain = super::super::limits::PropertyName::new("title").unwrap();
    assert!(extensions.insert(plain, PeJson::Null).is_err());
    let vendor = super::super::limits::PropertyName::new("x-key").unwrap();
    assert!(extensions.insert(vendor, PeJson::Bool(true)).is_ok());
}

// M2-105 §4.3 Table 11: ChannelList, with the Channel, Program name and Bank and
// Program Change of each entry.
#[test]
fn channel_list_reads_table_11() {
    let text = r#"[{"title":"Lead","channel":1,"programTitle":"Piano + Strings","bankPC":[1,0,76]},
        {"title":"Drums","channel":10,"programTitle":"GM2 Jazz Drum Set","bankPC":[0,0,33]}]"#;
    let PeData::ChannelList(list) = round_trips(StandardResource::ChannelList, text) else {
        panic!("not ChannelList");
    };
    let first = &list.entries()[0];
    assert_eq!(first.channel.get(), 1);
    let bank_program = first.bank_program.unwrap();
    assert_eq!(
        [
            bank_program.bank.msb.get(),
            bank_program.bank.lsb.get(),
            bank_program.program.get()
        ],
        [1, 0, 76]
    );
    assert_eq!(list.entries()[1].channel.get(), 10);
}

// M2-105 Table 10: `channel` is 1 to 256, across the Groups of a Function Block.
#[test]
fn a_channel_number_is_1_to_256() {
    let entry = |n: i64| format!(r#"[{{"title":"T","channel":{n}}}]"#);
    assert!(decode(StandardResource::ChannelList, &entry(1)).is_ok());
    assert!(decode(StandardResource::ChannelList, &entry(256)).is_ok());
    assert!(decode(StandardResource::ChannelList, &entry(0)).is_err());
    assert!(decode(StandardResource::ChannelList, &entry(257)).is_err());
    assert_eq!(
        fails(StandardResource::ChannelList, r#"[{"channel":1}]"#).fault,
        PeDataFault::Missing
    );
}

// M2-105 §4.6.2 Table 15 option A: a Mode 4 Cluster that starts on the Basic
// Channel.
#[test]
fn a_cluster_reads_its_start_length_and_mode() {
    let text = r#"[{"title":"Mode 4 Device Option A","channel":3,"clusterChannelStart":3,
        "clusterLength":6,"clusterMidiMode":4,"programTitle":"Church Organ 1","bankPC":[2,0,1]}]"#;
    let PeData::ChannelList(list) = round_trips(StandardResource::ChannelList, text) else {
        panic!("not ChannelList");
    };
    let cluster = list.entries()[0].cluster.unwrap();
    assert_eq!(cluster.start.get(), 3);
    assert_eq!(cluster.length.get(), 6);
    assert_eq!(cluster.mode, PeMidiMode::OmniOffMono);
    assert_eq!(cluster.kind, ClusterKind::Other);
}

// M2-105 §4.6.4 Table 18: an MPE zone is a Cluster of kind `mpe1`, in the default
// Mode 3, so `clusterMidiMode` is not written.
#[test]
fn a_cluster_has_the_defaults_of_table_10() {
    let text = r#"[{"title":"MPE Lower Zone Mode 3","channel":1,"programTitle":"MPE Synth",
        "bankPC":[2,0,1],"clusterChannelStart":2,"clusterLength":6,"clusterType":"mpe1"}]"#;
    let PeData::ChannelList(list) = round_trips(StandardResource::ChannelList, text) else {
        panic!("not ChannelList");
    };
    let cluster = list.entries()[0].cluster.unwrap();
    assert_eq!(cluster.kind, ClusterKind::Mpe1);
    assert_eq!(cluster.mode, PeMidiMode::OmniOffPoly);
}

// M2-105 Table 10: a Cluster has a start and a length, and a mode or a type needs a
// Cluster; the range of each is the table's.
#[test]
fn a_half_cluster_is_refused() {
    for bad in [
        r#"[{"title":"T","channel":1,"clusterChannelStart":2}]"#,
        r#"[{"title":"T","channel":1,"clusterLength":2}]"#,
        r#"[{"title":"T","channel":1,"clusterMidiMode":4}]"#,
        r#"[{"title":"T","channel":1,"clusterType":"mpe1"}]"#,
        r#"[{"title":"T","channel":1,"clusterChannelStart":2,"clusterLength":2,"clusterMidiMode":5}]"#,
        r#"[{"title":"T","channel":1,"clusterChannelStart":2,"clusterLength":2,"clusterType":"mpe2"}]"#,
    ] {
        assert!(decode(StandardResource::ChannelList, bad).is_err(), "{bad}");
    }
}

// M2-105 §4.5.2 Table 13: the links of a Channel to the ProgramList collections,
// each with the `resId` that selects it.
#[test]
fn channel_links_name_program_collections() {
    let text = r#"[{"title":"Lead","channel":1,"programTitle":"Piano + Strings","bankPC":[1,0,76],
        "links":[{"resource":"ProgramList","resId":"presets","title":"Factory Presets"},
        {"resource":"ProgramList","resId":"user1","title":"User Programs"}]}]"#;
    let PeData::ChannelList(list) = round_trips(StandardResource::ChannelList, text) else {
        panic!("not ChannelList");
    };
    let links = &list.entries()[0].links;
    assert_eq!(links[0].resource, StandardResource::ProgramList);
    assert_eq!(links[0].res_id, Some(id("presets")));
    assert_eq!(links[1].title.as_deref(), Some("User Programs"));
}

// M2-117 §3.4.1 Table 17: a link has a `role`, `cluster` among them, of at most 32
// characters (M2-103 Table 64).
#[test]
fn a_link_role_is_at_most_32_characters() {
    let link = |role: &str| {
        format!(
            r#"[{{"title":"T","channel":1,"links":[{{"resource":"ChCtrlList","resId":"m","role":"{role}"}}]}}]"#
        )
    };
    assert!(decode(StandardResource::ChannelList, &link("cluster")).is_ok());
    assert!(decode(StandardResource::ChannelList, &link(&"r".repeat(32))).is_ok());
    assert!(decode(StandardResource::ChannelList, &link(&"r".repeat(33))).is_err());
}

// M2-107 §2.2: ProgramList entries have a title, the Bank Select and Program Change
// that recall the Program, its categories and its tags.
/// Spec: m2-103/8.6.1#1
#[test]
fn program_list_reads_its_entries() {
    let text = r#"[{"title":"Acoustic Grand Piano","bankPC":[121,0,1],"category":["Piano","Keys"],
        "tags":["grand","acoustic"]},{"title":"60s Strings","bankPC":[121,2,49]}]"#;
    let PeData::ProgramList(list) = round_trips(StandardResource::ProgramList, text) else {
        panic!("not ProgramList");
    };
    assert_eq!(list.entries()[0].categories, ["Piano", "Keys"]);
    assert_eq!(list.entries()[1].bank_program.program.get(), 49);
}

// M2-107 §2.2: `bankPC` is required, three integers 0 to 127.
#[test]
fn a_program_has_a_3_item_7_bit_bank_pc() {
    assert_eq!(
        fails(StandardResource::ProgramList, r#"[{"title":"A"}]"#).fault,
        PeDataFault::Missing
    );
    for bad in [
        "[0,0]",
        "[0,0,0,0]",
        "[0,0,128]",
        "[0,0,-1]",
        r#"["a",0,0]"#,
    ] {
        let text = format!(r#"[{{"title":"A","bankPC":{bad}}}]"#);
        assert!(
            decode(StandardResource::ProgramList, &text).is_err(),
            "{text}"
        );
    }
}

// M2-106 §2.2: ModeList entries have a `modeId` of at most 36 characters, a
// title, and a description.
#[test]
fn mode_list_reads_its_entries() {
    let text = r#"[{"modeId":"singleChannelMode","title":"Single MIDI Channel Mode",
        "description":"This describes a single Program that plays one source."},
        {"modeId":"multiChannelMode","title":"Multiple MIDI Channel Mode"}]"#;
    let PeData::ModeList(list) = round_trips(StandardResource::ModeList, text) else {
        panic!("not ModeList");
    };
    assert_eq!(list.entries()[0].mode_id.as_str(), "singleChannelMode");
    assert!(list.entries()[1].description.is_none());
    let long = format!(r#"[{{"modeId":"{}","title":"T"}}]"#, "m".repeat(37));
    assert!(decode(StandardResource::ModeList, &long).is_err());
}

// M2-106 §3.2: CurrentMode is the `modeId` as a string.
#[test]
fn current_mode_is_a_mode_id_string() {
    let PeData::CurrentMode(mode) =
        round_trips(StandardResource::CurrentMode, r#""multiChannelMode""#)
    else {
        panic!("not CurrentMode");
    };
    assert_eq!(mode.0.as_str(), "multiChannelMode");
    assert!(decode(StandardResource::CurrentMode, "3").is_err());
    assert!(decode(StandardResource::CurrentMode, r#""""#).is_err());
}

// M2-108 §2.2: ChannelMode is 1 to 4: Omni On Poly, Omni On Mono, Omni Off Poly,
// Omni Off Mono.
#[test]
fn channel_mode_is_the_number_of_the_mode() {
    for (n, mode) in [
        (1, PeMidiMode::OmniOnPoly),
        (2, PeMidiMode::OmniOnMono),
        (3, PeMidiMode::OmniOffPoly),
        (4, PeMidiMode::OmniOffMono),
    ] {
        let PeData::ChannelMode(got) = round_trips(StandardResource::ChannelMode, &n.to_string())
        else {
            panic!("not ChannelMode");
        };
        assert_eq!(got.0, mode);
    }
    assert!(decode(StandardResource::ChannelMode, "0").is_err());
    assert!(decode(StandardResource::ChannelMode, "5").is_err());
}

// M2-108 §3.2 and §4.2: the Basic Channels are written 1 to 16, which the 0-based
// MidiChannel holds.
#[test]
fn a_basic_channel_is_written_1_to_16() {
    let PeData::BasicChannelRx(rx) = round_trips(StandardResource::BasicChannelRx, "1") else {
        panic!("not BasicChannelRx");
    };
    assert_eq!(rx.0, MidiChannel::of(0));
    let PeData::BasicChannelTx(tx) = round_trips(StandardResource::BasicChannelTx, "16") else {
        panic!("not BasicChannelTx");
    };
    assert_eq!(tx.0, MidiChannel::of(15));
    for resource in [
        StandardResource::BasicChannelRx,
        StandardResource::BasicChannelTx,
    ] {
        for bad in ["0", "17", "-1", "1.5", "true"] {
            assert!(decode(resource, bad).is_err(), "{bad}");
        }
    }
}

// M2-109 §2.2, M2-112 §2: the Property Data is a boolean.
#[test]
fn local_on_and_external_sync_are_booleans() {
    assert_eq!(
        round_trips(StandardResource::LocalOn, "false"),
        PeData::LocalOn(PeLocalOn(false))
    );
    assert_eq!(
        round_trips(StandardResource::ExternalSync, "true"),
        PeData::ExternalSync(PeExternalSync(true))
    );
    assert!(decode(StandardResource::LocalOn, "1").is_err());
    assert!(decode(StandardResource::ExternalSync, r#""true""#).is_err());
}

const ALL_CTRL: &str = r#"[
    {"title":"Volume","ctrlType":"cc","channel":1,"default":4294967295,"paramPath":"/volume",
     "ctrlIndex":[7,39],"ctrlMapId":"volumeDb"},
    {"title":"Filter Cutoff","ctrlType":"nrpn","channel":2,"default":2147483648,
     "paramPath":"/filter/cutoff","ctrlIndex":[0,55],"recognize":"both","ctrlMapId":"freq"},
    {"title":"Hold Pedal","ctrlType":"cc","channel":1,"default":0,"ctrlIndex":[67],
     "typeHint":"momentary"},
    {"title":"LFO Wave type","ctrlType":"cc","channel":2,"default":0,"paramPath":"/lfo/waveType",
     "ctrlIndex":[14],"ctrlMapId":"lfoWaveType","typeHint":"valueSelect"}]"#;

// M2-117 §2.1.2 Table 6: AllCtrlList.
#[test]
fn all_ctrl_list_reads_table_6() {
    let PeData::AllCtrlList(list) = round_trips(StandardResource::AllCtrlList, ALL_CTRL) else {
        panic!("not AllCtrlList");
    };
    let [volume, cutoff, hold, wave] = list.entries() else {
        panic!("four entries");
    };
    assert_eq!(volume.ctrl.default, Some(ControlValue::MAX));
    assert_eq!(
        volume.ctrl.controller,
        PeController::ControlChange(CcIndex::Pair {
            msb: U7::of(7),
            lsb: U7::of(39)
        })
    );
    assert_eq!(cutoff.ctrl.recognize, CtrlValueKind::Both);
    assert_eq!(cutoff.ctrl.transmit, CtrlValueKind::Absolute);
    assert_eq!(
        hold.ctrl.control,
        CtrlControl::Free {
            hint: Some(TypeHint::Momentary),
            map: None
        }
    );
    assert_eq!(
        wave.ctrl.control,
        CtrlControl::ValueSelect {
            map: id("lfoWaveType")
        }
    );
    assert_eq!(
        wave.ctrl.param_path.as_ref().unwrap().as_str(),
        "/lfo/waveType"
    );
}

// M2-117 §2.1.1.2: a `valueSelect` control sends the values of a CtrlMapList, so
// `ctrlMapId` shall be set.
/// Spec: m2-117/2.1.1.2#2
#[test]
fn value_select_needs_a_map() {
    let entry = |extra: &str| {
        format!(r#"[{{"title":"T","ctrlType":"cc","channel":1,"ctrlIndex":[1],{extra}}}]"#)
    };
    let error = fails(
        StandardResource::AllCtrlList,
        &entry(r#""typeHint":"valueSelect""#),
    );
    assert_eq!(error.fault, PeDataFault::Missing);
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""typeHint":"valueSelect","ctrlMapId":"m""#)
        )
        .is_ok()
    );
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""typeHint":"slider""#)
        )
        .is_err()
    );
}

// M2-117 §2.1.1.3: `minMax` and `stepCount` shall not be on the same entry.
/// Spec: m2-117/2.1.1#11, m2-117/2.1.1.3#2
#[test]
fn step_count_and_min_max_exclude_each_other() {
    let entry = |extra: &str| {
        format!(r#"[{{"title":"T","ctrlType":"cc","channel":1,"ctrlIndex":[1],{extra}}}]"#)
    };
    assert!(decode(StandardResource::AllCtrlList, &entry(r#""stepCount":5"#)).is_ok());
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""minMax":[10,200]"#)
        )
        .is_ok()
    );
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""stepCount":5,"minMax":[10,200]"#)
        )
        .is_err()
    );
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""minMax":[200,10]"#)
        )
        .is_err()
    );
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""minMax":[1,4294967296]"#)
        )
        .is_err()
    );
    assert!(decode(StandardResource::AllCtrlList, &entry(r#""stepCount":0"#)).is_err());
}

// M2-117 Table 5: `priority` is 1 to 5, `default` is an unsigned 32-bit value, and
// `numSigBits` is the bits of one.
/// Spec: m2-117/2.1.1#1
#[test]
fn controller_numbers_have_the_ranges_of_table_5() {
    let entry = |extra: &str| {
        format!(r#"[{{"title":"T","ctrlType":"cc","channel":1,"ctrlIndex":[1],{extra}}}]"#)
    };
    assert!(
        decode(
            StandardResource::AllCtrlList,
            &entry(r#""priority":1,"default":4294967295,"numSigBits":32"#)
        )
        .is_ok()
    );
    for bad in [
        r#""priority":0"#,
        r#""priority":6"#,
        r#""default":4294967296"#,
        r#""default":-1"#,
        r#""numSigBits":0"#,
        r#""numSigBits":33"#,
        r#""transmit":"sometimes""#,
    ] {
        assert!(
            decode(StandardResource::AllCtrlList, &entry(bad)).is_err(),
            "{bad}"
        );
    }
}

// M2-117 Table 5: `ctrlIndex` is required except for `chPress`, `pPress`, `pBend`
// and `pnp`, and the indexes of the others are what each needs.
#[test]
fn a_controller_has_the_index_its_type_needs() {
    let entry = |kind: &str, index: &str| {
        format!(r#"[{{"title":"T","ctrlType":"{kind}","channel":1{index}}}]"#)
    };
    for kind in ["chPress", "pPress", "pBend", "pnp"] {
        assert!(
            decode(StandardResource::AllCtrlList, &entry(kind, "")).is_ok(),
            "{kind}"
        );
    }
    for (kind, good, bad) in [
        ("cc", r#","ctrlIndex":[7]"#, ""),
        ("cc", r#","ctrlIndex":[7,39]"#, r#","ctrlIndex":[1,2,3]"#),
        ("rpn", r#","ctrlIndex":[0,2]"#, r#","ctrlIndex":[0]"#),
        ("nrpn", r#","ctrlIndex":[0,55]"#, r#","ctrlIndex":[128,0]"#),
        ("pnrc", r#","ctrlIndex":[74]"#, r#","ctrlIndex":[256]"#),
        ("pnac", r#","ctrlIndex":[200]"#, r#","ctrlIndex":[1,2]"#),
    ] {
        assert!(
            decode(StandardResource::AllCtrlList, &entry(kind, good)).is_ok(),
            "{kind}{good}"
        );
        assert!(
            decode(StandardResource::AllCtrlList, &entry(kind, bad)).is_err(),
            "{kind}{bad}"
        );
    }
    assert!(decode(StandardResource::AllCtrlList, &entry("sysex", "")).is_err());
}

// M2-117 §2.1.3 Table 7: one controller may be listed twice, once for what it
// sends and once for what it recognizes, and in no other case.
/// Spec: m2-117/2.1.1#3, m2-117/2.1.3#1, m2-117/2.1.3#2
#[test]
fn a_controller_is_listed_twice_only_for_transmit_and_recognize() {
    let pair = r#"[{"title":"Vibrato","ctrlType":"cc","channel":1,"default":0,"ctrlIndex":[2],"transmit":"none"},
        {"title":"Modulation Wheel","ctrlType":"cc","channel":1,"default":0,"ctrlIndex":[2],"recognize":"none"}]"#;
    assert!(decode(StandardResource::AllCtrlList, pair).is_ok());
    let twice = r#"[{"title":"A","ctrlType":"cc","channel":1,"ctrlIndex":[2]},
        {"title":"B","ctrlType":"cc","channel":1,"ctrlIndex":[2]}]"#;
    assert!(decode(StandardResource::AllCtrlList, twice).is_err());
    // The fault is the list's, and the repeat names its controller and Channel.
    let error = fails(StandardResource::AllCtrlList, twice);
    assert_eq!(error.place, Place::of("AllCtrlList"));
    assert_eq!(error.place.at_property(), None);
    let PeData::AllCtrlList(pair_list) = round_trips(StandardResource::AllCtrlList, pair) else {
        panic!("not AllCtrlList");
    };
    let first = pair_list.entries()[0].clone();
    let repeated =
        EntryList::<PeAllCtrlEntry>::try_from(vec![first.clone(), first.clone()]).unwrap_err();
    assert_eq!(
        repeated,
        ListedTwice {
            controller: first.ctrl.controller,
            channel: Some(first.channel),
        }
    );
    assert!(
        repeated
            .to_string()
            .contains("of Channel 1 is listed twice")
    );
    // Two entries that both describe what is sent, or both what is recognized.
    let entry = |extra: &str| {
        format!(r#"{{"title":"T","ctrlType":"cc","channel":1,"ctrlIndex":[2],{extra}}}"#)
    };
    for (a, b) in [
        (r#""transmit":"none""#, r#""transmit":"none""#),
        (r#""recognize":"none""#, r#""recognize":"none""#),
    ] {
        let both = format!("[{},{}]", entry(a), entry(b));
        assert!(
            decode(StandardResource::AllCtrlList, &both).is_err(),
            "{both}"
        );
    }
    // A third entry of the pair's controller is a repeat.
    let third = format!(
        r#"[{},{},{}]"#,
        entry(r#""transmit":"none""#),
        entry(r#""recognize":"none""#),
        entry(r#""transmit":"none""#)
    );
    assert!(
        decode(StandardResource::AllCtrlList, &third).is_err(),
        "{third}"
    );
    // The same controller on another Channel is another entry.
    let other = twice.replace(
        r#""title":"B","ctrlType":"cc","channel":1"#,
        r#""title":"B","ctrlType":"cc","channel":2"#,
    );
    assert!(decode(StandardResource::AllCtrlList, &other).is_ok());
}

// M2-117 §3.1.2 Table 12: ChCtrlList has no `channel`, and `defaultCCMap` is for a
// Control Change only (Table 11).
#[test]
fn ch_ctrl_list_reads_table_12() {
    let text = r#"[{"title":"Volume","ctrlType":"cc","default":4294967295,"paramPath":"/volume",
        "ctrlIndex":[7,39],"ctrlMapId":"volumeDb","defaultCCMap":true},
        {"title":"Aftertouch","ctrlType":"chPress","default":0,"transmit":"none"},
        {"title":"Vibrato","ctrlType":"pnac","default":2147483648,"ctrlIndex":[74]}]"#;
    let PeData::ChCtrlList(list) = round_trips(StandardResource::ChCtrlList, text) else {
        panic!("not ChCtrlList");
    };
    assert!(list.entries()[0].default_cc_map());
    assert!(!list.entries()[1].default_cc_map());
    assert_eq!(list.entries()[1].ctrl().transmit, CtrlValueKind::None);
    let bad = r#"[{"title":"A","ctrlType":"chPress","defaultCCMap":true}]"#;
    assert!(decode(StandardResource::ChCtrlList, bad).is_err());
}

// M2-117 §4.1.1 Table 20: CtrlMapList entries are an unsigned 32-bit value and the
// title of it.
#[test]
fn ctrl_map_list_reads_table_20() {
    let text = r#"[{"value":0,"title":"-infinity dB"},{"value":167772160,"title":"-100dB"},
        {"value":4294967295,"title":"+10dB"}]"#;
    let PeData::CtrlMapList(list) = round_trips(StandardResource::CtrlMapList, text) else {
        panic!("not CtrlMapList");
    };
    assert_eq!(list.entries()[2].value, ControlValue::MAX);
    assert!(
        decode(
            StandardResource::CtrlMapList,
            r#"[{"value":4294967296,"title":"x"}]"#
        )
        .is_err()
    );
    assert!(decode(StandardResource::CtrlMapList, r#"[{"value":1}]"#).is_err());
}

// M2-105 §5.1 Table 24: JSONSchema is a JSON Schema, an object.
#[test]
fn json_schema_is_an_object() {
    let text = r#"{"$schema":"http://json-schema.org/draft-04/schema#","type":"object",
        "properties":{"audioOut":{"type":"string","enum":["USB","line"]}}}"#;
    let PeData::JsonSchema(schema) = round_trips(StandardResource::JsonSchema, text) else {
        panic!("not JSONSchema");
    };
    assert!(schema.as_object().get("properties").is_some());
    assert!(decode(StandardResource::JsonSchema, "[]").is_err());
}

// M2-103 §14: Property Data of a Resource this crate has no type for is kept as
// JSON, whether the manufacturer's or not modelled; a typed Resource is never opaque.
/// Spec: m2-103/8.1#1
#[test]
fn a_resource_without_a_type_is_opaque_json() {
    let program = custom("X-ProgramEdit");
    let data = ok(program.clone(), r#"{"name":"PIANO 4","lfoSpeed":30}"#);
    assert_eq!(data.resource(), program);
    let PeData::Opaque(opaque) = &data else {
        panic!("not opaque");
    };
    assert!(opaque.body().json().unwrap().as_object().is_some());
    let state =
        PeResource::from_name(&super::super::limits::ResourceName::new("TuningList").unwrap());
    assert!(matches!(
        state,
        PeResource::Untyped(UntypedResource::Unmodelled(_))
    ));
    assert!(matches!(ok(state, "[]"), PeData::Opaque(_)));
}

// M2-103 §14.3: a standard Resource's name is the standard Resource, so no entry
// that may override flags is made for it, and a manufacturer's name is custom.
/// Spec: m2-103/14.3#3
#[test]
fn a_standard_or_manufacturer_name_is_not_unmodelled() {
    for name in ["DeviceInfo", "JSONSchema", "State", "X-Anything"] {
        assert_eq!(UnmodelledResource::new(name), None, "{name}");
    }
    assert!(UnmodelledResource::new("TuningList").is_some());
    let name = super::super::limits::ResourceName::new("DeviceInfo").unwrap();
    assert_eq!(
        PeResource::from_name(&name),
        PeResource::Standard(StandardResource::DeviceInfo)
    );
}

// M2-103 §8.4: a manufacturer Resource is named `X-` and 1 to 33 alphanumerics;
// §8.6: a List Resource's name ends `List`.
/// Spec: m2-103/8.4#3, m2-103/8.6#1
#[test]
fn resource_names_follow_8_4_and_8_6() {
    assert!(CustomResource::new("X-Anything").is_some());
    assert!(CustomResource::new("X-").is_none());
    assert!(CustomResource::new("Anything").is_none());
    assert!(CustomResource::new(&format!("X-{}", "a".repeat(35))).is_none());
    assert!(custom("X-SongList").is_list());
    assert!(!custom("X-Song").is_list());
    for (resource, list) in [
        (StandardResource::ProgramList, true),
        (StandardResource::ResourceList, true),
        (StandardResource::LocalOn, false),
        (StandardResource::DeviceInfo, false),
        (StandardResource::JsonSchema, false),
    ] {
        assert_eq!(resource.is_list(), list, "{}", resource.as_str());
    }
}

// M2-103 §14.1 Table 82: ResourceList entries, the `encodings` of one spelled
// MCoded7, and defaults filled in where an entry names nothing (§14.3).
#[test]
fn resource_list_reads_table_82() {
    let text = r#"[{"resource":"DeviceInfo"},{"resource":"ChannelList","canSubscribe":true},
        {"resource":"ProgramList"},
        {"resource":"X-Buffer","canSet":"full","mediaTypes":["application/octet-stream"],
         "encodings":["MCoded7"],"schema":{"title":"Buffer"}}]"#;
    let PeData::ResourceList(list) = ok(StandardResource::ResourceList, text) else {
        panic!("not ResourceList");
    };
    let device = list.entry(&StandardResource::DeviceInfo).unwrap();
    assert!(device.can_get());
    assert_eq!(device.can_set(), CanSet::None);
    assert!(!device.can_subscribe());
    assert_eq!(device.encodings(), [PeEncoding::Ascii]);
    assert!(
        list.entry(&StandardResource::ChannelList)
            .unwrap()
            .can_subscribe()
    );
    let buffer = list.entry(&custom("X-Buffer")).unwrap();
    assert_eq!(buffer.can_set(), CanSet::Full);
    assert_eq!(buffer.encodings(), [PeEncoding::Mcoded7]);
    assert_eq!(
        buffer.media_types(),
        [MediaType::new("application/octet-stream").unwrap()]
    );
}

// M2-103 §14.3 Table 84, M2-107 §2.4, M2-106 §3.4: an entry is written without the
// properties that have their defaults, and a default is the Resource's own.
/// Spec: m2-103/14.3#2
#[test]
fn a_default_entry_is_minimal() {
    let minimal = |resource: StandardResource| {
        ResourceEntry::standard(resource)
            .build()
            .unwrap()
            .to_json()
            .encode()
    };
    assert_eq!(
        minimal(StandardResource::ChannelList),
        br#"{"resource":"ChannelList"}"#
    );
    // ProgramList paginates and needs a resId by default; CurrentMode can be set.
    assert_eq!(
        minimal(StandardResource::ProgramList),
        br#"{"resource":"ProgramList"}"#
    );
    assert_eq!(
        minimal(StandardResource::CurrentMode),
        br#"{"resource":"CurrentMode"}"#
    );
    let programs = ResourceEntry::standard(StandardResource::ProgramList)
        .build()
        .unwrap();
    assert!(programs.can_paginate() && programs.require_res_id());
    let mode = ResourceEntry::standard(StandardResource::CurrentMode)
        .build()
        .unwrap();
    assert_eq!(mode.can_set(), CanSet::Full);
    let subscribable = ResourceEntry::standard(StandardResource::ChannelList)
        .can_subscribe(true)
        .build()
        .unwrap();
    assert_eq!(
        subscribable.to_json().encode(),
        br#"{"resource":"ChannelList","canSubscribe":true}"#
    );
}

// M2-103 §14.3: canGet, canSet, requireResId and canPaginate keep their defaults on a
// Resource an AMEI/MMA specification defines: the entry builder of one has no setter
// for them, and an entry a peer sent that declares another value is refused.
/// Spec: m2-103/14.3#3, m2-103/14.4#1
#[test]
fn a_standard_resource_keeps_its_defaults() {
    let entry = ResourceEntry::standard;
    let received = |text: &str| ResourceEntry::from_json(&json(text));
    for text in [
        r#"{"resource":"ChannelList","canSet":"full"}"#,
        r#"{"resource":"LocalOn","canSet":"none"}"#,
        r#"{"resource":"ChannelList","canGet":false}"#,
        r#"{"resource":"ChannelList","requireResId":true}"#,
        r#"{"resource":"ProgramList","canPaginate":false}"#,
        r#"{"resource":"ChannelList","canPaginate":true}"#,
    ] {
        let refused = received(text);
        assert!(
            matches!(
                &refused,
                Err(PeDataError {
                    fault: PeDataFault::NotValid(InvalidValue::Entry(
                        EntryError::NotOverridable { .. }
                    )),
                    ..
                })
            ),
            "{text}: {refused:?}"
        );
    }
    // The default itself is no override.
    assert!(received(r#"{"resource":"LocalOn","canSet":"full"}"#).is_ok());
    // Every standard Resource: each of the four flags stated as other than its
    // default is refused naming the property, and stated as its default is taken.
    for resource in StandardResource::ALL {
        let d = resource.defaults();
        let can_set = |c: CanSet| format!(r#""canSet":"{}""#, c.as_str());
        let other_set = if d.can_set == CanSet::None {
            CanSet::Full
        } else {
            CanSet::None
        };
        let flags = [
            (
                "canGet",
                format!(r#""canGet":{}"#, d.can_get),
                format!(r#""canGet":{}"#, !d.can_get),
            ),
            ("canSet", can_set(d.can_set), can_set(other_set)),
            (
                "requireResId",
                format!(r#""requireResId":{}"#, d.require_res_id),
                format!(r#""requireResId":{}"#, !d.require_res_id),
            ),
            (
                "canPaginate",
                format!(r#""canPaginate":{}"#, d.can_paginate),
                format!(r#""canPaginate":{}"#, !d.can_paginate),
            ),
        ];
        for (property, restated, flipped) in flags {
            let entry = |flag: &str| {
                ResourceEntry::from_json(&json(&format!(
                    r#"{{"resource":"{}",{flag}}}"#,
                    resource.as_str()
                )))
            };
            let refused = entry(&flipped);
            let Err(PeDataError {
                fault:
                    PeDataFault::NotValid(InvalidValue::Entry(EntryError::NotOverridable {
                        property: named,
                        ..
                    })),
                ..
            }) = &refused
            else {
                panic!("{resource} {flipped}: {refused:?}");
            };
            assert_eq!(*named, property, "{resource}");
            let taken = entry(&restated);
            assert!(taken.is_ok(), "{resource} {restated}: {taken:?}");
        }
    }
    // What the spec lets an entry declare is open.
    assert!(
        entry(StandardResource::ChannelList)
            .fc_on_get(true)
            .build()
            .is_ok()
    );
    assert!(
        entry(StandardResource::ChannelList)
            .encodings(vec![PeEncoding::Ascii, PeEncoding::ZlibMcoded7])
            .build()
            .is_ok()
    );
    // In a ResourceList the same rule holds.
    assert!(
        decode(
            StandardResource::ResourceList,
            r#"[{"resource":"ChannelList","canSet":"full"}]"#
        )
        .is_err()
    );
}

// M2-103 §14: ResourceList has no entry for itself, and each Resource has one entry.
/// Spec: m2-103/9.1#3, m2-103/14#4
#[test]
fn resource_list_does_not_list_itself_or_repeat() {
    assert_eq!(
        ResourceEntry::standard(StandardResource::ResourceList).build(),
        Err(EntryError::ListsItself)
    );
    assert!(
        decode(
            StandardResource::ResourceList,
            r#"[{"resource":"ResourceList"}]"#
        )
        .is_err()
    );
    let twice = r#"[{"resource":"DeviceInfo"},{"resource":"DeviceInfo"}]"#;
    assert!(decode(StandardResource::ResourceList, twice).is_err());
}

// M2-103 §14.2.1: `canPaginate` and `columns` are List Resource properties.
/// Spec: m2-103/14.2.1#1
#[test]
fn only_a_list_resource_paginates_and_has_columns() {
    let schema = r#"{"title":"Song","type":"object"}"#;
    let entry = || custom_entry("X-Song", schema);
    assert!(matches!(
        entry().can_paginate(true).build(),
        Err(EntryError::NotAList(_))
    ));
    let columns = vec![PeColumn {
        source: ColumnSource::Property(super::super::limits::PropertyName::new("title").unwrap()),
        title: Some("Title".to_owned()),
    }];
    assert!(matches!(
        entry().columns(columns.clone()).build(),
        Err(EntryError::NotAList(_))
    ));
    let list = || custom_entry("X-SongList", schema);
    assert!(list().can_paginate(true).build().is_ok());
    assert!(list().columns(columns).build().is_ok());
}

// M2-103 §14.4, Table 86: a manufacturer JSON Resource gives a schema with at least
// a title and a type.
/// Spec: m2-103/14.4#2, m2-103/14.4#3, m2-103/14.6#3
#[test]
fn a_custom_entry_needs_a_schema_with_a_title() {
    let wifi = || custom_name("X-WIFIOn");
    for incomplete in [
        r#"{"type":"boolean"}"#,
        r#"{"title":"WIFI Enabled"}"#,
        r#"{"title":"WIFI Enabled","type":7}"#,
        r#"{"title":3,"type":"boolean"}"#,
    ] {
        assert!(
            matches!(
                ResourceEntry::custom(wifi(), json(incomplete)).build(),
                Err(EntryError::SchemaIncomplete(_))
            ),
            "{incomplete}"
        );
    }
    let schema =
        json(r#"{"title":"WIFI Enabled","description":"Turn WIFI on or Off","type":"boolean"}"#);
    let entry = ResourceEntry::custom(wifi(), schema.clone())
        .can_set(CanSet::Full)
        .build()
        .unwrap();
    let text = entry.to_json();
    assert_eq!(
        text,
        json(
            r#"{"resource":"X-WIFIOn","canSet":"full","schema":{"title":"WIFI Enabled","description":"Turn WIFI on or Off","type":"boolean"}}"#
        )
    );
    assert_eq!(ResourceEntry::from_json(&text), Ok(entry));
}

// M2-103 §14.5 Table 90, §14.3 Table 85: columns of properties and of links.
#[test]
fn columns_name_a_property_or_a_link() {
    let text = r#"[{"resource":"ChannelList","canSubscribe":true,"columns":[
        {"property":"channel","title":"MIDI Channel"},{"property":"programTitle","title":"Program Name"},
        {"link":"ProgramList","title":"Program List"}]}]"#;
    let PeData::ResourceList(list) = round_trips(StandardResource::ResourceList, text) else {
        panic!("not ResourceList");
    };
    let columns = list.entries()[0].columns();
    assert_eq!(columns.len(), 3);
    assert_eq!(
        columns[2].source,
        ColumnSource::Link(StandardResource::ProgramList.into())
    );
    for bad in [
        r#"{"title":"x"}"#,
        r#"{"property":"a","link":"B"}"#,
        r#"{"property":"not a name"}"#,
    ] {
        let text = format!(r#"[{{"resource":"ChannelList","columns":[{bad}]}}]"#);
        assert!(
            decode(StandardResource::ResourceList, &text).is_err(),
            "{text}"
        );
    }
}

// M2-103 §8.5, §14.2: an entry that needs a `resId`, and a Resource that does not
// have entries, as targets of an inquiry.
/// Spec: m2-103/8.5#4
#[test]
fn a_target_has_a_res_id_when_the_resource_has_entries() {
    assert!(matches!(
        ResourceTarget::try_from(StandardResource::ProgramList),
        Err(RequestRefused::ResIdRequired(PeResource::Standard(
            StandardResource::ProgramList
        )))
    ));
    assert!(ResourceTarget::entry(StandardResource::ProgramList, id("general")).is_ok());
    assert!(matches!(
        ResourceTarget::entry(StandardResource::LocalOn, id("x")),
        Err(RequestRefused::ResIdUnused(PeResource::Standard(
            StandardResource::LocalOn
        )))
    ));
    assert!(ResourceTarget::try_from(StandardResource::LocalOn).is_ok());
    // A manufacturer Resource is either, as its entry says.
    assert!(ResourceTarget::try_from(custom("X-A")).is_ok());
    assert!(ResourceTarget::entry(custom("X-A"), id("one")).is_ok());
}

// M2-103 §8.6.2: only a List Resource takes `offset` and `limit`.
/// Spec: m2-103/8.6.2#2
#[test]
fn only_a_list_resource_is_asked_for_a_page() {
    let page = PePage {
        offset: 0,
        limit: NonZeroU32::new(5).unwrap(),
    };
    let target = ResourceTarget::try_from(StandardResource::LocalOn).unwrap();
    assert!(matches!(
        ResourceGet::new(target)
            .paged(page)
            .check_get(&entry_of(StandardResource::LocalOn)),
        Err(RequestRefused::NotPaginable(_))
    ));
    let list = ResourceTarget::entry(StandardResource::ProgramList, id("g")).unwrap();
    assert_eq!(
        ResourceGet::new(list)
            .paged(page)
            .check_get(&entry_of(StandardResource::ProgramList)),
        Ok(())
    );
}

// M2-103 §8.6.2: only a List Resource takes `offset` and `limit`, whether or not the
// peer's ResourceList is known yet.
/// Spec: m2-103/8.6.2#2
#[test]
fn a_page_of_a_non_list_resource_is_refused_before_the_resource_list_is_known() {
    let now = Instant::now();
    let (mut init, _) =
        ResourceInitiator::new(Muid::of(OURS), Muid::of(PEER), initiator_settings(512), now);
    let paged = ResourceGet::new(ResourceTarget::try_from(StandardResource::LocalOn).unwrap())
        .paged(PePage {
            offset: 0,
            limit: NonZeroU32::new(5).unwrap(),
        });
    assert!(matches!(
        init.get(&paged, now),
        Err(CallError::Refused(RequestRefused::NotPaginable(_)))
    ));
    assert!(matches!(
        init.subscribe(&paged, now),
        Err(CallError::Refused(RequestRefused::NotPaginable(_)))
    ));
}

// M2-103 §14: ResourceList has no entry of its own, so it declares no pagination, no
// Flow Control, no Set and no Subscription, and an Initiator that does not know the
// peer's ResourceList yet refuses what the Responder refuses with 400, 406 and 405.
#[test]
fn the_initiator_refuses_resource_list_what_it_does_not_declare() {
    let now = Instant::now();
    let (mut init, _) =
        ResourceInitiator::new(Muid::of(OURS), Muid::of(PEER), initiator_settings(512), now);
    let target = || ResourceTarget::try_from(StandardResource::ResourceList).unwrap();
    let page = PePage {
        offset: 0,
        limit: NonZeroU32::new(5).unwrap(),
    };
    assert!(matches!(
        init.get(&ResourceGet::new(target()).paged(page), now),
        Err(CallError::Refused(RequestRefused::NotDeclaredPaginable(_)))
    ));
    assert!(matches!(
        init.get(&ResourceGet::new(target()).flow_controlled(), now),
        Err(CallError::Refused(RequestRefused::FlowControlNotDeclared(
            _
        )))
    ));
    assert!(matches!(
        init.subscribe(&ResourceGet::new(target()), now),
        Err(CallError::Refused(RequestRefused::CannotSubscribe(_)))
    ));
    let set = ResourceSet::full(target(), PeData::ResourceList(PeResourceList::new())).unwrap();
    assert!(matches!(
        init.set(&set, now),
        Err(CallError::Refused(RequestRefused::CannotSet { .. }))
    ));
}

// M2-103 §10: the changes of a Partial Set are JSON, so an entry that lists no
// `application/json` is not partially set.
#[test]
fn a_partial_set_needs_json_among_the_media_types_of_the_entry() {
    let entry = custom_entry("X-Part", r#"{"title":"Part"}"#)
        .can_set(CanSet::Partial)
        .media_types(vec![MediaType::OCTET_STREAM])
        .build()
        .unwrap();
    let set = ResourceSet::partial(
        ResourceTarget::try_from(custom("X-Part")).unwrap(),
        PartialUpdate::new(),
    );
    assert!(matches!(
        set.check(&entry),
        Err(RequestRefused::MediaTypeNotDeclared { .. })
    ));
}

// M2-103 §10: a Set carries the data of the Resource it is for.
#[test]
fn a_set_carries_data_of_its_resource() {
    let target = ResourceTarget::try_from(StandardResource::LocalOn).unwrap();
    assert!(ResourceSet::full(target.clone(), PeData::LocalOn(PeLocalOn(true))).is_ok());
    assert_eq!(
        ResourceSet::full(target, PeData::ExternalSync(PeExternalSync(true))).unwrap_err(),
        RequestRefused::DataOfAnotherResource {
            data: StandardResource::ExternalSync.into(),
            target: StandardResource::LocalOn.into(),
        }
    );
}

fn entry_of(resource: StandardResource) -> ResourceEntry {
    ResourceEntry::standard(resource).build().unwrap()
}

// M2-103 §14.2, Table 79: a Get needs `canGet`, a `resId` where `requireResId` says,
// a page where `canPaginate` says, an encoding the entry lists, and Flow Control
// where `fcOnGet` says.
#[test]
fn a_get_is_checked_against_its_entry() {
    let page = PePage {
        offset: 0,
        limit: NonZeroU32::new(2).unwrap(),
    };
    let channels =
        ResourceGet::new(ResourceTarget::try_from(StandardResource::ChannelList).unwrap());
    let entry = entry_of(StandardResource::ChannelList);
    assert_eq!(channels.check_get(&entry), Ok(()));
    assert!(matches!(
        channels.clone().paged(page).check_get(&entry),
        Err(RequestRefused::NotDeclaredPaginable(_))
    ));
    assert!(matches!(
        channels
            .clone()
            .encoded(PeEncoding::Mcoded7)
            .check_get(&entry),
        Err(RequestRefused::EncodingNotDeclared { .. })
    ));
    assert!(matches!(
        channels.clone().flow_controlled().check_get(&entry),
        Err(RequestRefused::FlowControlNotDeclared(_))
    ));
    let rich = ResourceEntry::standard(StandardResource::ChannelList)
        .encodings(vec![PeEncoding::Ascii, PeEncoding::Mcoded7])
        .fc_on_get(true)
        .build()
        .unwrap();
    assert_eq!(
        channels
            .clone()
            .encoded(PeEncoding::Mcoded7)
            .check_get(&rich),
        Ok(())
    );
    assert_eq!(channels.flow_controlled().check_get(&rich), Ok(()));
    // ProgramList paginates by default, and wants its resId.
    let programs =
        ResourceGet::new(ResourceTarget::entry(StandardResource::ProgramList, id("g")).unwrap())
            .paged(page);
    assert_eq!(
        programs.check_get(&entry_of(StandardResource::ProgramList)),
        Ok(())
    );
    assert!(matches!(
        ResourceGet::new(ResourceTarget::try_from(custom("X-A")).unwrap()).check_get(
            &custom_entry("X-A", r#"{"title":"A","type":"string"}"#)
                .require_res_id(true)
                .build()
                .unwrap()
        ),
        Err(RequestRefused::ResIdDisagrees { .. })
    ));
}

// M2-103 §10: a Full Set needs `canSet` of `full` or `partial`, and a Partial Set
// needs `partial`.
/// Spec: m2-103/10#3, m2-103/10#9
#[test]
fn a_set_is_checked_against_its_entry() {
    let target = ResourceTarget::try_from(StandardResource::LocalOn).unwrap();
    let full = ResourceSet::full(target.clone(), PeData::LocalOn(PeLocalOn(true))).unwrap();
    let partial = ResourceSet::partial(target, PartialUpdate::new());
    let local_on = entry_of(StandardResource::LocalOn);
    assert_eq!(full.check(&local_on), Ok(()));
    assert!(matches!(
        partial.check(&local_on),
        Err(RequestRefused::CannotSet {
            scope: PeSetScope::Partial,
            ..
        })
    ));
    let read_only = ResourceSet::full(
        ResourceTarget::try_from(StandardResource::ChannelMode).unwrap(),
        PeData::ChannelMode(PeChannelMode(PeMidiMode::OmniOffPoly)),
    )
    .unwrap();
    assert!(matches!(
        read_only.check(&entry_of(StandardResource::ChannelMode)),
        Err(RequestRefused::CannotSet {
            scope: PeSetScope::Whole,
            ..
        })
    ));
    let x = custom("X-Edit");
    let editable = custom_entry("X-Edit", r#"{"title":"Edit","type":"string"}"#)
        .can_set(CanSet::Partial)
        .build()
        .unwrap();
    assert_eq!(
        ResourceSet::partial(ResourceTarget::try_from(x).unwrap(), PartialUpdate::new())
            .check(&editable),
        Ok(())
    );
}

// M2-103 §11, §14.2: a Subscription needs `canSubscribe`.
#[test]
fn a_subscription_needs_can_subscribe() {
    let get = ResourceGet::new(ResourceTarget::try_from(StandardResource::ChannelList).unwrap());
    let entry = entry_of(StandardResource::ChannelList);
    assert!(matches!(
        get.check_subscribe(&entry),
        Err(RequestRefused::CannotSubscribe(_))
    ));
    let subscribable = ResourceEntry::standard(StandardResource::ChannelList)
        .can_subscribe(true)
        .build()
        .unwrap();
    assert_eq!(get.check_subscribe(&subscribable), Ok(()));
}

// M2-103 §8: the Resources of the specifications have their spec's names, each
// Pascal Case, and a name with a space is no Resource name.
/// Spec: m2-103/8#2
#[test]
fn the_wire_names_of_the_resources_are_the_specs_and_pascal_case() {
    for (resource, name) in [
        (StandardResource::ResourceList, "ResourceList"),
        (StandardResource::DeviceInfo, "DeviceInfo"),
        (StandardResource::ChannelList, "ChannelList"),
        (StandardResource::JsonSchema, "JSONSchema"),
        (StandardResource::ModeList, "ModeList"),
        (StandardResource::CurrentMode, "CurrentMode"),
        (StandardResource::ChannelMode, "ChannelMode"),
        (StandardResource::BasicChannelRx, "BasicChannelRx"),
        (StandardResource::BasicChannelTx, "BasicChannelTx"),
        (StandardResource::ProgramList, "ProgramList"),
        (StandardResource::LocalOn, "LocalOn"),
        (StandardResource::ExternalSync, "ExternalSync"),
        (StandardResource::AllCtrlList, "AllCtrlList"),
        (StandardResource::ChCtrlList, "ChCtrlList"),
        (StandardResource::CtrlMapList, "CtrlMapList"),
        (StandardResource::StateList, "StateList"),
        (StandardResource::State, "State"),
    ] {
        assert_eq!(resource.as_str(), name);
        assert_eq!(PeResource::from_name(&resource.name()), resource);
        assert!(name.starts_with(|c: char| c.is_ascii_uppercase()), "{name}");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric()), "{name}");
    }
    for spaced in [
        "Program List",
        "ProgramList ",
        " ProgramList",
        "X-Program Edit",
    ] {
        assert!(
            super::super::limits::ResourceName::new(spaced).is_none(),
            "{spaced:?}"
        );
    }
    assert!(CustomResource::new("X-Program Edit").is_none());
}

// M2-103 §14.4, §14: an entry a peer sent is read as it is, where a device building one
// is refused.
#[test]
fn a_received_entry_is_taken_where_a_built_one_is_refused() {
    let from_json = |text: &str| ResourceEntry::from_json(&json(text));
    assert!(from_json(r#"{"resource":"X-NoSchema"}"#).is_ok());
    // A schema is the sender's to complete, and a standard Resource's entry in
    // M2-107's example carries one.
    assert!(from_json(r#"{"resource":"X-A","schema":{"title":"A"}}"#).is_ok());
    assert!(
        from_json(r#"{"resource":"ProgramList","schema":{"type":"array","title":"Program List"}}"#)
            .is_ok()
    );
    assert!(matches!(
        custom_entry("X-A", r#"{"title":"A"}"#).build(),
        Err(EntryError::SchemaIncomplete(_))
    ));
    assert!(from_json(r#"{"resource":"ResourceList"}"#).is_ok());
    assert_eq!(
        ResourceEntry::standard(StandardResource::ResourceList).build(),
        Err(EntryError::ListsItself)
    );
    // The list that holds it refuses it.
    assert!(
        decode(
            StandardResource::ResourceList,
            r#"[{"resource":"ResourceList"}]"#
        )
        .is_err()
    );
}

// A fault of a value names the type's own error, not only that the value failed.
/// Spec: m2-103/8.4#1
#[test]
fn a_resource_name_fault_carries_the_text_error() {
    let error = fails(
        StandardResource::ResourceList,
        r#"[{"resource":"has space","canGet":true}]"#,
    );
    assert_eq!(error.place.to_string(), "resource entry.resource");
    assert!(matches!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::Text(PeTextError::Character { .. }))
    ));
}

/// Spec: m2-117/2.1.1#5
#[test]
fn a_priority_fault_carries_the_range_error() {
    let entry = |extra: &str| {
        format!(r#"[{{"title":"T","ctrlType":"cc","channel":1,"ctrlIndex":[1],{extra}}}]"#)
    };
    let error = fails(StandardResource::AllCtrlList, &entry(r#""priority":9"#));
    assert_eq!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::Priority(NotAPriority(9)))
    );
    let error = fails(StandardResource::AllCtrlList, &entry(r#""priority":300"#));
    assert!(matches!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::Width {
            value: 300,
            bits: 8,
            ..
        })
    ));
    assert_eq!(
        error.fault.to_string(),
        "not valid: 300 does not fit an unsigned 8-bit value"
    );
    assert_eq!(
        fails(
            StandardResource::AllCtrlList,
            &entry(r#""minMax":[200,10]"#)
        )
        .fault,
        PeDataFault::NotValid(InvalidValue::MinAboveMax)
    );
}

/// Spec: m2-117/2.1.1#5
#[test]
fn a_controller_entry_fault_names_the_index_and_the_path_that_failed() {
    let entry = |extra: &str| format!(r#"[{{"title":"T","channel":1,{extra}}}]"#);
    let fault = |extra: &str| fails(StandardResource::AllCtrlList, &entry(extra)).fault;
    // `rpn` takes a bank and an index: one integer is the wrong shape.
    assert_eq!(
        fault(r#""ctrlType":"rpn","ctrlIndex":[0]"#),
        PeDataFault::NotValid(InvalidValue::ControllerIndex(ControllerIndexError::Shape {
            kind: CtrlKind::Rpn,
            integers: 1
        }))
    );
    assert_eq!(
        ControllerIndexError::Shape {
            kind: CtrlKind::Rpn,
            integers: 1
        }
        .to_string(),
        "a `rpn` controller takes no ctrlIndex of length 1"
    );
    assert_eq!(
        fault(r#""ctrlType":"cc""#),
        PeDataFault::NotValid(InvalidValue::ControllerIndex(
            ControllerIndexError::Missing {
                kind: CtrlKind::ControlChange
            }
        ))
    );
    assert_eq!(
        ControllerIndexError::Missing {
            kind: CtrlKind::ControlChange
        }
        .to_string(),
        "a `cc` controller needs a ctrlIndex"
    );
    assert_eq!(
        fault(r#""ctrlType":"nrpn","ctrlIndex":[128,0]"#),
        PeDataFault::NotValid(InvalidValue::ControllerIndex(
            ControllerIndexError::NotSevenBit(128)
        ))
    );
    assert_eq!(
        fault(r#""ctrlType":"pnrc","ctrlIndex":[256]"#),
        PeDataFault::NotValid(InvalidValue::ControllerIndex(
            ControllerIndexError::NotAByte(256)
        ))
    );
    let path = |text: &str| fault(&format!(r#""ctrlType":"pBend","paramPath":"{text}""#));
    assert_eq!(
        path("no-slash"),
        PeDataFault::NotValid(InvalidValue::ParamPath(ParamPathError::NotJsonPointer))
    );
    assert_eq!(
        path(&format!("/{}", "a".repeat(256))),
        PeDataFault::NotValid(InvalidValue::ParamPath(ParamPathError::TooLong {
            len: 257
        }))
    );
    assert_eq!(
        ParamPathError::TooLong { len: 257 }.to_string(),
        "the path is 257 bytes, and at most 256 fit"
    );
}

/// Spec: m2-104/7.1.3#1
#[test]
fn a_device_info_fault_carries_the_manufacturer_bytes_error() {
    let text = |id: &str| {
        format!(
            r#"{{"manufacturerId":{id},"manufacturer":"M","familyId":[0,0],"family":"F","modelId":[0,0],"model":"X","versionId":[0,0,0,0],"version":"1"}}"#
        )
    };
    assert_eq!(
        fails(StandardResource::DeviceInfo, &text("[0,0,0]")).fault,
        PeDataFault::NotValid(InvalidValue::ManufacturerId(
            ManufacturerBytesError::AllZero
        ))
    );
    assert_eq!(
        fails(StandardResource::DeviceInfo, &text("[65,1,0]")).fault,
        PeDataFault::NotValid(InvalidValue::ManufacturerId(
            ManufacturerBytesError::TrailingBytes { first: 65 }
        ))
    );
}

/// Spec: m2-103/14.2#1
#[test]
fn a_list_entry_fault_carries_the_error_of_the_entry_type() {
    let entry = |extra: &str| format!(r#"[{{"resource":"X-Buffer",{extra}}}]"#);
    let error = fails(
        StandardResource::ResourceList,
        &entry(r#""mediaTypes":["text/plain","bell\u0007"]"#),
    );
    assert_eq!(error.place.to_string(), "resource entry.mediaTypes");
    assert!(matches!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::Text(PeTextError::Character { .. }))
    ));
    let error = fails(
        StandardResource::ResourceList,
        &entry(r#""encodings":["ASCII","gzip"]"#),
    );
    assert!(matches!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::Unlisted(UnlistedText { allowed }))
            if allowed.contains(&"Mcoded7")
    ));
}

/// Spec: m2-105/4.3#2
#[test]
fn a_channel_fault_carries_the_function_block_channel_error() {
    let error = fails(
        StandardResource::ChannelList,
        r#"[{"title":"A","channel":257}]"#,
    );
    assert_eq!(
        error.fault,
        PeDataFault::NotValid(InvalidValue::FunctionBlockChannel(NotAPeChannel(257)))
    );
}

// M2-103 §14.6: a Resource that is not JSON leaves the schema `type` empty, and its
// `mediaTypes` says what the data is; the schema still has its `title`.
/// Spec: m2-103/14.6#1
#[test]
fn a_non_json_entry_leaves_the_schema_type_empty() {
    let sample = |schema: &str| {
        ResourceEntry::custom(custom_name("X-Sample"), json(schema))
            .can_set(CanSet::Full)
            .media_types(vec![MediaType::new("audio/wav").unwrap()])
            .encodings(vec![PeEncoding::Mcoded7])
            .build()
    };
    assert!(sample(r#"{"title":"Sample Upload","description":"Upload the sample here"}"#).is_ok());
    assert!(sample(r#"{"title":"Sample Upload","type":[]}"#).is_ok());
    assert!(matches!(
        sample(r#"{"title":"Sample Upload","type":"string"}"#),
        Err(EntryError::SchemaTypedNonJson(_))
    ));
    assert!(matches!(
        sample(r#"{"type":[]}"#),
        Err(EntryError::SchemaIncomplete(_))
    ));
}

// M2-103 §8.6.1: a list object holds plain values and arrays of plain values or
// strings, never a nested object; an `x-` property is no exception, read or inserted.
/// Spec: m2-103/8.6.1#3
#[test]
fn a_list_object_extension_holds_no_nested_object() {
    let entry = |extra: &str| format!(r#"[{{"title":"T","channel":1,{extra}}}]"#);
    let decode = |extra: &str| PeData::decode(StandardResource::ChannelList, &json(&entry(extra)));
    for plain in [
        r#""x-s":"a""#,
        r#""x-n":null"#,
        r#""x-a":[1,"b",true,null]"#,
        r#""x-e":[]"#,
    ] {
        assert!(decode(plain).is_ok(), "{plain}");
    }
    for nested in [
        r#""x-obj":{"a":1}"#,
        r#""x-arrobj":[{"a":1}]"#,
        r#""x-arrarr":[[1]]"#,
    ] {
        assert!(
            matches!(
                decode(nested),
                Err(PeDataError {
                    fault: PeDataFault::NotValid(InvalidValue::Extension(ExtensionError::Nested)),
                    ..
                })
            ),
            "{nested}"
        );
    }
    let name = super::super::limits::PropertyName::new("x-obj").unwrap();
    let mut extensions = PeExtensions::default();
    assert_eq!(
        extensions.insert(name.clone(), json(r#"{"a":1}"#)),
        Err(ExtensionError::Nested)
    );
    assert_eq!(
        extensions.insert(name, json(r#"[{"a":1}]"#)),
        Err(ExtensionError::Nested)
    );
    assert!(extensions.is_empty());
}

// M2-103 §13.1.2: the options of a selector Link are a List Resource.
/// Spec: m2-103/13.1.2#5
#[test]
fn a_selector_link_needs_a_list_resource_for_its_options() {
    let entry = |resource: &str| {
        format!(
            r#"[{{"title":"T","channel":1,"links":[{{"resource":"{resource}","role":"selectorAction",
            "actionResource":"X-Set","selectedProperty":"value"}}]}}]"#
        )
    };
    let decode =
        |resource: &str| PeData::decode(StandardResource::ChannelList, &json(&entry(resource)));
    assert!(decode("X-OptionList").is_ok());
    assert!(matches!(
        decode("X-Options"),
        Err(PeDataError {
            fault: PeDataFault::NotValid(InvalidValue::NotAListResource),
            ..
        })
    ));
}

// M2-103 §13.1.1: an action Resource is listed in the ResourceList, so a store takes no
// data whose action Link names a Resource it has not declared.
/// Spec: m2-103/13.1.1#4
#[test]
fn a_store_refuses_a_link_to_an_undeclared_action_resource() {
    let simple = |resource: &str| {
        let text = format!(
            r#"[{{"title":"Piano","channel":1,"links":[
            {{"resource":"{resource}","propData":1,"role":"simpleAction"}}]}}]"#
        );
        PeData::decode(StandardResource::ChannelList, &json(&text)).unwrap()
    };
    let selector = PeData::decode(
        StandardResource::ChannelList,
        &json(
            r#"[{"title":"Piano","channel":1,"links":[{"resource":"X-OptionList",
            "role":"selectorAction","actionResource":"X-Nowhere","selectedProperty":"v"}]}]"#,
        ),
    )
    .unwrap();
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::ChannelList)
            .build()
            .unwrap(),
    );
    store.declare(
        custom_entry("X-Copy", r#"{"title":"Copy","type":"integer"}"#)
            .build()
            .unwrap(),
    );
    assert_eq!(store.put(None, simple("X-Copy")), Ok(()));
    assert_eq!(
        store.put(None, simple("X-Paste")),
        Err(StoreError::ActionNotDeclared(custom("X-Paste")))
    );
    // The options of a selector are a List Resource on write too (§13.1.2).
    let PeData::ChannelList(list) = selector.clone() else {
        panic!("not ChannelList");
    };
    let mut entries = list.into_entries();
    entries[0].links[0].resource = custom("X-Options");
    assert_eq!(
        store.put(
            None,
            PeData::ChannelList(EntryList::<PeChannelEntry>::new(entries))
        ),
        Err(StoreError::OptionsNotAList(custom("X-Options")))
    );
    assert_eq!(
        store.put(None, selector),
        Err(StoreError::ActionNotDeclared(custom("X-Nowhere")))
    );
}

fn programs(n: u8) -> PeData {
    PeData::ProgramList(EntryList::<PeProgramEntry>::new(vec![
        super::exchange::program(n),
    ]))
}

// M2-103 §8.5: a Resource with entries has one entry for each `resId`: data put under
// a `resId` held already replaces it, and other `resId`s keep theirs.
/// Spec: m2-103/8.5#3
#[test]
fn a_store_keeps_one_entry_for_each_res_id() {
    let mut store = ResourceStore::new();
    store.declare(entry_of(StandardResource::ProgramList));
    let target =
        |name: &str| ResourceTarget::entry(StandardResource::ProgramList, id(name)).unwrap();
    store.put(Some(id("a")), programs(1)).unwrap();
    store.put(Some(id("b")), programs(2)).unwrap();
    store.put(Some(id("a")), programs(3)).unwrap();
    assert_eq!(store.get(&target("a")), Some(&programs(3)));
    assert_eq!(store.get(&target("b")), Some(&programs(2)));
    assert_eq!(store.get(&target("c")), None);
}

// M2-103 §8.5, §14.2: a Resource that has entries says `requireResId` true in the
// ResourceList, and one that has none says it is not; the store holds each to it.
/// Spec: m2-103/8.5#5
#[test]
fn a_resource_with_entries_says_require_res_id_true_in_the_resource_list() {
    let mut store = ResourceStore::new();
    store.declare(entry_of(StandardResource::ProgramList));
    let edit = custom_entry("X-Edit", r#"{"title":"Edit","type":"object"}"#)
        .require_res_id(true)
        .build()
        .unwrap();
    store.declare(edit);
    store.declare(entry_of(StandardResource::LocalOn));
    let edit_data = || PeData::decode(custom("X-Edit"), &json(r#"{"a":1}"#)).unwrap();
    assert!(store.put(Some(id("a")), programs(1)).is_ok());
    assert!(store.put(Some(id("a")), edit_data()).is_ok());
    assert_eq!(
        store.put(None, programs(1)),
        Err(StoreError::ResIdDisagrees {
            resource: StandardResource::ProgramList.into(),
            required: true
        })
    );
    assert_eq!(
        store.put(None, edit_data()),
        Err(StoreError::ResIdDisagrees {
            resource: custom("X-Edit"),
            required: true
        })
    );
    assert_eq!(
        store.put(Some(id("a")), PeData::LocalOn(PeLocalOn(true))),
        Err(StoreError::ResIdDisagrees {
            resource: StandardResource::LocalOn.into(),
            required: false
        })
    );
    let list = store.resource_list();
    let requires = |resource: PeResource| list.entry(&resource).unwrap().require_res_id();
    assert!(requires(StandardResource::ProgramList.into()));
    assert!(requires(custom("X-Edit")));
    assert!(!requires(StandardResource::LocalOn.into()));
    // On the wire a manufacturer's entry says so.
    let written = list.entry(&custom("X-Edit")).unwrap().to_json().encode();
    assert!(
        String::from_utf8(written)
            .unwrap()
            .contains(r#""requireResId":true"#)
    );
}

// M2-103 §6.1: a number in Property Data is decimal too: the writer writes the
// numbers of a Resource as decimal digits and a hexadecimal literal is not JSON.
/// Spec: m2-103/6.1#4
#[test]
fn a_property_data_number_is_written_and_read_in_decimal() {
    let data = ok(
        StandardResource::ChannelList,
        r#"[{"title":"T","channel":10,"bankPC":[125,0,127]}]"#,
    );
    let written = String::from_utf8(data.to_json().unwrap().encode()).unwrap();
    assert!(written.contains(r#""channel":10"#), "{written}");
    assert!(written.contains("[125,0,127]"), "{written}");
    assert!(
        !written.contains("0x") && !written.contains("0X"),
        "{written}"
    );
    for hex in ["0x0A", "0X0a", "0Ah", "$0A"] {
        let text = format!(r#"[{{"title":"T","channel":{hex}}}]"#);
        assert!(PeJson::try_from(text.as_bytes()).is_err(), "{text}");
    }
    assert_eq!(PeJson::Integer(0x7D).encode(), b"125");
    assert_eq!(PeJson::Integer(-0x10).encode(), b"-16");
}
