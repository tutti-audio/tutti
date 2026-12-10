//! The cases. Each is a plain generic function over a [`Format`]; `contract!`
//! makes a test of each. Expected figures come from [`spec`].

use crate::active::main_thread;
use crate::transcript::select_tail;
use tutti_buffers::FloatWidth;
use tutti_buffers::InputOutput;
use tutti_graph_node::{Offset, UmpAt};
use tutti_plugin_types::{
    Activation, BusRole, BypassWrite, Control, Driven, EditPasses, Loaded, OwnBypass, ParamFlags,
    ParamWriteError, ParameterChanges, PluginBus, PluginIo, PluginPreset, PluginTail, PluginWiring,
    PresetId, ProcessContext, ProcessOutput, Processor, Reopen, Samples, TransportInfo, Wraps,
    Writes,
};
use tutti_plugin_types::{
    Event, Hand, HostOp, Lifecycle, Notice, ParamEdit, ParamMapping, PlainMap, Request, State,
};
use tutti_ump::{MidiChannel, MidiGroup, NoteVelocity};
use tutti_units::Normalized;

use crate::spec::{self, Mode, Param};
use crate::{
    Active, BLOCK, Format, Hosting, Kind, ParamTiming, RATE, Render, Shell, ThroughController,
    prepare, select, set_level, set_mode, transcript,
};
use crate::{CLOSED_ON_CREATOR, close_record_path, state_with_fault};
use tutti_fixtures::midi;

use tutti_ump::U7;

mod midi_learn;
mod ports;
mod requires_process;
mod served_width;
mod table_change;
mod thread_pool;
mod transport_change;
pub use midi_learn::the_plugins_own_midi_learn_is_told_every_live_controller;
pub use ports::{
    a_declared_port_pair_shares_one_buffer,
    a_pull_past_the_hosts_answers_is_one_refused_pull_per_block,
    an_output_flag_is_never_trusted_over_the_buffer,
    an_unfed_input_channel_is_flagged_constant_over_silence,
};
pub use requires_process::{
    a_requires_process_write_is_stated_pending_until_a_block, assert_requires_process_write,
};
pub use served_width::a_served_launch_at_f64_carries_f64_blocks;
pub use table_change::a_changed_controller_table_reaches_the_app_unasked;
pub use thread_pool::a_thread_pool_request_outside_process_is_refused_and_the_plugin_runs_its_tasks;
pub use transport_change::{
    a_loop_wrap_inside_a_block_is_told_at_its_frame, a_seek_inside_a_block_is_told_at_its_frame,
    events_after_a_transport_change_keep_their_frames, transport_change_is_told_at_its_frame,
};

/// How long a wait for a host tick's outcome is allowed to run: it only guards a
/// hang.
const TICK_HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// The host's idle pass, as the plugin node's pump runs it: what the plugin asked
/// for is stepped as a request, then the tick. Returns whether the app was told
/// [`Notice::MidiMapChanged`] by it.
fn tick<L: Loaded>(
    lifecycle: &mut Lifecycle<L>,
    state: &mut State,
    hand: &mut Hand<L::Processor>,
) -> bool {
    let main = main_thread();
    let mut told = false;
    let mut asked = Vec::new();
    lifecycle
        .driven()
        .expect("a plugin")
        .take_requests(main, &mut asked);
    for event in asked.into_iter().map(Event::Request).chain([Event::Tick]) {
        let next = std::mem::replace(state, Lifecycle::<L>::initial_state());
        *state = lifecycle.drive(next, event, hand, main, |notice| {
            told |= matches!(notice, Notice::MidiMapChanged);
        });
    }
    told
}

/// A loaded plugin driven through the production lifecycle to active at the
/// case's rate and block, with what the setup raised ticked away: it is not the
/// witness of a case.
fn activated<L: Loaded>(loaded: L) -> (Lifecycle<L>, State, Hand<L::Processor>) {
    let main = main_thread();
    let mut hand = Hand::local();
    let mut lifecycle = Lifecycle::new(loaded);
    let mut state = Lifecycle::<L>::initial_state();
    state = lifecycle.drive(
        state,
        Event::Op(HostOp::Activate(prepare(RATE, BLOCK, FloatWidth::F32))),
        &mut hand,
        main,
        |_| {},
    );
    tick(&mut lifecycle, &mut state, &mut hand);
    (lifecycle, state, hand)
}

/// Ticks until `done` holds after a tick, which a served plugin's answer needs
/// (what the server does on its own main arrives after the call that caused it);
/// returns whether any of the ticks told the app the map changed. The wait only
/// guards a hang.
///
/// # Panics
///
/// Panics when `done` never holds.
fn tick_until<L: Loaded>(
    what: &str,
    lifecycle: &mut Lifecycle<L>,
    state: &mut State,
    hand: &mut Hand<L::Processor>,
    mut done: impl FnMut(&mut Lifecycle<L>, bool) -> bool,
) -> bool {
    let mut told = false;
    tutti_fixtures::wait_until(what, TICK_HANG_GUARD, || {
        told |= tick(lifecycle, state, hand);
        done(lifecycle, told)
    });
    told
}

fn read<C: Control + ?Sized>(c: &C, param: Param) -> Option<f64> {
    c.parameter(main_thread(), param.id()).map(Normalized::get)
}

fn write<W: Writes + ?Sized>(c: &mut W, param: Param, value: f64) {
    c.set_parameter(main_thread(), param.id(), Normalized::clamped(value))
        .unwrap_or_else(|why| panic!("writing {param:?}: {why}"));
}

/// A save as the host states it: the bytes, and the writes no block has applied
/// beside them ([`Writes::pending`]).
type Saved = (Vec<u8>, Vec<(tutti_units::ParamId, Normalized)>);

fn save<C: Control + ?Sized>(c: &mut C) -> Saved {
    let pending = c.pending();
    let bytes = c
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("saves");
    (bytes, pending)
}

/// A save put back: the bytes, then the pending writes replayed over them.
fn restore<W: Writes + ?Sized>(c: &mut W, (bytes, pending): &Saved) {
    c.load_state(main_thread(), bytes, tutti_plugin_types::StateUse::Project)
        .expect("loads");
    for &(id, value) in pending {
        c.set_parameter(main_thread(), id, value)
            .unwrap_or_else(|why| panic!("replaying {id:?}: {why}"));
    }
}

fn activate<L: Loaded>(loaded: L, block: usize) -> Active<L> {
    Active::activate(loaded, prepare(RATE, block, FloatWidth::F32))
        .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
}

fn active_in<F: Format, H: Hosting<F>>(mode: Mode) -> Active<H::L> {
    active_with::<F, H>(mode, BLOCK, FloatWidth::F32)
}

fn active_with<F: Format, H: Hosting<F>>(
    mode: Mode,
    block: usize,
    format: FloatWidth,
) -> Active<H::L> {
    let mut loaded = H::load();
    set_mode::<F, _>(&mut H::loaded_shell(&mut loaded), mode);
    Active::activate(loaded, prepare(RATE, block, format))
        .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
}

fn silence(frames: usize) -> [Vec<f32>; 2] {
    [vec![0.0; frames], vec![0.0; frames]]
}

fn ramp(frames: usize, base: f32) -> Vec<f32> {
    (0..frames).map(|i| base + i as f32 * 0.001).collect()
}

fn note(offset: usize, on: bool) -> UmpAt {
    let (group, channel) = (MidiGroup::FIRST, MidiChannel::of(0));
    let ump = if on {
        // 7-bit 100, upscaled (M2-115).
        midi::note_on(
            tutti_ump::Address::new(group, channel),
            60,
            NoteVelocity::from(U7::of(100)).get(),
        )
    } else {
        midi::note_off(tutti_ump::Address::new(group, channel), 60, 0)
    };
    let offset = Offset::of(Samples::new(offset), Samples::new(BLOCK));
    (offset, ump)
}

