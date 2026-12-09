//! A plugin's cumulative [`Plugin::losses`](crate::Plugin::losses): each kind
//! of loss it sums, each exactly, and what a swap of the plugin or a rebuild of
//! its node does to the count. The counters are driven as the plugin's node and
//! handle drive them: the delivery's queue, the bridge's MIDI cell and the
//! control's dropped edits.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{ForkByClone, NodeKey, Offset};
use tutti_nodes::testing::Const;
use tutti_plugin_host::{ParamDelivery, PluginControls, PluginHandle};
use tutti_plugin_types::PluginTail;
use tutti_plugin_types::fake::FakePlugin;
use tutti_units::Losses;
use tutti_units::ParamId;
use tutti_units::{SampleRate, Samples};

use super::{host, host_served_over, load_fake, replace_served};
use crate::Session;

/// A fake plugin loaded in process for `s`, and the knobs of its control.
fn handle(s: &Session) -> (PluginHandle, FakePlugin) {
    let (fake, loaded) = FakePlugin::new();
    (load_fake(s, &loaded), fake)
}

fn plugin() -> tutti_plugin_types::PluginRef {
    tutti_plugin_types::PluginRef::file("fake.clap")
}

/// What a test drives of one node: its controls' counters.
struct Counters {
    controls: PluginControls,
    /// The bridge thread's count of the MIDI events it did not send.
    bridge_midi: tutti_rt::Tally<u64>,
    delivery: ParamDelivery,
    /// The points a parameter's queue holds in the chunk the delivery is prepared for.
    queue_room: usize,
}

impl Counters {
    fn new() -> Self {
        let (controls, _) =
            PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
        let delivery_counters = controls.delivery_counters();
        let bridge_midi = tutti_rt::tally();
        delivery_counters.attach_bridge_midi(bridge_midi.clone());
        let mut delivery = ParamDelivery::new([ParamId::new(0)], delivery_counters);
        let queue_room = delivery.prepare(64);
        delivery.begin();
        Self {
            controls,
            bridge_midi,
            delivery,
            queue_room,
        }
    }

    /// `n` MIDI events that never reached the plugin.
    fn lose_midi(&self, n: u64) {
        self.bridge_midi.writer().add(n);
    }

    /// One grid point lost to a full queue, one point that replaced the last
    /// of it, and one for a parameter with no slot.
    fn lose_one_point_of_each_kind(&mut self) {
        let value = |k: usize| if k.is_multiple_of(2) { 0.25 } else { 0.75 };
        let slots = self.delivery.room();
        let at = |frame: usize| Offset::of(Samples::new(frame), Samples::new(4096));
        // A queue of corners is full at its room.
        let queue = self.queue_room;
        for k in 0..queue {
            assert!(self.delivery.point(ParamId::new(0), at(k), value(k)));
        }
        // A grid point at full is dropped.
        assert!(
            self.delivery
                .grid_point(ParamId::new(0), at(1000), value(queue))
        );
        // A corner at full, in a queue of corners, replaces the last point.
        assert!(self.delivery.point(ParamId::new(0), at(2000), value(queue)));
        // Every spare slot learns an address; the next one has none.
        for address in 1..slots as u32 {
            assert!(
                self.delivery
                    .point(ParamId::new(address), Offset::ZERO, 0.5)
            );
        }
        assert!(!self.delivery.point(ParamId::new(9999), Offset::ZERO, 0.5));
    }
}

/// An offline session with the fake plugin, hosted in process, at a node, given a
/// node's counters.
fn hosted() -> (Session, NodeKey, Counters, FakePlugin) {
    hosted_as(false)
}

/// [`hosted`], over the counters' controls as a served plugin's when `served`.
fn hosted_as(served: bool) -> (Session, NodeKey, Counters, FakePlugin) {
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let (handle, fake) = handle(&s);
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let counters = Counters::new();
    if served {
        host_served_over(&mut s, node, handle, plugin(), counters.controls.clone());
    } else {
        host(&mut s, node, handle, plugin());
    }
    s.commit();
    let node = node.erase();
    if !served {
        s.graph
            .plugins
            .get_mut(&node)
            .expect("hosted")
            .take_over(Some((*counters.controls).clone()));
    }
    (s, node, counters, fake)
}

