//! The cases of the audio block: what a render gives back and what the plugin
//! was given of it, in every hosting. A chunked Processor's blocks are cut and
//! its latency taken off by [`Render`].

use super::{
    active_in, active_with, changes, note, notes_of_three_groups, ramp, silence,
    undeclared_and_level_points,
};
use crate::active::main_thread;
use crate::spec::{self, Mode, Param};
use crate::{BLOCK, Format, Hosting, Kind, ParamTiming, Render, RendersHere, prepare, transcript};
use tutti_buffers::{FloatWidth, InputOutput};
use tutti_plugin_types::{Loaded, PluginIo, ProcessContext, ProcessOutput, Processor, Samples};
use tutti_units::Normalized;

/// Each input channel lands in its own output slot: `out = in + tag`.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.plugin.process, vst3.IAudioProcessor.process, vst2.field.processReplacing, au.select.AudioUnitRender
pub fn routing_tag_oracle<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    let ins = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
    let out = a.render(&ins, BLOCK, &ProcessContext::new());
    for c in 0..2 {
        for i in 0..BLOCK {
            assert_eq!(out[c][i], ins[c][i] + spec::tag(c), "ch{c} frame {i}");
        }
    }
}

/// The calls the plugin is given for `renders`, the frames of each render since
/// the activation or reset: the renders themselves for a Processor that renders
/// what it is handed; for a chunked one, each render's frames and the latency's
/// pad, carried to the next chunk edge, in whole chunks.
fn given_for<L: Loaded>(a: &crate::Active<L>, renders: &[u32]) -> Vec<u32> {
    let processor = a.processor_shared();
    let Some(chunk) = processor.chunk() else {
        return renders.to_vec();
    };
    let chunk = chunk.get();
    renders
        .iter()
        .flat_map(|&sent| {
            let total = (sent as usize + processor.latency().get()).next_multiple_of(chunk);
            vec![u32::try_from(chunk).expect("a chunk fits a u32"); total / chunk]
        })
        .collect()
}

/// A rate and block change reaches the plugin and rendering goes on.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn reconfigure_keeps_rendering<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    a.silent(BLOCK);
    a.reconfigure(prepare(44_100.0, 128, FloatWidth::F32))
        .expect("the reference plugin takes 44.1k");
    let out = a.render(&silence(128), 128, &ProcessContext::new());
    assert!(out[0].iter().all(|&v| v == spec::tag(0)));
    assert!(out[1].iter().all(|&v| v == spec::tag(1)));
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    assert_eq!((t.rate, t.max_block), (44_100.0, 128), "what it was told");
    assert_eq!(t.prepares, 2);
    let given = given_for(&a, &[128]);
    assert_eq!(t.blocks, given, "the blocks the plugin was given");
    assert_eq!(
        (t.calls, t.frames),
        (
            given.len() as u64,
            given.iter().map(|&n| u64::from(n)).sum()
        ),
        "counted from the activation"
    );
    if a.processor_shared().chunk().is_none() {
        assert_eq!((t.calls, t.frames), (1, 128));
    }
    assert_eq!((t.level, t.aux), (0.5, 0.25), "the defaults");
}

/// The reported latency is the delay the plugin applies, across blocks.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn latency_applied<F: Format, H: Hosting<F>>() {
    let mut a = active_with::<F, H>(Mode::Delay, 128, FloatWidth::F32);
    let frames = 100;
    let mut impulse = vec![0.0f32; 4 * frames];
    impulse[0] = 1.0;
    let (out, _) = a.render_blocks(
        &[impulse.clone(), impulse],
        &[frames; 4],
        &ProcessContext::new(),
    );
    let heard = &out[0];
    for (i, &v) in heard.iter().enumerate() {
        let want = spec::tag(0) + if i == spec::LATENCY.get() { 1.0 } else { 0.0 };
        assert_eq!(v, want, "frame {i}");
    }
}

