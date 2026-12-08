//! What VST3 asks of a host that the other formats do not: controllers as
//! parameters (`IMidiMapping`, which the plugin node's controller map applies, not
//! the format host: a controller never reaches this host as MIDI), no event for the rest of MIDI 1.0, a non-null
//! parameter list, `outputParameterChanges` to the controller, the editor's
//! edits and the parameter flush. Each case runs against both VST3 plugins, the
//! Rust one (a combined component and controller) and the C++ one (separate
//! halves), through the host's typed activation.
//!
//! The plugins' side of each is the spec in `tutti-shared-plugin`'s `core`
//! module, "VST3 controllers and flushes".

use tutti_buffers::FloatWidth;
use tutti_fixtures::main_thread;
use tutti_fixtures::midi;
use tutti_graph_node::{Offset, UmpAt};

use tutti_plugin_contract::spec::{Mode, PROGRAM_ID, Param};
use tutti_plugin_contract::{
    Active, BLOCK, Format, Kind, RATE, Render, ThroughController, Vst3, Vst3Cpp, prepare, select,
    set_mode, transcript,
};
use tutti_plugin_types::{
    Control, EditPasses, ParameterChanges, PresetId, ProcessContext, Processor, Samples,
    TransportChange, TransportInfo, Wraps, Writes,
};
use tutti_ump::{CCNumber, ControlValue, MidiChannel, NoteVelocity, U7};
use tutti_units::Normalized;
use tutti_vst3_host::Vst3Loaded;

fn active<F: Format<L = Vst3Loaded>>() -> Active<Vst3Loaded> {
    let mut loaded = F::load();
    set_mode::<F, _>(&mut loaded, Mode::Tag);
    Active::activate(loaded, prepare(RATE, BLOCK, FloatWidth::F32))
        .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
}

fn at(frame: usize, ump: tutti_ump::Ump) -> UmpAt {
    (Offset::of(Samples::new(frame), Samples::new(BLOCK)), ump)
}

fn silent_block(a: &mut Active<Vst3Loaded>, midi: &[UmpAt]) {
    let ins = [vec![0.0f32; BLOCK], vec![0.0; BLOCK]];
    a.render(&ins, BLOCK, &ProcessContext::new().midi(midi));
}

fn cc(channel: u8, controller: u8, value: u8) -> tutti_ump::Ump {
    midi::cc(
        MidiChannel::of(channel),
        CCNumber::new(controller).unwrap(),
        ControlValue::from(U7::of(value)).get(),
    )
}

/// Everything else of MIDI 1.0 has no VST3 event: `DataEvent` has one type,
/// `kMidiSysEx` (ivstevents.h), and a plugin reads it as SysEx. A controller no
/// mapping takes (another number, another channel), a pitch bend, a program
/// change and channel pressure are not sent as one.
fn unmapped_channel_messages_are_not_sent_as_sysex_data<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let events = [
        at(1, cc(0, 7, 90)),
        at(2, cc(1, 74, 90)),
        at(3, midi::pitch_bend(MidiChannel::of(0), 0x9000_0000)),
        at(4, midi::program_change(MidiChannel::of(0), 5, None)),
        at(5, midi::channel_pressure(MidiChannel::of(0), 0x4000_0000)),
    ];
    silent_block(&mut a, &events);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    let heard: Vec<_> = t.events.iter().collect();
    assert!(heard.is_empty(), "the plugin heard {heard:?}");
}

/// `inputParameterChanges` is not annotated optional in `ProcessData`
/// (ivstaudioprocessor.h): a block with no parameter changes passes an empty
/// list, never null.
fn the_input_parameter_list_is_never_null<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    silent_block(&mut a, &[]);
    silent_block(&mut a, &[]);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    assert_eq!(t.calls, 2);
    assert_eq!(t.of(Kind::NullParams).count(), 0, "a block got a null list");
}

