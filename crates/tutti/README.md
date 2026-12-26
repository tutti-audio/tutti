# tutti

A real-time audio engine for building DAWs in Rust.

This crate is the one an app will depend on. It is being built again: it re-exports the crates below
and `session`, which wires them together and plays them on a sound card.

```rust
use tutti::timeline::tutti_music::MeterMap;
use tutti::timeline::tutti_tempo::TempoMap;
use tutti::timeline::Transport;
use tutti::units::{Beat, Bpm, Frame, SampleRate, Samples};

let tempo = TempoMap::constant(Bpm::new(120.0).unwrap());
let transport = Transport::new(tempo, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
assert_eq!(transport.position_at(Frame::ZERO).beat, Beat::ZERO);
```
