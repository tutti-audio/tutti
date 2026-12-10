//! What a block does while a plugin thread holds a list, and with input at frames it does not have.
//!
//! The host never waits on the plugin: `begin` and `clear` try the borrow, and so
//! does the staging of the parameter lists and their queues. A
//! list it could not stage still holds the last block's events, so the block
//! must not be processed (the plugin would replay them).

#![cfg(feature = "conformance")]

use crate::active;
use tutti_buffers::{InputOutput, Planes, PlanesMut};
use tutti_fixtures::midi;
use tutti_graph_node::Offset;
use tutti_ump::MidiChannel;
use tutti_units::{Losses, ParamId, Samples};

use active::{Active, ActiveExt};
use tutti_fixtures::main_thread;
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{
    Control, NoteExpressionType, NoteExpressionValue, ParameterChanges, TransportChange,
};
use tutti_shared_plugin::transcript::{Kind, Transcript, find_blob};
use tutti_vst3_host::{InputEvents, TransportInfo};

/// The shared plugin, active at 16 frames per block.
fn shared_plugin() -> Active {
    let library = tutti_fixtures::cdylib("tutti_shared_plugin", "tutti-shared-plugin");
    Active::<f32>::load(&library, 48_000.0, 16).expect("the plugin loads")
}

/// **A block skipped for a busy input list fails, silent, and is counted.** The
/// shared plugin's default mode renders `input + tag`, so a processed block is
/// never zero and a skipped one is.
#[test]
fn a_block_is_skipped_while_the_plugin_holds_the_input_list() {
    let mut plugin = shared_plugin();
    let input = [[1.0f32; 16]; 2];
    let transport = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    let render = |plugin: &mut Active| {
        let mut out = [[9.0f32; 16]; 2];
        let [l, r] = &mut out;
        let outs: &mut [&mut [f32]] = &mut [&mut l[..], &mut r[..]];
        let ins: &[&[f32]] = &[&input[0][..], &input[1][..]];
        let mut buffer = InputOutput::new(
            tutti_plugin_types::Samples::new(ins[0].len()),
            Planes::new(ins).expect("equal channels"),
            PlanesMut::new(outs).expect("equal channels"),
        )
        .expect("equal lengths");
        let result = plugin.try_process(&mut buffer, &InputEvents::default(), None, &transport);
        (out, result.is_ok())
    };

    let (free, ran) = render(&mut plugin);
    assert!(ran);
    assert!(
        free[0].iter().all(|&s| s > 1.0),
        "processed: input plus tag"
    );
    assert_eq!(plugin.processor().lists_busy(), 0);

    let list = plugin.processor().input_event_list();
    let (held, ran) = {
        let _hold = list.hold_as_plugin();
        render(&mut plugin)
    };
    assert!(!ran, "the block fails");
    assert!(
        held.iter().flatten().all(|&s| s == 0.0),
        "a skipped block is silence"
    );
    assert_eq!(plugin.processor().lists_busy(), 1);

    let (after, ran) = render(&mut plugin);
    assert!(ran);
    assert!(
        after[0].iter().all(|&s| s > 1.0),
        "the next block is processed"
    );
    assert_eq!(plugin.processor().lists_busy(), 1, "and counts nothing");
}

/// **A block skipped for a parameter queue a plugin thread still holds
/// fails, silent and counted, never a panic**: the plugin's worker is still
/// inside the queue (`getPoint`) when the host stages the next block.
#[test]
fn a_block_is_skipped_while_the_plugin_holds_a_parameter_queue() {
    let mut plugin = shared_plugin();
    let input = [[1.0f32; 16]; 2];
    let transport = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    let mut automation = tutti_plugin_types::ParameterChanges::reserved(1, 4);
    automation.add_change(ParamId::new(0u32), at_frame(0), unit_value(0.5));
    let render = |plugin: &mut Active| {
        let mut out = [[9.0f32; 16]; 2];
        let [l, r] = &mut out;
        let outs: &mut [&mut [f32]] = &mut [&mut l[..], &mut r[..]];
        let ins: &[&[f32]] = &[&input[0][..], &input[1][..]];
        let mut buffer = InputOutput::new(
            tutti_plugin_types::Samples::new(ins[0].len()),
            Planes::new(ins).expect("equal channels"),
            PlanesMut::new(outs).expect("equal channels"),
        )
        .expect("equal lengths");
        let result = plugin.try_process(
            &mut buffer,
            &InputEvents::default(),
            Some(&automation),
            &transport,
        );
        (out, result.is_ok())
    };

    let (free, ran) = render(&mut plugin);
    assert!(ran);
    assert!(free[0].iter().all(|&s| s > 1.0), "processed");
    assert_eq!(plugin.processor().lists_busy(), 0);

    let list = plugin.processor().input_param_list();
    let (held, ran) = {
        let _hold = list.hold_queue_as_plugin(0);
        render(&mut plugin)
    };
    assert!(!ran, "the block fails");
    assert!(
        held.iter().flatten().all(|&s| s == 0.0),
        "a skipped block is silence"
    );
    assert_eq!(plugin.processor().lists_busy(), 1);

    let (after, ran) = render(&mut plugin);
    assert!(ran);
    assert!(after[0].iter().all(|&s| s > 1.0), "the next is processed");
    assert_eq!(plugin.processor().lists_busy(), 1, "and counts nothing");
}