/// A reset makes the plugin forget its signal history: an impulse in the delay line before the
/// reset never comes out after it. The oracle is the spec's own delay,
/// [`spec::LATENCY`]; the silence after the reset is longer than it, so a
/// remembered impulse would be heard. The impulse fills one whole chunk, so the
/// plugin has received it before the reset.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.plugin.reset, vst3.IAudioProcessor.setProcessing, vst2.eff.StopProcess, au.select.AudioUnitReset
pub fn reset_clears_the_delay_line<F: Format, H: Hosting<F>>() {
    let mut a = active_with::<F, H>(Mode::Delay, 128, FloatWidth::F32);
    let frames = 128;
    let mut impulse = vec![0.0f32; frames];
    impulse[0] = 1.0;
    // Still in the delay line: it would come out at frame 137.
    a.feed_blocks(
        &[impulse.clone(), impulse],
        &[frames],
        &ProcessContext::new(),
    );
    a.reset();
    let (out, _) = a.render_blocks(&silence(4 * frames), &[frames; 4], &ProcessContext::new());
    let heard = &out[0];
    assert!(heard.len() > spec::LATENCY.get(), "longer than the delay");
    for (i, &v) in heard.iter().enumerate() {
        assert_eq!(
            v,
            spec::tag(0),
            "the impulse came out after the reset, at frame {i}"
        );
    }
}

/// Automation for the read-only parameter is not applied: a block whose
/// automation names the meter and the level moves the level and sends the
/// plugin no event for the meter, whichever route carries the points. (A format
/// that delivers a point directly leaves no event for either, so the transcript
/// half is vacuous there, as in [`read_only_parameter_write_is_refused`](super::read_only_parameter_write_is_refused); VST2
/// is not applicable for the same spec reason.)
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn automation_to_a_read_only_parameter_is_not_applied<F: Format, H: Hosting<F>>() {
    if !F::SURFACE.reports_access {
        return;
    }
    let mut a = active_in::<F, H>(Mode::Level);
    let points = changes(&[
        (Param::Meter, 0, spec::WRITE),
        (Param::Level, 0, spec::WRITE),
    ]);
    let (out, counted) = a.render_out(
        &silence(BLOCK),
        BLOCK,
        &ProcessContext::new().params(&points),
    );
    assert!(
        out[0].iter().all(|&v| v == spec::WRITE as f32),
        "the writable parameter took its point"
    );
    assert_eq!(
        counted.params_refused(),
        1,
        "the queue of the read-only parameter is the one write refused"
    );
    tutti_plugin_types::EditPasses::flush_edits(a.controller_mut(), main_thread());
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    assert!(
        t.of(Kind::Param).all(|e| e.id != Param::Meter.id().get()),
        "automation reached the read-only parameter: {:?}",
        t.events
    );
}

/// Automation for an id the plugin does not declare is not applied: a block
/// whose automation names it and the level moves the level and sends the plugin
/// no event for the undeclared id, whichever route carries the points. (AU and
/// VST2 deliver a point directly and leave no event for either id, so the
/// transcript half is vacuous there. AU's refusal is pinned by its own unit test,
/// `automation_for_an_undeclared_parameter_is_counted_not_written` in
/// `tutti-au-host`'s processor; VST2's is `Vst2Processor::write_automation`, which
/// turns an id outside `numParams` into a refusal before `setParameter` and
/// counts it.)
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn automation_to_an_undeclared_parameter_is_not_applied<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Level);
    let points = undeclared_and_level_points();
    let (out, counted) = a.render_out(
        &silence(BLOCK),
        BLOCK,
        &ProcessContext::new().params(&points),
    );
    assert!(
        out[0].iter().all(|&v| v == spec::WRITE as f32),
        "the declared parameter took its point"
    );
    assert_eq!(
        counted.params_refused(),
        1,
        "the queue of the undeclared id is the one write refused"
    );
    tutti_plugin_types::EditPasses::flush_edits(a.controller_mut(), main_thread());
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    assert!(
        t.of(Kind::Param).all(|e| e.id != spec::UNLISTED.get()),
        "automation reached an undeclared parameter: {:?}",
        t.events
    );
}