/// What the processor writes into `outputParameterChanges` reaches the edit
/// controller as `setParamNormalized` (the portal's "Processor and Controller":
/// the host transmits them). The plugin reports `aux = key / 127` for a note on
/// channel 15; its own `aux` does not move, so the controller reads it only if
/// the host delivered the point.
fn output_parameter_changes_reach_the_controller<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let key = 100;
    let note = midi::note_on(
        MidiChannel::of(15),
        key,
        NoteVelocity::from(U7::of(90)).get(),
    );
    silent_block(&mut a, &[at(5, note)]);
    let main = main_thread();
    let before = a
        .controller()
        .plugin()
        .parameter(main, Param::Aux.id())
        .map(Normalized::get);
    a.controller_mut().flush_edits(main);
    let after = a
        .controller()
        .plugin()
        .parameter(main, Param::Aux.id())
        .map(Normalized::get);
    assert_eq!(before, Some(0.25), "nothing is delivered before the tick");
    let want = f64::from(key) / 127.0;
    assert!(
        after.is_some_and(|v| (v - want).abs() < 1e-9),
        "the controller reads {after:?}, the plugin reported {want}"
    );
}

/// The edit a plugin's editor performs through the host's component handler
/// reaches the processor: `take_reported_edits` reports it, and the next block
/// carries it as a parameter point (a separate controller has no other way to
/// tell its component). The plugin performs one (`aux` to 0.75) on each state
/// load once told to.
fn an_editors_edit_reaches_the_processor<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    select::<F, _>(&mut ThroughController(a.controller_mut()), 0, 1);
    let main = main_thread();
    let mut edits = Vec::new();
    a.controller_mut().take_reported_edits(main, &mut edits);
    let changes: Vec<_> = edits
        .iter()
        .filter_map(|e| e.value().map(|v| (e.id(), v)))
        .collect();
    assert_eq!(
        changes,
        [(Param::Aux.id(), Normalized::clamped(0.75))],
        "reported to the host"
    );
    silent_block(&mut a, &[]);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    let aux: Vec<_> = t
        .of(Kind::Param)
        .filter(|e| e.id == Param::Aux.id().get())
        .collect();
    assert!(
        aux.last().is_some_and(|e| e.value == 0.75),
        "the processor heard {aux:?}"
    );
}

/// A parameter written while the plugin is active but not processing reaches
/// the processor with a `process` call of no samples and no buses (the portal's
/// FAQ, "Processing"): applied at once, with no block counted. A Processor that
/// is processing does not flush: the next block carries the write.
fn a_parameter_written_while_not_processing_is_flushed<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let main = main_thread();
    a.controller_mut()
        .set_parameter(main, Param::Aux.id(), Normalized::clamped(0.9))
        .expect("a declared, writable parameter");
    assert!(
        !a.processor().flush_parameters().unwrap(),
        "it is processing"
    );
    a.processor().stop();
    assert!(a.processor().flush_parameters().unwrap(), "it is stopped");
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    assert_eq!(t.of(Kind::Flush).count(), 1);
    assert_eq!(
        (t.calls, t.aux),
        (0, 0.9),
        "no block, and the value applied"
    );
    let points: Vec<_> = t.of(Kind::Param).map(|e| (e.id, e.value)).collect();
    assert_eq!(points, [(Param::Aux.id().get(), 0.9)]);
    // Nothing is queued now: a second flush calls nothing.
    assert!(!a.processor().flush_parameters().unwrap());
}

/// A block cut in two pieces by a transport change at `spec::CHANGE_AT`.
fn cut_block() -> (TransportInfo, [TransportChange; 1]) {
    let head = TransportInfo::new(tutti_plugin_types::SampleRate::of(RATE));
    let change = TransportChange {
        offset: tutti_plugin_contract::spec::CHANGE_AT as u32,
        transport: head.tempo(tutti_units::Bpm::of(140.0)),
    };
    (head, [change])
}

/// The offset `frame` of a block of `BLOCK` frames, even past its end: the
/// host's producers may hand one, and the host counts it.
fn offset_at(frame: usize) -> Offset {
    Offset::new(Samples::new(frame), Samples::new(usize::MAX)).expect("an offset")
}

