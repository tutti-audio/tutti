# tutti

tutti is an audio engine for apps that play and mix sound, such as a digital audio workstation (DAW).
An app says what should be heard, and tutti plays it without a break in the sound.

* Play oscillators, filters and effects on the speakers, or render them without a sound card.
* Connect them as you like, and change that while they play.
* Set a parameter from any thread, as from a knob that the user turns.
* Play, stop, loop and seek on an exact beat.

It is the one crate that an app depends on. It is not finished: clips, notes, recording and plugins
come next.

## Example

This plays a quiet tone on the default sound card:

```rust,no_run
use std::{thread, time::Duration};
use tutti::nodes::oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti::units::{Amplitude, Hz};
use tutti::{Key, Session, Speakers, node, wire};

const TONE: Key<OscillatorControls> = Key::new(1);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let session = Session::start()?;
    session.patch((
        node(TONE, OscillatorWave::Sine, |wave| {
            Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
        }),
        wire(TONE, Speakers),
    ))?;
    thread::sleep(Duration::from_secs(1));

    // An octave lower. A parameter is set at once, without another patch.
    session.controls(TONE)?.now().frequency.store(Hz::new(220.0));
    thread::sleep(Duration::from_secs(1));
    Ok(())
}
```

The sound stops when `session` is dropped. Without a sound card, `Session::start` is not an error:
the sound begins when the user plugs one in, and `session.output_state()` says whether it plays. The
[`session`] module explains how a patch works, and how to render without a sound card.

## Features

- `cpal` (default): playing on a sound card. On Linux it needs the ALSA headers (`libasound2-dev`).
- `nodes` (default): the oscillators, filters and effects in `tutti::nodes`.
- `serde`: saving and loading.

[`session`]: https://github.com/tutti-audio/tutti/tree/main/crates/tutti-session
