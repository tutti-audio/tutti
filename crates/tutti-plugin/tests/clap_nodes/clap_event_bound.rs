//! **A CLAP node declares the event-input bound its list holds**, in process:
//! the node's own MIDI intake (256 notes), which is what the activation's
//! input list is built for, and a block-dependent number of parameter events a
//! parameter (`PARAM_EVENTS_PER_ID`) above it, at every block the graph is
//! prepared for.

#![cfg(feature = "clap")]

use crate::clap_probe::SAMPLE_RATE;
use tutti_fixtures::{machine_lock, main_thread};

use tutti_buffers::MaxBlock;
use tutti_clap_host::ClapLoaded;
use tutti_graph_node::{Node, Prepare};
use tutti_units::{SampleRate, Samples};

/// The node's declared bound after a `prepare` at a graph block of `frames`.
fn declared_at(node: &mut impl Node, frames: usize) -> Option<u32> {
    node.prepare(&Prepare::new(
        SampleRate::of(SAMPLE_RATE),
        MaxBlock::of(Samples::new(frames)),
    ));
    node.shape().event_input_capacity.map(|n| n.get())
}

#[test]
fn the_declared_bound_is_what_the_list_holds_and_the_intake_takes() {
    let _lock = machine_lock();
    let (client, _handle) = tutti_plugin_host::load_client::<ClapLoaded, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::clap_probe()),
        SampleRate::of(SAMPLE_RATE),
    )
    .expect("the reference plugin loads in process");
    let mut node = client
        .bind(tutti_timeline::TempoReader::constant(tutti_units::Bpm::of(120.0)).expect("a tempo"));
    // The activation's list holds 256 events (the intake's size) for the
    // notes, whatever the block; each parameter adds the protocol's rate for
    // the block the graph is prepared for.
    let params = tutti_clap_test_plugin::params_state::probe_params().len();
    assert!(params > 0, "the reference plugin declares parameters");
    let mut sizes = Vec::new();
    for frames in [64, 2048, 8192] {
        let declared = declared_at(&mut node, frames).expect("a declared bound");
        let rate =
            tutti_graph_node::PARAM_EVENTS_PER_ID.in_block(MaxBlock::of(Samples::new(frames)));
        let want = 256 + u32::try_from(params * rate).expect("a bound in u32");
        assert_eq!(
            declared, want,
            "{frames} frames: the notes' 256 and a block-dependent number of parameter events a parameter (PARAM_EVENTS_PER_ID)"
        );
        sizes.push(declared);
    }
    assert!(
        sizes.windows(2).all(|w| w[0] < w[1]),
        "the declared bound grows with the block: {sizes:?}"
    );
}
