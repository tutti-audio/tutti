//! An app saves a whole project with what `tutti` gives it, and a new session that is made from the
//! file sounds the same.

#![cfg(all(
    feature = "serde",
    feature = "export",
    feature = "wav",
    feature = "soundfont"
))]

use std::convert::Infallible;
use std::io::Cursor;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tutti::buffers::{AudioBuf, ChannelMap};
use tutti::files::MemorySource;
use tutti::midi::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti::midi::midi2::{ChannelVoice, Velocity};
use tutti::midi::utility::TicksPerQuarterNote;
use tutti::midi::{Message, Ump};
use tutti::midi_file::clip::{ConfigurationHeader, SequenceData};
use tutti::midi_file::{Clip, Tick};
use tutti::nodes::clip::{ClipFade, Law, SampleLayout, VocoderSettings};
use tutti::nodes::gain::{Gain as Level, GainControls};
use tutti::nodes::oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti::nodes::soundfont::tutti_soundfont::{Bank, BankLoader};
use tutti::nodes::soundfont::tutti_soundfont_file as file;
use tutti::nodes::soundfont::{SoundFontConfig, SoundFontControls, soundfont_instrument};
use tutti::session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};
use tutti::timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti::timeline::{At, SecondsPerBeat, Segment, TimeMap};
use tutti::units::{
    Amplitude, Beat, BeatDuration, Bpm, Db, Gain, Hz, SampleRate, Samples, Seconds,
};
use tutti::{
    ClipConfig, ClipControls, ClipPitch, ClipTimeline, ConnectionConfig, ExportConfig, ExportTail,
    Key, MidiClipConfig, MidiClipControls, Offline, Session, Speakers, Uncompared, Values, clip,
    midi_clip, node, wire,
};

const DRUMS: Key<ClipControls> = Key::new(1);
const PAD: Key<ClipControls> = Key::new(2);
const MELODY: Key<MidiClipControls> = Key::new(3);
const PIANO: Key<SoundFontControls> = Key::new(4);
const HUM: Key<OscillatorControls> = Key::new(5);
const HUM_LEVEL: Key<GainControls> = Key::new(6);

/// The beats by which the notes are moved in the file, because a file holds none before beat 0.
const NOTES_MOVED: f64 = 4.0;

/// What the app writes. Sounds are files of the app, which it names.
#[derive(Serialize, Deserialize)]
struct Project {
    tempo: TempoMap,
    drums: SavedClip,
    pad: SavedClip,
    melody: SavedNotes,
    piano: SavedInstrument,
    knobs: Values<u32>,
    output: ConnectionConfig,
    export: ExportConfig,
}

#[derive(Serialize, Deserialize)]
struct SavedClip {
    sound: String,
    config: ClipConfig,
}

#[derive(Serialize, Deserialize)]
struct SavedNotes {
    /// A MIDI Clip File.
    notes: Vec<u8>,
    config: MidiClipConfig,
}

#[derive(Serialize, Deserialize)]
struct SavedInstrument {
    bank: String,
    config: SoundFontConfig,
}

/// What a session is made of, before it is saved and after it is loaded.
struct Song {
    tempo: TempoMap,
    drums: (String, ClipConfig),
    pad: (String, ClipConfig),
    melody: (ClipTimeline, MidiClipConfig),
    piano: (String, SoundFontConfig),
}

/// A recording of the app: a second of a tone, whose level says where in it one is.
fn recording(name: &str) -> AudioBuf<f32> {
    let period = match name {
        "drums.wav" => 100.0,
        "pad.wav" => 73.0,
        other => panic!("the app has no recording {other}"),
    };
    let values: Vec<f32> = (0..48_000)
        .map(|frame| {
            let phase = frame as f32 / period * std::f32::consts::TAU;
            phase.sin() * (0.1 + 0.2 * frame as f32 / 48_000.0)
        })
        .collect();
    AudioBuf::from_mono(SampleRate::HZ_48000, &values)
}