/// A note on in each of the Groups 0, 1 and 2: the shared plugin has one note
/// port (CLAP) or event bus (VST3), which is Group 0's, so the other two are
/// the host's to refuse.
///
/// # Panics
///
/// Never: the Groups are in range.
#[must_use]
pub fn notes_of_three_groups() -> [UmpAt; 3] {
    let note = |group: u8| {
        let address =
            tutti_ump::Address::new(MidiGroup::new(group).expect("a group"), MidiChannel::of(0));
        (
            Offset::of(Samples::new(3), Samples::new(BLOCK)),
            midi::note_on(address, 60, 0x4000),
        )
    };
    [note(0), note(1), note(2)]
}

/// A write to the id the plugin does not declare beside one to its level.
///
/// # Panics
///
/// Never: the figures are the spec's.
#[must_use]
pub fn undeclared_and_level_points() -> ParameterChanges {
    let mut points = ParameterChanges::reserved(2, 4);
    let write = Normalized::new(spec::WRITE).expect("the spec's write is normalized");
    assert!(points.add_change(spec::UNLISTED, Offset::ZERO, write));
    assert!(points.add_change(Param::Level.id(), Offset::ZERO, write));
    points
}

fn changes(points: &[(Param, i32, f64)]) -> ParameterChanges {
    let mut changes = ParameterChanges::reserved(points.len(), 4);
    for &(param, offset, value) in points {
        let offset = usize::try_from(offset).expect("a case's offset is not negative");
        let offset = Offset::of(Samples::new(offset), Samples::new(BLOCK));
        let value = Normalized::new(value).expect("a case's value is normalized");
        assert!(changes.add_change(param.id(), offset, value));
    }
    changes
}

/// Each input channel lands in its own output slot: `out = in + tag`.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.plugin.process, vst3.IAudioProcessor.process, vst2.field.processReplacing, au.select.AudioUnitRender
pub fn routing_tag_oracle<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    let ins = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
    let out = a.render(&ins, BLOCK, &ProcessContext::new());
    for c in 0..2 {
        for i in 0..BLOCK {
            assert_eq!(out[c][i], ins[c][i] + spec::tag(c), "ch{c} frame {i}");
        }
    }
}

/// A rate and block change reaches the plugin and rendering goes on.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn reconfigure_keeps_rendering<F: Format, H: Hosting<F, L = F::L>>() {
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
    assert_eq!((t.calls, t.frames), (1, 128), "counted from the activation");
    assert_eq!((t.level, t.aux), (0.5, 0.25), "the defaults");
}

/// The plugin's buses as the host reports them, loaded and active: one stereo
/// main bus a side, with the role the format gives it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.audio_ports.count, clap.ext.audio_ports.get, vst3.IComponent.getBusCount, vst3.IComponent.getBusInfo, vst2.field.numInputs, vst2.field.numOutputs
pub fn buses_reported<F: Format, H: Hosting<F>>() {
    let main = main_thread();
    let want = [(spec::MAIN_BUS, BusRole::Main)];
    let of =
        |buses: &[PluginBus]| -> Vec<_> { buses.iter().map(|b| (b.channels, b.role)).collect() };
    let loaded = H::load().wiring(main);
    assert_eq!(of(&loaded.inputs), want, "loaded inputs");
    assert_eq!(of(&loaded.outputs), want, "loaded outputs");
    let mut a = active_in::<F, H>(Mode::Tag);
    let active = H::shell(a.controller_mut()).driven().wiring(main);
    assert_eq!(of(&active.inputs), want, "active inputs");
    assert_eq!(of(&active.outputs), want, "active outputs");
}

/// Reported latency follows the plugin's mode.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.latency.get, vst3.IAudioProcessor.getLatencySamples, vst2.field.initialDelay, au.prop.Latency
pub fn latency_reported<F: Format, H: Hosting<F>>() {
    let latency = |mode| {
        let mut a = active_in::<F, H>(mode);
        H::shell(a.controller_mut()).driven().latency(main_thread())
    };
    assert_eq!(latency(Mode::Delay), spec::LATENCY);
    assert_eq!(latency(Mode::Tag), Samples::new(0));
}

/// The reported latency is the delay the plugin applies, across blocks.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn latency_applied<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_with::<F, H>(Mode::Delay, 128, FloatWidth::F32);
    let frames = 100;
    let mut impulse = vec![0.0f32; frames];
    impulse[0] = 1.0;
    let mut heard = Vec::new();
    for block in 0..4 {
        let ins = if block == 0 {
            [impulse.clone(), impulse.clone()]
        } else {
            silence(frames)
        };
        heard.extend_from_slice(&a.render(&ins, frames, &ProcessContext::new())[0]);
    }
    for (i, &v) in heard.iter().enumerate() {
        let want = spec::tag(0) + if i == spec::LATENCY.get() { 1.0 } else { 0.0 };
        assert_eq!(v, want, "frame {i}");
    }
}

/// A reset makes the plugin forget its signal history: an impulse in the delay line before the
/// reset never comes out after it.
/// The oracle is the spec's own delay, [`spec::LATENCY`]; the silence after the
/// reset is longer than it, so a remembered impulse would be heard.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.plugin.reset, vst3.IAudioProcessor.setProcessing, vst2.eff.StopProcess, au.select.AudioUnitReset
pub fn reset_clears_the_delay_line<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_with::<F, H>(Mode::Delay, 128, FloatWidth::F32);
    let frames = 100;
    let mut impulse = vec![0.0f32; frames];
    impulse[0] = 1.0;
    // Still in the delay line: it would come out at frame 137.
    a.render(&[impulse.clone(), impulse], frames, &ProcessContext::new());
    a.processor().reset();
    let mut heard = Vec::new();
    for _ in 0..4 {
        heard.extend_from_slice(&a.render(&silence(frames), frames, &ProcessContext::new())[0]);
    }
    assert!(heard.len() > spec::LATENCY.get(), "longer than the delay");
    for (i, &v) in heard.iter().enumerate() {
        assert_eq!(
            v,
            spec::tag(0),
            "the impulse came out after the reset, at frame {i}"
        );
    }
}

/// The tail the plugin reports.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.tail.get, vst3.IAudioProcessor.getTailSamples, vst2.eff.GetTailSize, au.prop.TailTime
pub fn tail_reported<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    assert_eq!(
        H::shell(a.controller_mut()).driven().tail(main_thread()),
        PluginTail::Finite(spec::TAIL)
    );
}

/// **The format host reports the plugin's tail whole**: a tail past what the
/// graph bounds (`MAX_NODE_TAIL`, 60 s) is the finite figure the plugin gave,
/// not a clamped one (a clamp here would cut a longer ring-out off), and the
/// format's infinite marker is `Unbounded`, not a huge finite count.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn tail_markers_reported<F: Format, H: Hosting<F>>() {
    let spec = F::SURFACE;
    if !spec.selects_tail {
        return;
    }
    let main = main_thread();
    let mut loaded = H::load();
    select_tail::<F, _>(&mut H::loaded_shell(&mut loaded), spec::TAIL_PAST_CAP);
    assert_eq!(
        loaded.wiring(main).tail,
        PluginTail::Finite(spec::TAIL_PAST_CAP_FRAMES),
        "a finite tail past the graph's bound"
    );
    if let Some(infinite) = spec.infinite_tail {
        select_tail::<F, _>(&mut H::loaded_shell(&mut loaded), spec::TAIL_INFINITE);
        assert_eq!(loaded.wiring(main).tail, infinite, "the infinite marker");
    }
}

