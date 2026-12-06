//! A wave held in `i16`, `I24` or `i32` plays as `x / 2^(n-1)` in the voice's
//! float, at the frames, placement and loop the same wave in floats has.
//!
//! The material is an integer ramp with a per-channel offset, so a frame, a
//! channel or a scale that is off shows as a wrong number. Every expectation is
//! the integer over its format's scale; none is another render. Played at the
//! wave's own rate on whole frames, the cubic returns the tap itself.

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, Float, I24, Interleaved, ReadsAs, Sample, Wave};
use tutti_graph_node::Node;
use tutti_node_contract::Direct;
use tutti_sampler::testing::{
    MockTransport, loop_frames, placed_config, placed_source, voice_node,
};
use tutti_sampler::{
    MemorySource, MemorySourceConfig, PlayDirection, Playback, SamplerFloat, VoiceWindow,
};
use tutti_units::{Beat, Bpm, SamplePosition, SampleRate};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 64;
const FRAMES: usize = 4 * BLOCK;

/// Raw value `k` of channel `c` in an `n`-bit format: spread over the range
/// (so the top bits are used) and distinct per frame and channel.
fn raw(bits: u32, c: usize, k: usize) -> i32 {
    let full = 1i32 << (bits - 1);
    let step = full / 2048;
    ((k * 7919 + c * 331) % 2001) as i32 * step - 1000 * step + (k + c) as i32
}

/// The wave of `channels` channels of `FRAMES` frames in format `S`, from raw values.
fn wave<S: Sample>(channels: usize, make: impl Fn(i32) -> S) -> Arc<Wave<S>> {
    let mut data = Vec::new();
    for k in 0..FRAMES {
        for c in 0..channels {
            data.push(make(raw(S::BITS, c, k)));
        }
    }
    let layout = ChannelLayout::from(channels as u16);
    Arc::new(Wave::from_interleaved(
        RATE,
        Interleaved::new(&data, layout).expect("whole frames"),
    ))
}

/// What the integer `v` of an `n`-bit format is in `F`: the spec's `v / 2^(n-1)`.
fn nominal<F: Float>(bits: u32, v: i32) -> F {
    F::from_f64(f64::from(v) / 2f64.powi(bits as i32 - 1))
}

/// `blocks` blocks of `node` under a rolling transport from beat 0, per channel.
fn render<F: SamplerFloat, N: Node<F>>(node: N, blocks: usize) -> Vec<Vec<F>> {
    let mut direct = Direct::<N, F>::with_format(node, RATE, BLOCK);
    let transport = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
    let mut out: Vec<Vec<F>> = Vec::new();
    for _ in 0..blocks {
        direct.block_in(&transport.env(BLOCK, RATE));
        transport.advance(BLOCK as i64, RATE);
        let planes = direct.output();
        if out.is_empty() {
            out = vec![Vec::new(); planes.channels()];
        }
        for (c, lane) in out.iter_mut().enumerate() {
            lane.extend_from_slice(planes.plane(c).samples());
        }
    }
    assert!(
        out.iter().all(|lane| lane.len() == blocks * BLOCK),
        "every block rendered"
    );
    out
}

fn window() -> VoiceWindow {
    VoiceWindow::from(Beat::new(0.0))
}

/// A stereo wave in `S` plays at unity as `raw / 2^(n-1)` in `F`, in a block
/// read and in a frame read.
fn unity_reads_nominal<F: SamplerFloat, S: ReadsAs<F>>(make: impl Fn(i32) -> S + Copy) {
    let wave = wave::<S>(2, make);
    let out = render::<F, _>(placed_source::<F, _>(Arc::clone(&wave), window()), 3);
    for (c, lane) in out.iter().enumerate() {
        for (k, &got) in lane.iter().enumerate() {
            assert_eq!(
                got,
                nominal::<F>(S::BITS, raw(S::BITS, c, k)),
                "channel {c} frame {k}"
            );
        }
    }
    let source = MemorySource::from(
        MemorySourceConfig::new(wave, ChannelLayout::STEREO).expect("stereo places"),
    );
    let mut frame = [F::ZERO; 2];
    for k in [0, 1, 70, FRAMES - 1] {
        source.sample_raw_into(SamplePosition::new(k as f64), &mut frame);
        for (c, &got) in frame.iter().enumerate() {
            assert_eq!(
                got,
                nominal::<F>(S::BITS, raw(S::BITS, c, k)),
                "channel {c} frame {k}"
            );
        }
    }
}

#[test]
fn an_i16_wave_plays_as_its_value_over_2_to_the_15() {
    unity_reads_nominal::<f64, i16>(|v| v as i16);
    unity_reads_nominal::<f32, i16>(|v| v as i16);
}

#[test]
fn an_i24_wave_plays_as_its_value_over_2_to_the_23() {
    unity_reads_nominal::<f64, I24>(I24::of);
    unity_reads_nominal::<f32, I24>(I24::of);
}

#[test]
fn an_i32_wave_plays_as_its_value_over_2_to_the_31_in_f64() {
    unity_reads_nominal::<f64, i32>(|v| v);
}

