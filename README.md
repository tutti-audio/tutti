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

## Status

tutti is being put together again from smaller crates, and **is not finished**: it plays oscillators,
filters and effects on a sound card, but no clips, notes or plugins yet. [`tutti`](crates/tutti) has
a first example. Each part has a repository of its own:

| Part | Repositories |
|---|---|
| Units, tempo, meter, parameters | [tutti-units](https://github.com/tutti-audio/tutti-units) |
| Audio buffers | [tutti-buffers](https://github.com/tutti-audio/tutti-buffers) |
| The graph and its renderer | [tutti-graph](https://github.com/tutti-audio/tutti-graph), [tutti-rt](https://github.com/tutti-audio/tutti-rt) |
| Transport | [tutti-timeline](https://github.com/tutti-audio/tutti-timeline), [tutti-sync](https://github.com/tutti-audio/tutti-sync) |
| DSP and nodes | [tutti-dsp](https://github.com/tutti-audio/tutti-dsp), [tutti-nodes](https://github.com/tutti-audio/tutti-nodes) |
| Sound cards | [tutti-audio-device](https://github.com/tutti-audio/tutti-audio-device) |
| Audio files, export | [tutti-audio-formats](https://github.com/tutti-audio/tutti-audio-formats), [tutti-export](https://github.com/tutti-audio/tutti-export) |
| SFZ and SoundFont | [tutti-sfz](https://github.com/tutti-audio/tutti-sfz), [tutti-soundfont](https://github.com/tutti-audio/tutti-soundfont) |
| MIDI | [tutti-midi-spec](https://github.com/tutti-audio/tutti-midi-spec), [tutti-midi](https://github.com/tutti-audio/tutti-midi), [tutti-midi-platform](https://github.com/tutti-audio/tutti-midi-platform) |
| Plugins: CLAP, VST 3, Audio Units, ARA | [tutti-plugin](https://github.com/tutti-audio/tutti-plugin), [tutti-plugin-formats](https://github.com/tutti-audio/tutti-plugin-formats), [tutti-ipc](https://github.com/tutti-audio/tutti-ipc), [tutti-vst3-sys](https://github.com/tutti-audio/tutti-vst3-sys), [tutti-ara-sys](https://github.com/tutti-audio/tutti-ara-sys) |

What belongs here is [`tutti-session`](crates/tutti-session), which wires them together and keeps
them running, and [`tutti`](crates/tutti), the one crate an app depends on. The session plays
on a sound card and renders offline.

The engine as it was before the split is under the tag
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
