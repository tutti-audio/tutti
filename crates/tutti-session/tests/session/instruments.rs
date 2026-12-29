//! Instruments from SoundFont and SFZ files.

use crate::TestSample;
use crate::support::{session_builder, to_f32};
use tutti_session::tutti_graph::Samples;
use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
use tutti_session::tutti_ump::{Message, Ump};
use tutti_session::{Key, LoadError, NotesControls, Offline, Session};

const KEYS: Key<NotesControls> = Key::new(1);

type Offlined = (Session<u32, TestSample>, Offline<u32, TestSample>);

fn offline_session() -> Offlined {
    session_builder().offline().unwrap()
}

/// Presses A4, and returns how many cycles the left speaker makes in the next second.
fn press_a4(session: &Session<u32, TestSample>, offline: &mut Offline<u32, TestSample>) -> usize {
    press_a4_on(MidiChannel::MIN, session, offline)
}

/// Presses A4 on `channel`, and returns the same.
fn press_a4_on(
    channel: MidiChannel,
    session: &Session<u32, TestSample>,
    offline: &mut Offline<u32, TestSample>,
) -> usize {
    let key = NoteNumber::new(69).unwrap();
    let press = ChannelVoice::note_on(key, Velocity::MAX);
    let message = Ump::from(Message::midi2(channel, press));
    session.controls(KEYS).unwrap().now().send(message).unwrap();
    let mut left = Vec::new();
    offline.render(Samples::new(48_000), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    let rises = left
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0);
    rises.count()
}

#[cfg(feature = "soundfont")]
mod soundfont {
    use std::io;
    use std::sync::Arc;

    use super::*;
    use tutti_session::tutti_nodes_soundfont::tutti_soundfont::{Bank, BankLoader, StreamSettings};
    use tutti_session::tutti_nodes_soundfont::tutti_soundfont_file as file;
    use tutti_session::tutti_nodes_soundfont::tutti_voice_allocation::tutti_midi_set::Set;
    use tutti_session::tutti_nodes_soundfont::{
        SoundFontConfig, SoundFontControls, soundfont_instrument,
    };
    use tutti_session::{Speakers, Uncompared, node, notes, wire};

    const PIANO: Key<SoundFontControls> = Key::new(2);

    /// The bytes of a SoundFont with one preset: a square wave, 440 Hz on A4.
    fn square_wave_file() -> Vec<u8> {
        let mut bank = file::Bank::new(file::InfoText::new("Squares").unwrap());
        add_square_preset(&mut bank, 0, 100);
        bank.to_vec().unwrap().0
    }

    /// The bytes of a SoundFont with a melody preset, 440 Hz on A4, and a percussion preset,
    /// which is in bank 128, with 880 Hz there.
    fn melody_and_percussion_file() -> Vec<u8> {
        let mut bank = file::Bank::new(file::InfoText::new("Squares").unwrap());
        add_square_preset(&mut bank, 0, 100);
        add_square_preset(&mut bank, 128, 50);
        bank.to_vec().unwrap().0
    }

    /// Adds the preset 0 of the bank `preset_bank`: a square wave of `period` points, at 44 kHz.
    fn add_square_preset(bank: &mut file::Bank, preset_bank: u16, period: usize) {
        let points = (0..200).map(|n| if n % period < period / 2 { 8000 } else { -8000 });
        let points = file::Pcm::new(points.collect::<Vec<i16>>()).unwrap();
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
        let name = file::Name::new("Square").unwrap();
        let mut preset = file::Preset::new(name, 0, preset_bank);
        preset.zones.push(file::PresetZone {
            keys: None,
            velocities: None,
            generators: Default::default(),
            modulators: Vec::new(),
            instrument,
        });
        bank.push_preset(preset).unwrap();
    }