fn losses(s: &Session, node: NodeKey) -> Losses {
    s.plugin_view(node).expect("hosted").losses()
}

/// **Each kind of loss lands in `losses()`, exactly.** A plugin that lost no
/// event reads none; then 5 MIDI events (`lost`), 3 parameter edits the host
/// did not hear (`lost`), a grid point a full queue dropped (`lost`), a point
/// that replaced the last of a full queue (`evicted`) and a point for a
/// parameter with no slot (`refused`) read as lost 9, evicted 1, refused 1.
#[test]
fn each_kind_of_loss_lands_in_the_plugins_losses() {
    let (s, node, mut counters, fake) = hosted();
    assert_eq!(losses(&s, node), Losses::NONE, "nothing lost yet");

    counters.lose_midi(5);
    assert_eq!(losses(&s, node), Losses::lost(5), "MIDI past the plugin");
    fake.drop_reported_edits(3);
    assert_eq!(
        losses(&s, node),
        Losses::lost(5 + 3),
        "edits the host did not hear"
    );
    counters.lose_one_point_of_each_kind();
    assert_eq!(
        losses(&s, node),
        Losses::lost(5 + 3 + 1) + Losses::evicted(1) + Losses::refused(1)
    );
}

/// **Every count a served plugin's bridge and server report lands in
/// `losses()`, and the blocks the server sanitized in `block_losses()`.** The
/// bridge's refused commands (2), settings it did not apply (3) and editor
/// transfers it refused (4), and the server's refused commands (6) and failed
/// flushes (7) read as `refused` 22; the editor requests the bridge dropped (5)
/// as `lost`; the server's 8 non-finite blocks add to the node's own.
#[test]
fn the_bridges_and_servers_counts_land_in_the_plugins_losses() {
    use tutti_plugin_types::ServerLosses;
    use tutti_units::{Blocks, Calls};
    let (s, node, counters, _fake) = hosted_as(true);
    let chunks = counters.controls.chunk_counters();
    let cell = |n: u64| {
        let cell = tutti_rt::tally::<u64>();
        cell.writer().add(n);
        cell
    };
    chunks.attach_commands_refused(cell(2));
    chunks.attach_unapplied_settings(cell(3));
    chunks.attach_mirror_transfers_refused(cell(4));
    chunks.attach_editor_requests_dropped(cell(5));
    chunks.note_server_losses(ServerLosses {
        commands_refused: 6,
        flushes_failed: Calls::new(7),
        nonfinite_blocks: Blocks::new(8),
        ..ServerLosses::default()
    });
    assert_eq!(
        losses(&s, node),
        Losses::refused(2 + 3 + 4 + 6 + 7) + Losses::lost(5)
    );
    assert_eq!(block_losses(&s, node).nonfinite, Blocks::new(8));
}

/// **The chords a plugin node had no room for are the plugin's refused events,
/// counted by the node itself.** A real node over the fake plugin, sharing the
/// hosted node's controls, is given `HARMONY_CAPACITY` + 3 chords in one block:
/// the 3 past the cap read as `refused` in `losses()`, and nothing else is lost.
#[test]
fn chords_the_node_had_no_room_for_land_in_the_plugins_losses() {
    use tutti_graph_node::{Event, Harmony, Node as _, Offset};
    use tutti_node_contract::Direct;
    use tutti_plugin_types::{HARMONY_CAPACITY, HostGates};

    let (s, node, counters, _fake) = hosted();
    let client = client_sharing(
        &counters.controls,
        HostGates {
            sequencer_context: true,
            ..HostGates::default()
        },
    );
    let mut unit = Direct::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    let over = 3;
    let chords: Vec<Event> = (0..HARMONY_CAPACITY + over)
        .map(|i| {
            Event::harmony(
                Offset::of(Samples::new(i), Samples::new(64)),
                Harmony::chord(0, 0, 0b1001),
            )
        })
        .collect();
    assert_eq!(losses(&s, node), Losses::NONE);
    unit.events(unit_in, &chords);
    unit.block();
    assert_eq!(losses(&s, node), Losses::refused(over as u64));
}

/// A client over a new fake plugin that also sends `gates`, sharing
/// `controls` with the node the session hosts.
pub(super) fn client_sharing(
    controls: &PluginControls,
    gates: tutti_plugin_types::HostGates,
) -> tutti_plugin_host::InProcessClient<tutti_plugin_types::fake::FakeLoaded, f32> {
    client_over_fake(controls, gates).0
}

