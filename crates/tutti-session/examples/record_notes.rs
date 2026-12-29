//! Records notes that are played on a synthesizer into a clip, saves it as a MIDI Clip File, and
//! adds it to the patch to hear it:
//!
//! ```sh
//! cargo run -p tutti-session --example record_notes -- take.midi2
//! ```
//!
//! The notes are sent by the program while it renders without a sound card. With a keyboard, record
//! a `midi_input` instead.

use std::error::Error;
use std::{env, fs};

use tutti_nodes_instrument::tutti_voice_allocation::VoiceConfig;
use tutti_nodes_instrument::{Instrument, InstrumentControls, MelodicPatch, SynthVoice};
use tutti_session::tutti_graph::Samples;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::tutti_timeline::{At, StopMode};
use tutti_session::tutti_ump::Message;
use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
use tutti_session::{
    IntoPatch, Key, MidiClipControls, NotesControls, Patch, Session, Speakers, midi_clip, node,
    notes, wire,
};

const KEYS: Key<NotesControls> = Key::new(1);
const SYNTH: Key<InstrumentControls> = Key::new(2);
const TAKE: Key<MidiClipControls> = Key::new(3);

/// A quarter of a second, which is half a beat at 120 beats per minute.
const HALF_BEAT: Samples = Samples::new(12_000);

/// The keys, a synthesizer that they play, and the speakers.
fn band() -> Patch {
    (
        notes(KEYS),
        node(SYNTH, VoiceConfig::default(), |config| {
            let (voice, _) = SynthVoice::new();
            Instrument::new(*config, MelodicPatch, voice)
        }),
        wire(KEYS, SYNTH),
        wire(SYNTH, Speakers),
    )
        .into_patch()
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args_os()
        .nth(1)
        .ok_or("give the path of the file to write")?;

    let (session, mut offline) = Session::builder().offline()?;
    session.patch(band())?;
    // The first bar of the song.
    let recording = session.record_events(KEYS, Beat::ZERO..Beat::new(4.0))?;
    let task = recording.into_midi_clip();
    session.transport().play(At::NextBlock)?;
    let keys = session.controls(KEYS)?;
    // C, E and G.
    for number in [60, 64, 67] {
        let note = NoteNumber::new(number).ok_or("no such note")?;
        let pressed = ChannelVoice::note_on(note, Velocity::MAX);
        keys.now().send(Message::midi2(MidiChannel::MIN, pressed))?;
        offline.render(HALF_BEAT, |_| {});
        let released = ChannelVoice::note_off(note, Velocity::MAX);
        keys.now()
            .send(Message::midi2(MidiChannel::MIN, released))?;
        offline.render(HALF_BEAT, |_| {});
    }
    // Past the end of the bar, where the recording ends.
    offline.render(Samples::new(3 * 48_000), |_| {});
    // The rendering is on this thread, so the task has ended by now, and this does not wait.
    let (take, config) = task.wait();

    let (file, _) = take.to_clip(&config)?;
    fs::write(path, file.to_bytes())?;
    for (beat, message) in take.packets() {
        println!("beat {:.2}: {message:?}", beat.get());
    }

    // The take plays where it was recorded, on the synthesizer that stays in the patch.
    session.patch((band(), midi_clip(TAKE, take, config), wire(TAKE, SYNTH)))?;
    session.transport().stop(StopMode::Stop, At::NextBlock)?;
    session.transport().play(At::NextBlock)?;
    let mut peak = 0.0_f32;
    offline.render(Samples::new(2 * 48_000), |block| {
        let samples = block.plane(0).iter();
        peak = samples.fold(peak, |peak, sample| peak.max(sample.abs()));
    });
    assert!(peak > 0.01, "the take is silent");
    println!("played again, up to {peak:.2} of full scale");
    Ok(())
}