/// The bytes of a SoundFont of the app, with one preset: a square wave, 440 Hz on A4.
fn sound_font(name: &str) -> Vec<u8> {
    assert_eq!(name, "squares.sf2");
    let points = (0..200).map(|n| if n % 100 < 50 { 8000 } else { -8000 });
    let points = file::Pcm::new(points.collect::<Vec<i16>>()).unwrap();
    let mut bank = file::Bank::new(file::InfoText::new("Squares").unwrap());
    let sample = bank
        .push_sample(file::Sample {
            name: file::Name::new("square").unwrap(),
            content: file::Content::Pcm(points.looped(50..150).unwrap()),
            sample_rate: 44_000.try_into().unwrap(),
            original_key: NoteNumber::new(69),
            correction: 0,
        })
        .unwrap();
    let instrument = bank
        .push_instrument(file::Instrument {
            name: file::Name::new("square").unwrap(),
            global: None,
            zones: vec![file::InstrumentZone {
                keys: None,
                velocities: None,
                generators: Default::default(),
                sample_generators: file::SampleGenerators {
                    mode: Some(file::SampleMode::Continuous),
                    ..Default::default()
                },
                modulators: Vec::new(),
                sample,
            }],
        })
        .unwrap();
    let mut preset = file::Preset::new(file::Name::new("Square").unwrap(), 0, 0);
    preset.zones.push(file::PresetZone {
        keys: None,
        velocities: None,
        generators: Default::default(),
        modulators: Vec::new(),
        instrument,
    });
    bank.push_preset(preset).unwrap();
    bank.to_vec().unwrap().0
}

fn written() -> Song {
    let tempo = TempoMap::new([
        TempoPoint::step(Beat::ZERO, Bpm::new(120.0).unwrap()),
        TempoPoint::step(Beat::new(2.0), Bpm::new(150.0).unwrap()),
    ])
    .unwrap();

    let fade = ClipFade::new(Seconds::new(0.05), Law::Linear);
    let drums = ClipConfig::new(Beat::new(0.5))
        .with_length(BeatDuration::new(1.5))
        .with_gain(Gain::new(0.8))
        .with_fade_in(fade)
        .with_fade_out(fade)
        .with_layout(SampleLayout::new(Samples::new(48_000)).unwrap());
    // Slower than it was recorded, at its recorded pitch.
    let slower = TimeMap::<Beat>::new([Segment {
        start: BeatDuration::ZERO,
        source: Seconds::ZERO,
        slope: SecondsPerBeat::new(0.35).unwrap(),
    }])
    .unwrap();
    let pad = ClipConfig::new(Beat::new(1.0))
        .with_length(BeatDuration::new(2.0))
        .with_map(slower)
        .with_pitch(ClipPitch::Kept(VocoderSettings::new()));

    // A note that begins a beat before the content start of zero, and one in the song.
    let note = |beat: f64, key: u8, is_on: bool| {
        let key = NoteNumber::new(key).unwrap();
        let voice = if is_on {
            ChannelVoice::note_on(key, Velocity::MAX)
        } else {
            ChannelVoice::note_off(key, Velocity::MAX)
        };
        (
            Beat::new(beat),
            Ump::from(Message::midi2(MidiChannel::MIN, voice)),
        )
    };
    let mut timeline = tutti::midi_file::clip::Timeline::default();
    timeline.packets = vec![
        note(-1.0, 69, true),
        note(0.0, 69, false),
        note(0.25, 76, true),
        note(1.75, 76, false),
    ];
    let notes = ClipTimeline::try_from(&timeline).unwrap();
    let melody = MidiClipConfig::new(Beat::new(0.25)).with_content_start(Beat::new(-1.0));

    let piano = SoundFontConfig {
        channel: Some(MidiChannel::MIN),
        ..SoundFontConfig::default()
    };

    Song {
        tempo,
        drums: ("drums.wav".into(), drums),
        pad: ("pad.wav".into(), pad),
        melody: (notes, melody),
        piano: ("squares.sf2".into(), piano),
    }
}

/// Loads the sounds of `song` into a session of its own, and patches it with `knobs`.
fn open(song: &Song, knobs: Values<u32>) -> (Session, Offline<u32>) {
    let (session, offline) = Session::builder().offline().unwrap();
    session
        .transport()
        .set_tempo(song.tempo.clone(), At::NextBlock)
        .unwrap();

    let drums = session
        .load(MemorySource::new(recording(&song.drums.0)))
        .wait()
        .unwrap()
        .with_name(song.drums.0.as_str());
    // Read from the file while it plays.
    let path = song.pad.0.clone();
    let pad = session
        .stream(move || Ok::<_, Infallible>(MemorySource::new(recording(&path))))
        .wait()
        .unwrap()
        .with_name(song.pad.0.as_str());
    let bank: Arc<Bank> = session
        .load_soundfont(BankLoader::new(sound_font(&song.piano.0)))
        .wait()
        .unwrap();

    let (notes, melody) = song.melody.clone();
    let piano = node(PIANO, (Uncompared(bank), song.piano.1), |settings| {
        soundfont_instrument(settings.1, settings.0.0.clone())
    });
    // A tone that the app has turned down to silence.
    let hum = node(HUM, OscillatorWave::Saw, |wave| {
        Oscillator::new(*wave, Hz::new(110.0), Amplitude::UNITY)
    });
    let hum_level = node(HUM_LEVEL, ChannelMap::MONO, |channels| {
        Level::new(*channels, Db::new(0.0))
    });
    session
        .patch((
            (
                clip(DRUMS, drums, song.drums.1.clone()),
                clip(PAD, pad, song.pad.1.clone()),
                midi_clip(MELODY, notes, melody),
            ),
            (piano, hum, hum_level),
            [wire(DRUMS, Speakers), wire(PAD, Speakers)],
            wire(MELODY, PIANO),
            wire(PIANO, Speakers),
            wire(HUM, HUM_LEVEL),
            wire(HUM_LEVEL, Speakers),
            knobs,
        ))
        .unwrap();
    (session, offline)
}