/// [`client_sharing`], with the fake plugin's knobs.
fn client_over_fake(
    controls: &PluginControls,
    gates: tutti_plugin_types::HostGates,
) -> (
    tutti_plugin_host::InProcessClient<tutti_plugin_types::fake::FakeLoaded, f32>,
    FakePlugin,
) {
    use tutti_plugin_types::fake::FakeLoaded;
    use tutti_plugin_types::{Control, Driven, Loaded, MaxBlock, Prepare};

    let (plugin, loaded) = FakePlugin::new();
    let main = tutti_fixtures::main_thread();
    let mut wiring = loaded.wiring(main);
    wiring.gates = gates;
    let descriptor = loaded.info().clone();
    let prepare = Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::new(Samples::new(64)).expect("a block"),
    );
    let Ok(activation) = loaded.activate(main, prepare) else {
        panic!("the fake activates");
    };
    let client = tutti_plugin_host::client_over::<FakeLoaded, f32>(
        activation,
        prepare,
        descriptor,
        &wiring,
        [],
        0,
        Some(controls.clone()),
    )
    .expect("the fake is narrow");
    (client, plugin)
}

/// `blocks` blocks a node over the fake plugin rendered silent because the
/// plugin restarted, counted in `controls`: the node took its Processor, the
/// plugin announced a latency (a restart of the same activation), the main
/// thread's tick recalled the Processor, and no tick has lent it again.
fn leave_restarting(controls: &PluginControls, blocks: usize) {
    use tutti_node_contract::Direct;
    use tutti_plugin_types::Request;

    let (client, fake) = client_over_fake(controls, tutti_plugin_types::HostGates::default());
    let rebinder = client.rebinder(tutti_fixtures::tempo());
    let mut unit = Direct::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    unit.block();
    fake.set_latency(Samples::new(128));
    Request::LatencyChanged.raise(fake.request_flags());
    rebinder.tick(tutti_fixtures::main_thread());
    for _ in 0..blocks {
        unit.block();
    }
}

/// `blocks` blocks a node over the fake plugin rendered silent because the main
/// thread recalled its Processor for a new activation, counted in `controls`:
/// the node took its Processor, a node built for the plugin asked for a larger
/// block ceiling (an activation the plugin runs at another setting, not the
/// same one again), the main thread's tick recalled the Processor for it, and no
/// tick has lent one again. A new rate would silence the node as
/// not yet prepared, and count nothing, until the activation ends.
fn leave_rate_changed(controls: &PluginControls, blocks: usize) {
    use tutti_buffers::MaxBlock;
    use tutti_graph_node::{Node as _, Prepare};
    use tutti_node_contract::Direct;

    let (client, _fake) = client_over_fake(controls, tutti_plugin_types::HostGates::default());
    let rebinder = client.rebinder(tutti_fixtures::tempo());
    let mut unit = Direct::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
    unit.block();
    let (mut successor, _pending) = rebinder.prepare().expect("a successor");
    // The node's prepare records what it was asked for (off the main thread it
    // can do no more), and the main thread's tick recalls the Processor for it.
    successor.prepare(&Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(128)),
    ));
    rebinder.tick(tutti_fixtures::main_thread());
    for _ in 0..blocks {
        unit.block();
    }
}

/// `blocks` blocks a node over the fake plugin did not render, counted in
/// `controls`: a node built for new ports and not yet given the Processor.
fn leave_unlent(controls: &PluginControls, blocks: usize) {
    use tutti_node_contract::Direct;

    let client = client_sharing(controls, tutti_plugin_types::HostGates::default());
    let rebinder = client.rebinder(tutti_fixtures::tempo());
    let (successor, _pending) = rebinder.prepare().expect("a successor");
    let mut unit = Direct::new(successor, SampleRate::SR_48K, 64);
    for _ in 0..blocks {
        unit.block();
    }
}

fn block_losses(s: &Session, node: NodeKey) -> tutti_plugin_host::BlockLosses {
    s.plugin_view(node)
        .expect("hosted")
        .diagnostics()
        .block_losses()
}