/// The plugin lists its parameters with their names, defaults and, where the
/// format reports it, that they are automatable. Not step counts: CLAP's stepped
/// flag carries none, and VST2 has no steps.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.params.count, clap.ext.params.get_info, vst3.IEditController.getParameterCount, vst3.IEditController.getParameterInfo, vst2.field.numParams, vst2.eff.GetParamName, au.prop.ParameterList, au.prop.ParameterInfo
pub fn parameters_listed<F: Format, H: Hosting<F, L = F::L>>() {
    let mut got = H::load().parameters(main_thread());
    // The bypass parameter some formats list is the bypass cases' witness.
    got.retain(|p| p.id() != spec::BYPASS_ID);
    if F::SURFACE.preset_ids == spec::PresetIds::Programs {
        got.retain(|p| p.id() != spec::PROGRAM_ID && p.id() != spec::HELPER_ID);
    }
    got.sort_by_key(|p| p.id().get());
    assert_eq!(got.len(), Param::ALL.len(), "the listed parameters");
    for (info, &(param, default)) in got.iter().zip(&Param::ALL) {
        assert_eq!(info.id(), param.id());
        assert_eq!(info.name(), param.name(), "{param:?} name");
        if param == Param::Tone {
            // The default is the format's own plain value where it has one,
            // and the plugin's exact figure (not a point on a line).
            let tone = F::SURFACE.tone;
            assert_close::<F>(info.default_value(), tone.default, "tone default");
            assert_eq!(info.bounds(), tone.bounds, "tone bounds");
        } else {
            assert_eq!(info.default_value(), default, "{param:?} default");
        }
        // The plain map the format declares: its variant, and where it has a
        // formula, the spec's plain figures for `tone` from that map.
        let kind = if param == Param::Mode {
            F::SURFACE.mode_plain_map
        } else {
            F::SURFACE.plain_map
        };
        assert_eq!(
            match info.plain_map() {
                Some(PlainMap::Linear(_)) => spec::MapKind::Linear,
                Some(PlainMap::Stepped(_)) => spec::MapKind::Stepped,
                None => spec::MapKind::PluginDefined,
            },
            kind,
            "{param:?} plain map"
        );
        if param == Param::Tone
            && let Some(map) = info.plain_map()
        {
            let plain = F::SURFACE
                .tone
                .plain
                .expect("a format with a formula has figures");
            for (n, want) in spec::TONE_AT.into_iter().zip(plain) {
                assert_close::<F>(
                    map.plain(Normalized::of(n)),
                    want,
                    "tone from the declared map",
                );
            }
        }
        // The access the spec gives each parameter: the meter alone is read-only
        // and never automatable; the others are writable. A format that reports
        // no read-only bit (VST2) reports neither answer.
        if F::SURFACE.reports_access {
            assert_eq!(
                info.flag(ParamFlags::READ_ONLY),
                Some(param == Param::Meter),
                "{param:?} read-only"
            );
        }
        if F::SURFACE.reports_automatable {
            assert_eq!(
                info.flag(ParamFlags::AUTOMATABLE),
                Some(param != Param::Meter),
                "{param:?} automatable"
            );
        }
    }
}

/// The plugin lists its presets in the spec's order with the spec's names
/// ([`spec::PROGRAMS`]), and loading a listed preset makes the plugin's current
/// preset the one loaded.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IUnitInfo.getProgramListCount, vst3.IUnitInfo.getProgramListInfo, vst3.IUnitInfo.getProgramName, vst2.eff.GetProgramNameIndexed, vst2.eff.SetProgram, vst2.eff.GetProgram, au.prop.FactoryPresets, au.prop.PresentPreset
pub fn presets_listed_in_order<F: Format, H: Hosting<F, L = F::L>>() {
    let main = main_thread();
    let mut loaded = H::load();
    let programs = &spec::PROGRAMS;
    let want: Vec<PluginPreset> = programs
        .names
        .iter()
        .zip(0u32..)
        .map(|(&name, index)| match F::SURFACE.preset_ids {
            spec::PresetIds::Programs => PluginPreset::in_bank(
                PresetId::Program {
                    list_id: programs.list_id,
                    index,
                },
                name,
                programs.list,
            ),
            spec::PresetIds::Numbered => PluginPreset::new(PresetId::Number(index as i32), name),
        })
        .collect();
    let listed = loaded.presets(main);
    assert_eq!(
        listed,
        want,
        "{}: the presets listed, in the spec's order",
        F::NAME
    );
    for preset in listed.iter().rev() {
        assert_eq!(
            loaded.load_preset(main, &preset.id),
            Ok(()),
            "{}: the plugin takes the listed preset {}",
            F::NAME,
            preset.name
        );
        assert_eq!(
            loaded.current_preset(main),
            Some(preset.id.clone()),
            "{}: the current preset is the one loaded, {}",
            F::NAME,
            preset.name
        );
    }
}

/// A load of an id the plugin does not list answers the variant the spec gives
/// the format ([`spec::Surface::unlisted_preset`]) and never `Refused`, and the
/// plugin's current preset stays where it was.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IUnitInfo.getProgramListInfo, vst2.eff.SetProgram, au.prop.FactoryPresets, clap.ext.preset_load.from_location
pub fn an_unlisted_preset_is_answered_as_the_format_defines<F: Format, H: Hosting<F, L = F::L>>() {
    let main = main_thread();
    let mut loaded = H::load();
    let before = loaded.current_preset(main);
    for id in spec::unlisted_ids(F::SURFACE.preset_ids) {
        assert_eq!(
            loaded.load_preset(main, &id),
            Err(F::SURFACE.unlisted_preset),
            "{}: the answer to the unlisted {id:?}",
            F::NAME
        );
    }
    assert_eq!(
        loaded.current_preset(main),
        before,
        "{}: an unlisted preset moves nothing",
        F::NAME
    );
}

/// A plugin with a bypass of its own says so in its wiring, and the host's
/// write of it reaches the plugin: `set_bypassed(true)` tells it `1`,
/// `set_bypassed(false)` tells it `0`, each in the next block, loaded or not
/// (the plugin's own transcript is the witness). Where the format keeps the
/// bypass in a parameter (VST3, CLAP) it is that parameter's point; an AU's is
/// its `BypassEffect` property, which the plugin tells as the same point. The
/// host reads the bypass back (a bypass it cannot read is not claimed), so every
/// write is confirmed against the plugin.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.params.get_info, vst3.IEditController.getParameterInfo, vst2.eff.SetBypass, au.prop.BypassEffect
pub fn own_bypass_is_declared_and_written<F: Format, H: Hosting<F, L = F::L>>() {
    let main = main_thread();
    let site = |wiring: tutti_plugin_types::PluginWiring, when: &str| {
        let site = wiring
            .own_bypass
            .unwrap_or_else(|| panic!("{}: the {when} plugin has its own bypass", F::NAME));
        // The bypass lives where the format keeps it: a parameter the spec lists
        // (VST3, CLAP), or not a parameter at all (AU).
        match (F::SURFACE.bypass, site) {
            (spec::Bypass::Parameter, OwnBypass::Parameter(id)) => {
                assert_eq!(id, spec::BYPASS_ID, "{}: the bypass parameter", F::NAME);
            }
            (spec::Bypass::Property, OwnBypass::Property) => {}
            (spec::Bypass::None, got) => panic!("{}: claims {got:?}, the spec says none", F::NAME),
            (want, got) => panic!("{}: the bypass is {got:?}, the spec says {want:?}", F::NAME),
        }
    };
    site(H::load().wiring(main), "loaded");
    let mut a = active_in::<F, H>(Mode::Tag);
    site(a.controller().plugin().wiring(main), "active");
    for (bypassed, want) in [(true, 1.0), (false, 0.0)] {
        assert_eq!(
            a.controller_mut().set_bypassed(main, bypassed),
            BypassWrite::Sent,
            "{}: the plugin takes a write of its bypass",
            F::NAME
        );
        a.silent(BLOCK);
        assert_eq!(
            a.controller().plugin().bypassed(main),
            Some(bypassed),
            "{}: the plugin reads its bypass back as written",
            F::NAME
        );
        let told = transcript::<F, _>(&mut ThroughController(a.controller_mut()));
        let last = told
            .events
            .iter()
            .rev()
            .find(|e| e.kind == Kind::Param && e.id == spec::BYPASS_ID.get())
            .unwrap_or_else(|| panic!("{}: the plugin was told its bypass", F::NAME));
        assert_eq!(last.value, want, "{}: bypassed = {bypassed}", F::NAME);
    }
}

