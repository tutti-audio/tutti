//! What the node lends a Processor of the render's helpers.

use std::sync::Arc;

use tutti_buffers::Float;
use tutti_graph_node::{CallerOnly, Helpers};
use tutti_plugin_types::{
    MIDI_STACK_BOUND, MidiEventVec, PluginIo, PluginResult, ProcessOutput, Processor, Recall,
    TransportInfo,
};
use tutti_rt::handoff_with_reason;
use tutti_units::SampleRate;

use super::client::{Inputs, Rendered, poll_processor, render_with};
use crate::ParamDelivery;
use crate::node_losses::LossCounts;

/// A Processor that records the participants of the helpers each block was
/// lent.
struct Lent(Vec<Option<usize>>);

impl Processor for Lent {
    fn event_input(&self) -> std::num::NonZeroU32 {
        MIDI_STACK_BOUND
    }

    fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
        self.0.push(io.ctx.helpers.map(Helpers::participants));
        Ok(())
    }

    fn stop(&mut self) {}

    fn reset(&mut self) {}
}

/// **The helpers a block carries reach the Processor's context, and none
/// is none**: a block lent the render's helpers hands the plugin them, and
/// one inside a spread block (`Io::helpers()` is `None`) hands it none, so
/// the plugin's request is refused.
///
/// Spec: tutti.services.pool#1, tutti.services.pool#2
#[test]
fn a_blocks_helpers_reach_the_processors_context() {
    let (mut hand, mut rt) = handoff_with_reason::<Lent, Recall>();
    assert!(hand.lend(Lent(Vec::new())).is_ok());
    let params = ParamDelivery::closed([], Arc::default());
    let losses = LossCounts::default();
    let mut out = ProcessOutput::default();
    for helpers in [Some(&CallerOnly as &dyn Helpers), None] {
        let mut midi = MidiEventVec::new();
        let mut channel = [0.0f32; 8];
        let (processor, away) = poll_processor(&mut rt);
        let rendered = render_with(
            processor,
            away,
            &losses,
            &params,
            &mut midi,
            &mut out,
            Inputs {
                transport: &TransportInfo::new(SampleRate::SR_48K),
                changes: &[],
                expressive: None,
                helpers,
            },
            &[],
            &mut [&mut channel[..]],
            8,
        );
        assert_eq!(rendered, Rendered::Ran);
    }
    assert_eq!(rt.held().expect("in hand").0, [Some(1), None]);
}