/// A mono wave is placed on the centre of a stereo frame (both channels) and
/// as it is in a mono one.
#[test]
fn a_mono_integer_wave_places_into_stereo_and_mono() {
    let wave = wave::<i16>(1, |v| v as i16);
    for (width, channels) in [(ChannelLayout::STEREO, 2), (ChannelLayout::MONO, 1)] {
        let source = MemorySource::from(
            MemorySourceConfig::<f64>::new(Arc::clone(&wave), width)
                .expect("a mono wave places")
                .window(window()),
        );
        let out = render::<f64, _>(source, 2);
        assert_eq!(out.len(), channels);
        for lane in &out {
            for (k, &got) in lane.iter().enumerate() {
                assert_eq!(got, nominal::<f64>(16, raw(16, 0, k)), "frame {k}");
            }
        }
    }
}

/// A loop plays frame `start + (p - start) mod (end - start)` once past `end`.
#[test]
fn a_looped_integer_wave_wraps_at_its_end() {
    let wave = wave::<i16>(2, |v| v as i16);
    let config = placed_config::<f64, _>(wave, window()).looped(loop_frames(8, 40, 0));
    let out = render::<f64, _>(MemorySource::from(config), 2);
    for (c, lane) in out.iter().enumerate() {
        for (p, &got) in lane.iter().enumerate() {
            let k = if p < 40 { p } else { 8 + (p - 8) % 32 };
            assert_eq!(
                got,
                nominal::<f64>(16, raw(16, c, k)),
                "channel {c} position {p}"
            );
        }
    }
}

/// A reversed read at position `p` plays frame `len - 1 - p`.
#[test]
fn a_reversed_integer_wave_plays_from_its_last_frame() {
    let wave = wave::<I24>(2, I24::of);
    let play = Playback {
        direction: PlayDirection::Reverse,
        ..Playback::default()
    };
    let node = voice_node(placed_config::<f64, _>(wave, window()), play);
    let out = render::<f64, _>(node, 2);
    for (c, lane) in out.iter().enumerate() {
        for (p, &got) in lane.iter().enumerate() {
            let k = FRAMES - 1 - p;
            assert_eq!(
                got,
                nominal::<f64>(24, raw(24, c, k)),
                "channel {c} position {p}"
            );
        }
    }
}

/// A decoded wave of a format a float reads (its own width, `i16`, `I24`, `i32`) becomes a
/// resident source's config; any other format is refused naming both formats.
#[test]
fn a_config_takes_a_decoded_wave_of_a_format_it_reads_and_refuses_the_rest() {
    use tutti_buffers::{AnyWave, SampleFormat, WrongFormat};
    use tutti_sampler::{MemorySourceConfig, PlaceError};

    let any = |format: SampleFormat| -> AnyWave {
        match format {
            SampleFormat::I16 => Wave::<i16>::new(2, RATE).into(),
            SampleFormat::I24 => Wave::<I24>::new(2, RATE).into(),
            SampleFormat::I32 => Wave::<i32>::new(2, RATE).into(),
            SampleFormat::F32 => Wave::<f32>::new(2, RATE).into(),
            SampleFormat::F64 => Wave::<f64>::new(2, RATE).into(),
            SampleFormat::I8 => Wave::<i8>::new(2, RATE).into(),
            other => panic!("not under test: {other:?}"),
        }
    };
    for format in [
        SampleFormat::I16,
        SampleFormat::I24,
        SampleFormat::I32,
        SampleFormat::F32,
    ] {
        MemorySourceConfig::<f32>::try_from(any(format)).expect("a format a float reads");
    }
    for found in [SampleFormat::F64, SampleFormat::I8] {
        let refused = MemorySourceConfig::<f32>::try_from(any(found))
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            refused,
            PlaceError::Format(WrongFormat {
                expected: SampleFormat::F32,
                found
            })
        );
    }
}

/// A config over a wave alone is as wide as the wave: a 5.1 wave is six channels wide, and a
/// wave with a channel no speaker names is refused with that channel.
#[test]
fn a_config_over_a_wave_alone_is_as_wide_as_the_wave_and_refuses_an_unnamed_channel() {
    use tutti_buffers::{Bed, ChannelTopology, FoldEnd, FoldError, Speaker::*};
    use tutti_sampler::PlaceError;

    let surround = Wave::<f32>::with_topology(Bed::Surround51.topology(), RATE);
    let config = MemorySourceConfig::<f32>::try_from(Arc::new(surround)).expect("5.1 places");
    assert_eq!(
        MemorySource::from(config).channels(),
        ChannelLayout::from(6u16)
    );

    let lfe2 = ChannelTopology::new([FrontLeft, FrontRight, FrontCenter, LowFrequency, Unknown(5)])
        .expect("a topology");
    let refused =
        MemorySourceConfig::<f32>::try_from(Arc::new(Wave::<f32>::with_topology(lfe2, RATE)))
            .map(|_| ())
            .unwrap_err();
    assert_eq!(
        refused,
        PlaceError::Fold(FoldError::Unnamed {
            end: FoldEnd::Source,
            channel: 4
        })
    );
}

/// A source built over an `f32` wave reads an `i16` wave as `x / 2^15` once it is
/// swapped to one, in a block read and from the first frame.
#[test]
fn a_source_swapped_from_a_float_wave_to_an_integer_wave_reads_the_integer_figures() {
    let mut source = placed_source::<f32, _>(wave::<f32>(2, |v| v as f32), window());
    source.set_wave(wave::<i16>(2, |v| v as i16));
    let out = render::<f32, _>(source, 3);
    for (c, lane) in out.iter().enumerate() {
        for (k, &got) in lane.iter().enumerate() {
            assert_eq!(
                got,
                nominal::<f32>(16, raw(16, c, k)),
                "channel {c} frame {k}"
            );
        }
    }
}
