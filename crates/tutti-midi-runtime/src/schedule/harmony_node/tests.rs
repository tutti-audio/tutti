use super::*;
use std::sync::Arc;
use tutti_graph_node::Harmony;

/// **Lanes a block still held when a publish replaced them are freed by the
/// collector's next tick**, with no further publish.
#[test]
fn a_tick_frees_lanes_a_block_held_across_their_replacement() {
    let c_major = Harmony::chord(60, 60, 0b1001_0001);
    let mut node = HarmonyNode::from(HarmonyConfig::default().changes(
        HarmonyChanges::new([TimedHarmony::new(Beat::new(0.0), c_major)]).expect("one change"),
    ));
    let controls = HarmonyControls {
        cell: node.cell.clone(),
        serial: Arc::default(),
    };
    let gone = Arc::downgrade(&node.cell.current());
    let mut collector = tutti_rt::Collector::new();
    tutti_rt::Adopt::adopt(&controls, &mut collector);
    {
        // A block in progress across the replacement.
        let _held = node.lanes.lend();
        controls.set(HarmonyChanges::default());
    }
    assert!(gone.upgrade().is_some(), "retired, pinned until a scan");
    assert_eq!(collector.tick().total(), 0);
    assert!(gone.upgrade().is_none(), "freed by the reclaim");
}
