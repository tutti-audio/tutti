//! An app saves a whole project with what `tutti` gives it, and a new session that is made from the
//! file sounds the same.

#![cfg(all(
    feature = "serde",
    feature = "export",
    feature = "wav",
    feature = "midi",
    feature = "soundfont",
    feature = "sfz"
))]

use std::convert::Infallible;
use std::io::{self, Cursor};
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
use tutti::nodes::sfz::tutti_sfz::SampleSource;
use tutti::nodes::sfz::tutti_sfz_file::{self as sfz_file, Limits, NoIncludes, Text};
use tutti::nodes::sfz::{LoadSfz, LoadedSfz, SfzConfig, SfzControls, SfzNode};
use tutti::nodes::soundfont::tutti_soundfont::{Bank, BankLoader};
use tutti::nodes::soundfont::tutti_soundfont_file as file;
use tutti::nodes::soundfont::{SoundFontConfig, SoundFontControls, soundfont_instrument};
use tutti::session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};
use tutti::session::tutti_midi_connection::tutti_midi_os::testing::TestSystem;
use tutti::session::tutti_midi_connection::tutti_midi_os::{OsPortIdentity, SavedPort};
use tutti::timeline::tutti_tempo::{TempoMap, TempoPoint};
use tutti::timeline::{At, LoopRegion, SecondsPerBeat, Segment, TimeMap};
use tutti::units::{
    Amplitude, Beat, BeatDuration, Bpm, Db, Gain, Hz, SampleRate, Samples, Seconds,
};
use tutti::{
    ClipConfig, ClipControls, ClipPitch, ClipTimeline, ConnectionConfig, ExportConfig, ExportTail,
    FollowConfig, Key, MidiClipConfig, MidiClipControls, MidiInputConfig, MidiInputControls,
    MidiOutputConfig, MidiOutputControls, MidiPorts, Offline, Session, Speakers, Uncompared,
    Values, clip, midi_clip, midi_input, midi_output, node, wire,
};

const DRUMS: Key<ClipControls> = Key::new(1);
const PAD: Key<ClipControls> = Key::new(2);
const MELODY: Key<MidiClipControls> = Key::new(3);
const PIANO: Key<SoundFontControls> = Key::new(4);
const HUM: Key<OscillatorControls> = Key::new(5);
const HUM_LEVEL: Key<GainControls> = Key::new(6);
const STRINGS: Key<SfzControls<f32>> = Key::new(7);
const KEYBOARD: Key<MidiInputControls> = Key::new(8);
const SYNTH: Key<MidiOutputControls> = Key::new(9);

/// The beats by which the notes are moved in the file, because a file holds none before beat 0.
const NOTES_MOVED: f64 = 4.0;