/// **An event at a frame the block does not have is counted, not told**
/// (tutti.notes.deliver#4): a note on at frame `BLOCK` is in no piece of the
/// cut block, so it is neither clamped to the last frame nor passed through to
/// the last piece. The note inside the block is told once, at its frame from its
/// piece's start; the host reports the other as one refused input event.
/// Spec: tutti.notes.deliver#4
fn an_event_past_the_block_is_counted_and_never_told<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let note = |frame, key| {
        (
            offset_at(frame),
            midi::note_on(
                MidiChannel::FIRST,
                key,
                NoteVelocity::from(U7::of(100)).get(),
            ),
        )
    };
    let events = [note(40, 60), note(BLOCK, 61)];
    let (head, changes) = cut_block();
    let ctx = ProcessContext::new()
        .transport(&head)
        .transport_changes(&changes)
        .midi(&events);
    let (_, out) = a.render_out(&[vec![0.0f32; BLOCK], vec![0.0; BLOCK]], BLOCK, &ctx);
    assert_eq!(out.input_refused(), 1);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    let told: Vec<_> = t.of(Kind::NoteOn).map(|e| (e.id, e.offset)).collect();
    let in_second_piece = 40 - tutti_plugin_contract::spec::CHANGE_AT as u32;
    assert_eq!(
        told,
        [(60, in_second_piece)],
        "the late note was never told"
    );
}

/// **A parameter point at a frame the block does not have is never told**
/// (tutti.notes.deliver#4): a point at frame `BLOCK` of the cut block reaches
/// neither piece, so the plugin hears the point inside the block and not it.
/// Spec: tutti.notes.deliver#4
fn a_point_past_the_block_is_never_told<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let mut points = ParameterChanges::reserved(1, 4);
    let id = Param::Aux.id();
    assert!(points.add_change(id, offset_at(36), Normalized::clamped(0.25)));
    assert!(points.add_change(id, offset_at(BLOCK), Normalized::clamped(0.75)));
    let (head, changes) = cut_block();
    let ctx = ProcessContext::new()
        .transport(&head)
        .transport_changes(&changes)
        .params(&points);
    a.render(&[vec![0.0f32; BLOCK], vec![0.0; BLOCK]], BLOCK, &ctx);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    let told: Vec<_> = t.of(Kind::Param).map(|e| (e.offset, e.value)).collect();
    let in_second_piece = 36 - tutti_plugin_contract::spec::CHANGE_AT as u32;
    assert_eq!(told, [(in_second_piece, 0.25)]);
}

/// **A program loaded into an active plugin reaches its next block**: the
/// program is a write of the `kIsProgramChange` parameter, and the plugin's own
/// state stream does not hold it, so the host queues it to the processor, which
/// tells it as that parameter's point (`index / 2` normalized) in the next block.
/// Spec: vst3.IUnitInfo.getProgramListInfo, vst3.IAudioProcessor.process
fn a_program_loaded_while_active_reaches_the_next_block<F: Format<L = Vst3Loaded>>() {
    let mut a = active::<F>();
    let programs = &tutti_plugin_contract::spec::PROGRAMS;
    let index = 2;
    let id = PresetId::Program {
        list_id: programs.list_id,
        index,
    };
    assert_eq!(
        Wraps::load_preset(a.controller_mut(), main_thread(), &id),
        Ok(())
    );
    silent_block(&mut a, &[]);
    let t = transcript::<F, _>(a.controller_mut().plugin_mut());
    let program = t
        .of(Kind::Param)
        .filter(|e| e.id == PROGRAM_ID.get())
        .last();
    let want = f64::from(index) / (programs.names.len() - 1) as f64;
    assert_eq!(
        program.map(|e| e.value),
        Some(want),
        "the processor heard {program:?}"
    );
}

macro_rules! vst3_cases {
    ($($case:ident),*) => {
        mod rust { use super::*; $( #[test] fn $case() { super::$case::<Vst3>() } )* }
        mod cpp { use super::*; $( #[test] fn $case() { super::$case::<Vst3Cpp>() } )* }
    };
}

vst3_cases!(
    unmapped_channel_messages_are_not_sent_as_sysex_data,
    the_input_parameter_list_is_never_null,
    output_parameter_changes_reach_the_controller,
    an_editors_edit_reaches_the_processor,
    a_parameter_written_while_not_processing_is_flushed,
    an_event_past_the_block_is_counted_and_never_told,
    a_point_past_the_block_is_never_told,
    a_program_loaded_while_active_reaches_the_next_block
);
