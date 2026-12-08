//! What a node's link does to the plugin's standing it keeps: it reads hosted
//! once made, ends when its record retires or a swap replaces it, and carries
//! the death and the give-up the session saw at the node. Each test keeps the
//! `Arc<Standing>` the link was made over and reads it there.

use std::sync::atomic::Ordering;

use tutti_buffers::ChannelLayout;
use tutti_plugin_host::PluginHandle;
use tutti_plugin_types::fake::FakePlugin;
use tutti_plugin_types::{PluginFailure, PluginRef};
use tutti_units::SampleRate;

use super::{linked_standing, load_fake, record_of};
use crate::PluginCause;
use crate::plugin::opened::Standing;
use crate::{GiveUp, Session};

fn handle() -> PluginHandle {
    let (_fake, loaded) = FakePlugin::new();
    let s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    load_fake(&s, &loaded)
}

fn hosted(standing: &Standing) -> bool {
    standing.hosted.load(Ordering::Acquire)
}

fn retired(standing: &Standing) -> bool {
    standing.retired.load(Ordering::Acquire)
}

/// **A link hands the plugin to its node**: the standing reads hosted and the
/// owner's handle is let go, so no clone of it keeps a server alive.
#[test]
fn a_link_reads_the_plugin_hosted_and_lets_the_handle_go() {
    let (link, standing) = linked_standing(&handle());
    assert!(hosted(&standing), "the node hosts the plugin");
    assert!(!retired(&standing), "and nothing retired it");
    assert!(
        standing.handle.lock().is_none(),
        "the owner's handle is let go"
    );
    drop(link);
}

/// **A retired record ends its standing before the retired value drops.**
#[test]
fn a_retired_record_ends_its_standing_at_the_retire() {
    let handle = handle();
    let (link, standing) = linked_standing(&handle);
    let (mut record, _controls) = record_of(handle, PluginRef::file("fake.clap"));
    record.relink(link);
    let retired_record = record.retire();
    assert!(retired(&standing), "retired at the retire");
    assert!(!hosted(&standing), "no node hosts it");
    drop(retired_record);
}

/// **A swap's link ends the outgoing plugin's standing and hosts the incoming
/// one's.**
#[test]
fn a_relink_ends_the_outgoing_standing_and_hosts_the_incoming() {
    let (outgoing_handle, incoming_handle) = (handle(), handle());
    let (mut record, _controls) = record_of(outgoing_handle.clone(), PluginRef::file("fake.clap"));
    let (outgoing, out_standing) = linked_standing(&outgoing_handle);
    record.relink(outgoing);
    let (incoming, in_standing) = linked_standing(&incoming_handle);
    record.relink(incoming);
    assert!(
        retired(&out_standing) && !hosted(&out_standing),
        "outgoing ended"
    );
    assert!(
        hosted(&in_standing) && !retired(&in_standing),
        "incoming hosted"
    );
}

/// **What the session saw at the node is the standing's cause**, and a plugin
/// that died with recovery off reads lost.
#[test]
fn a_link_carries_the_give_up_and_the_death_to_the_standing() {
    let (link, standing) = linked_standing(&handle());
    assert!(!standing.lost(), "alive until the session sees otherwise");
    link.died(PluginFailure::StreamClosed);
    assert!(standing.lost(), "dead with recovery off is lost");
    assert!(matches!(
        standing.cause(),
        PluginCause::Died(PluginFailure::StreamClosed)
    ));
    link.gave_up(GiveUp {
        failures: 3,
        window: std::time::Duration::from_secs(60),
        last: PluginFailure::StreamClosed.into(),
    });
    assert!(matches!(standing.cause(), PluginCause::GaveUp(ref got) if got.failures == 3));
}

/// **Ending a standing twice is ending it once**, and one that no node ever hosted
/// ends too (a swap the graph refused): retired, not hosted, no handle.
#[test]
fn ending_a_standing_is_idempotent_and_ends_an_unhosted_one() {
    let standing = Standing::new(false, handle());
    assert!(!hosted(&standing) && !retired(&standing));
    standing.end();
    standing.end();
    assert!(retired(&standing) && !hosted(&standing));
    assert!(standing.handle.lock().is_none());
}
