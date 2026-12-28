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
    let key = NoteNumber::new(69).unwrap();
    let press = ChannelVoice::note_on(key, Velocity::MAX);
    let message = Ump::from(Message::midi2(MidiChannel::MIN, press));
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
    use tutti_session::tutti_nodes_soundfont::tutti_voice_allocation::VoiceConfig;
    use tutti_session::tutti_nodes_soundfont::{SoundFontControls, soundfont_instrument};
    use tutti_session::{Speakers, Uncompared, node, notes, wire};

    const PIANO: Key<SoundFontControls> = Key::new(2);

    /// The bytes of a SoundFont with one preset: a square wave, 440 Hz on A4.
    fn square_wave_file() -> Vec<u8> {
        let mut bank = file::Bank::new(file::InfoText::new("Squares").unwrap());
        let points = (0..200).map(|n| if n % 100 < 50 { 8000 } else { -8000 });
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

    fn assert_plays(bank: Arc<Bank>) {
        let (session, mut offline) = offline_session();
        let piano = node(PIANO, Uncompared(bank), |bank| {
            soundfont_instrument(VoiceConfig::default(), bank.0.clone())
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

    use super::*;
    use tutti_session::tutti_nodes_sfz::tutti_sfz::SampleSource;
    use tutti_session::tutti_nodes_sfz::tutti_sfz_file::{self, Limits, NoIncludes, Text};
    use tutti_session::tutti_nodes_sfz::{LoadSfz, SfzConfig, SfzControls, SfzNode};
    use tutti_session::{Speakers, Uncompared, node, notes, wire};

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

    #[test]
    fn a_loaded_instrument_plays() {
        let (session, mut offline) = offline_session();
        // `*sine` is a tone the loader makes itself.
        let task = session.load_sfz(loader("<region> sample=*sine", false));
        let instrument = task.wait().unwrap();
        let piano = node(PIANO, Uncompared(instrument), |instrument| {
            SfzNode::new(instrument.0.clone(), SfzConfig::default())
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
