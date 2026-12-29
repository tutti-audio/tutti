//! Plays a MIDI file through a General MIDI SoundFont on the default sound card:
//!
//! ```sh
//! cargo run -p tutti-session --features cpal,soundfont --example midi_file -- song.mid gm.sf2
//! ```
//!
//! With a SoundFont that is not General MIDI, a program that it lacks is silent. A drum set that it
//! lacks is played by the standard one, and is silent only if that is missing too.

use std::error::Error;
use std::time::Duration;
use std::{env, fs, thread};

use tutti_session::tutti_audio_device::ConnectionEvent;
use tutti_session::tutti_nodes_midi::tutti_midi_file::Smf;
use tutti_session::tutti_nodes_soundfont::tutti_soundfont::BankLoader;
use tutti_session::tutti_nodes_soundfont::{
    SoundFontConfig, SoundFontControls, soundfont_instrument,
};
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::{
    ClipTimeline, Event, Key, MidiClipConfig, MidiClipControls, Session, Speakers, midi_clip, node,
    wire,
};

const SONG: Key<MidiClipControls> = Key::new(1);
const PIANO: Key<SoundFontControls> = Key::new(2);

fn main() -> Result<(), Box<dyn Error>> {
    let mut paths = env::args_os().skip(1);
    let (Some(song_path), Some(sound_path)) = (paths.next(), paths.next()) else {
        return Err(
            "give the paths of a MIDI file and of a General MIDI SoundFont (gm.sf2)".into(),
        );
    };

    let file = Smf::from_bytes(&fs::read(song_path)?)?;
    // A file of format 2 has several sequences: this plays the first.
    let sequence = file.sequences().next().ok_or("the file has no music")?;
    if sequence.tracks().iter().all(|t| t.notes().next().is_none()) {
        return Err("the file has no notes".into());
    }
    let tempo = sequence.tempo_map();
    // A long file takes longer here, about 0.04 s for a million notes: see `midi_clip`.
    let notes = ClipTimeline::try_from(&sequence.timeline(&tempo))?;
    let end = notes.end();

    let session = Session::start()?;
    let loader = BankLoader::new(fs::read(sound_path)?);
    let bank = session.load_soundfont(loader).wait()?;
    // Without this the song plays at 120 beats a minute, whatever the file says.
    session
        .transport()
        .set_tempo((*tempo).clone(), At::NextBlock)?;
    session.patch((
        midi_clip(SONG, notes, MidiClipConfig::new(Beat::ZERO)),
        node(PIANO, bank, |bank| {
            soundfont_instrument(SoundFontConfig::default(), bank.clone())
        }),
        wire(SONG, PIANO),
        wire(PIANO, Speakers),
    ))?;
    session.transport().play(At::NextBlock)?;
    // Wait until the song is at its last message. The position stands still while no sound card
    // runs. The session looks for one by itself and then goes on, so a loss is only told.
    let mut events = session.events();
    while session.transport().position().beat < end {
        while let Some(event) = events.try_next() {
            match event {
                Event::Output(ConnectionEvent::Lost { error, .. }) => {
                    eprintln!("no sound: {error}. It goes on when a sound card is there.");
                }
                Event::Output(ConnectionEvent::Ended { error, .. }) => return Err(error.into()),
                Event::NodeFailed { error, .. } => return Err(error.into()),
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    // The sound stops when the session is dropped. Two seconds more give the last notes
    // time to die away.
    thread::sleep(Duration::from_secs(2));
    Ok(())
}
