//! What a block does while a plugin thread holds the input event list.
//!
//! The host never waits on the plugin: `begin` and `clear` try the borrow, and so
//! does the staging of the parameter lists and their queues. A
//! list it could not stage still holds the last block's events, so the block
//! must not be processed (the plugin would replay them).

#![cfg(feature = "conformance")]

use crate::active;
use tutti_buffers::{InputOutput, Planes, PlanesMut};
use tutti_units::ParamId;

use active::{Active, ActiveExt};
use tutti_plugin_types::fake::{at_frame, unit_value};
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
/// fails, silent and counted, never a panic.** A plugin whose worker is still
/// reading a queue (`getPoint`) when the host stages the next block used to
/// panic the audio thread in the host's `borrow_mut`.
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
    use tutti_plugin_types::TransportChange;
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
/// Processing resumes lazily after a stop, and the refusal used to be dropped
/// (`let _ =`), so the plugin rendered while the host believed it was
/// processing.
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
