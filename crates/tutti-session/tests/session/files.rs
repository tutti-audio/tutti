//! Sound files, loaded and streamed with the sample type of the session.

use std::f64::consts::TAU;
use std::io::{self, Cursor};

use crate::TestSample;
use crate::support::{TestId, loaded, mono_sound, session, to_f32};
use tutti_session::tutti_export::{
    AiffOptions, AiffSampleFormat, ExportOptions, Mp3Options, VorbisOptions, WavOptions,
    WavSampleFormat,
};
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_stream::{
    AiffSource, ClipSource, Mp3Source, VorbisSource, WavSource,
};
use tutti_session::tutti_timeline::At;
use tutti_session::{
    ClipConfig, ClipControls, ClipSound, ExportConfig, Key, Offline, Session, Speakers, clip, wire,
};
use tutti_units::Beat;

/// Half a second.
const FRAMES: usize = 24_000;

/// A 440 Hz tone at 48 kHz.
fn tone(frame: usize) -> f32 {
    (0.5 * (TAU * 440.0 * frame as f64 / 48_000.0).sin()) as f32
}

/// A session whose song is `sound`.
fn song(
    sound: ClipSound<TestSample>,
) -> (Session<TestId, TestSample>, Offline<TestId, TestSample>) {
    let (session, offline) = session();
    let key: Key<ClipControls<TestSample>, TestId> = Key::new(TestId::Other(1));
    let config = ClipConfig::new(sound, Beat::ZERO);
    session
        .patch((clip(key, config), wire(key, Speakers)))
        .unwrap();
    (session, offline)
}

/// The tone as a file of `options`.
fn file(options: ExportOptions) -> Vec<u8> {
    let values: Vec<f32> = (0..FRAMES).map(tone).collect();
    let audio = mono_sound(SampleRate::HZ_48000, &values);
    let (_session, offline) = song(ClipSound::from(audio));
    // Half a second at 120 beats a minute.
    let config = ExportConfig::new(options, Beat::ZERO..Beat::new(1.0));
    let written = offline.export(config, Cursor::new(Vec::new())).wait();
    written.unwrap().0.into_inner()
}

/// Loads and streams the file that `open` reads, and compares what is heard with the tone.
fn assert_is_read<S>(bytes: Vec<u8>, open: fn(Cursor<Vec<u8>>) -> io::Result<S>, tolerance: f32)
where
    S: ClipSource<TestSample, Error: Send + Sync> + Send + 'static,
{
    let (session, _offline) = session();
    let source = open(Cursor::new(bytes.clone())).unwrap();
    let in_memory = session.load(source).wait().unwrap();
    assert_eq!(loaded(&in_memory).as_planes().plane(0).len(), FRAMES);
    let streamed = session
        .stream(move || open(Cursor::new(bytes.clone())))
        .wait()
        .unwrap();
    for sound in [in_memory, streamed] {
        let (session, mut offline) = song(sound);
        session.transport().play(At::NextBlock).unwrap();
        let mut heard = Vec::new();
        offline.render(Samples::new(FRAMES), |block| {
            heard.extend(to_f32(block.plane(0)));
        });
        // The ends of a lossy file are less exact.
        for (frame, &value) in heard.iter().enumerate().take(FRAMES - 2_000).skip(2_000) {
            let expected = tone(frame);
            assert!(
                (value - expected).abs() <= tolerance,
                "frame {frame} is {value}, not {expected}"
            );
        }
    }
}

#[test]
fn a_wav_file_of_32_bit_floats_is_loaded_and_streamed() {
    let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
    let open = |file| WavSource::new(file).map_err(io::Error::other);
    assert_is_read(file(options), open, 1e-6);
}

#[test]
fn an_aiff_file_of_32_bit_floats_is_loaded_and_streamed() {
    let options = ExportOptions::new(AiffOptions::new(AiffSampleFormat::F32));
    let open = |file| AiffSource::new(file).map_err(io::Error::other);
    assert_is_read(file(options), open, 1e-6);
}

#[test]
fn an_mp3_file_is_loaded_and_streamed() {
    let options = ExportOptions::new(Mp3Options::new());
    let open = |file| Mp3Source::new(file).map_err(io::Error::other);
    assert_is_read(file(options), open, 0.03);
}

#[test]
fn an_ogg_file_is_loaded_and_streamed() {
    let options = ExportOptions::new(VorbisOptions::new());
    let open = |file| VorbisSource::new(file).map_err(io::Error::other);
    assert_is_read(file(options), open, 0.03);
}
