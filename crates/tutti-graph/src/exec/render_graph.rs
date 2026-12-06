//! Rendering the graph under a clock, one block at a time.

use tutti_buffers::{Float, Planes, PlanesMut};
use tutti_graph_node::{MAX_PORTS, RenderClock};
use tutti_units::Samples;

use crate::exec::Executor;

/// Renders one block through `exec` under `clock`, then advances the clock by
/// it: [`graph_piece`](RenderClock::graph_piece),
/// `Executor::apply_pending` and `Executor::render_applied` (lending the
/// clock's [`meter`](RenderClock::meter) and [`tempo`](RenderClock::tempo)), then [`advance`](RenderClock::advance),
/// again for each piece — the one order that keeps every reader of the clock
/// on the frame the graph renders (emit-then-advance, as [`RenderClock`] says). The block is
/// the frames of `outputs`, so it needs at least one output plane (a view
/// has none to give otherwise); a block of zero frames renders nothing and
/// leaves the clock where it was. `inputs` holds at least as many per channel, or
/// is [`Planes::default`] for a graph that reads none. A clock whose block
/// has more changes than the executor takes splits it into pieces, each
/// narrowed from the views as the executor's slice tables, held in fixed
/// arrays (the executor ignores slices past the plan's channels), so nothing
/// allocates; one that does not hands the executor the whole block, and a
/// node reads a transport change inside it from its `Env`.
///
/// # Panics
///
/// As `Executor::process_with_changes`: if a piece is past the executor's
/// prepared maximum block.
pub fn render_graph<F: Float>(
    clock: &dyn RenderClock,
    exec: &mut Executor<F>,
    inputs: Planes<'_, F>,
    mut outputs: PlanesMut<'_, '_, F>,
) {
    let frames = outputs.frames().get();
    let mut done = 0;
    while done < frames {
        let (transport, changes, n) = clock.graph_piece(frames - done);
        let piece = Samples::new(done)..Samples::new(done + n);
        // A graph with no inputs hands none.
        let ins = if inputs.channels() == 0 {
            Planes::default()
        } else {
            inputs.slice(piece.clone())
        };
        let mut outs = outputs.slice_mut(piece);
        let mut table_in: [&[F]; MAX_PORTS] = [&[]; MAX_PORTS];
        for (to, from) in table_in.iter_mut().zip(ins.iter()) {
            *to = from.samples();
        }
        let (ni, no) = (
            ins.channels().min(MAX_PORTS),
            outs.channels().min(MAX_PORTS),
        );
        let mut from = outs.iter_mut();
        let mut table_out: [&mut [F]; MAX_PORTS] = std::array::from_fn(|_| {
            from.next()
                .map_or(Default::default(), |o| o.into_samples_mut())
        });
        exec.apply_pending();
        exec.render_applied(
            n,
            &transport,
            &changes,
            &table_in[..ni],
            &mut table_out[..no],
            clock.meter(),
            clock.tempo(),
        );
        clock.advance(Samples::new(n));
        done += n;
    }
}