/// Writes what the session has now.
fn save(session: &Session, song: &Song, output: ConnectionConfig, export: ExportConfig) -> String {
    let saved_clip = |key: Key<ClipControls>| {
        let (sound, config) = session.controls(key).unwrap().now().sound_and_config();
        SavedClip {
            sound: sound.name().expect("the app named it").into(),
            config,
        }
    };
    let (notes, mut config) = session.controls(MELODY).unwrap().now().notes_and_config();
    config.content_start = Beat::new(config.content_start.get() + NOTES_MOVED);
    let project = Project {
        tempo: session.transport().tempo(),
        drums: saved_clip(DRUMS),
        pad: saved_clip(PAD),
        melody: SavedNotes {
            notes: clip_file(&notes),
            config,
        },
        piano: SavedInstrument {
            bank: song.piano.0.clone(),
            config: song.piano.1,
        },
        knobs: session.values(),
        output,
        export,
    };
    serde_json::to_string(&project).unwrap()
}

/// The notes as a MIDI Clip File, all of them moved later.
fn clip_file(notes: &ClipTimeline) -> Vec<u8> {
    // Fine, and a multiple of the fractions of a beat that the notes are on.
    let ticks = TicksPerQuarterNote::new(61_440).unwrap();
    let sequence = notes
        .packets()
        .iter()
        .map(|&(beat, packet)| {
            let beat = Beat::new(beat.get() + NOTES_MOVED);
            Some((Tick::from_beat(beat, ticks)?, packet))
        })
        .collect::<Option<SequenceData>>()
        .expect("no note is before beat 0 any more");
    Clip::new(ticks, ConfigurationHeader::new(), sequence)
        .unwrap()
        .to_bytes()
}

fn read(project: &Project) -> Song {
    let file = Clip::from_bytes(&project.melody.notes).unwrap();
    let notes = ClipTimeline::try_from(&file.timeline()).unwrap();
    Song {
        tempo: project.tempo.clone(),
        drums: (project.drums.sound.clone(), project.drums.config.clone()),
        pad: (project.pad.sound.clone(), project.pad.config.clone()),
        melody: (notes, project.melody.config),
        piano: (project.piano.bank.clone(), project.piano.config),
    }
}

fn export(offline: Offline<u32>, config: ExportConfig) -> Vec<u8> {
    let task = offline.export(config, Cursor::new(Vec::new()));
    let (file, _report) = task.wait().unwrap();
    file.into_inner()
}

#[test]
fn a_project_that_is_saved_and_loaded_sounds_the_same() {
    let song = written();
    let (session, offline) = open(&song, Values::default());
    let level = session.controls(HUM_LEVEL).unwrap();
    level.now().gain.store(Db::new(f64::NEG_INFINITY));
    let output = ConnectionConfig::default();
    let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
    let export_config = ExportConfig::new(options, Beat::ZERO..Beat::new(3.0))
        .tail(ExportTail::until_quiet(Db::new(-60.0)));
    let json = save(&session, &song, output.clone(), export_config.clone());
    let original = export(offline, export_config);

    let project: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(project.output, output);
    let loaded = read(&project);
    let (session, offline) = open(&loaded, project.knobs.clone());
    session.set_output(project.output.clone());
    let level = session.controls(HUM_LEVEL).unwrap();
    assert_eq!(level.now().gain.load(), Db::new(f64::NEG_INFINITY));
    let again = export(offline, project.export.clone());

    // More than the header and silence.
    assert!(original.len() > 4 * 48_000, "{}", original.len());
    assert!(original[100..].iter().any(|&byte| byte != 0));
    let first_other = original.iter().zip(&again).position(|(a, b)| a != b);
    assert_eq!((first_other, original.len()), (None, again.len()));
}