/// A plugin's bypass is the node's mode, so it is not a listed control. Where the
/// format keeps it in a parameter the parameter is listed, flagged as the
/// bypass, and left out of `controls`; where it is a property (AU) there is no
/// parameter to leave out. The four other parameters are controls either way.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.params.get_info, vst3.IEditController.getParameterInfo, vst2.eff.SetBypass, au.prop.BypassEffect
pub fn the_bypass_parameter_is_not_a_listed_control<F: Format, H: Hosting<F, L = F::L>>() {
    let main = main_thread();
    let loaded = H::load();
    let listed = loaded.parameters(main);
    let controls = loaded.controls(main);
    let flagged: Vec<_> = listed
        .iter()
        .filter(|p| p.flag(ParamFlags::BYPASS) == Some(true))
        .map(|p| p.id())
        .collect();
    match F::SURFACE.bypass {
        spec::Bypass::Parameter => assert_eq!(
            flagged,
            [spec::BYPASS_ID],
            "{}: the plugin lists its bypass parameter, flagged",
            F::NAME
        ),
        spec::Bypass::Property | spec::Bypass::None => assert_eq!(
            flagged,
            [],
            "{}: the plugin lists no bypass parameter",
            F::NAME
        ),
    }
    // The program-change parameter VST3 lists is a control the host leaves in: it is the
    // preset selector, and `presets_listed_in_order` is its witness.
    let mut ids: Vec<_> = controls
        .iter()
        .map(|p| p.id())
        .filter(|&id| {
            !(F::SURFACE.preset_ids == spec::PresetIds::Programs
                && (id == spec::PROGRAM_ID || id == spec::HELPER_ID))
        })
        .map(|id| id.get())
        .collect();
    ids.sort_unstable();
    let want: Vec<_> = Param::ALL.iter().map(|(p, _)| p.id().get()).collect();
    assert_eq!(ids, want, "{}: the controls are the four", F::NAME);
}

/// What the plugin declares of a control reaches the host: `aux`'s group (and
/// no other's), the roles of VST3's function names, the AU overview's
/// shortlist, and the shape a control surface draws (`mode` is a
/// five-position selector, the others continuous), loaded and active alike.
/// Spec: clap.ext.params.get_info, vst3.IUnitInfo.getUnitInfo, vst3.IParameterFunctionName.getParameterIDFromFunctionName, au.prop.ParameterClumpName, au.prop.ParameterIDName, au.prop.ParametersForOverview, au.prop.ParameterInfo
pub fn a_control_carries_what_the_plugin_declares_of_it<F: Format, H: Hosting<F, L = F::L>>() {
    fn check<F: Format, C: Control + ?Sized>(c: &C, when: &str) {
        let spec = F::SURFACE;
        for info in c.controls(main_thread()) {
            // The preset selector of the program list, not a parameter of the plugin's sound.
            if F::SURFACE.preset_ids == spec::PresetIds::Programs
                && (info.id() == spec::PROGRAM_ID || info.id() == spec::HELPER_ID)
            {
                continue;
            }
            let (param, _) = *Param::ALL
                .iter()
                .find(|(p, _)| p.id() == info.id())
                .unwrap_or_else(|| panic!("{} ({when}): an unlisted control", F::NAME));
            let what = format!("{} {param:?} ({when})", F::NAME);
            let group = if param == Param::Aux {
                spec.aux_group
            } else {
                ""
            };
            assert_eq!(info.group(), group, "{what} group");
            assert_eq!(
                info.short_name(),
                if spec.short_names {
                    spec::short_name(param)
                } else {
                    ""
                },
                "{what} short name"
            );
            let role = spec
                .roles
                .iter()
                .find(|(p, _)| *p == param)
                .map(|&(_, role)| role);
            assert_eq!(info.role(), role, "{what} role");
            assert_eq!(
                info.overview(),
                spec.overview.contains(&param),
                "{what} overview"
            );
            let steps = if param == Param::Mode {
                spec.mode_steps
            } else {
                spec.continuous_steps
            };
            assert_eq!(info.steps(), steps, "{what} steps");
        }
    }
    let loaded = H::load();
    check::<F, _>(&loaded, "loaded");
    let active = activate(loaded, BLOCK);
    check::<F, _>(active.controller().plugin(), "active");
}

/// What the plugin declares in tables is listed in its wiring as data: the
/// controller table (VST3's `IMidiMapping`, Control Change 74 on channel 0
/// drives `level`; an AU's mapping table; none for CLAP and VST2), the names of
/// MIDI keys (CLAP's `note-name`, VST3's keyswitches, VST2's
/// `effGetMidiKeyName`) and the groups of parameters as a tree (VST3's units,
/// CLAP's module path).
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IMidiMapping.getMidiControllerAssignment, au.prop.AllParameterMIDIMappings, clap.ext.note_name.get, vst3.IKeyswitchController.getKeyswitchInfo, vst2.eff.GetMidiKeyName, vst3.IUnitInfo.getUnitInfo, clap.ext.params.get_info
pub fn the_plugins_declared_tables_are_listed<F: Format, H: Hosting<F>>() {
    let loaded = H::load();
    assert_tables::<F>(&loaded.wiring(main_thread()), "loaded");
    let mut active = activate(loaded, BLOCK);
    assert_tables::<F>(
        &H::shell(active.controller_mut())
            .driven()
            .wiring(main_thread()),
        "active",
    );
}

/// The tables of `wiring` are the format's own ([`the_plugins_declared_tables_are_listed`]).
///
/// # Panics
///
/// Panics when a table differs.
pub fn assert_tables<F: Format>(wiring: &PluginWiring, when: &str) {
    let spec = F::SURFACE;
    assert_eq!(
        wiring.assignments,
        spec.midi_tables.first(),
        "{}: {when}",
        F::NAME
    );
    let keys: Vec<_> = wiring
        .note_names
        .iter()
        .map(|n| {
            (
                n.key.get(),
                n.channel.map(MidiChannel::get),
                n.text.as_str(),
            )
        })
        .collect();
    assert_eq!(keys, spec.note_names, "{}: key names, {when}", F::NAME);
    let groups: Vec<_> = wiring
        .param_groups
        .iter()
        .map(|g| (g.path.as_str(), g.parent.as_deref()))
        .collect();
    assert_eq!(groups, spec.groups, "{}: groups, {when}", F::NAME);
}

/// `got` is `want` to the format's own representation (`Format::PARAM_VALUE_TOLERANCE`,
/// relative) and, at most, to the double's last places.
fn assert_close<F: Format>(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() <= want.abs() * (1e-12 + F::PARAM_VALUE_TOLERANCE),
        "{what}: got {got}, want {want}"
    );
}

/// A value read back is the one written, to the format's tolerance.
fn assert_reads<F: Format>(got: Option<f64>, want: f64, what: &str) {
    let got = got.unwrap_or_else(|| panic!("{what}: read nothing"));
    assert_close::<F>(got, want, what);
}