/// **A plugin's own restart counts the blocks it silences as `restart_silent`
/// and never as `unlent`, in a served node's counters as in a node's own.** The
/// plugin requests a restart, the main thread recalls the Processor with the
/// restart's reason, and 5 blocks render before the lend. A node built for a
/// rebind that has not yet been given the Processor counts `unlent` instead
/// (the Processor was never recalled).
///
/// Spec: tutti.life.restart#2, tutti.life.counter#1, tutti.fund.rt#4, tutti.fund.counter#5, tutti.ports.change#3, tutti.timing.latency#1
#[test]
fn a_plugins_own_restart_counts_restart_silent_blocks_and_never_unlent_ones() {
    use tutti_units::Blocks;
    let (s, node, counters, _fake) = hosted_as(true);
    leave_restarting(&counters.controls, 5);
    let counted = block_losses(&s, node);
    assert_eq!(counted.restart_silent, Blocks::new(5));
    assert_eq!(counted.unlent, Blocks::ZERO, "a restart is no unlent block");

    leave_unlent(&counters.controls, 2);
    let counted = block_losses(&s, node);
    assert_eq!(counted.unlent, Blocks::new(2), "a rebind's first blocks");
    assert_eq!(
        counted.restart_silent,
        Blocks::new(5),
        "still the restart's"
    );
}

/// **A recall for a new activation counts the blocks it silences as `unlent` and
/// never as `restart_silent`, in a served node's counters as in a node's own**:
/// a change of rate, block ceiling or format is a new activation, not the same
/// one activated again. 3
/// blocks render before the lend, beside the 5 a restart silenced, which stay
/// the restart's.
///
/// Spec: tutti.life.restart#1, tutti.life.counter#1, tutti.fund.rt#4, tutti.fund.counter#5
#[test]
fn a_rate_change_recall_counts_unlent_blocks_and_never_restart_silent_ones() {
    use tutti_units::Blocks;
    let (s, node, counters, _fake) = hosted_as(true);
    leave_rate_changed(&counters.controls, 3);
    let counted = block_losses(&s, node);
    assert_eq!(counted.unlent, Blocks::new(3));
    assert_eq!(
        counted.restart_silent,
        Blocks::ZERO,
        "a rate change is no restart"
    );

    leave_restarting(&counters.controls, 5);
    let counted = block_losses(&s, node);
    assert_eq!(counted.restart_silent, Blocks::new(5));
    assert_eq!(counted.unlent, Blocks::new(3), "still the rate change's");
}

/// **The blocks a node did not render are counted over the life of the plugin
/// at the node**, as `losses()` are: a rebuilt node starts its own count at
/// zero and a swapped-in plugin brings its own, and what the ones before
/// counted stays in `Diagnostics::block_losses`.
#[test]
fn block_losses_keep_what_a_rebuilt_node_and_a_swapped_plugin_did_not_render() {
    let (mut s, node, counters, _fake) = hosted();
    assert_eq!(block_losses(&s, node).unlent, tutti_units::Blocks::ZERO);
    leave_unlent(&counters.controls, 3);
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::ZERO,
        "a node's first blocks are no restart's"
    );
    leave_restarting(&counters.controls, 4);
    assert_eq!(
        block_losses(&s, node).unlent,
        tutti_units::Blocks::new(3),
        "the node's own"
    );
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::new(4),
        "the node's own restart's"
    );

    let rebuilt = Counters::new();
    s.graph
        .plugins
        .get_mut(&node)
        .unwrap()
        .take_over(Some((*rebuilt.controls).clone()));
    assert_eq!(
        block_losses(&s, node).unlent,
        tutti_units::Blocks::new(3),
        "the rebuild lost nothing"
    );
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::new(4),
        "the rebuild kept the restart's"
    );
    leave_unlent(&rebuilt.controls, 2);
    leave_restarting(&rebuilt.controls, 2);
    assert_eq!(block_losses(&s, node).unlent, tutti_units::Blocks::new(5));
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::new(6)
    );

    let (incoming, _incoming_fake) = handle(&s);
    let swapped = Counters::new();
    let outgoing = replace_served(
        s.graph.plugins.get_mut(&node).unwrap(),
        incoming,
        swapped.controls.clone(),
        plugin(),
    );
    drop(outgoing);
    assert_eq!(
        block_losses(&s, node).unlent,
        tutti_units::Blocks::new(5),
        "the swap lost nothing"
    );
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::new(6),
        "the swap kept the restart's"
    );
    leave_unlent(&swapped.controls, 1);
    leave_restarting(&swapped.controls, 1);
    assert_eq!(
        block_losses(&s, node).unlent,
        tutti_units::Blocks::new(6),
        "the incoming plugin's add to the outgoing's"
    );
    assert_eq!(
        block_losses(&s, node).restart_silent,
        tutti_units::Blocks::new(7),
        "the incoming plugin's restarts add to the outgoing's"
    );
}

