# tutti-session

[![CI](https://github.com/tutti-audio/tutti/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](https://github.com/tutti-audio/tutti/blob/main/Cargo.toml)

tutti-session plays sound for an app. The app says what should be heard, and the session changes
what is playing to match, without a break in the sound.

* Play sound generators and effects on the speakers, or render them as fast as the computer can.
* Change the sound while it plays. What stays the same goes on undisturbed.
* Turn a knob from any thread, and hear it at once.
* Save the position of every knob, and set them all again.
* Play, stop, seek and loop a song's beat, for what follows it, such as a metronome.
* Play notes at a place in the song, such as those of a MIDI file.
* Load instruments from SoundFont and SFZ files, in the background.
* Play MIDI keyboards and synthesizers, and follow the MIDI Clock or Time Code of another device.
* Make a MIDI port that other programs see and connect to, on Linux and macOS.
* Carry on by itself when the headphones are unplugged.
* Play on the device that the user chose, and return to it when it is plugged in again.
* Compute in `f32`, or in `f64` where rounding would add up.

Most apps depend on [`tutti`](https://github.com/tutti-audio/tutti/tree/main/crates/tutti), which
has this crate in it.

## Example

This plays a tone for a second, and then the same tone an octave lower:

```rust,no_run
use std::{thread, time::Duration};
use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti_session::{Key, Session, Speakers, node, wire};
use tutti_units::{Amplitude, Hz};

// The app's own number for the tone. The type says which knobs it has.
const TONE: Key<OscillatorControls> = Key::new(1);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Plays on the default sound card until `session` is dropped.
    let session = Session::start()?;
    session.patch((
        // A 440 Hz sine wave at a tenth of full volume.
        node(TONE, OscillatorWave::Sine, |wave| {
            Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
        }),
        wire(TONE, Speakers),
    ))?;
    thread::sleep(Duration::from_secs(1));
    // Without a sound card this is not an error, because the user can plug one in.
    println!("{:?}", session.output_state());

    session.controls(TONE)?.now().frequency.store(Hz::new(220.0));
    thread::sleep(Duration::from_secs(1));
    Ok(())
}
```

It needs these in `Cargo.toml`:

```toml
[dependencies]
tutti-session = { git = "https://github.com/tutti-audio/tutti", features = ["cpal"] }
```

Take `tutti-nodes-oscillator` and `tutti-units` at the revisions that the
[`Cargo.toml` of this repository](https://github.com/tutti-audio/tutti/blob/main/Cargo.toml) has, so
that their types fit. The feature `cpal` brings the sound cards. On Linux it needs the ALSA headers
(`libasound2-dev` on Debian and Ubuntu).

## More

* `cargo doc --open -p tutti-session` shows the documentation, with a tour of what a session can do.
* `cargo run -p tutti-session --features cpal --example play` plays a tone with a filter to turn.
* `cargo run -p tutti-session --features cpal,soundfont --example midi_file -- song.mid gm.sf2`
  plays a MIDI file through a General MIDI SoundFont: with another, a program that it lacks is
  silent. A drum set that it lacks is played by the standard one, and is silent only if that is
  missing too. A compressed SoundFont (SF3) needs the feature `vorbis` too.
* `cargo run -p tutti-session --features cpal,plugin,serde --example plugin_save -- Synth.clap`
  plays a CLAP or VST 3 plugin in a process of its own, shows its window, and saves it.
  `--example plugin_open` plays it again as it was.
* Needs Rust 1.100 or newer.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