    /// Returns how many cycles A4 on channel 10 makes in a second, on a node with `config`.
    fn cycles_on_channel_10(config: SoundFontConfig) -> usize {
        let (session, mut offline) = offline_session();
        let loader = BankLoader::new(melody_and_percussion_file());
        let bank = session.load_soundfont(loader).wait().unwrap();
        let piano = node(PIANO, Uncompared((bank, config)), |settings| {
            let (bank, config) = settings.0.clone();
            soundfont_instrument(config, bank)
        });
        session
            .patch((notes(KEYS), piano, wire(KEYS, PIANO), wire(PIANO, Speakers)))
            .unwrap();
        let channel_10 = MidiChannel::new(9).unwrap();
        press_a4_on(channel_10, &session, &mut offline)
    }

    #[test]
    fn channel_10_plays_the_percussion_of_a_soundfont_unless_it_has_no_drums() {
        let with_drums = SoundFontConfig::default();
        let cycles = cycles_on_channel_10(with_drums);
        assert!((878..=882).contains(&cycles), "{cycles}");
        let without_drums = SoundFontConfig {
            voices: with_drums.voices.with_rhythm_channels(Set::EMPTY),
            ..with_drums
        };
        let cycles = cycles_on_channel_10(without_drums);
        assert!((439..=441).contains(&cycles), "{cycles}");
    }

    fn assert_plays(bank: Arc<Bank>) {
        let (session, mut offline) = offline_session();
        let piano = node(PIANO, bank, |bank| {
            soundfont_instrument(SoundFontConfig::default(), bank.clone())
        });
        session
            .patch((notes(KEYS), piano, wire(KEYS, PIANO), wire(PIANO, Speakers)))
            .unwrap();
        let cycles = press_a4(&session, &mut offline);
        assert!((439..=441).contains(&cycles), "{cycles}");
    }

    #[test]
    fn a_loaded_soundfont_plays() {
        let (session, _offline) = offline_session();
        let loader = BankLoader::new(square_wave_file());
        assert_plays(session.load_soundfont(loader).wait().unwrap());
    }

    #[test]
    fn a_soundfont_that_stays_in_its_file_is_loaded_too() {
        let (session, _offline) = offline_session();
        let bytes = square_wave_file();
        let open = move || Ok(io::Cursor::new(bytes.clone()));
        let loader = BankLoader::streamed(open, StreamSettings::default());
        assert_plays(session.load_soundfont(loader).wait().unwrap());
    }

    #[cfg(all(feature = "export", feature = "wav"))]
    #[test]
    fn a_midi_clip_on_an_instrument_is_exported_as_it_is_played() {
        use crate::export::{assert_same, beats, export_samples};
        use tutti_session::tutti_nodes_midi::tutti_midi_file::clip::Timeline;
        use tutti_session::tutti_timeline::At;
        use tutti_session::{ClipTimeline, MidiClipConfig, MidiClipControls, midi_clip};
        use tutti_units::Beat;

        const MELODY: Key<MidiClipControls> = Key::new(3);

        let (loader, _offline) = offline_session();
        let task = loader.load_soundfont(BankLoader::new(square_wave_file()));
        let bank = task.wait().unwrap();
        let key = NoteNumber::new(69).unwrap();
        let message = |voice| Ump::from(Message::midi2(MidiChannel::MIN, voice));
        let mut timeline = Timeline::default();
        timeline.packets = vec![
            (
                Beat::new(0.5),
                message(ChannelVoice::note_on(key, Velocity::MAX)),
            ),
            (
                Beat::new(1.5),
                message(ChannelVoice::note_off(key, Velocity::MAX)),
            ),
        ];
        let notes = ClipTimeline::try_from(&timeline).unwrap();
        let song = || {
            let (session, offline) = offline_session();
            let clip = midi_clip(MELODY, notes.clone(), MidiClipConfig::new(Beat::ZERO));
            let piano = node(PIANO, bank.clone(), |bank| {
                soundfont_instrument(SoundFontConfig::default(), bank.clone())
            });
            let patch = (clip, piano, wire(MELODY, PIANO), wire(PIANO, Speakers));
            session.patch(patch).unwrap();
            (session, offline)
        };

        let (session, mut offline) = song();
        session.transport().play(At::NextBlock).unwrap();
        let mut played = Vec::new();
        offline.render(Samples::new(48_000), |block| {
            played.extend(to_f32(block.plane(0)));
        });
        assert!(played.iter().any(|&value| value != 0.0));
        let (_session, offline) = song();
        assert_same(&export_samples(offline, beats(0.0, 2.0)), &played);
    }