/// **A block fails whole when a later piece meets a list a plugin thread holds**:
/// the first piece's frames are silenced with the rest and nothing is emitted.
/// The block is cut at frame 8 and its one parameter point falls in the second
/// piece, whose queue the plugin holds; the first piece stages and renders.
#[test]
fn a_busy_queue_in_a_later_piece_fails_the_whole_block() {
    use tutti_vst3_ffi::Vst3Error;

    let mut plugin = shared_plugin();
    let head = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    let cut = [TransportChange {
        offset: 8,
        transport: head.tempo(tutti_units::Bpm::of(140.0)),
    }];
    let mut automation = tutti_plugin_types::ParameterChanges::reserved(1, 4);
    automation.add_change(ParamId::new(0u32), at_frame(12), unit_value(0.5));
    let list = plugin.processor().input_param_list();
    let _hold = list.hold_queue_as_plugin(0);
    let mut out = [[9.0f32; 16]; 2];
    let [l, r] = &mut out;
    let outs: &mut [&mut [f32]] = &mut [&mut l[..], &mut r[..]];
    let mut buffer = InputOutput::new(
        tutti_plugin_types::Samples::new(16),
        Planes::default(),
        PlanesMut::new(outs).expect("equal channels"),
    )
    .expect("equal lengths");
    let failed = plugin
        .processor()
        .process(
            &mut buffer,
            &InputEvents::default(),
            Some(&automation),
            &head,
            &cut,
        )
        .map(|_| ())
        .expect_err("the second piece's queue is held");
    assert_eq!(failed.error, Vst3Error::ListBusy);
    assert!(
        out.iter().flatten().all(|&s| s == 0.0),
        "the whole block is silent"
    );
    assert_eq!(plugin.processor().lists_busy(), 1);
}

/// **A plugin that refuses `setProcessing(1)` fails the block that needs it.**
/// Processing resumes lazily after a stop; the refusal is the block's error, so
/// the plugin never renders while the host believes it is not processing.
/// Spec: vst3.IAudioProcessor.setProcessing
#[test]
fn a_refused_set_processing_fails_the_block() {
    let library = tutti_fixtures::cdylib("tutti_shared_plugin", "tutti-shared-plugin");
    let mut plugin = Active::<f32>::load_class(
        &library,
        "Tutti Shared Test Plugin (processing refused)",
        48_000.0,
        16,
    )
    .expect("the plugin loads and activates");
    plugin.stop();
    let input = [[1.0f32; 16]; 2];
    let mut out = [[9.0f32; 16]; 2];
    let [l, r] = &mut out;
    let outs: &mut [&mut [f32]] = &mut [&mut l[..], &mut r[..]];
    let ins: &[&[f32]] = &[&input[0][..], &input[1][..]];
    let mut buffer = InputOutput::new(
        tutti_plugin_types::Samples::new(ins[0].len()),
        Planes::new(ins).expect("equal channels"),
        PlanesMut::new(outs).expect("equal channels"),
    )
    .expect("equal lengths");
    let result = plugin.try_process(
        &mut buffer,
        &InputEvents::default(),
        None,
        &TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K),
    );
    assert!(result.is_err(), "the refusal fails the block");
    assert!(
        out.iter().flatten().all(|&s| s == 0.0),
        "and the block is silent"
    );
}

// A block with input at frames it does not have.

/// Frames of the shared plugin's block, and where the transport changes in it.
const BLOCK: usize = 16;
const CUT: usize = 8;

/// Renders one block of `BLOCK` frames cut in two at `CUT`.
fn render_cut_block(plugin: &mut Active, events: &InputEvents<'_>, params: &ParameterChanges) {
    let head = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    let cut = [TransportChange {
        offset: CUT as u32,
        transport: head.tempo(tutti_units::Bpm::of(140.0)),
    }];
    render_block(plugin, events, Some(params), &head, &cut);
}

