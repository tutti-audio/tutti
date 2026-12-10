//! The cases a transport change inside a block is told by, and their oracle:
//! the figures of [`spec::Scene`] against what the plugin recorded.

use super::{active_in, changes, note, silence, transport};
use crate::spec::{self, Mode, Param};
use crate::{Active, BLOCK, Format, Hosting, Kind, ParamTiming, Render, transcript};
use tutti_graph_node::UmpAt;
use tutti_plugin_types::{
    ParameterChanges, ProcessContext, Processor, TransportChange, TransportInfo,
};

/// What the plugin was told of one transport: its call, offset, rolling and
/// cycle state, tempo and beat.
type Heard = (u32, u32, bool, bool, f64, f64);

/// `scene`'s transport at its head and at its change.
fn scene_transports(scene: &spec::Scene) -> (TransportInfo, [TransportChange; 1]) {
    let shaped = |(tempo, beat): (f64, f64)| {
        let info = transport(true, tempo, beat);
        match scene.cycle {
            Some((start, end)) => info.loop_region(tutti_plugin_types::LoopRegion::new(
                tutti_music::LoopRange::new(
                    tutti_units::Beat::new(start),
                    tutti_units::Beat::new(end),
                )
                .expect("a cycle"),
            )),
            None => info,
        }
    };
    let change = TransportChange {
        offset: spec::CHANGE_AT as u32,
        transport: shaped(scene.change),
    };
    (shaped(scene.head), [change])
}

/// Renders a block over `scene` (and `ctx`'s other inputs) and asserts what the
/// format's own means ([`spec::ChangeDelivery`]) told the plugin: the head's
/// transport, then the change's, the second in a call of its own or at its
/// frame inside the one call.
/// Returns the plugin's transcript.
fn render_scene<F: Format, H: Hosting<F>>(
    a: &mut Active<H::L>,
    scene: &spec::Scene,
    midi: &[UmpAt],
    params: &ParameterChanges,
) -> (Vec<Vec<f32>>, crate::Transcript) {
    let (head, changes) = scene_transports(scene);
    let ctx = ProcessContext::new()
        .transport(&head)
        .transport_changes(&changes)
        .midi(midi)
        .params(params);
    let out = a.render(&silence(BLOCK), BLOCK, &ctx);
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    // The block's head and its change come first; what follows is the calls that
    // flush the Processor's latency, which carry no transport and so read as
    // stopped.
    let (block, flush) = t.transports.split_at(t.transports.len().min(2));
    assert!(
        flush.iter().all(|x| !x.playing),
        "the flush's calls carry no transport: {flush:?}"
    );
    let told: Vec<Heard> = block
        .iter()
        .map(|x| (x.call, x.offset, x.playing, x.cycle, x.tempo, x.beat))
        .collect();
    assert!(
        told.len() > 1,
        "no transport at frame {}: {told:?}",
        spec::CHANGE_AT
    );
    let cycle = scene.cycle.is_some();
    let (head_at, change_at) = match F::SURFACE.change_delivery {
        spec::ChangeDelivery::Event => ((0, 0), (0, spec::CHANGE_AT as u32)),
        spec::ChangeDelivery::PerPiece => ((0, 0), (1, 0)),
    };
    assert_eq!(
        told,
        [
            (
                head_at.0,
                head_at.1,
                true,
                cycle,
                scene.head.0,
                scene.head.1
            ),
            (
                change_at.0,
                change_at.1,
                true,
                cycle,
                scene.change.0,
                scene.change.1
            ),
        ],
        "the block's transport, then the change's"
    );
    if F::SURFACE.change_delivery == spec::ChangeDelivery::PerPiece {
        // The pieces tile the block: every frame the plugin was given is the
        // block's or the flush's, which the latency and the chunk fix.
        let processor = a.processor_shared();
        let sent = BLOCK + processor.latency().get();
        let flushed = processor
            .chunk()
            .map_or(sent, |chunk| sent.next_multiple_of(chunk.get()));
        assert_eq!(t.frames, flushed as u64, "the pieces tile the block");
    }
    (out, t)
}

/// A transport change inside a block is told at its frame, after the block's
/// own, by the format's own means ([`spec::ChangeDelivery`]): CLAP has an event
/// for it (`CLAP_EVENT_TRANSPORT`) inside the block's one call; a format that
/// reads one transport per call is told one per piece of the block, cut at the
/// change, so the pieces' frames sum to the block's.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.transport, tutti.transport.deliver#1, tutti.transport.deliver#4, tutti.transport.hosting#1
pub fn transport_change_is_told_at_its_frame<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    render_scene::<F, H>(
        &mut a,
        &spec::TEMPO_CHANGE,
        &[],
        &ParameterChanges::default(),
    );
}

/// A seek inside a block is told at its frame as the new beat, not the
/// block's beat run on to it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.transport, tutti.transport.deliver#1, tutti.transport.deliver#4, tutti.transport.hosting#1
pub fn a_seek_inside_a_block_is_told_at_its_frame<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    render_scene::<F, H>(&mut a, &spec::SEEK, &[], &ParameterChanges::default());
}

/// A loop wrap inside a block is told at its frame as the loop's start, still
/// cycling.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.transport, tutti.transport.deliver#1, tutti.transport.deliver#4, tutti.transport.hosting#1
pub fn a_loop_wrap_inside_a_block_is_told_at_its_frame<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    render_scene::<F, H>(&mut a, &spec::LOOP_WRAP, &[], &ParameterChanges::default());
}

/// A note and a parameter point after a transport change fall in the piece the
/// change starts, at their offsets from the piece's start; a format that is
/// told the change as an event keeps the block's offsets. The note sounds from
/// its frame to its off's whichever way the block is cut.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.note_on, tutti.transport.deliver#4
pub fn events_after_a_transport_change_keep_their_frames<F: Format, H: Hosting<F>>() {
    const ON: usize = 40;
    const OFF: usize = 50;
    const POINT: i32 = 36;
    let mut a = active_in::<F, H>(Mode::Notes);
    let events = [note(ON, true), note(OFF, false)];
    let points = changes(&[(Param::Aux, POINT, 0.75)]);
    let (out, t) = render_scene::<F, H>(&mut a, &spec::TEMPO_CHANGE, &events, &points);
    for (i, (&c0, &c1)) in out[0].iter().zip(&out[1]).enumerate() {
        let held = (ON..OFF).contains(&i);
        assert_eq!(c0, if held { 60.0 } else { 0.0 }, "ch0 frame {i}");
        assert_eq!(c1, if held { 1060.0 } else { 0.0 }, "ch1 frame {i}");
    }
    // The piece the change starts begins at `CHANGE_AT`; an event after it is
    // that many frames earlier in the piece.
    let rebase = match F::SURFACE.change_delivery {
        spec::ChangeDelivery::Event => 0,
        spec::ChangeDelivery::PerPiece => spec::CHANGE_AT as u32,
    };
    let notes: Vec<u32> = t.of(Kind::NoteOn).map(|e| e.offset).collect();
    assert_eq!(notes, [ON as u32 - rebase], "the note on's offset");
    let sent: Vec<(u32, f64)> = t.of(Kind::Param).map(|e| (e.offset, e.value)).collect();
    match F::PARAM_TIMING {
        // A lone point is a point at its offset, a ramp's lone point included.
        ParamTiming::SampleAccurate | ParamTiming::Ramped => {
            assert_eq!(sent, [(POINT as u32 - rebase, 0.75)]);
        }
        // One value per parameter, at the block's head.
        ParamTiming::BlockHead => assert_eq!(sent, [(0, 0.75)]),
    }
}