    /// The sounds in `frames`, each as the frames it lasts: what is between two silences of 1,000
    /// frames or more.
    fn sounds(frames: &[f32]) -> Vec<std::ops::Range<usize>> {
        let mut sounds: Vec<std::ops::Range<usize>> = Vec::new();
        for (frame, _) in frames
            .iter()
            .enumerate()
            .filter(|(_, value)| **value != 0.0)
        {
            match sounds.last_mut() {
                Some(sound) if frame - sound.end < 1_000 => sound.end = frame + 1,
                _ => sounds.push(frame..frame + 1),
            }
        }
        sounds
    }

    /// The steps of the example `midi_file`, offline: a MIDI file of three notes at 90 beats a
    /// minute, the first on beat 0.
    #[test]
    fn a_midi_file_is_heard_note_for_note() {
        use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::header::{
            Division, FirstTrack, Format,
        };
        use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::meta;
        use tutti_session::tutti_nodes_midi::tutti_midi_file::smf::track::Track;
        use tutti_session::tutti_nodes_midi::tutti_midi_file::tutti_midi1::{
            MidiChannel, U7, channel_voice::NoteNumber,
        };
        use tutti_session::tutti_nodes_midi::tutti_midi_file::{Smf, Tick};
        use tutti_session::tutti_timeline::At;
        use tutti_session::tutti_timeline::tutti_units::{Beat, Bpm};
        use tutti_session::{ClipTimeline, MidiClipConfig, MidiClipControls, midi_clip};

        const SONG: Key<MidiClipControls> = Key::new(3);
        // A beat is two thirds of a second, 32,000 frames, and 480 ticks.
        let frame = |tick: u64| tick as usize * 32_000 / 480;
        // Each note: its key, its pitch in Hz, and the ticks where it starts and is released.
        let written = [
            (69, 440.0, 0, 240),
            (76, 659.3, 480, 720),
            (81, 880.0, 960, 1_440),
        ];

        let tempo = meta::Event::tempo(Bpm::new(90.0).unwrap()).unwrap();
        let mut track = Track::new().meta(Tick::new(0), tempo);
        for (key, _, start, end) in written {
            let key = NoteNumber::new(key).unwrap();
            let (start, end) = (Tick::new(start), Tick::new(end));
            let velocity = U7::new(100).unwrap();
            track = track.note(start, end, MidiChannel::MIN, key, velocity);
        }
        let format = Format::Format0(FirstTrack::new(track));
        let file = Smf::new(Division::per_quarter_note(480), format).unwrap();
        let file = Smf::from_bytes(&file.to_bytes()).unwrap();

        let sequence = file.sequences().next().unwrap();
        let tempo = sequence.tempo_map();
        let notes = ClipTimeline::try_from(&sequence.timeline(&tempo)).unwrap();
        assert_eq!(notes.end(), Beat::new(3.0));
        let (session, mut offline) = offline_session();
        // As a session that has played for a while, so that the song is not on its first frame.
        offline.render(Samples::new(2_000), |_| {});
        let loader = BankLoader::new(square_wave_file());
        let bank = session.load_soundfont(loader).wait().unwrap();
        let transport = session.transport();
        transport
            .set_tempo((*tempo).clone(), At::NextBlock)
            .unwrap();
        session
            .patch((
                midi_clip(SONG, notes, MidiClipConfig::new(Beat::ZERO)),
                node(PIANO, bank, |bank| {
                    soundfont_instrument(SoundFontConfig::default(), bank.clone())
                }),
                wire(SONG, PIANO),
                wire(PIANO, Speakers),
            ))
            .unwrap();
        transport.play(At::NextBlock).unwrap();
        let mut left = Vec::new();
        offline.render(Samples::new(150_000), |block| {
            left.extend(to_f32(block.plane(0)));
        });

        let heard = sounds(&left);
        assert_eq!(heard.len(), written.len(), "{heard:?}");
        // Counted from where the first note is heard, which the file has on beat 0.
        let song_start = heard[0].start;
        for (sound, (key, pitch, start, end)) in heard.iter().zip(written) {
            let (from, to) = (sound.start - song_start, sound.end - song_start);
            let (start, end) = (frame(start), frame(end));
            // A few frames for the resampling and the release of the instrument.
            assert!(from.abs_diff(start) < 100, "{key} starts at {from}");
            assert!(to.abs_diff(end) < 500, "{key} ends at {to}");
            let rises = left[sound.clone()]
                .windows(2)
                .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0);
            let seconds = sound.len() as f64 / 48_000.0;
            let heard_pitch = rises.count() as f64 / seconds;
            assert!(
                (heard_pitch / pitch - 1.0).abs() < 0.02,
                "{key} is {heard_pitch} Hz"
            );
        }
    }

    #[test]
    fn what_is_no_soundfont_ends_the_task_with_an_error() {
        let (session, _offline) = offline_session();
        let task = session.load_soundfont(BankLoader::new(b"RIFF".to_vec()));
        assert!(matches!(task.wait(), Err(LoadError::Read(_))));
    }

    #[test]
    fn a_source_that_panics_ends_the_task_and_not_the_worker() {
        let (session, _offline) = offline_session();
        let open = || -> io::Result<io::Empty> { panic!("no file today") };
        let loader = BankLoader::streamed(open, StreamSettings::default());
        let task = session.load_soundfont(loader);
        let Err(LoadError::Panicked(message)) = task.wait() else {
            panic!("the panic was not told");
        };
        assert_eq!(message, "no file today");
        let loader = BankLoader::new(square_wave_file());
        assert!(session.load_soundfont(loader).wait().is_ok());
    }
}

