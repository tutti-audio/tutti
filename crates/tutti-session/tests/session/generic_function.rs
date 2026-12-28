//! An app that is generic over the sample type names `SessionSample` and no other bound.

#[cfg(feature = "export")]
use std::io::Cursor;

use tutti_nodes_filter::{Response, Svf, SvfControls};
use tutti_nodes_gain::{Gain, GainControls};
use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti_session::tutti_buffers::{AudioBuf, ChannelMap};
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_stream::MemorySource;
use tutti_session::tutti_timeline::At;
use tutti_session::{
    ClipConfig, ClipControls, FeedbackConfig, IntoPatch, Key, NoControls, NotesControls, Patch,
    Session, SessionSample, Speakers, clip, feedback, node, notes, wire,
};
use tutti_units::{Amplitude, Beat, Db, Hz, Q};

const TONE: Key<OscillatorControls> = Key::new(1);
const FILTER: Key<SvfControls> = Key::new(2);
const LEVEL: Key<GainControls> = Key::new(3);
const LOOP: Key<NoControls> = Key::new(4);
const NOTES: Key<NotesControls> = Key::new(5);
const DRUMS: u32 = 6;

fn tone<F: SessionSample>() -> Patch<u32, F> {
    node(TONE, OscillatorWave::Saw, |wave| {
        Oscillator::new(*wave, Hz::new(220.0), Amplitude::new(0.1).unwrap())
    })
}

fn song_of_every_node<F: SessionSample>(
    drums: Key<ClipControls<F>>,
    config: ClipConfig<F>,
) -> Patch<u32, F> {
    let filter = node(FILTER, ChannelMap::MONO, |channels| {
        Svf::new(
            *channels,
            Response::LowPass,
            Hz::new(1_000.0),
            Q::BUTTERWORTH,
        )
    });
    let level = node(LEVEL, ChannelMap::MONO, |channels| {
        Gain::new(*channels, Db::new(-6.0))
    });
    let back = feedback(LOOP, FeedbackConfig::new(ChannelMap::MONO));
    (
        (
            tone(),
            filter,
            level,
            back,
            notes(NOTES),
            clip(drums, config),
        ),
        [wire(TONE, FILTER), wire(FILTER, LEVEL)],
        [wire(LEVEL, LOOP), wire(LOOP, Speakers)],
        [wire(LEVEL, Speakers), wire(drums, Speakers)],
    )
        .into_patch()
}

/// Loads a sound, plays, records and, with `export`, writes a file.
fn play_a_song<F: SessionSample>() {
    let (session, mut offline) = Session::builder()
        .sample_type::<F>()
        .offline::<u32>()
        .unwrap();
    let audio = AudioBuf::from_mono(SampleRate::HZ_48000, &[i16::MAX / 2; 4_800]);
    let sound = session.load(MemorySource::new(audio)).wait().unwrap();
    let drums: Key<ClipControls<F>> = Key::new(DRUMS);
    session
        .patch(song_of_every_node(
            drums,
            ClipConfig::new(sound, Beat::ZERO),
        ))
        .unwrap();
    let mut recording = session.record(LEVEL, Beat::ZERO..Beat::new(0.01)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let mut loudest = 0.0_f64;
    offline.render(Samples::new(1_024), |block| {
        for sample in block.plane(0) {
            loudest = loudest.max(sample.to_f64().abs());
        }
    });
    assert!(loudest > 0.1, "{loudest}");
    let recorded = recording.try_next().unwrap();
    assert!(recorded.into_vec().iter().any(|&sample| sample != F::ZERO));

    #[cfg(feature = "export")]
    {
        use tutti_session::ExportConfig;
        use tutti_session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};

        let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
        let config = ExportConfig::new(options, Beat::ZERO..Beat::new(0.5));
        let written = offline.export(config, Cursor::new(Vec::new())).wait();
        let (file, _) = written.unwrap();
        assert!(!file.into_inner().is_empty());
    }
}

#[test]
fn a_function_that_is_generic_over_the_sample_type_plays_both() {
    play_a_song::<f32>();
    play_a_song::<f64>();
}