/// **The count only grows across a rebuild of the node and a swap of the
/// plugin at the same key.** A node rebuilt for new ports starts its counters
/// at zero, and a swap brings a handle that has dropped no edits: what the
/// outgoing ones counted stays, and what the incoming ones count adds to it.
#[test]
fn losses_keep_what_a_rebuilt_node_and_a_swapped_plugin_lost() {
    let (mut s, node, counters, fake) = hosted();
    counters.lose_midi(5);
    fake.drop_reported_edits(3);
    let before = Losses::lost(5 + 3);
    assert_eq!(losses(&s, node), before);

    // The node is rebuilt: its controls are new, and count from zero.
    let rebuilt = Counters::new();
    s.graph
        .plugins
        .get_mut(&node)
        .unwrap()
        .take_over(Some((*rebuilt.controls).clone()));
    assert_eq!(losses(&s, node), before, "the rebuild lost nothing");
    rebuilt.lose_midi(2);
    assert_eq!(losses(&s, node), before + Losses::lost(2));

    // The plugin is swapped: a new handle and new controls.
    let (incoming, incoming_fake) = handle(&s);
    let swapped = Counters::new();
    let outgoing = replace_served(
        s.graph.plugins.get_mut(&node).unwrap(),
        incoming,
        swapped.controls.clone(),
        plugin(),
    );
    drop(outgoing);
    assert_eq!(
        losses(&s, node),
        before + Losses::lost(2),
        "the swap lost nothing, and the outgoing plugin's count stays"
    );
    incoming_fake.drop_reported_edits(4);
    swapped.lose_midi(1);
    assert_eq!(
        losses(&s, node),
        before + Losses::lost(2 + 4 + 1),
        "the incoming plugin's losses add"
    );
}

/// A count a plugin makes is read per plugin, and a swap keeps the outgoing
/// plugin's count: two hosted plugins count apart, and the count a replaced
/// plugin made stays in the record.
fn assert_counted_per_plugin(
    read: impl Fn(&crate::Diagnostics<'_>) -> tutti_units::Calls,
    count: impl Fn(&FakePlugin, u64),
) {
    let (mut s, node, _counters, fake) = hosted();
    let (_other, _, _, other_fake) = hosted();
    let read =
        |s: &Session, node: NodeKey| read(&s.plugin_view(node).expect("hosted").diagnostics());
    assert_eq!(read(&s, node), tutti_units::Calls::ZERO);
    count(&fake, 2);
    count(&other_fake, 7);
    assert_eq!(
        read(&s, node),
        tutti_units::Calls::new(2),
        "another plugin's count is not this one's"
    );

    let (incoming, incoming_fake) = handle(&s);
    let swapped = Counters::new();
    let outgoing = replace_served(
        s.graph.plugins.get_mut(&node).unwrap(),
        incoming,
        swapped.controls.clone(),
        plugin(),
    );
    drop(outgoing);
    assert_eq!(
        read(&s, node),
        tutti_units::Calls::new(2),
        "the outgoing plugin's count stays"
    );
    count(&incoming_fake, 3);
    assert_eq!(
        read(&s, node),
        tutti_units::Calls::new(5),
        "the incoming plugin's adds"
    );
}

/// **A plugin's off-context callbacks are counted per plugin.**
#[test]
fn off_context_calls_are_counted_per_plugin() {
    assert_counted_per_plugin(
        |d| d.off_context_calls(),
        |fake, n| fake.count_off_context_calls(n),
    );
}

/// **A plugin's panicked host callbacks are counted per plugin.**
#[test]
fn panicked_callbacks_are_counted_per_plugin() {
    assert_counted_per_plugin(
        |d| d.panicked_callbacks(),
        |fake, n| fake.panic_callbacks(n),
    );
}