#[cfg(feature = "sfz")]
mod sfz {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;
    use crate::load::wait_until;
    use tutti_rt_lock::Mutex;
    use tutti_session::tutti_nodes_sfz::tutti_sfz::SampleSource;
    use tutti_session::tutti_nodes_sfz::tutti_sfz_file::{self, Limits, NoIncludes, Text};
    use tutti_session::tutti_nodes_sfz::{LoadSfz, SfzConfig, SfzControls, SfzNode};
    use tutti_session::{Speakers, node, notes, wire};

    const PIANO: Key<SfzControls<TestSample>> = Key::new(2);

    /// Where the recordings are: nowhere. It panics where `is_broken`.
    struct NoRecordings {
        is_broken: bool,
    }

    impl SampleSource for NoRecordings {
        type Reader<'a> = io::Empty;
        type Error = io::Error;

        fn open(&self, _: &Text) -> Result<io::Empty, io::Error> {
            assert!(!self.is_broken, "no file today");
            Err(io::ErrorKind::NotFound.into())
        }
    }

    fn loader(text: &str, is_broken: bool) -> LoadSfz<TestSample, NoRecordings> {
        let text = text.as_bytes();
        let sfz = tutti_sfz_file::parse(text, &mut NoIncludes, &Limits::default()).unwrap();
        LoadSfz::new(sfz, NoRecordings { is_broken })
    }

    /// Recordings that are held back: each is counted and told of when it is opened, and is found
    /// to be missing once the test lets the source go on.
    struct HeldRecordings {
        opened: Arc<AtomicUsize>,
        is_opened: Sender<()>,
        go_on: Mutex<Receiver<()>>,
    }

    impl SampleSource for HeldRecordings {
        type Reader<'a> = io::Empty;
        type Error = io::Error;

        fn open(&self, _: &Text) -> Result<io::Empty, io::Error> {
            self.opened.fetch_add(1, Ordering::SeqCst);
            let _ = self.is_opened.send(());
            // The test drops the sender, and no call waits any more.
            let _ = self.go_on.lock().recv();
            Err(io::ErrorKind::NotFound.into())
        }
    }

