//! Every input element of an AU is staged and answered from its own channels, in
//! process, through AUMultiChannelMixer (8 input elements of 2 channels, so a
//! flat 16-channel input).
//!
//! The mixer sums its input elements at the volumes written below, so the output
//! of a block is the analytic sum of the elements' DC levels: an element that
//! reached the wrong pull, or none, changes the figure.
//!
//! The suite runs in the area binary, whose allocator aborts on an allocation
//! inside a realtime scope, so every render here is also an allocation check.

use tutti_au_host::BusDirection;
use tutti_au_host::parameters::{self, ParamAddress};
use tutti_rt::Mutex;

use crate::support::au::Au;
use crate::support::corpus::{MULTI_CHANNEL_MIXER, render, silence};

/// Serializes AU instantiation across these tests.
static AU_LOCK: Mutex<()> = Mutex::new(());

const RATE: tutti_units::SampleRate = tutti_units::SampleRate::SR_48K;
const BLOCK: u32 = 64;

/// Blocks rendered per figure: the mixer ramps a volume it was just given over
/// 1200 frames (25 ms at 48 kHz, linear), so the last block is read well past it:
/// 64 blocks of 64 frames put its first frame at 4032.
const BLOCKS: usize = 64;

/// Channels in the mixer's flat input: 8 elements of stereo.
const INPUT_CHANNELS: usize = 16;

/// `kMultiChannelMixerParam_Volume`, on each input element and on the output.
const VOLUME: u32 = 0;

/// The mixer, initialized, with every input element's volume and the output
/// volume written to unity.
fn unity_mixer() -> Au {
    let au = MULTI_CHANNEL_MIXER.open(RATE, BLOCK);
    let unit = au.unit().clone();
    for element in 0..8 {
        let address = ParamAddress::on_bus(BusDirection::Input, element);
        parameters::set_at(&unit, address, VOLUME, 1.0).expect("an input element's volume");
    }
    parameters::set_at(
        &unit,
        ParamAddress::on_bus(BusDirection::Output, 0),
        VOLUME,
        1.0,
    )
    .expect("the output volume");
    au
}

/// `channels` planes of `BLOCK` frames, each plane the DC level of its element
/// in `levels` (`(element, level)`: the element's two channels), zero elsewhere.
fn dc_planes(channels: usize, levels: &[(usize, f32)]) -> Vec<Vec<f32>> {
    let mut planes = silence(channels, BLOCK as usize);
    for &(element, level) in levels {
        for plane in &mut planes[2 * element..2 * element + 2] {
            plane.fill(level);
        }
    }
    planes
}

/// The stereo output of the last of [`BLOCKS`] blocks of `input`.
fn mixed(au: &mut Au, input: &[Vec<f32>]) -> Vec<Vec<f32>> {
    let mut output = silence(2, BLOCK as usize);
    for _ in 0..BLOCKS {
        render(au, input, &mut output, BLOCK).expect("a block renders");
    }
    output
}

/// Every sample of both output channels is `want`.
fn assert_level(output: &[Vec<f32>], want: f32, what: &str) {
    for (ch, plane) in output.iter().enumerate() {
        for (frame, &sample) in plane.iter().enumerate() {
            assert!(
                (sample - want).abs() < 1e-3,
                "{what}: channel {ch} frame {frame} is {sample}, want {want}"
            );
        }
    }
}

/// Element 0 at DC 0.25 and element 1 at DC 0.5, in one flat 16-channel input:
/// each element's pull is answered from its own two channels, so the mixer, at
/// unity, outputs the sum 0.75.
///
/// Spec: tutti.process.au#1, tutti.process.au#8
#[test]
fn each_element_is_answered_from_its_own_channels() {
    let _g = AU_LOCK.lock();
    let mut au = unity_mixer();
    assert_eq!(au.num_inputs() as usize, INPUT_CHANNELS);

    let input = dc_planes(INPUT_CHANNELS, &[(0, 0.25), (1, 0.5)]);
    assert_level(&mixed(&mut au, &input), 0.75, "elements 0 and 1");
}

/// With no planes past element 0's, element 1 is answered with silence, so the
/// output is element 0's level alone.
///
/// Spec: tutti.process.au#3, tutti.ports.au#2
#[test]
fn an_unwired_element_is_answered_with_silence() {
    let _g = AU_LOCK.lock();
    let mut au = unity_mixer();

    let input = dc_planes(2, &[(0, 0.25)]);
    assert_level(&mixed(&mut au, &input), 0.25, "element 0 alone");
}

/// Element 1's samples never reach element 0's pull: fed alone, the output is
/// element 1's own level, not twice it.
///
/// Spec: tutti.process.au#1
#[test]
fn element_one_never_reaches_element_zeros_pull() {
    let _g = AU_LOCK.lock();
    let mut au = unity_mixer();

    let input = dc_planes(INPUT_CHANNELS, &[(1, 0.5)]);
    assert_level(&mixed(&mut au, &input), 0.5, "element 1 alone");
}
