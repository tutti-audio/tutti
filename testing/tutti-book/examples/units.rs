//! Units: two tones a perfect fifth apart, one in each ear, written to a FLAC file.
//!
//! ```text
//! cargo run -p tutti-book --example units -- <dir>
//! ```

use std::path::Path;

// ANCHOR: imports
use futures_lite::future::block_on;
use std::future::IntoFuture as _;
use tutti::nodes::{OscillatorConfig, OscillatorWave};
use tutti::{
    Amplitude, Bipolar, Bounce, Cents, Db, Hz, MainOutput, Mention, NodeDecl, SampleRate, Samples,
    Seconds, Session, ToFile,
};
// ANCHOR_END: imports

// ANCHOR: units
/// The left tone and the one a perfect fifth above it.
fn pitches() -> (Hz, Hz) {
    let left = Hz::new(220.0);
    // A fifth is 700 cents, and cents become a pitch ratio by name.
    let right = left * Cents::new(700.0).to_pitch_ratio();
    (left, right)
}

/// Each tone's loudness: 12 dB below full scale.
fn level() -> Amplitude {
    Db::new(-12.0).to_amplitude()
}

/// How long the bounce runs, and the frames that makes at a rate.
fn length() -> Seconds {
    Seconds::new(2.0)
}

fn frames(rate: SampleRate) -> Samples {
    length().to_samples_floor(rate)
}
// ANCHOR_END: units

// ANCHOR: checked
/// The session's rate, taken from a number that might not be one.
fn rate() -> Result<SampleRate, &'static str> {
    // A checked unit answers `None` for a value out of range; it never clamps.
    assert!(Bipolar::new(1.5).is_none());
    SampleRate::new(48_000.0).ok_or("a sample rate is positive and finite")
}
// ANCHOR_END: checked

// ANCHOR: session
/// A session whose left channel plays the low tone and whose right plays the fifth.
fn two_tones() -> Result<Session, Box<dyn std::error::Error>> {
    // No sound card: the session renders when we ask it to.
    let mut session = Session::builder().sample_rate(rate()?).build()?;
    let (left, right) = pitches();

    session
        .patch((
            NodeDecl::new(
                "low",
                OscillatorConfig::new(OscillatorWave::Sine)
                    .frequency(left)
                    .level(level()),
            ),
            NodeDecl::new(
                "high",
                OscillatorConfig::new(OscillatorWave::Sine)
                    .frequency(right)
                    .level(level()),
            ),
            // One tone in each ear.
            Mention::new("low").output(0).connect(MainOutput::input(0)),
            Mention::new("high").output(0).connect(MainOutput::input(1)),
        ))
        .expect("the patch declares every key it names");
    Ok(session)
}
// ANCHOR_END: session

// ANCHOR: main
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    std::fs::create_dir_all(&dir)?;
    let path = Path::new(&dir).join("units.flac");

    let mut session = two_tones()?;
    let bounce = Bounce::new().range(Seconds::new(0.0)..length());
    let rendering = session.bounce(bounce.main_output(ToFile::new(&path)))?;
    let rendered = block_on(rendering.into_future());
    session.apply(rendered)?;

    println!(
        "wrote {} frames to {}",
        frames(rate()?).get(),
        path.display()
    );
    Ok(())
}
// ANCHOR_END: main

#[cfg(test)]
mod tests {
    use super::*;
    use tutti::ToMemory;

    /// The bounce of both tones, in memory.
    fn render() -> tutti::Wave {
        let mut session = two_tones().unwrap();
        let bounce = Bounce::new().range(Seconds::new(0.0)..length());
        let rendering = session.bounce(bounce.main_output(ToMemory::new())).unwrap();
        session
            .apply(block_on(rendering.into_future()))
            .unwrap()
            .into_main_output()
    }

    /// One channel after the connection's fade-in: its second half.
    fn settled(wave: &tutti::Wave, channel: usize) -> &[f32] {
        &wave.channel(channel).samples()[wave.len().get() / 2..]
    }

    #[test]
    fn each_channel_peaks_at_its_level_in_decibels() {
        let wave = render();
        let expected = 10f32.powf(-12.0 / 20.0);
        for channel in 0..2 {
            let peak = settled(&wave, channel)
                .iter()
                .copied()
                .map(f32::abs)
                .fold(0.0, f32::max);
            assert!((peak - expected).abs() < 1e-3, "channel {channel}: {peak}");
        }
    }

    #[test]
    fn the_right_channel_is_a_perfect_fifth_above_the_left() {
        let wave = render();
        // A sine crosses zero twice a cycle: the crossings over the settled
        // second give the frequency.
        let hertz = |channel| {
            let x = settled(&wave, channel);
            let crossings = x.windows(2).filter(|w| w[0] * w[1] < 0.0).count();
            crossings as f64 / 2.0 / (x.len() as f64 / 48_000.0)
        };
        let fifth = 220.0 * 2f64.powf(7.0 / 12.0);
        assert!((hertz(0) - 220.0).abs() < 1.0, "left {}", hertz(0));
        assert!((hertz(1) - fifth).abs() < 1.0, "right {}", hertz(1));
    }

    #[test]
    fn two_seconds_at_48k_is_96000_frames() {
        assert_eq!(frames(SampleRate::SR_48K), Samples::new(96_000));
        assert_eq!(render().len(), Samples::new(96_000));
    }

    #[test]
    fn a_checked_unit_refuses_an_out_of_range_value() {
        assert!(Bipolar::new(1.5).is_none());
        assert!(SampleRate::new(0.0).is_none());
        assert!(SampleRate::new(f64::NAN).is_none());
    }
}
