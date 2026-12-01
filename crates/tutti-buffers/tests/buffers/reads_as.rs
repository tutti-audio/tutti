//! `ReadsAs`: an integer format reads into a float as `x / 2^(n-1)`, exactly
//! where the float's mantissa holds the integer, and a float reads as itself.

use tutti_buffers::{I24, ReadsAs};

fn read<F: tutti_buffers::Float, S: ReadsAs<F>>(x: S) -> F {
    x.read_as()
}

#[test]
fn full_scale_endpoints_are_minus_one_and_one_less_a_step_in_f64() {
    assert_eq!(read::<f64, _>(i16::MIN), -1.0);
    assert_eq!(read::<f64, _>(i16::MAX), 1.0 - 2f64.powi(-15));
    assert_eq!(read::<f64, _>(I24::MIN), -1.0);
    assert_eq!(read::<f64, _>(I24::MAX), 1.0 - 2f64.powi(-23));
    assert_eq!(read::<f64, _>(i32::MIN), -1.0);
    assert_eq!(read::<f64, _>(i32::MAX), 1.0 - 2f64.powi(-31));
}

#[test]
fn full_scale_endpoints_are_exact_in_f32_for_16_and_24_bits() {
    assert_eq!(read::<f32, _>(i16::MIN), -1.0);
    assert_eq!(read::<f32, _>(i16::MAX), 1.0 - 2f32.powi(-15));
    assert_eq!(read::<f32, _>(I24::MIN), -1.0);
    assert_eq!(read::<f32, _>(I24::MAX), 1.0 - 2f32.powi(-23));
}

#[test]
fn a_24_bit_value_reads_into_f32_without_loss() {
    let mut x = I24::MIN.get();
    while x <= I24::MAX.get() {
        let exact = f64::from(x) / f64::from(1 << 23);
        let got = read::<f32, _>(I24::of(x));
        assert_eq!(f64::from(got), exact, "{x}");
        x += 4099;
    }
}

#[test]
fn a_32_bit_value_reads_into_f32_rounded_to_nearest_even() {
    // Above 0.5 the f32 step is 2^-24, which is 128 in units of 2^-31.
    let half = 1i32 << 30;
    let unit = 2f32.powi(-31);
    assert_eq!(read::<f32, _>(half + 64), 0.5, "a tie goes to the even 0.5");
    assert_eq!(
        read::<f32, _>(half + 65),
        0.5 + 128.0 * unit,
        "past the tie goes up"
    );
    assert_eq!(
        read::<f32, _>(half + 128 + 64),
        0.5 + 256.0 * unit,
        "a tie goes to the even"
    );
    assert_eq!(read::<f32, _>(i32::MAX), 1.0, "the top rounds up to 1.0");
}

#[test]
fn a_float_reads_as_itself() {
    assert_eq!(read::<f32, _>(0.3f32).to_bits(), 0.3f32.to_bits());
    assert_eq!(read::<f64, _>(-0.7f64).to_bits(), (-0.7f64).to_bits());
}
