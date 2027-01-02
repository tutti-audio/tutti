//! Plays the plugin that `plugin_save` saved, as it was then.
//!
//! `cargo run -p tutti-session --features cpal,plugin,serde --example plugin_open`

use std::error::Error;
use std::{fs, thread, time::Duration};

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
    let program = ChildProgram::init()?;
    let session = Session::builder().plugins(Plugins::new(&program)).start()?;

    let saved = serde_json::from_str(&fs::read_to_string("synth.json")?)?;
    // At once, with its ports and knobs, while the plugin loads.
    let synth = session.load_saved_plugin(&saved);
    session.patch((
        notes(KEYS),
        plugin(SYNTH, &synth),
        wire(KEYS, SYNTH),
        wire(SYNTH, Speakers),
    ))?;
    // A note sent sooner is dropped.
    synth.ready().wait()?;

    let middle_c = NoteNumber::new(60).ok_or("no such key")?;
    let pressed = ChannelVoice::note_on(middle_c, Velocity::MAX);
    let keys = session.controls(KEYS)?;
    keys.now().send(Message::midi2(MidiChannel::MIN, pressed))?;
    thread::sleep(Duration::from_secs(5));
    Ok(())
}