/// Renders one block of `BLOCK` frames of silence input, cut at `cuts`.
fn render_block(
    plugin: &mut Active,
    events: &InputEvents<'_>,
    params: Option<&ParameterChanges>,
    head: &TransportInfo,
    cuts: &[TransportChange],
) {
    let mut out = [[9.0f32; BLOCK]; 2];
    let [l, r] = &mut out;
    let outs: &mut [&mut [f32]] = &mut [&mut l[..], &mut r[..]];
    let mut buffer = InputOutput::new(
        tutti_plugin_types::Samples::new(BLOCK),
        Planes::default(),
        PlanesMut::new(outs).expect("equal channels"),
    )
    .expect("equal lengths");
    plugin
        .processor()
        .process(&mut buffer, events, params, head, cuts)
        .expect("the block renders");
}

/// **A parameter point past the block is counted once and the plugin never
/// hears it** (notes.deliver#4): the block has points at frames 3 and 12 and
/// two past its end, and is cut at frame 8. The plugin hears the first two, the
/// second at frame 4 of its piece; the other two are counted refused, once each
/// by the block and not again by either piece.
/// Spec: tutti.notes.deliver#4
#[test]
fn a_parameter_point_past_the_block_is_counted_once_and_never_told() {
    let mut plugin = shared_plugin();
    let id = ParamId::new(0u32);
    let mut params = ParameterChanges::reserved(1, 8);
    for frame in [3, 12, 16, 40] {
        params.add_change(id, at_frame(frame), unit_value(0.5));
    }
    render_cut_block(&mut plugin, &InputEvents::default(), &params);

    assert_eq!(plugin.param_points_dropped(), Losses::refused(2));
    let state = plugin
        .loaded_mut()
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("the plugin saves");
    let transcript = Transcript::parse(&find_blob(&state)).complete();
    let told: Vec<u32> = transcript.of(Kind::Param).map(|e| e.offset).collect();
    assert_eq!(told, [3, 12 - CUT as u32]);
}

/// **A note expression at a negative frame, and one past the block, are counted
/// once each and never handed to a piece** (notes.deliver#4): the host counts
/// them with the events it cannot route, and the one inside the block is not
/// counted.
/// Spec: tutti.notes.deliver#4
#[test]
fn a_note_expression_outside_the_block_is_counted_once_each() {
    let mut plugin = shared_plugin();
    let expression = |sample_offset| NoteExpressionValue {
        sample_offset,
        note_id: -1,
        expression_type: NoteExpressionType::Volume,
        value: 0.25,
    };
    let expressions = [expression(-1), expression(5), expression(BLOCK as i32)];
    let events = InputEvents {
        note_expressions: &expressions,
        ..Default::default()
    };
    render_cut_block(&mut plugin, &events, &ParameterChanges::default());
    assert_eq!(plugin.processor().groups_dropped(), 2);
}

/// **A point the plugin emits past its queue's room is evicted, and none is
/// outside the block** (notes.deliver#4): the shared plugin reports each note on
/// of channel 15 as a point of one parameter at the note's frame, so `ROOM + 4`
/// notes give the queue four points more than its room, each giving way to the
/// parameter's latest. Every stamp is a frame of the block, so no point is late.
/// Spec: tutti.notes.deliver#4
#[test]
fn an_emitted_point_past_the_queue_room_is_evicted_and_none_is_outside_the_block() {
    let mut plugin = shared_plugin();
    assert_eq!(plugin.output_param_points_dropped(), Losses::NONE);
    let room = tutti_vst3_ffi::MIN_POINT_ROOM;
    let notes: Vec<_> = (0..room + 4)
        .map(|k| {
            let key = u8::try_from(k).expect("a key");
            let frame = k.min(BLOCK - 1);
            (
                Offset::of(Samples::new(frame), Samples::new(BLOCK)),
                midi::note_on(MidiChannel::of(15), key, 0x8000),
            )
        })
        .collect();
    let events = InputEvents {
        midi: &notes,
        ..Default::default()
    };
    let transport = TransportInfo::new(tutti_plugin_types::SampleRate::SR_48K);
    render_block(&mut plugin, &events, None, &transport, &[]);

    assert_eq!(plugin.output_param_points_dropped(), Losses::evicted(4));
    assert_eq!(plugin.output_param_points_outside_block(), Losses::NONE);
}