/// The conversion between a normalized value and the plugin's plain one is the
/// format's own, whatever shape the plugin gives it.
///
/// The figures are [`spec::Tone`]'s: VST3 answers the plugin's decreasing
/// exponential (`20000` at 0, `20` at 1, not the line between them), CLAP the
/// host's line over the range the plugin declares, and VST2, with no integer
/// range, has no plain value. Each plain value converts back to the value it
/// came from, and an id the plugin lacks has none, loaded and active.
pub fn parameter_conversion_is_the_formats_own<F: Format, H: Hosting<F, L = F::L>>() {
    fn check<F: Format, C: Control + ?Sized>(c: &C, when: &str) {
        let main = main_thread();
        let tone = F::SURFACE.tone;
        for (i, &n) in spec::TONE_AT.iter().enumerate() {
            let plain = c.parameter_plain(main, Param::Tone.id(), Normalized::of(n));
            let Some(want) = tone.plain else {
                assert_eq!(plain, None, "tone plain at {n} ({when})");
                assert_eq!(
                    c.parameter_normalized(main, Param::Tone.id(), 0.5),
                    None,
                    "tone normalized ({when})"
                );
                continue;
            };
            let plain = plain.unwrap_or_else(|| panic!("tone plain at {n} ({when}): none"));
            assert_close::<F>(plain, want[i], &format!("tone plain at {n} ({when})"));
            let back = c
                .parameter_normalized(main, Param::Tone.id(), plain)
                .unwrap_or_else(|| panic!("tone normalized at {plain} ({when}): none"));
            assert!(
                (back.get() - n).abs() < 1e-9,
                "tone normalized at {plain} ({when}): got {}, want {n}",
                back.get()
            );
        }
        // A value past an end reads as that end, an infinity included, and
        // NaN, which is past neither, reads as position 0 (`ParamMapping`).
        if let Some(want) = tone.plain {
            let rising = want[want.len() - 1] > want[0];
            let at = |plain: f64| {
                c.parameter_normalized(main, Param::Tone.id(), plain)
                    .unwrap_or_else(|| panic!("tone normalized at {plain} ({when}): none"))
                    .get()
            };
            assert_eq!(at(f64::NAN), 0.0, "tone at NaN ({when})");
            assert_eq!(
                at(f64::INFINITY),
                if rising { 1.0 } else { 0.0 },
                "tone at +inf ({when})"
            );
            assert_eq!(
                at(f64::NEG_INFINITY),
                if rising { 0.0 } else { 1.0 },
                "tone at -inf ({when})"
            );
        }
        assert_eq!(
            c.parameter_plain(main, spec::UNLISTED, Normalized::of(0.5)),
            None,
            "an unlisted id has a plain value ({when})"
        );
        assert_eq!(
            c.parameter_normalized(main, spec::UNLISTED, 0.5),
            None,
            "an unlisted id has a normalized value ({when})"
        );
    }
    let loaded = H::load();
    check::<F, _>(&loaded, "loaded");
    let a = activate(loaded, BLOCK);
    check::<F, _>(a.controller().plugin(), "active");
}

/// A parameter written loaded reads back, loaded and active.
/// Spec: clap.ext.params.get_value, vst3.IEditController.getParamNormalized, vst3.IEditController.setParamNormalized, vst2.field.getParameter, vst2.field.setParameter, au.select.AudioUnitGetParameter, au.select.AudioUnitSetParameter
pub fn parameter_round_trip<F: Format, H: Hosting<F, L = F::L>>() {
    let mut loaded = H::load();
    write(&mut loaded, Param::Aux, 0.75);
    assert_reads::<F>(read(&loaded, Param::Aux), 0.75, "loaded");
    let a = activate(loaded, BLOCK);
    assert_reads::<F>(read(a.controller().plugin(), Param::Aux), 0.75, "active");
}

/// An id the plugin lacks reads `None`.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn unlisted_parameter_is_none<F: Format, H: Hosting<F, L = F::L>>() {
    let loaded = H::load();
    assert_eq!(
        loaded.parameter(main_thread(), spec::UNLISTED),
        None,
        "loaded"
    );
    // The program-change parameter is listed by the formats that declare a program list, and by no
    // other: where it is not listed it reads `None`.
    if F::SURFACE.preset_ids != spec::PresetIds::Programs {
        assert_eq!(
            loaded.parameter(main_thread(), spec::PROGRAM_ID),
            None,
            "loaded: the program parameter, which the format does not list"
        );
    }
    let a = activate(loaded, BLOCK);
    assert_eq!(
        a.controller()
            .plugin()
            .parameter(main_thread(), spec::UNLISTED),
        None,
        "active"
    );
    if F::SURFACE.preset_ids != spec::PresetIds::Programs {
        assert_eq!(
            a.controller()
                .plugin()
                .parameter(main_thread(), spec::PROGRAM_ID),
            None,
            "active: the program parameter, which the format does not list"
        );
    }
}

/// A write to the parameter the plugin declares read-only (the meter) fails at
/// the call with `ReadOnly`, loaded and active, and does not reach the plugin:
/// beside an accepted write of `level`, which the plugin holds afterwards, the
/// plugin's record of what the host sent has no event for the meter. (A format
/// that delivers a write directly, as AU's `AudioUnitSetParameter` and VST2's
/// `setParameter` do, leaves no event for either, so the transcript half is
/// vacuous there and `Err(ReadOnly)` is the check.)
///
/// VST2 is not applicable by its spec: no opcode carries a read-only bit
/// (`effGetParameterProperties` has none), so the format has no read-only
/// parameter to refuse a write to ([`spec::Surface::reports_access`]).
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn read_only_parameter_write_is_refused<F: Format, H: Hosting<F, L = F::L>>() {
    if !F::SURFACE.reports_access {
        return;
    }
    let main = main_thread();
    let id = Param::Meter.id();
    let refused = Err(ParamWriteError::ReadOnly(id));
    let mut loaded = H::load();
    assert_eq!(
        loaded.set_parameter(main, id, Normalized::of(spec::WRITE)),
        refused,
        "read-only write refused (loaded)"
    );
    let mut a = activate(loaded, BLOCK);
    assert_eq!(
        a.controller_mut()
            .set_parameter(main, id, Normalized::of(spec::WRITE)),
        refused,
        "read-only write refused (active)"
    );
    write(a.controller_mut(), Param::Level, spec::WRITE);
    a.silent(BLOCK);
    tutti_plugin_types::EditPasses::flush_edits(a.controller_mut(), main_thread());
    let t = transcript::<F, _>(&mut ThroughController(a.controller_mut()));
    assert_eq!(
        t.level,
        spec::WRITE,
        "the writable parameter took its write"
    );
    assert!(
        t.of(Kind::Param).all(|e| e.id != id.get()),
        "the refused write reached the plugin: {:?}",
        t.events
    );
}

