//! `MidiPolicy` on a session with no OS MIDI layer: the identity is held for a
//! network to apply, and a store or an offer, which only the OS layer serves, is
//! refused where it is set.

use std::sync::Arc;

use tutti_midi_ci::{
    CiDeviceId, ProfileChannels, ProfileId, ProfileOffer, ProfileOfferEntry, ResourceStore,
};
use tutti_session::{
    MidiPolicy, MidiPolicyError, NoHardware, Session, SetRefusal, Target, ValueErrorKind,
};
use tutti_ump::MidiChannel;
use tutti_units::SampleRate;

use crate::common::policy_of;

fn session() -> Session {
    Session::builder()
        .sample_rate(SampleRate::of(48_000.0))
        .build()
        .expect("builds")
}

fn refused() -> ValueErrorKind {
    ValueErrorKind::Refused(SetRefusal::MidiPolicy(MidiPolicyError::NoHardware(
        NoHardware,
    )))
}

/// An identity names no node or port, so a session with no OS MIDI layer holds it
/// as the wanted record a network applies; a read answers it.
#[test]
fn an_identity_is_accepted_and_read_back_on_a_session_with_no_os_midi_layer() {
    let s = session();
    let wanted = policy_of(2, "My App");
    assert_eq!(s.set(s.policy::<MidiPolicy>().to(wanted.clone())), Ok(()));
    assert_eq!(s.get(s.policy::<MidiPolicy>()), Ok(wanted));
}

/// A store is refused on a session with no OS MIDI layer and the policy in force
/// is kept, identity included.
#[test]
fn a_store_is_refused_on_a_session_with_no_os_midi_layer() {
    let s = session();
    let held = policy_of(2, "My App");
    s.set(s.policy::<MidiPolicy>().to(held.clone())).unwrap();
    let store = MidiPolicy {
        properties: Some(Arc::new(ResourceStore::new())),
        ..held.clone()
    };
    assert_eq!(
        s.set(s.policy::<MidiPolicy>().to(store)).unwrap_err().kind,
        refused()
    );
    assert_eq!(s.get(s.policy::<MidiPolicy>()), Ok(held));
}

/// An offer is refused on a session with no OS MIDI layer, as a store is, and the
/// policy in force is kept; the empty offer is always accepted.
#[test]
fn an_offer_is_refused_on_a_session_with_no_os_midi_layer() {
    let s = session();
    let entry = ProfileOfferEntry::new(ProfileChannels::of(1));
    let offer = MidiPolicy {
        profiles: ProfileOffer::try_from(vec![(
            CiDeviceId::Channel(MidiChannel::of(0)),
            ProfileId::ARTICULATION,
            entry,
        )])
        .unwrap(),
        ..MidiPolicy::default()
    };
    assert_eq!(
        s.set(s.policy::<MidiPolicy>().to(offer)).unwrap_err().kind,
        refused()
    );
    assert!(s.get(s.policy::<MidiPolicy>()).unwrap().profiles.is_empty());
    assert_eq!(
        s.set(s.policy::<MidiPolicy>().to(MidiPolicy::default())),
        Ok(())
    );
}
