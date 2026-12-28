//! That an `f64` session computes in `f64` at every place where the app gets or gives sound.

#[cfg(all(feature = "export", feature = "wav"))]
use std::io::Cursor;

use crate::support::{TestId, level, level_node, session};
use tutti_session::tutti_buffers::AudioBuf;
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_stream::MemorySource;
use tutti_session::tutti_timeline::At;
use tutti_session::{ClipConfig, ClipControls, Key, Offline, Speakers, clip, wire};
use tutti_units::Beat;

/// A number that an `f32` cannot tell from 1.
const NOT_AN_F32: f64 = 1.0 + 1.0 / (1_u64 << 40) as f64;

fn render(offline: &mut Offline<TestId, f64>) -> Vec<f64> {
    let mut heard = Vec::new();
    offline.render(Samples::new(64), |block| {
        heard.extend_from_slice(block.plane(0));
    });
    heard
}

#[test]
fn what_is_rendered_and_recorded_is_not_rounded() {
    const { assert!(NOT_AN_F32 as f32 as f64 != NOT_AN_F32) };
    let (session, mut offline) = session();
    session
        .patch((level_node(1, NOT_AN_F32), wire(level(1), Speakers)))
        .unwrap();
    let mut recording = session.record(level(1), Beat::ZERO..).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline), [NOT_AN_F32; 64]);
    assert_eq!(recording.try_next().unwrap().into_vec(), [NOT_AN_F32; 64]);
}

#[test]
fn a_loaded_sound_is_not_rounded() {
    let (session, mut offline) = session();
    let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[NOT_AN_F32; 4_800]);
    let sound = session.load(MemorySource::new(audio)).wait().unwrap();
    let drums: Key<ClipControls<f64>, TestId> = Key::new(TestId::Other(1));
    let config = ClipConfig::new(sound, Beat::ZERO);
    session
        .patch((clip(drums, config), wire(drums, Speakers)))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline), [NOT_AN_F32; 64]);
}

#[cfg(all(feature = "export", feature = "wav"))]
#[test]
fn a_file_of_64_bit_floats_is_not_rounded() {
    use tutti_session::ExportConfig;
    use tutti_session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};
    use tutti_session::tutti_nodes_stream::WavSource;

    let (session, offline) = session();
    session
        .patch((level_node(1, NOT_AN_F32), wire(level(1), Speakers)))
        .unwrap();
    let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F64));
    let config = ExportConfig::new(options, Beat::ZERO..Beat::new(0.01));
    let written = offline.export(config, Cursor::new(Vec::new())).wait();
    let (mut file, _) = written.unwrap();
    file.set_position(0);
    // The export closed its session, so another one reads the file.
    let (reader, _offline) = crate::support::session();
    let sound = reader.load(WavSource::new(file).unwrap()).wait().unwrap();
    let Some(tutti_session::ClipAudio::Float(audio)) = sound.audio() else {
        panic!("{sound:?} is not in memory");
    };
    assert!(
        audio
            .as_planes()
            .plane(0)
            .iter()
            .all(|&sample| sample == NOT_AN_F32)
    );
}
