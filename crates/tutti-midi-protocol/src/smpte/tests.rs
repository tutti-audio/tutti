use super::*;

/// **MTC's two-bit code names 24, 25, 29.97 drop-frame and 30 (M1 p.53)**: the
/// code reads back to the rate and the rate to its code, only the low two bits
/// are read, each converts to the timecode rate of the same speed and back, and
/// a code's frame field wraps at the labels of its rate.
#[test]
fn the_mtc_code_is_the_two_bit_field_of_the_spec() {
    let table = [
        (0u8, MtcRate::Fps24, SmpteFrameRate::Fps24, 24),
        (1, MtcRate::Fps25, SmpteFrameRate::Fps25, 25),
        (2, MtcRate::Fps2997Df, SmpteFrameRate::Fps2997Df, 30),
        (3, MtcRate::Fps30, SmpteFrameRate::Fps30, 30),
    ];
    for (code, rate, smpte, labels) in table {
        assert_eq!(MtcRate::masked(code), rate);
        assert_eq!(MtcRate::masked(code | 0x7C), rate);
        assert_eq!(rate.code(), code);
        assert_eq!(MtcRate::ALL[code as usize], rate);
        assert_eq!(rate.labels_per_second(), labels);
        assert_eq!(SmpteFrameRate::from(rate), smpte);
        assert_eq!(MtcRate::try_from(smpte), Ok(rate));
    }
}

/// **MTC has no code for the seven other rates**: each is refused, carrying the
/// rate it was asked for.
#[test]
fn a_rate_without_an_mtc_code_is_refused_with_itself() {
    let coded = MtcRate::ALL.map(MtcRate::frame_rate);
    let uncoded = SmpteFrameRate::ALL
        .into_iter()
        .filter(|rate| !coded.contains(rate))
        .collect::<Vec<_>>();
    assert_eq!(uncoded.len(), 7);
    for rate in uncoded {
        assert_eq!(MtcRate::try_from(rate), Err(NoMtcRate(rate)), "{rate:?}");
    }
}