/// Automation for the read-only parameter is not applied: a block whose
/// automation names the meter and the level moves the level and sends the
/// plugin no event for the meter, whichever route carries the points. (A format
/// that delivers a point directly leaves no event for either, so the transcript
/// half is vacuous there, as in [`read_only_parameter_write_is_refused`]; VST2
/// is not applicable for the same spec reason.)
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn automation_to_a_read_only_parameter_is_not_applied<F: Format, H: Hosting<F, L = F::L>>() {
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
pub fn automation_to_an_undeclared_parameter_is_not_applied<F: Format, H: Hosting<F, L = F::L>>() {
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

/// A write to an id the plugin does not declare fails at the call with a named
/// error, loaded and active (`ParamWriteError`, one policy for every format).
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn undeclared_parameter_write_is_refused<F: Format, H: Hosting<F, L = F::L>>() {
    let main = main_thread();
    let refused = Err(ParamWriteError::Undeclared(spec::UNLISTED));
    let mut loaded = H::load();
    assert_eq!(
        loaded.set_parameter(main, spec::UNLISTED, Normalized::of(0.25)),
        refused,
        "loaded"
    );
    let mut a = activate(loaded, BLOCK);
    assert_eq!(
        a.controller_mut()
            .set_parameter(main, spec::UNLISTED, Normalized::of(0.25)),
        refused,
        "active"
    );
}

/// A write to an active plugin is applied at the head of its next block.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn active_write_applied<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_in::<F, H>(Mode::Level);
    assert!(
        a.silent(BLOCK)[0].iter().all(|&v| v == 0.5),
        "default level"
    );
    write(a.controller_mut(), Param::Level, 0.75);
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
pub fn automation_point_offset<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_in::<F, H>(Mode::Level);
    let points = changes(&[(Param::Level, 32, 0.75)]);
    let ctx = ProcessContext::new().params(&points);
    let out = a.render(&silence(BLOCK), BLOCK, &ctx);
    for (i, &v) in out[0].iter().enumerate() {
        let moved = i >= 32 || F::PARAM_TIMING == ParamTiming::BlockHead;
        assert_eq!(v, if moved { 0.75 } else { 0.5 }, "frame {i}");
    }
}

/// A segment between two points moves the parameter linearly and a step jumps:
/// the points are linear breakpoints. A format that ramps natively receives the
/// segment as one ramp with its start value, end value, start offset and
/// length, and the step as a point; a format that takes points receives the
/// points.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.param_value, vst3.IParamValueQueue.getPoint, vst3.IParamValueQueue.getPointCount, au.select.AudioUnitScheduleParameters, au.param.event.Immediate, au.param.event.Ramped
pub fn automation_segment_and_step<F: Format, H: Hosting<F>>() {
    let [(from_at, from), (to_at, to)] = spec::SEGMENT;
    let step = spec::SEGMENT_STEP;
    let mut a = active_in::<F, H>(Mode::Level);
    let points = changes(&[
        (Param::Level, from_at, from),
        (Param::Level, to_at, to),
        (Param::Level, to_at, step),
    ]);
    let out = a.render(
        &silence(BLOCK),
        BLOCK,
        &ProcessContext::new().params(&points),
    );
    tutti_plugin_types::EditPasses::flush_edits(a.controller_mut(), main_thread());
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    let sent: Vec<(u32, f64)> = t.of(Kind::Param).map(|e| (e.offset, e.value)).collect();
    let level = Param::Level.id().get();
    match F::PARAM_TIMING {
        ParamTiming::Ramped => {
            let ramps: Vec<_> = t
                .of(Kind::Ramp)
                .map(|e| {
                    let r = e.ramp.expect("a ramp carries its span");
                    (e.offset, e.id, e.value, r.duration, r.end)
                })
                .collect();
            assert_eq!(
                ramps,
                [(from_at as u32, level, from, (to_at - from_at) as u32, to)]
            );
            assert_eq!(sent, [(to_at as u32, step)], "the step is a point");
            let (param, default) = Param::ALL[0];
            assert_eq!(param, Param::Level);
            for (i, &v) in out[0].iter().enumerate() {
                let i = i as i32;
                let want = if i < from_at {
                    default as f32
                } else if i < to_at {
                    (from + (to - from) * f64::from(i - from_at) / f64::from(to_at - from_at))
                        as f32
                } else {
                    step as f32
                };
                assert_eq!(v, want, "frame {i}");
            }
        }
        ParamTiming::SampleAccurate => {
            assert_eq!(t.of(Kind::Ramp).count(), 0, "the host sent a ramp");
            assert_eq!(
                sent,
                [
                    (from_at as u32, from),
                    (to_at as u32, to),
                    (to_at as u32, step)
                ]
            );
        }
        ParamTiming::BlockHead => {
            assert_eq!(t.of(Kind::Ramp).count(), 0, "the host sent a ramp");
            assert_eq!(sent, [(0, step)]);
        }
    }
}

/// A note starts and stops at its sample offset.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.note_on, clap.event.note_off, vst3.IEventList.getEvent, vst2.eff.ProcessEvents, vst2.event.kVstMidiType, au.midi.MusicDeviceMIDIEventList
pub fn note_at_offset<F: Format, H: Hosting<F, L = F::L>>() {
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
pub fn arrival_is_ordered_and_sized<F: Format, H: Hosting<F, L = F::L>>() {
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
    assert_eq!(t.blocks, [64, 1, 7, 33], "block sizes the host sent");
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
        (4, 105),
        "blocks and frames the host sent"
    );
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

/// A transport at `tempo` BPM and quarter note `beat`, rolling or not: the
/// one position every format reads.
fn transport(playing: bool, tempo: f64, beat: f64) -> TransportInfo {
    TransportInfo::new(tutti_plugin_types::SampleRate::of(RATE))
        .playing(playing)
        .tempo(tutti_units::Bpm::of(tempo))
        .beat(tutti_units::Beat::new(beat))
}

/// Each block's transport reaches the plugin at its first frame, as the host
/// was given it: rolling, then stopped, each with its tempo and position, both
/// flagged valid. The figures are exact in every format's encoding (CLAP's
/// beat is a fixed point of 2^31 per beat).
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn transport_reaches_the_plugin<F: Format, H: Hosting<F>>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    let (rolling, stopped) = (transport(true, 132.0, 6.5), transport(false, 90.0, 12.0));
    a.render(
        &silence(BLOCK),
        BLOCK,
        &ProcessContext::new().transport(&rolling),
    );
    a.render(
        &silence(BLOCK),
        BLOCK,
        &ProcessContext::new().transport(&stopped),
    );
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    let heads: Vec<_> = t
        .transports
        .iter()
        .filter(|x| x.offset == 0)
        .map(|x| {
            (
                x.call,
                x.playing,
                x.tempo_valid,
                x.tempo,
                x.beat_valid,
                x.beat,
            )
        })
        .collect();
    assert_eq!(
        heads,
        [
            (0, true, true, 132.0, true, 6.5),
            (1, false, true, 90.0, true, 12.0)
        ],
        "the transport at each block's first frame"
    );
}

/// The host's automation mode reaches the plugin in the format's own channel
/// (VST3 `IAutomationState`, CLAP `param-indication`, VST2
/// `audioMasterGetAutomationState`): each mode is told, a block runs (a VST2
/// plugin asks once per block), and the plugin's transcript holds the raw state
/// the spec names for the mode as the last it was told.
///
/// AU is not applicable by its spec: no property or call of `AudioUnitProperties.h`,
/// `AUComponent.h` or `AUAudioUnit.h` tells a unit the host's automation mode, so
/// the format has nothing to be told ([`spec::Surface::automation`] is empty) and
/// the case asks only that the host does not claim to have told it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.param_indication.set_automation, vst3.IAutomationState.setAutomationState, vst2.audioMaster.GetAutomationState
pub fn the_automation_mode_reaches_the_plugin<F: Format, H: Hosting<F>>() {
    use tutti_plugin_types::AutomationMode;
    if F::SURFACE.automation.is_empty() {
        let mut a = active_in::<F, H>(Mode::Tag);
        let before = transcript::<F, _>(&mut H::shell(a.controller_mut())).automation_sent;
        H::set_automation_state(a.controller_mut(), AutomationMode::Writing);
        a.silent(BLOCK);
        assert_eq!(
            transcript::<F, _>(&mut H::shell(a.controller_mut())).automation_sent,
            before,
            "the host told a format with no automation state"
        );
        return;
    }
    let mut a = active_in::<F, H>(Mode::Tag);
    let mut told_before = transcript::<F, _>(&mut H::shell(a.controller_mut())).automation_sent;
    for mode in [
        AutomationMode::Off,
        AutomationMode::Reading,
        AutomationMode::Writing,
        AutomationMode::ReadWriting,
        AutomationMode::Off,
    ] {
        H::set_automation_state(a.controller_mut(), mode);
        a.silent(BLOCK);
        let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
        let (_, raw) = F::SURFACE
            .automation
            .iter()
            .find(|(m, _)| *m == mode)
            .expect("the spec names the raw state of every mode");
        assert_eq!(t.automation_last, *raw, "{mode:?}: the last raw state told");
        assert!(
            t.automation_sent > told_before,
            "{mode:?}: the host told the plugin nothing"
        );
        told_before = t.automation_sent;
    }
}

/// What a plugin's control surface answers, read through `&mut dyn Control`.
#[derive(Debug, PartialEq)]
struct Surfaced {
    has_editor: bool,
    render_mode: tutti_plugin_types::RenderModeSupport,
    reports_render_mode: bool,
    requests: Vec<Request>,
    edits: Vec<ParamEdit>,
}

/// Reads the surface: the editor, the render mode, and what the plugin raises
/// when a state load selects the notice (once, outside any block).
fn surfaced<F: Format>(c: &mut dyn Shell) -> Surfaced {
    let main = main_thread();
    let mut requests = Vec::new();
    let mut edits = Vec::new();
    // What the setup itself raised (its own state loads) is not the witness.
    c.driven().take_requests(main, &mut requests);
    c.edit_passes().take_reported_edits(main, &mut edits);
    requests.clear();
    edits.clear();
    if F::SURFACE.notices {
        select::<F, _>(
            c,
            if F::SURFACE.selects_editor {
                spec::EDITOR_TIDY
            } else {
                0
            },
            spec::NOTICE_ON_LOAD,
        );
    }
    c.driven().take_requests(main, &mut requests);
    c.edit_passes().take_reported_edits(main, &mut edits);
    Surfaced {
        has_editor: c.has_editor(main),
        render_mode: c.driven().render_mode_support(main),
        reports_render_mode: c
            .driven()
            .wiring(main)
            .features
            .contains(tutti_plugin_types::Features::RENDER_MODE),
        requests,
        edits,
    }
}

/// The control surface a shell reads through (`has_editor`, `render_mode_support`
/// and the `RENDER_MODE` feature that reports it,
/// `take_requests`, `take_reported_edits`) answers the same in a loaded plugin
/// and in an active one, and each answer is the spec's row for the format. A
/// format that has no editor, no render mode, or reports nothing outside a
/// block answers so in both states.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn the_control_surface_answers_alike_loaded_and_active<F: Format, H: Hosting<F>>() {
    let spec = F::SURFACE;
    let mut loaded = H::load();
    if spec.selects_editor && !spec.notices {
        select::<F, _>(&mut H::loaded_shell(&mut loaded), spec::EDITOR_TIDY, 0);
    }
    let on_loaded = surfaced::<F>(&mut H::loaded_shell(&mut loaded));
    let mut active = activate(loaded, BLOCK);
    let on_active = surfaced::<F>(&mut H::shell(active.controller_mut()));

    let expected = Surfaced {
        has_editor: spec.has_editor,
        render_mode: spec.render_mode,
        reports_render_mode: spec.render_mode != tutti_plugin_types::RenderModeSupport::Unsupported,
        requests: spec.request.into_iter().collect(),
        edits: spec.edits.iter().map(|e| e.expected()).collect(),
    };
    assert_eq!(on_loaded, expected, "loaded");
    assert_eq!(on_active, expected, "active");
}

