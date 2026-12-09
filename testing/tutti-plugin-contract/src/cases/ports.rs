//! The cases of the host's port buffers: what the host flags, and what it shares.

use super::{BLOCK, active_in, ramp};
use crate::spec::{self, Mode};
use crate::{Active, Format, Hosting, RATE, Render, prepare, set_ports, set_pulls, transcript};
use tutti_buffers::FloatWidth;
use tutti_plugin_types::ProcessContext;

/// An activation whose state selected the port behaviour `ports` (`spec::PORTS_*`)
/// before it was activated, rendering the tag mode.
fn active_with_ports<F: Format, H: Hosting<F>>(ports: u32) -> Active<H::L> {
    let mut loaded = H::load();
    set_ports::<F, _>(&mut H::loaded_shell(&mut loaded), ports);
    Active::activate(loaded, prepare(RATE, BLOCK, FloatWidth::F32))
        .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
}

/// A plugin that raises its output port's silence flag over audio it wrote has
/// that audio passed on: the flag is never trusted over the buffer. The plugin
/// raises it in every block, and the output is the tag mode's `in + tag` all the
/// same. Run for the formats whose shell raises a flag on a buffer (CLAP's
/// `constant_mask`, VST3's `silenceFlags`, AU's `kAudioUnitRenderAction_OutputIsSilence`).
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: tutti.ports.silence#1
pub fn an_output_flag_is_never_trusted_over_the_buffer<F: Format, H: Hosting<F, L = F::L>>() {
    let mut a = active_with_ports::<F, H>(spec::PORTS_RAISE_OUTPUT_FLAG);
    let ins = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
    for block in 0..2 {
        let out = a.render(&ins, BLOCK, &ProcessContext::new());
        for c in 0..2 {
            for i in 0..BLOCK {
                assert_eq!(
                    out[c][i],
                    ins[c][i] + spec::tag(c),
                    "block {block} ch{c} frame {i}"
                );
            }
        }
    }
}

/// An input channel the caller does not feed is silence in a valid buffer and is
/// flagged constant on its port, as the host sent it; a channel the caller feeds
/// is not flagged. CLAP's `constant_mask` is the only input flag the plugin
/// records.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: tutti.ports.silence#1, tutti.ports.unfed#1
pub fn an_unfed_input_channel_is_flagged_constant_over_silence<
    F: Format,
    H: Hosting<F, L = F::L>,
>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    let fed = ramp(BLOCK, 0.25);
    let out = a.render(std::slice::from_ref(&fed), BLOCK, &ProcessContext::new());
    let seen = transcript::<F, _>(&mut H::shell(a.controller_mut())).ports();
    assert_eq!(
        seen.constant_mask, 0b10,
        "only the unfed channel is flagged"
    );
    for i in 0..BLOCK {
        assert_eq!(
            out[0][i],
            fed[i] + spec::tag(0),
            "the fed channel, frame {i}"
        );
        assert_eq!(
            out[1][i],
            spec::tag(1),
            "the unfed channel is silence, frame {i}"
        );
    }
    let both = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
    a.render(&both, BLOCK, &ProcessContext::new());
    let seen = transcript::<F, _>(&mut H::shell(a.controller_mut())).ports();
    assert_eq!(seen.constant_mask, 0, "a fed channel is never flagged");
}

/// A port pair the plugin declares shares one buffer: the plugin's input and
/// output channels are the same memory, the input holds what the caller sent
/// (never what the output held before), the figures are the tag mode's, and the
/// input is not flagged. Without the declaration the buffers are separate.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: tutti.ports.inplace#1
pub fn a_declared_port_pair_shares_one_buffer<F: Format, H: Hosting<F, L = F::L>>() {
    for (ports, aliased) in [(0, 0b00), (spec::PORTS_PAIRED, 0b11)] {
        let mut a = active_with_ports::<F, H>(ports);
        let ins = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
        let out = a.render(&ins, BLOCK, &ProcessContext::new());
        let seen = transcript::<F, _>(&mut H::shell(a.controller_mut())).ports();
        assert_eq!(
            seen.aliased, aliased,
            "channels sharing a buffer, ports {ports}"
        );
        assert_eq!(seen.constant_mask, 0, "a fed input is not flagged");
        for c in 0..2 {
            for i in 0..BLOCK {
                assert_eq!(
                    out[c][i],
                    ins[c][i] + spec::tag(c),
                    "ports {ports} ch{c} frame {i}"
                );
            }
        }
    }
}

/// A pull the host cannot answer is counted in the block's own `ProcessOutput`,
/// which the node reads as its refused input pulls: the unit pulls nine more
/// times than the host keeps answers for, so one pull is refused in each block,
/// and the second block reads one again, not two. Run for the format whose shell
/// pulls its input through a callback (AU); the others ignore the pull state.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: tutti.process.au#1, tutti.process.au#2
pub fn a_pull_past_the_hosts_answers_is_one_refused_pull_per_block<
    F: Format,
    H: Hosting<F, L = F::L>,
>() {
    let mut loaded = H::load();
    set_pulls::<F, _>(&mut H::loaded_shell(&mut loaded), spec::PULLS_PAST_SLOTS);
    let mut a = Active::activate(loaded, prepare(RATE, BLOCK, FloatWidth::F32))
        .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"));
    let ins = [ramp(BLOCK, 0.25), ramp(BLOCK, 0.5)];
    for block in 1..=2 {
        let (_, out) = a.render_out(&ins, BLOCK, &ProcessContext::new());
        assert_eq!(out.input_pulls_refused(), 1, "block {block}");
    }
}
