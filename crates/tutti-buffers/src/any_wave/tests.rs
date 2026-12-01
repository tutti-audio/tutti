use super::*;
use crate::{ChannelLayout, I24, Interleaved};

fn stereo<S: Sample>(frames: &[S]) -> Wave<S> {
    Wave::from_interleaved(
        SampleRate::SR_48K,
        Interleaved::new(frames, ChannelLayout::STEREO).unwrap(),
    )
}

/// Every variant reports the format of the sample it holds.
#[test]
fn format_is_the_samples_format_for_every_variant() {
    macro_rules! check {
        ($($t:ty),*) => {$(
            let any = AnyWave::from(Wave::<$t>::new(1, SampleRate::SR_48K));
            assert_eq!(any.format(), <$t as Sample>::FORMAT);
        )*};
    }
    check!(i8, i16, I24, i32, u8, u16, u32, f32, f64);
}

/// The shared accessors answer the wrapped wave's.
#[test]
fn accessors_answer_the_wrapped_wave() {
    let wave = stereo(&[0.5f32, -0.5, 0.25, -0.25]);
    let any = AnyWave::from(wave.clone());
    assert_eq!(any.channels(), 2);
    assert_eq!(any.frames(), Samples::new(2));
    assert_eq!(any.sample_rate(), SampleRate::SR_48K);
    assert_eq!(any.channel_set(), wave.channel_set());
}

/// Converting to the held format keeps every sample exactly, and so do the rate and speakers.
#[test]
fn into_wave_at_the_held_format_is_the_identity() {
    let wave = stereo(&[i16::MIN, -1, 0, i16::MAX]);
    assert_eq!(AnyWave::from(wave.clone()).into_wave::<i16>(), wave);
}

/// Converting to the held format moves the wave: its planes are the same allocation.
#[test]
fn into_wave_at_the_held_format_moves_the_planes() {
    let wave = stereo(&[i16::MIN, -1, 0, i16::MAX]);
    let before = wave.channel(0).samples().as_ptr();
    let back = AnyWave::from(wave).into_wave::<i16>();
    assert_eq!(back.channel(0).samples().as_ptr(), before);
}

/// A narrowing conversion follows `Sample`'s rule: scale by `2^(n-1)`, round half to even, clip.
#[test]
fn into_wave_narrows_by_the_sample_rule() {
    let any = AnyWave::from(stereo(&[1.0f32, -1.0, 0.5, 2.0]));
    let narrow = any.into_wave::<i16>();
    assert_eq!(narrow.channel(0).samples(), &[i16::MAX, 16_384]);
    assert_eq!(narrow.channel(1).samples(), &[i16::MIN, i16::MAX]);
    assert_eq!(narrow.sample_rate(), SampleRate::SR_48K);
}

/// Widening an integer is exact: the value shifts left by the width difference.
#[test]
fn into_wave_widens_integers_exactly() {
    let wide = AnyWave::from(stereo(&[0x1234i16, -2])).into_wave::<i32>();
    assert_eq!(wide.channel(0).samples(), &[0x1234_0000]);
    assert_eq!(wide.channel(1).samples(), &[-0x2_0000]);
}

/// The exact take names the format held and the format asked for.
#[test]
fn a_wrong_exact_take_names_both_formats() {
    let any = AnyWave::from(stereo(&[0.0f32, 0.0]));
    let err = Wave::<i16>::try_from(any.clone()).unwrap_err();
    assert_eq!(
        err,
        WrongFormat {
            expected: SampleFormat::I16,
            found: SampleFormat::F32
        }
    );
    assert_eq!(Wave::<f32>::try_from(any).unwrap().len(), Samples::new(1));
}
