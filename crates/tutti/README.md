# tutti

[![CI](https://github.com/tutti-audio/tutti/actions/workflows/ci.yml/badge.svg)](https://github.com/tutti-audio/tutti/actions/workflows/ci.yml)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![rust 1.100+](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](https://github.com/tutti-audio/tutti/blob/main/Cargo.toml)

tutti is an audio engine for apps that play and mix sound, such as a digital audio workstation (DAW).
An app says what should be heard, and tutti plays it without a break in the sound.

* Play oscillators, filters and effects on the speakers, or render them without a sound card.
* Connect one to another, and change that while they play.
* Play synthesizers from MIDI keyboards or from keys on the screen, also those that are MIDI
  devices.
* Make a MIDI port that other programs connect to, on Linux and macOS.
* Set a parameter from any thread, as from a knob that the user turns.
* Play, stop, seek and loop a song's beat, for a metronome and for effects that follow its tempo.
* Follow the MIDI Clock or Time Code of another device, or send it a MIDI Clock.

It is not finished: plugins come next.

## Example

This plays a tone for a second, and then the same tone an octave lower:

```rust,no_run
use std::{thread, time::Duration};
use tutti::nodes::oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti::units::{Amplitude, Hz};
use tutti::{Key, Session, Speakers, node, wire};

// The app's own number for the tone. The type says which parameters it has.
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

It needs this in `Cargo.toml`, and on Linux the ALSA headers (`libasound2-dev` on Debian and
Ubuntu):

```toml
[dependencies]
tutti = { git = "https://github.com/tutti-audio/tutti" }
```

## Features

* `cpal`, on by default: playing on a sound card.
* `nodes`, on by default: the oscillators, filters and effects in `tutti::nodes`.
* `export`, on by default: writing a song to a sound file.
* `midi`, on by default: MIDI devices, with `midi_input`, `midi_output` and
  `TransportControls::follow`.
* `wav`, `aiff`, `flac`, `mp3`, `vorbis`, all on by default: reading these sound files.
* `soundfont`, `sfz`: instruments from SoundFont and SFZ files.
* `pipewire`, `pulseaudio`: on Linux, playing through PipeWire or PulseAudio where it runs. Without
  them, the sound goes through ALSA. PipeWire needs `libpipewire-0.3-dev` and `libclang-dev` to build.
* `serde`: saving and loading the settings of a project, such as clips and knobs, with
  [serde](https://serde.rs). Sounds and notes are files of their own.

## More

* `cargo doc --open -p tutti` shows the documentation. `tutti::session` has a tour of what an app can
  do.
* [`examples/egui`](https://github.com/tutti-audio/tutti/tree/main/examples/egui) is a metronome with
  a window, made with [egui](https://github.com/emilk/egui). `cargo run` in that folder starts it.
* Needs Rust 1.100 or newer.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
