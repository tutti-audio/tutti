//! Plays a MIDI file through a SoundFont on the default sound card:
//!
//! ```sh
//! cargo run -p tutti-session --features cpal,soundfont --example midi_file -- song.mid piano.sf2
//! ```

use std::error::Error;
use std::time::Duration;
use std::{env, fs, thread};

use tutti_session::tutti_nodes_midi::tutti_midi_file::Smf;
use tutti_session::tutti_nodes_soundfont::tutti_soundfont::BankLoader;
use tutti_session::tutti_nodes_soundfont::{
    SoundFontConfig, SoundFontControls, soundfont_instrument,
};
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::{
    ClipTimeline, Key, MidiClipConfig, MidiClipControls, Session, Speakers, midi_clip, node, wire,
};

const SONG: Key<MidiClipControls> = Key::new(1);
const PIANO: Key<SoundFontControls> = Key::new(2);

fn main() -> Result<(), Box<dyn Error>> {
    let mut paths = env::args_os().skip(1);
    let (Some(song_path), Some(sound_path)) = (paths.next(), paths.next()) else {
        return Err("give the path of a MIDI file and of a SoundFont".into());
    };

    let file = Smf::from_bytes(&fs::read(song_path)?)?;
    let sequence = file.sequences().next().ok_or("the file has no music")?;
    let tempo = sequence.tempo_map();
    let notes = ClipTimeline::try_from(&sequence.timeline(&tempo))?;
    let length = tempo.seconds_at(notes.end()).get();

    let session = Session::start()?;
    let loader = BankLoader::new(fs::read(sound_path)?);
    let bank = session.load_soundfont(loader).wait()?;
    // Without this the song plays at 120 beats a minute, whatever the file says.
    session
        .transport()
        .set_tempo((*tempo).clone(), At::NextBlock)?;
    session.patch((
        midi_clip(SONG, MidiClipConfig::new(notes, Beat::ZERO)),
        node(PIANO, bank, |bank| {
            soundfont_instrument(SoundFontConfig::default(), bank.clone())
        }),
        wire(SONG, PIANO),
        wire(PIANO, Speakers),
    ))?;
    session.transport().play(At::NextBlock)?;
    // The sound stops when the session is dropped. Two seconds more let the last notes die away.
    thread::sleep(Duration::from_secs_f64(length + 2.0));
    Ok(())
}
