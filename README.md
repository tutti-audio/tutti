<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/tutti-banner-dark.svg">
    <img alt="tutti" src="assets/brand/tutti-banner-light.svg" width="640">
  </picture>
</h1>

A real-time audio engine for building DAWs in Rust.

[![CI](https://img.shields.io/github/actions/workflow/status/tutti-audio/tutti/ci.yml?branch=main&style=flat&label=CI)](https://github.com/tutti-audio/tutti/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-blue?style=flat)](#license)

</div>

Audio software has always felt a little chaotic to us: formats with their own
rules, specs with their own corners, vendor quirks no document mentions, and
systems code and DSP math in the same program. tutti is our attempt to tame
that chaos with Rust's expressive type system.

* Play oscillators, filters and effects on the speakers, or render them without a sound card.
* Add, remove and rewire them while the sound goes on without a break.
* Turn a knob from any thread, and hear it at once.
* Play sound files at a place in the song, from memory or from the disk.
* Play synthesizers from MIDI keyboards, or from keys on the screen.
* Make a MIDI port that other programs connect to, on Linux and macOS.
* Play, stop, seek and loop a song's beat.

**It is not finished.** Plugins cannot be played with it yet. Most of their parts are
written, in repositories of their own ([below](#the-parts)).

## Example

```toml
[dependencies]
tutti = { git = "https://github.com/tutti-audio/tutti" }
```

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

    session.controls(TONE)?.now().frequency.store(Hz::new(220.0));
    thread::sleep(Duration::from_secs(1));
    Ok(())
}
```

On Linux it needs the ALSA headers (`libasound2-dev` on Debian and Ubuntu).

## The parts

Most apps need only the first of these. The others can each be used without the rest of tutti.

### Playing

| Looking for | Use |
|---|---|
| Everything an app needs, in one crate | [`tutti`](crates/tutti) |
| Saying what should be heard, and changing it while it plays | [`tutti-session`](crates/tutti-session) |
| Connecting audio processors to one another, and running them | [tutti-graph](https://github.com/tutti-audio/tutti-graph) |
| Playing on a sound card, and recording from one | [tutti-audio-device](https://github.com/tutti-audio/tutti-audio-device) |
| A song's position: play, stop, seek, loop and tempo changes | [tutti-timeline](https://github.com/tutti-audio/tutti-timeline) |
| Following the tempo and position of another machine | [tutti-sync](https://github.com/tutti-audio/tutti-sync) |

### Sound

| Looking for | Use |
|---|---|
| Ready-made instruments, effects, mixing and metering for the graph | [tutti-nodes](https://github.com/tutti-audio/tutti-nodes) |
| The same algorithms without the graph, and audio analysis | [tutti-dsp](https://github.com/tutti-audio/tutti-dsp) |
| Playing SFZ instruments | [tutti-sfz](https://github.com/tutti-audio/tutti-sfz) |
| Playing SoundFonts | [tutti-soundfont](https://github.com/tutti-audio/tutti-soundfont) |
| Reading tuning files (`.scl` and `.kbm`), to play in another scale | [tutti-scala](https://github.com/tutti-audio/tutti-scala) |

### Audio files

| Looking for | Use |
|---|---|
| Reading and writing WAV, AIFF, FLAC, MP3 and Ogg Vorbis files | [tutti-audio-formats](https://github.com/tutti-audio/tutti-audio-formats) |
| Reading a sound file while it plays, and converting its sample rate | [tutti-stream](https://github.com/tutti-audio/tutti-stream) |
| Exporting a song to a file: sample rate, loudness, fades and tags | [tutti-export](https://github.com/tutti-audio/tutti-export) |

### MIDI

| Looking for | Use |
|---|---|
| MIDI messages, files and rules, for MIDI 1.0 and 2.0 | [tutti-midi-spec](https://github.com/tutti-audio/tutti-midi-spec) |
| MIDI ports, and MIDI over a network | [tutti-midi](https://github.com/tutti-audio/tutti-midi) |
| The MIDI system of Linux, macOS or Windows, called directly | [tutti-midi-platform](https://github.com/tutti-audio/tutti-midi-platform) |

### Plugins

| Looking for | Use |
|---|---|
| Finding, loading and running plugins: CLAP, VST 3 and, on macOS, Audio Units | [tutti-plugin](https://github.com/tutti-audio/tutti-plugin) |
| One plugin format, called directly | [tutti-plugin-formats](https://github.com/tutti-audio/tutti-plugin-formats) |
| The raw interfaces of VST 3 and ARA | [tutti-vst3-sys](https://github.com/tutti-audio/tutti-vst3-sys), [tutti-ara-sys](https://github.com/tutti-audio/tutti-ara-sys) |

### Building blocks

| Looking for | Use |
|---|---|
| Types for hertz, decibels, beats, tempo and other quantities | [tutti-units](https://github.com/tutti-audio/tutti-units) |
| Audio in memory: samples, channels and blocks | [tutti-buffers](https://github.com/tutti-audio/tutti-buffers) |
| Passing data to and from the audio thread without making it wait | [tutti-rt](https://github.com/tutti-audio/tutti-rt) |
| Sharing memory and signals between two processes | [tutti-ipc](https://github.com/tutti-audio/tutti-ipc) |

## Good to know

* `cargo doc --open -p tutti` shows the documentation, with a tour of what an app can do.
* Nothing is on crates.io yet.
* The engine as it was before it was split into these parts is under the tag
  [`before-split-cleanup`](https://github.com/tutti-audio/tutti/tree/before-split-cleanup).

## Getting help

Open an [issue](https://github.com/tutti-audio/tutti/issues).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Supported Rust versions

tutti supports the stable Rust pinned in
[`rust-toolchain.toml`](rust-toolchain.toml), and CI tests only that
toolchain.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in tutti by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