    /// A load of 100 recordings that waits at the first one.
    struct HeldLoad {
        loader: LoadSfz<TestSample, HeldRecordings>,
        /// How many were opened. The loader holds the other handle of it.
        opened: Arc<AtomicUsize>,
        is_opened: Receiver<()>,
        go_on: Sender<()>,
    }

    fn held_load() -> HeldLoad {
        let text: String = (0..100)
            .map(|key| format!("<region> sample={key}.wav key={key} "))
            .collect();
        let parsed = tutti_sfz_file::parse(text.as_bytes(), &mut NoIncludes, &Limits::default());
        let opened = Arc::default();
        let (is_opened_sender, is_opened) = channel();
        let (go_on, waits_for) = channel();
        let source = HeldRecordings {
            opened: Arc::clone(&opened),
            is_opened: is_opened_sender,
            go_on: Mutex::new(waits_for),
        };
        HeldLoad {
            loader: LoadSfz::new(parsed.unwrap(), source),
            opened,
            is_opened,
            go_on,
        }
    }

    #[test]
    fn a_dropped_load_stops_reading_and_frees_its_source() {
        let (session, _offline) = offline_session();
        let held = held_load();
        let task = session.load_sfz(held.loader);
        held.is_opened.recv().unwrap();
        drop(task);
        drop(held.go_on);
        wait_until(|| Arc::strong_count(&held.opened) == 1);
        assert_eq!(held.opened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_task_tells_how_far_the_load_is() {
        let (session, _offline) = offline_session();
        let held = held_load();
        let task = session.load_sfz(held.loader);
        held.is_opened.recv().unwrap();
        assert_eq!(task.progress(), 0.0);
        held.go_on.send(()).unwrap();
        // The second recording is opened once the step of the first one is done.
        held.is_opened.recv().unwrap();
        let progress = task.progress();
        assert!(progress > 0.0 && progress < 0.1, "{progress}");
        drop(held.go_on);
        assert!(task.wait().is_ok());
    }

    #[test]
    fn a_load_ends_when_the_session_closes() {
        let (session, offline) = offline_session();
        let held = held_load();
        let task = session.load_sfz(held.loader);
        held.is_opened.recv().unwrap();
        drop(offline);
        drop(held.go_on);
        assert!(matches!(task.wait(), Err(LoadError::Closed)));
        wait_until(|| Arc::strong_count(&held.opened) == 1);
        assert_eq!(held.opened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_loaded_instrument_plays() {
        let (session, mut offline) = offline_session();
        // `*sine` is a tone the loader makes itself.
        let task = session.load_sfz(loader("<region> sample=*sine", false));
        let instrument = task.wait().unwrap();
        let piano = node(PIANO, instrument, |instrument| {
            SfzNode::new(instrument.clone(), SfzConfig::default())
        });
        session
            .patch((notes(KEYS), piano, wire(KEYS, PIANO), wire(PIANO, Speakers)))
            .unwrap();
        let cycles = press_a4(&session, &mut offline);
        assert!((439..=441).contains(&cycles), "{cycles}");
    }

    #[test]
    fn a_missing_recording_is_left_out_and_the_load_goes_on() {
        let (session, _offline) = offline_session();
        let text = "<region> sample=*sine key=60 <region> sample=lost.wav key=62";
        let instrument = session.load_sfz(loader(text, false)).wait().unwrap();
        // The region without its recording is listed, and is silent.
        assert_eq!(instrument.bank().skipped().len(), 1);
    }

    #[test]
    fn a_source_that_panics_ends_the_task() {
        let (session, _offline) = offline_session();
        let task = session.load_sfz(loader("<region> sample=lost.wav", true));
        let Err(LoadError::Panicked(message)) = task.wait() else {
            panic!("the panic was not told");
        };
        assert_eq!(message, "no file today");
    }
}
