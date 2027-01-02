//! Plays a plugin in a window of its own, and saves it when Enter is pressed.
//! `plugin_open` plays it again.
//!
//! `cargo run -p tutti-session --features cpal,plugin,serde --example plugin_save -- \
//! /path/to/Synth.clap`

use std::error::Error;
use std::{env, fs, io};

use tutti_session::tutti_ump::Message;
use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
use tutti_session::{
    ChildProgram, Key, NotesControls, PluginControls, Plugins, Session, Speakers, notes, plugin,
    wire,
};

const KEYS: Key<NotesControls> = Key::new(1);
const SYNTH: Key<PluginControls> = Key::new(2);

fn main() -> Result<(), Box<dyn Error>> {
    // First: a plugin runs in a process of its own, which is this program again.
    let program = ChildProgram::init()?;
    let path = env::args_os().nth(1).ok_or("give the path of a plugin")?;

    let session = Session::builder().plugins(Plugins::new(&program)).start()?;
    let synth = session.load_plugin(path).wait()?;
    session.patch((
        notes(KEYS),
        plugin(SYNTH, &synth),
        wire(KEYS, SYNTH),
        wire(SYNTH, Speakers),
    ))?;
    let middle_c = NoteNumber::new(60).ok_or("no such key")?;
    let pressed = ChannelVoice::note_on(middle_c, Velocity::MAX);
    let keys = session.controls(KEYS)?;
    keys.now().send(Message::midi2(MidiChannel::MIN, pressed))?;

    // A plugin with no window plays all the same.
    if let Err(error) = synth.open_window("Synth").wait() {
        println!("No window: {error}");
    }
    println!("Set the sound, then press Enter to save it.");
    io::stdin().read_line(&mut String::new())?;

    let saved = synth.save().wait()?;
    fs::write("synth.json", serde_json::to_string(&saved)?)?;
    println!("Saved in synth.json.");
    Ok(())
}
