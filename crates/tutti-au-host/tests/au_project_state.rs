//! A Project state is read and set through `ClassInfoFromDocument`, with
//! `ClassInfo` as the fallback (`state.au#2`), and a restore through either
//! tells the open editors the values moved (`state.au#1`).
//!
//! No Apple unit implements property 50 (`au_aupreset`'s Project round trip is
//! the fallback on one), so the subject is the shared test plugin registered as
//! an Audio Unit. Its state can select the document-state notice, which makes the
//! unit declare property 50: a read answers its `ClassInfo` plus a `document`
//! entry (1, or 2 once the last restore came through property 50), and a plain
//! `ClassInfo` has no such entry. The notice is part of the loaded state, so each
//! case primes it with a plain `ClassInfo` load before it asserts the document
//! path.

#![cfg(target_os = "macos")]

use tutti_fixtures::main_thread;
use tutti_plugin_types::StateUse;
use tutti_rt::Mutex;

mod support;
use support::au::{Au, document_entry, with_document_notice};

/// Serializes component instantiation across these tests.
static AU_LOCK: Mutex<()> = Mutex::new(());

const RATE: tutti_units::SampleRate = tutti_units::SampleRate::SR_48K;
const BLOCK: u32 = 512;

/// A shared-plugin unit whose state selects the document notice, and the state
/// it was primed with.
fn primed() -> (Au, Vec<u8>) {
    let mut au = Au::shared(RATE, BLOCK);
    let plain = au.get_state(main_thread()).unwrap();
    let flagged = with_document_notice(&plain);
    au.set_state(main_thread(), &flagged).unwrap();
    (au, flagged)
}

#[test]
fn a_project_save_reads_the_document_state_when_the_unit_has_one() {
    let _g = AU_LOCK.lock();
    let (mut au, _) = primed();
    let project = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert_eq!(
        document_entry(&project),
        Some(1),
        "a Project save of a unit with property 50 reads the document flavour"
    );
}

#[test]
fn a_project_save_falls_back_to_the_plain_state_when_the_unit_refuses() {
    let _g = AU_LOCK.lock();
    let mut au = Au::shared(RATE, BLOCK);
    let project = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert!(!project.is_empty(), "the fallback is a state, not nothing");
    assert_eq!(
        document_entry(&project),
        None,
        "a unit that refuses property 50 saves its plain ClassInfo"
    );
}

#[test]
fn a_duplicate_save_reads_the_plain_state_whether_or_not_the_unit_has_a_document_one() {
    let _g = AU_LOCK.lock();
    let (mut au, _) = primed();
    let duplicate = au.save_for(main_thread(), StateUse::Duplicate).unwrap();
    assert_eq!(document_entry(&duplicate), None, "with property 50");
    let mut plain = Au::shared(RATE, BLOCK);
    let duplicate = plain.save_for(main_thread(), StateUse::Duplicate).unwrap();
    assert_eq!(document_entry(&duplicate), None, "without property 50");
}

#[test]
fn a_project_load_reaches_the_unit_through_property_50_when_it_has_one() {
    let _g = AU_LOCK.lock();
    let (mut au, flagged) = primed();
    au.load_for(main_thread(), &flagged, StateUse::Project)
        .unwrap();
    let after = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert_eq!(
        document_entry(&after),
        Some(2),
        "the last restore came through the document property"
    );

    au.load_for(main_thread(), &flagged, StateUse::Duplicate)
        .unwrap();
    let after = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert_eq!(
        document_entry(&after),
        Some(1),
        "a Duplicate load is a plain ClassInfo restore"
    );
}

#[test]
fn a_project_load_into_a_unit_without_property_50_goes_through_class_info() {
    let _g = AU_LOCK.lock();
    let mut au = Au::shared(RATE, BLOCK);
    let plain = au.get_state(main_thread()).unwrap();
    au.load_for(main_thread(), &plain, StateUse::Project)
        .unwrap();
    let after = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert_eq!(document_entry(&after), None, "the restore stayed plain");
}

#[test]
fn an_empty_project_state_is_inert() {
    let _g = AU_LOCK.lock();
    let (mut au, flagged) = primed();
    au.load_for(main_thread(), &flagged, StateUse::Project)
        .unwrap();
    au.load_for(main_thread(), &[], StateUse::Project).unwrap();
    let after = au.save_for(main_thread(), StateUse::Project).unwrap();
    assert_eq!(
        document_entry(&after),
        Some(2),
        "an empty blob restored nothing, so the last restore still stands"
    );
}
