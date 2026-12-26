# tutti-session

Wires the tutti crates together. An app describes what should sound, and the session changes the
running graph to match.

```rust
use tutti_nodes_filter::{Response, Svf, SvfControls};
use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti_session::tutti_graph::{ChannelMap, Samples};
use tutti_session::{IntoPatch, Key, Session, Speakers, node, wire};
use tutti_units::{Amplitude, Hz, Q};

const TONE: Key<OscillatorControls> = Key::new(1);
const FILTER: Key<SvfControls> = Key::new(2);

fn song(response: Response) -> impl IntoPatch<u32> {
    (
        node(TONE, OscillatorWave::Saw, |wave| {
            Oscillator::new(*wave, Hz::new(220.0), Amplitude::new(0.5).unwrap())
        }),
        node(FILTER, response, |response| {
            Svf::new(ChannelMap::MONO, *response, Hz::new(1_000.0), Q::BUTTERWORTH)
        }),
        wire(TONE, FILTER),
        wire(FILTER, Speakers),
    )
}

let (session, mut offline) = Session::builder().offline()?;
session.patch(song(Response::LowPass))?;

// A parameter is set at once, without a patch.
session.controls(FILTER)?.now().cutoff.store(Hz::new(300.0));

// The oscillator goes on. Only the filter is built again, and its cutoff is still 300 Hz.
session.patch(song(Response::HighPass))?;

offline.render(Samples::new(48_000), |block| {
    let (_left, _right): (&[f32], &[f32]) = (block.plane(0), block.plane(1));
});
# Ok::<(), Box<dyn std::error::Error>>(())
```

- **`patch`** is the only way to change what sounds. It takes the whole description each time, so
  undo, opening a project and rendering to a file are all the same call. A patch that does not fit
  together is refused, and changes nothing.
- **A `Key`** is the app's own id of one node, with the type of the node's controls. A parameter that the node does
  not have, or a value of the wrong unit, does not compile.
- **The `Speakers`** take sound with their channels, stereo by default, or mono. Any other wire
  between different channels is refused, with an error that names both sides.
- **`session.values()`** returns the parameters of all nodes as one value to save, with serde
  (feature `serde`). As a part of a patch it sets them again.
- **`transport`** plays, stops and seeks on exact frames. Nodes that follow the song take its
  `source()`.
- **`Session::start()`** plays on the default sound card (feature `cpal`), as in
  `examples/play.rs`. When the device is lost, the session goes on with the next one, and `events()`
  tells what happens.
- **An `OutputConfig`** says which device to play on. It is plain data for the settings of the app:
  `OutputConfig::device(id)` is the one that the user chose, `SessionBuilder::output` starts with it, and
  `session.set_output` changes it. Any type that implements `OutputDevice` can take the place of the
  sound cards, with `SessionBuilder::output_devices` and without the feature `cpal`.
- **Nothing waits for the audio thread.** `patch` returns at once. Its `applied` is a future that needs
  no runtime and tells when the change is heard, and its `skipped` has the saved values that did not
  fit.

Undo, project files, tracks and paths belong to the app.

## License

MIT or Apache-2.0, at your option.