/// What the app writes. Sounds are files of the app, which it names.
#[derive(Serialize, Deserialize)]
struct Project {
    tempo: TempoMap,
    loop_region: Option<LoopRegion>,
    drums: SavedClip,
    pad: SavedClip,
    melody: SavedNotes,
    piano: SavedInstrument<SoundFontConfig>,
    strings: SavedInstrument<SfzConfig>,
    keyboard: MidiInputConfig,
    synth: MidiOutputConfig,
    follow: FollowConfig,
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
struct SavedInstrument<C> {
    bank: String,
    config: C,
}

/// What a session is made of, before it is saved and after it is loaded.
struct Song {
    tempo: TempoMap,
    loop_region: Option<LoopRegion>,
    drums: (String, ClipConfig),
    pad: (String, ClipConfig),
    melody: (ClipTimeline, MidiClipConfig),
    piano: (String, SoundFontConfig),
    strings: (String, SfzConfig),
    keyboard: MidiInputConfig,
    synth: MidiOutputConfig,
    output: ConnectionConfig,
}

/// A recording of the app: a second of a tone, whose level says where in it one is.
fn recording(name: &str) -> AudioBuf<f32> {
    let period = match name {
        "drums.wav" => 100.0,
        "pad.wav" => 73.0,
        "fill.wav" => 41.0,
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

/// An SFZ file of the app: a saw, as loud as the seed of the random numbers says.
fn sfz(name: &str) -> LoadSfz<f32, NoRecordings> {
    assert_eq!(name, "strings.sfz");
    let text = b"<region> sample=*saw amp_random=12";
    let file = sfz_file::parse(text, &mut NoIncludes, &Limits::default()).unwrap();
    LoadSfz::new(file, NoRecordings)
}

struct NoRecordings;

impl SampleSource for NoRecordings {
    type Reader<'a> = io::Empty;
    type Error = io::Error;

    fn open(&self, _: &Text) -> io::Result<io::Empty> {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// The notes, each a channel, a key, and the content beats from which to which it is down.
fn notes(notes: &[(u8, u8, f64, f64)]) -> ClipTimeline {
    let mut packets = Vec::new();
    for &(channel, key, from, to) in notes {
        let channel = MidiChannel::new(channel).unwrap();
        let key = NoteNumber::new(key).unwrap();
        let message = |voice| Ump::from(Message::midi2(channel, voice));
        let on = message(ChannelVoice::note_on(key, Velocity::MAX));
        let off = message(ChannelVoice::note_off(key, Velocity::MAX));
        packets.extend([(Beat::new(from), on), (Beat::new(to), off)]);
    }
    packets.sort_by(|a, b| a.0.get().total_cmp(&b.0.get()));
    let mut timeline = tutti::midi_file::clip::Timeline::default();
    timeline.packets = packets;
    ClipTimeline::try_from(&timeline).unwrap()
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
        .with_layout(
            SampleLayout::new(Samples::new(48_000))
                .unwrap()
                .with_region(Samples::new(2_400)..Samples::new(45_600))
                .unwrap(),
        );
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

    // It begins a beat before beat 0 of the content, and its end cuts the second note short. The
    // piano does not read channel 4.
    let timeline = notes(&[(0, 69, -1.0, 0.0), (0, 76, 0.25, 1.75), (4, 60, 0.5, 1.5)]);
    let melody = MidiClipConfig::new(Beat::new(0.25))
        .with_content_start(Beat::new(-1.0))
        .with_length(BeatDuration::new(2.5));

    let piano = SoundFontConfig {
        channel: Some(MidiChannel::MIN),
        ..SoundFontConfig::default()
    };
    let strings = SfzConfig {
        seed: 7,
        ..SfzConfig::default()
    };

    let mut keyboard = MidiInputConfig::port(saved_port("Keys"));
    keyboard.accepts_same_name = true;
    let mut synth = MidiOutputConfig::port(saved_port("Synth"));
    synth.accepts_same_name = true;
    let mut output = ConnectionConfig::default();
    output.device = Some(tutti::session::DeviceId::new("studio"));
    output.has_fallback = false;
    output.buffer_size = Some(Samples::new(256));
    output.channels = Some(vec![2, 3]);
    output.latency_offset = Seconds::new(0.012);
    output.is_sample_rate_exact = true;

    Song {
        tempo,
        loop_region: LoopRegion::new(Beat::new(1.0), Beat::new(2.0)),
        drums: ("drums.wav".into(), drums),
        pad: ("pad.wav".into(), pad),
        melody: (timeline, melody),
        piano: ("squares.sf2".into(), piano),
        strings: ("strings.sfz".into(), strings),
        keyboard,
        synth,
        output,
    }
}

fn saved_port(name: &str) -> SavedPort {
    SavedPort::new(OsPortIdentity::Other(name.to_owned()), name)
}

/// Loads the sounds of `song` into a session of its own, and patches it with `knobs`. With `solo`,
/// only that one of the [`SOURCES`] is heard.
fn open(song: &Song, knobs: Values<u32>, solo: Option<usize>) -> (Session, Offline<u32>) {
    let (session, offline) = Session::builder().offline().unwrap();
    session
        .transport()
        .set_tempo(song.tempo.clone(), At::NextBlock)
        .unwrap();
    session
        .transport()
        .set_loop(song.loop_region, At::NextBlock)
        .unwrap();
    session.set_output(song.output.clone());
    // MIDI ports with nothing plugged in. An offline session opens none.
    let ports = MidiPorts::open_with(TestSystem::new().builder()).unwrap();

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
    let strings: Arc<LoadedSfz<f32>> = session.load_sfz(sfz(&song.strings.0)).wait().unwrap();

    let (notes, melody) = song.melody.clone();
    let piano = node(PIANO, (Uncompared(bank), song.piano.1), |settings| {
        soundfont_instrument(settings.1, settings.0.0.clone())
    });
    let strings = node(
        STRINGS,
        (Uncompared(strings), song.strings.1.clone()),
        |settings| SfzNode::new(settings.0.0.clone(), settings.1.clone()),
    );
    // A tone that the app has turned down to silence.
    let hum = node(HUM, OscillatorWave::Saw, |wave| {
        Oscillator::new(*wave, Hz::new(110.0), Amplitude::UNITY)
    });
    let hum_level = node(HUM_LEVEL, ChannelMap::MONO, |channels| {
        Level::new(*channels, Db::new(0.0))
    });
    let sources = [
        wire(DRUMS, Speakers),
        wire(PAD, Speakers),
        wire(PIANO, Speakers),
        wire(STRINGS, Speakers),
        wire(HUM_LEVEL, Speakers),
    ];
    assert_eq!(sources.len(), SOURCES);
    let heard: Vec<_> = sources
        .into_iter()
        .enumerate()
        .filter(|(source, _)| solo.is_none_or(|solo| solo == *source))
        .map(|(_, wire)| wire)
        .collect();
    session
        .patch((
            (
                clip(DRUMS, drums, song.drums.1.clone()),
                clip(PAD, pad, song.pad.1.clone()),
                midi_clip(MELODY, notes, melody),
            ),
            (piano, strings, hum, hum_level),
            (
                midi_input(KEYBOARD, &ports, song.keyboard.clone()),
                midi_output(SYNTH, &ports, song.synth.clone()),
            ),
            (
                wire(MELODY, PIANO),
                wire(MELODY, STRINGS),
                wire(MELODY, SYNTH),
            ),
            wire(HUM, HUM_LEVEL),
            heard,
            knobs,
        ))
        .unwrap();
    (session, offline)
}

/// Writes what the session has now. `song` gives what a session does not tell: the names of the
/// files and what the instruments were made with.
fn save(session: &Session, song: &Song, follow: FollowConfig, export: ExportConfig) -> String {
    let saved_clip = |key: Key<ClipControls>| {
        let (sound, config) = session.controls(key).unwrap().now().sound_and_config();
        SavedClip {
            sound: sound.name().expect("the app named it").into(),
            config,
        }
    };
    let (notes, config) = session.controls(MELODY).unwrap().now().notes_and_config();
    let (notes, config) = clip_file(&notes, config);
    let project = Project {
        tempo: session.transport().tempo(),
        loop_region: session.transport().loop_region(),
        drums: saved_clip(DRUMS),
        pad: saved_clip(PAD),
        melody: SavedNotes { notes, config },
        piano: SavedInstrument {
            bank: song.piano.0.clone(),
            config: song.piano.1,
        },
        strings: SavedInstrument {
            bank: song.strings.0.clone(),
            config: song.strings.1.clone(),
        },
        keyboard: session.controls(KEYBOARD).unwrap().now().config(),
        synth: session.controls(SYNTH).unwrap().now().config(),
        follow,
        knobs: session.values(),
        output: session.output_config(),
        export,
    };
    serde_json::to_string(&project).unwrap()
}

/// The notes as a MIDI Clip File and the config to save with it, as the docs of `midi_clip` say.
fn clip_file(notes: &ClipTimeline, config: MidiClipConfig) -> (Vec<u8>, MidiClipConfig) {
    let ticks = TicksPerQuarterNote::new(61_440).unwrap();
    let tick = |beat: Beat| {
        Tick::from_beat(Beat::new(beat.get() + NOTES_MOVED), ticks).expect("moved far enough")
    };
    let packets = notes.packets().iter();
    let sequence: SequenceData = packets
        .map(|&(beat, packet)| (tick(beat), packet))
        .collect();
    let start = tick(config.content_start).to_beats(ticks);
    let end = tick(config.content_start + config.length.expect("it has one")).to_beats(ticks);
    let file = Clip::new(ticks, ConfigurationHeader::new(), sequence).unwrap();
    let config = config.with_content_start(start).with_length(end - start);
    (file.to_bytes(), config)
}

fn read(project: &Project) -> Song {
    let file = Clip::from_bytes(&project.melody.notes).unwrap();
    let notes = ClipTimeline::try_from(&file.timeline()).unwrap();
    Song {
        tempo: project.tempo.clone(),
        loop_region: project.loop_region,
        drums: (project.drums.sound.clone(), project.drums.config.clone()),
        pad: (project.pad.sound.clone(), project.pad.config.clone()),
        melody: (notes, project.melody.config),
        piano: (project.piano.bank.clone(), project.piano.config),
        strings: (project.strings.bank.clone(), project.strings.config.clone()),
        keyboard: project.keyboard.clone(),
        synth: project.synth.clone(),
        output: project.output.clone(),
    }
}

fn export(offline: Offline<u32>, config: ExportConfig) -> Vec<u8> {
    let task = offline.export(config, Cursor::new(Vec::new()));
    let (file, _report) = task.wait().unwrap();
    file.into_inner()
}

/// The loudest sample of a WAV file of `f32` samples.
fn peak(file: &[u8]) -> f32 {
    let data = file.windows(4).position(|chunk| chunk == b"data").unwrap();
    let (samples, _) = file[data + 8..].as_chunks();
    samples.iter().fold(0.0, |peak, bytes| {
        peak.max(f32::from_le_bytes(*bytes).abs())
    })
}

/// How many nodes of the song put sound out. The last one is the hum.
const SOURCES: usize = 5;

/// Sets through the controls what the song was not written with.
fn change(session: &Session) {
    let fill = session
        .load(MemorySource::new(recording("fill.wav")))
        .wait()
        .unwrap()
        .with_name("fill.wav");
    let drums = session.controls(DRUMS).unwrap().now().clone();
    drums.set_sound(fill, drums.config()).unwrap();
    drums.set(drums.config().with_gain(Gain::new(0.6))).unwrap();
    let melody = session.controls(MELODY).unwrap().now().clone();
    let others = notes(&[(0, 72, -1.0, 0.0), (0, 79, 0.25, 1.75), (4, 62, 0.5, 1.5)]);
    melody.set_notes(others, melody.config()).unwrap();
    let level = session.controls(HUM_LEVEL).unwrap();
    level.now().gain.store(Db::new(f64::NEG_INFINITY));
}

#[test]
fn a_project_that_is_saved_and_loaded_sounds_the_same() {
    let song = written();
    let (session, offline) = open(&song, Values::default(), None);
    change(&session);
    let mut follow = FollowConfig::midi_clock(saved_port("Drum machine"));
    follow.accepts_same_name = true;
    let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
    let export_config = ExportConfig::new(options, Beat::ZERO..Beat::new(3.0))
        .tail(ExportTail::until_quiet(Db::new(-60.0)));
    let json = save(&session, &song, follow.clone(), export_config.clone());
    let original = export(offline, export_config);

    let project: Project = serde_json::from_str(&json).unwrap();
    // The settings of the devices, which the sound does not tell of.
    assert_eq!(project.output, song.output);
    assert_eq!(project.keyboard, song.keyboard);
    assert_eq!(project.synth, song.synth);
    assert_eq!(project.follow, follow);
    let loaded = read(&project);
    let (session, offline) = open(&loaded, project.knobs.clone(), None);
    assert_eq!(session.output_config(), song.output);
    assert_eq!(session.transport().loop_region(), song.loop_region);
    let keyboard = session.controls(KEYBOARD).unwrap().now().config();
    let synth = session.controls(SYNTH).unwrap().now().config();
    assert_eq!((keyboard, synth), (song.keyboard, song.synth));
    let level = session.controls(HUM_LEVEL).unwrap();
    assert_eq!(level.now().gain.load(), Db::new(f64::NEG_INFINITY));
    let again = export(offline, project.export.clone());

    let first_other = original.iter().zip(&again).position(|(a, b)| a != b);
    assert_eq!((first_other, original.len()), (None, again.len()));
    // Each source is heard by itself, but for the hum, which is at silence.
    for source in 0..SOURCES {
        let (_session, offline) = open(&loaded, project.knobs.clone(), Some(source));
        let peak = peak(&export(offline, project.export.clone()));
        if source == SOURCES - 1 {
            assert_eq!(peak, 0.0, "the hum");
        } else {
            assert!(peak > 0.05, "source {source}: {peak}");
        }
    }
}