/// A write to an active plugin is applied at the head of its next block.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn active_write_applied<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Level);
    assert!(
        a.silent(BLOCK)[0].iter().all(|&v| v == 0.5),
        "default level"
    );
    H::write_parameter(a.controller_mut(), Param::Level, Normalized::of(0.75));
    let out = a.silent(BLOCK);
    assert!(out[0].iter().all(|&v| v == 0.75), "got {:?}", &out[0][..4]);
}

/// A parameter point lands at its sample offset, or at the block head where
/// the format cannot place it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.param_value, vst3.IParamValueQueue.getPoint, vst3.IParamValueQueue.getPointCount, au.select.AudioUnitScheduleParameters, au.param.event.Immediate
pub fn automation_point_offset<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Level);
    let points = changes(&[(Param::Level, 32, 0.75)]);
    let ctx = ProcessContext::new().params(&points);
    let out = a.render(&silence(BLOCK), BLOCK, &ctx);
    for (i, &v) in out[0].iter().enumerate() {
        let moved = i >= 32 || F::PARAM_TIMING == ParamTiming::BlockHead;
        assert_eq!(v, if moved { 0.75 } else { 0.5 }, "frame {i}");
    }
}

/// A note starts and stops at its sample offset.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.note_on, clap.event.note_off, vst3.IEventList.getEvent, vst2.eff.ProcessEvents, vst2.event.kVstMidiType, au.midi.MusicDeviceMIDIEventList
pub fn note_at_offset<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Notes);
    let events = [note(10, true), note(40, false)];
    let out = a.render(&silence(BLOCK), BLOCK, &ProcessContext::new().midi(&events));
    for (i, (&c0, &c1)) in out[0].iter().zip(&out[1]).enumerate() {
        let held = (10..40).contains(&i);
        assert_eq!(c0, if held { 60.0 } else { 0.0 }, "ch0 frame {i}");
        assert_eq!(c1, if held { 1060.0 } else { 0.0 }, "ch1 frame {i}");
    }
}

/// What the host sent arrives as sent: events by offset, blocks by size.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn arrival_is_ordered_and_sized<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Notes);
    let events = [note(5, true), note(20, false), note(30, true)];
    let points = changes(&[(Param::Aux, 3, 0.5), (Param::Aux, 25, 0.75)]);
    let ctx = ProcessContext::new().midi(&events).params(&points);
    a.render(&silence(BLOCK), BLOCK, &ctx);
    for frames in [1, 7, 33] {
        a.silent(frames);
    }
    // The control side's tick: a host that tells its listeners of the block's
    // parameters writes the unit here, and the transcript would show it.
    tutti_plugin_types::EditPasses::flush_edits(a.controller_mut(), main_thread());
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    let given = given_for(&a, &[64, 1, 7, 33]);
    assert_eq!(t.blocks, given, "block sizes the plugin was given");
    for kind in [Kind::Param, Kind::NoteOn, Kind::NoteOff] {
        let offsets: Vec<u32> = t.of(kind).map(|e| e.offset).collect();
        assert!(
            offsets.is_sorted(),
            "{kind:?} arrived out of order: {offsets:?}"
        );
        assert!(
            offsets.iter().all(|&o| (o as usize) < BLOCK),
            "{kind:?} outside the block"
        );
    }
    assert_eq!(
        (t.calls, t.frames),
        (
            given.len() as u64,
            given.iter().map(|&n| u64::from(n)).sum()
        ),
        "blocks and frames the plugin was given"
    );
    if a.processor_shared().chunk().is_none() {
        assert_eq!((t.calls, t.frames), (4, 105));
    }
    assert_eq!(
        (t.level, t.aux),
        (0.5, 0.75),
        "parameters as the events left them"
    );
    let points: Vec<(u32, f64)> = t.of(Kind::Param).map(|e| (e.offset, e.value)).collect();
    match F::PARAM_TIMING {
        ParamTiming::SampleAccurate => assert_eq!(points, [(3, 0.5), (25, 0.75)]),
        // One value per parameter at the head: the latest. This is stricter than
        // VST2 requires (two in-order `setParameter` calls would be legal), and it
        // cannot tell a host that keeps the last point on purpose from one that
        // loses the first by accident. Kept, so a change in either direction is seen.
        ParamTiming::BlockHead => assert_eq!(points, [(0, 0.75)]),
        ParamTiming::Ramped => {
            assert!(points.is_empty(), "the segment arrives as a ramp");
            let ramps: Vec<_> = t
                .of(Kind::Ramp)
                .map(|e| (e.offset, e.ramp.map(|r| (r.duration, r.end))))
                .collect();
            assert_eq!(ramps, [(3, Some((22, 0.75)))]);
        }
    }
    assert_eq!(t.of(Kind::NoteOn).count(), 2);
    assert_eq!(t.of(Kind::NoteOff).count(), 1);
}