/// The gesture notice's edits ([`spec::GESTURE`]) as a host reads them.
#[must_use]
pub fn gesture_edits() -> Vec<ParamEdit> {
    spec::GESTURE.iter().map(|e| e.expected()).collect()
}

/// A gesture the plugin makes of its own accord is reported in the order it
/// made it, as the spec's four edits ([`spec::GESTURE`]): the begin, the two
/// changes with their values, the end, each for `aux`, and each to be recorded.
/// CLAP's plugin says it in the first block after the state load (its output
/// events); the others at the load, and a block after it adds nothing.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.event.param_gesture_begin, clap.event.param_gesture_end, clap.event.param_value, vst3.IComponentHandler.beginEdit, vst3.IComponentHandler.performEdit, vst3.IComponentHandler.endEdit, vst2.audioMaster.BeginEdit, vst2.audioMaster.Automate, vst2.audioMaster.EndEdit
pub fn a_gesture_is_reported_in_order<F: Format, H: Hosting<F>>() {
    let (loaded, ear) = H::load_hearing();
    let mut a = activate(loaded, BLOCK);
    // What the setup itself reported is not the witness.
    H::reported(&mut a, &ear, 0);
    select::<F, _>(
        &mut H::shell(a.controller_mut()),
        if F::SURFACE.selects_editor {
            spec::EDITOR_TIDY
        } else {
            0
        },
        spec::NOTICE_GESTURE_ON_LOAD,
    );
    let got = H::reported(&mut a, &ear, gesture_edits().len());
    assert_eq!(got, gesture_edits(), "the gesture, in order");

    // One load is one gesture: nothing more arrives from a quiet block.
    let more = H::reported(&mut a, &ear, 0);
    assert_eq!(more, [], "the gesture is reported once");
}

/// The document-state notice (`spec::NOTICE_DOCUMENT_STATE`) is read by the AU
/// alone: a state load that selects it raises nothing in a format that has
/// notices, neither a request nor an edit, and the load is accepted (the plugin
/// refuses a notice it does not know). The AU's reading of it is
/// `tutti-au-host`'s `au_project_state` suite.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn the_document_state_notice_raises_nothing<F: Format, H: Hosting<F>>() {
    if !F::SURFACE.notices {
        return;
    }
    let mut a = active_in::<F, H>(Mode::Tag);
    let main = main_thread();
    let taken = |a: &mut _| {
        let mut c = H::shell(a);
        let (mut requests, mut edits) = (Vec::new(), Vec::new());
        c.driven().take_requests(main, &mut requests);
        c.edit_passes().take_reported_edits(main, &mut edits);
        (requests, edits)
    };
    // What the setup itself raised is not the witness.
    taken(a.controller_mut());
    select::<F, _>(
        &mut H::shell(a.controller_mut()),
        if F::SURFACE.selects_editor {
            spec::EDITOR_TIDY
        } else {
            0
        },
        spec::NOTICE_DOCUMENT_STATE,
    );
    a.silent(BLOCK);
    let (requests, edits) = taken(a.controller_mut());
    assert_eq!((requests, edits), (vec![], vec![]), "nothing is raised");
}

/// A host's gesture toward a plugin parameter reaches the plugin as the format
/// defines it: VST3 tells a helper parameter's controller `beginEditFromHost`,
/// each value, `endEditFromHost`, in that order, and an automatable parameter
/// nothing; CLAP and VST2 define no host gesture, so the plugin keeps no list
/// to post to.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IEditControllerHostEditing.beginEditFromHost, vst3.IEditControllerHostEditing.endEditFromHost, vst3.IEditController.setParamNormalized, au.select.AUEventListenerNotify
pub fn a_host_gesture_reaches_the_plugin_as_the_format_defines<
    F: Format,
    H: Hosting<F, L = F::L>,
>() {
    use tutti_plugin_types::ParamEdit;
    let mut a = active_in::<F, H>(Mode::Tag);
    let main = main_thread();
    let helper = spec::HELPER_ID;
    let level = Param::Level.id();
    match F::SURFACE.host_gesture {
        spec::HostGesture::None => {
            assert!(
                a.controller().plugin().host_edits().is_none(),
                "{}: the format defines no host gesture, so there is no list to post to",
                F::NAME
            );
        }
        spec::HostGesture::Helper => {
            let list = a
                .controller()
                .plugin()
                .host_edits()
                .expect("the format defines a host gesture")
                .clone();
            for edit in [
                ParamEdit::Begin(helper),
                ParamEdit::change(helper, Normalized::of(0.25)),
                ParamEdit::change(helper, Normalized::of(0.75)),
                ParamEdit::End(helper),
                // An automatable parameter: VST3 defines no host gesture for it.
                ParamEdit::Begin(level),
                ParamEdit::change(level, Normalized::of(0.5)),
                ParamEdit::End(level),
            ] {
                list.post(edit);
            }
            a.controller_mut().flush_edits(main);
            let t = transcript::<F, _>(&mut ThroughController(a.controller_mut()));
            let heard: Vec<_> = t
                .events
                .iter()
                .filter(|e| matches!(e.kind, Kind::HostBegin | Kind::HostValue | Kind::HostEnd))
                .map(|e| (e.kind, e.id, e.value))
                .collect();
            let id = helper.get();
            assert_eq!(
                heard,
                [
                    (Kind::HostBegin, id, 0.0),
                    (Kind::HostValue, id, 0.75),
                    (Kind::HostEnd, id, 0.0),
                ],
                "{}: begin, the latest value, end on the helper, and nothing for `level`",
                F::NAME
            );
        }
        spec::HostGesture::Notified => {
            // The notifications go to every listener of the unit, the plugin's own
            // view among them; the plugin has no view here, so the case is that the
            // format keeps the list its notifications are drained from.
            assert!(
                a.controller().plugin().host_edits().is_some(),
                "{}: the format defines a host gesture, so the plugin keeps a list to post to",
                F::NAME
            );
        }
    }
}