/// 64-bit audio carries the same arithmetic, at 64 bits: 0.1 is not exact in 32.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn f64_carries_same_audio<F: Format, H: Hosting<F>>() {
    let mut a = active_with::<F, H>(Mode::Tag, BLOCK, FloatWidth::F64);
    let ins = [vec![0.1f64; BLOCK], vec![0.2f64; BLOCK]];
    let out = a.render(&ins, BLOCK, &ProcessContext::new());
    assert!(
        out[0].iter().all(|&v| v == 0.1 + 1.0),
        "ch0 {:?}",
        &out[0][..2]
    );
    assert!(
        out[1].iter().all(|&v| v == 0.2 + 2.0),
        "ch1 {:?}",
        &out[1][..2]
    );
}

/// A plugin whose log overflowed fails the oracle instead of passing on the
/// part it kept.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn overflowing_log_fails_the_oracle<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    for _ in 0..=spec::LOG_BLOCKS {
        a.silent(BLOCK);
    }
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        transcript::<F, _>(&mut H::shell(a.controller_mut()))
    }));
    let why = read.expect_err("a transcript past the log's room is refused");
    let text = why
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| why.downcast_ref::<&str>().copied());
    assert!(
        text.is_some_and(|t| t.contains("log overflowed")),
        "{text:?}"
    );
}

/// Rendering a block allocates nothing (run under `AllocDisabler`).
///
/// A failure aborts the process, so under plain `cargo test` it takes the whole
/// test binary with it, and a [`Gap`](crate::Gap) cannot express it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn process_does_not_allocate<F: Format, H: RendersHere<F>>() {
    let mut a = active_in::<F, H>(Mode::Notes);
    let events = [note(5, true), note(20, false)];
    let points = changes(&[(Param::Aux, 3, 0.5)]);
    let ctx = ProcessContext::new().midi(&events).params(&points);
    let ins = silence(BLOCK);
    let refs = [ins[0].as_slice(), ins[1].as_slice()];
    let (mut left, mut right) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut outs = [left.as_mut_slice(), right.as_mut_slice()];
    let mut out = ProcessOutput::default();
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(Samples::new(BLOCK), &refs, &mut outs)
            .expect("equal channels"),
        ctx: &ctx,
        out: &mut out,
    };
    // The first block may size the host's buffers.
    a.processor().process(&mut io).expect("renders");
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..50 {
            a.processor().process(&mut io).expect("renders");
        }
    });
}

/// A block carrying the notes of Groups 1 and 2 beside Group 0's has the two
/// refused: the shared plugin has one note port, Group 0's, so the host counts
/// the other two as refused input in the block's own `ProcessOutput`, whichever
/// side of a wire the host is.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn the_notes_of_other_groups_are_refused_inputs<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Notes);
    let notes = notes_of_three_groups();
    let (_, counted) = a.render_out(&silence(BLOCK), BLOCK, &ProcessContext::new().midi(&notes));
    assert_eq!(counted.input_refused(), 2, "the notes of Groups 1 and 2");
}