/// State round-trips what the plugin persists.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.state.save, clap.ext.state.load, clap.stream.istream.read, clap.stream.ostream.write, vst3.IComponent.getState, vst3.IComponent.setState, vst3.IBStream.read, vst3.IBStream.write, vst2.eff.GetChunk, vst2.eff.SetChunk, au.prop.ClassInfo
pub fn state_round_trip<F: Format, H: Hosting<F, L = F::L>>() {
    let mut loaded = H::load();
    write(&mut loaded, Param::Level, 0.75);
    write(&mut loaded, Param::Aux, 0.5);
    let saved = save(&mut loaded);
    write(&mut loaded, Param::Level, 0.125);
    write(&mut loaded, Param::Aux, 0.0);
    restore(&mut loaded, &saved);
    assert_reads::<F>(read(&loaded, Param::Level), 0.75, "level");
    assert_reads::<F>(read(&loaded, Param::Aux), 0.5, "aux");
}

/// A parameter written to a loaded plugin reaches its audio at the first block.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn loaded_write_reaches_the_audio<F: Format, H: Hosting<F, L = F::L>>() {
    let mut loaded = H::load();
    set_mode::<F, _>(&mut loaded, Mode::Level);
    write(&mut loaded, Param::Level, 0.75);
    let out = activate(loaded, BLOCK).silent(BLOCK);
    assert!(out[0].iter().all(|&v| v == 0.75), "got {:?}", &out[0][..4]);
}

/// A parameter written to a loaded plugin and saved before it ever renders is
/// stated by the save (in its bytes or beside them as pending); a restore of
/// that save reads it back and renders it.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn loaded_write_survives_a_save<F: Format, H: Hosting<F, L = F::L>>() {
    let mut loaded = H::load();
    set_mode::<F, _>(&mut loaded, Mode::Level);
    write(&mut loaded, Param::Level, 0.75);
    let saved = save(&mut loaded);
    let mut other = H::load();
    restore(&mut other, &saved);
    assert_eq!(read(&other, Param::Level), Some(0.75), "read");
    let out = activate(other, BLOCK).silent(BLOCK);
    assert!(out[0].iter().all(|&v| v == 0.75), "got {:?}", &out[0][..4]);
}

/// A reopen is a fresh instance of the same plugin, from the same file: its
/// identity, its defaults and nothing of the one it came from, which it leaves
/// as it was; and it renders.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
// Not covered: a reopen that carries the original's state over (`reopen` takes
// `&self`, and saving a state takes `&mut`, so the impl cannot write one); the fresh-
// default read is what would catch it.
pub fn reopen_is_a_fresh_instance<F: Format, H: Hosting<F, L = F::L>>()
where
    F::L: Reopen,
{
    let mut loaded = H::load();
    write(&mut loaded, Param::Level, 0.75);
    let mut fresh = loaded.reopen(main_thread()).expect("reopens");
    assert_eq!(fresh.info(), loaded.info(), "the same plugin");
    let (_, default) = Param::ALL[0];
    assert_eq!(Param::ALL[0].0, Param::Level);
    assert_eq!(read(&fresh, Param::Level), Some(default), "the fresh one");
    assert_eq!(read(&loaded, Param::Level), Some(0.75), "the original");
    set_mode::<F, _>(&mut fresh, Mode::Level);
    let out = activate(fresh, BLOCK).silent(BLOCK);
    assert!(
        out[0].iter().all(|&v| f64::from(v) == default),
        "got {:?}",
        &out[0][..4]
    );
}

/// Bytes that are not the plugin's state leave it working, with the level it held.
///
/// The level and the mode go in through the state, so they sit in the component
/// itself: a host that carries a later write to the component's first block
/// cannot hide a plugin that loses them on a refusal.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn corrupt_state_leaves_plugin_usable<F: Format, H: Hosting<F, L = F::L>>() {
    let mut loaded = H::load();
    set_mode::<F, _>(&mut loaded, Mode::Level);
    set_level::<F, _>(&mut loaded, 0.75);
    let _refused = loaded.load_state(
        main_thread(),
        b"not the plugin's state",
        tutti_plugin_types::StateUse::Project,
    );
    assert_eq!(read(&loaded, Param::Level), Some(0.75));
    let out = activate(loaded, BLOCK).silent(BLOCK);
    assert!(out[0].iter().all(|&v| v == 0.75), "got {:?}", &out[0][..4]);
}

/// Halves of two activations do not rejoin.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn halves_of_two_activations_are_stuck<F: Format, H: Hosting<F>>() {
    let p = prepare(RATE, BLOCK, FloatWidth::F32);
    let Activation {
        processor: pa,
        controller: ca,
        ..
    } = H::load()
        .activate(main_thread(), p)
        .map_err(|r| r.reason)
        .expect("first");
    let Activation {
        processor: pb,
        controller: cb,
        ..
    } = H::load()
        .activate(main_thread(), p)
        .map_err(|r| r.reason)
        .expect("second");
    let stuck = <H::L as Loaded>::deactivate(main_thread(), pa, cb);
    assert!(stuck.is_err(), "halves of two activations joined");
    drop((stuck, pb, ca));
}

/// A plugin that declares 64-bit processing reports both widths before
/// activation, a 64-bit request settles on 64-bit, a 32-bit request is never
/// raised, and the activation at the settled width renders.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn widths_report_the_declared_precision<F: Format, H: Hosting<F>>() {
    let mut loaded = H::load();
    let widths = loaded.widths(main_thread());
    assert!(
        widths.accepts(FloatWidth::F64),
        "the shared plugin declares 64-bit audio: widths {widths:?}"
    );
    assert!(widths.accepts(FloatWidth::F32), "every plugin takes 32-bit");
    assert_eq!(
        H::descriptor(&loaded).widths,
        Some(spec::WIDTHS),
        "the loaded plugin's descriptor carries its widths, as the scan record does"
    );
    let settled = widths.negotiate(FloatWidth::F64);
    assert_eq!(settled, FloatWidth::F64);
    assert_eq!(widths.negotiate(FloatWidth::F32), FloatWidth::F32);
    let mut a = Active::activate(loaded, prepare(RATE, BLOCK, settled))
        .unwrap_or_else(|(_, why)| panic!("activation at {settled:?} refused: {why:?}"));
    let ins = [vec![0.0f64; BLOCK], vec![0.0f64; BLOCK]];
    a.render(&ins, BLOCK, &ProcessContext::new());
}

/// 64-bit audio carries the same arithmetic, at 64 bits: 0.1 is not exact in 32.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn f64_carries_same_audio<F: Format, H: Hosting<F, L = F::L>>() {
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
pub fn overflowing_log_fails_the_oracle<F: Format, H: Hosting<F, L = F::L>>() {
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
pub fn process_does_not_allocate<F: Format, H: Hosting<F, L = F::L>>() {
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

/// The last handle dropped off the main thread does not close the plugin
/// there: its close waits for the owner's main-thread tick and runs on the
/// thread that loaded it, and nothing is stranded.
///
/// The plugin is told through its state to record its close (the thread that
/// closed it against the thread that created it), the only witness once it is
/// gone.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn the_last_handle_dropped_off_the_main_thread_closes_on_the_main_thread<
    F: Format,
    H: Hosting<F, L = F::L>,
>()
where
    F::L: 'static,
{
    let record = close_record_path();
    let _ = std::fs::remove_file(&record);
    let (work, handle) = tutti_plugin_types::MainWork::new();
    let mut loaded = F::load_with(&handle);
    loaded
        .load_state(
            main_thread(),
            &state_with_fault::<F>(spec::FAULT_RECORD_CLOSE),
            tutti_plugin_types::StateUse::Project,
        )
        .expect("the plugin takes its configuration");
    let stranded = tutti_plugin_types::MainWork::stranded();

    std::thread::spawn(move || drop(loaded))
        .join()
        .expect("the drop does not panic");
    assert!(
        !record.exists(),
        "the plugin closed before the main thread ran"
    );

    assert!(
        work.run(main_thread()) > 0,
        "the close was handed to the collector"
    );
    let closed = std::fs::read(&record).expect("the plugin recorded its close");
    let _ = std::fs::remove_file(&record);
    assert_eq!(
        closed,
        [CLOSED_ON_CREATOR],
        "the plugin closed on the thread that loaded it"
    );
    assert_eq!(
        tutti_plugin_types::MainWork::stranded(),
        stranded,
        "nothing stranded"
    );
}
