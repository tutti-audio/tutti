//! A quiet tone on the default sound card. Unplug the headphones to see the session go on with another
//! device.
//!
//! `cargo run -p tutti-session --features cpal --example play`

use std::error::Error;
use std::io;
use std::thread;

use tutti_nodes_filter::{Response, Svf, SvfControls};
use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
use tutti_session::tutti_graph::ChannelMap;
use tutti_session::{Key, Session, Speakers, node, wire};
use tutti_units::{Amplitude, Hz, Q};

const TONE: Key<OscillatorControls, u32> = Key::new(1);
const FILTER: Key<SvfControls, u32> = Key::new(2);

fn main() -> Result<(), Box<dyn Error>> {
    let session = Session::builder().speakers(ChannelMap::MONO).start()?;
    let mut events = session.events();
    println!("{:?}", session.output_state());
    thread::spawn(move || {
        while let Some(event) = events.wait() {
            println!("{event:?}");
        }
    });

    session.patch((
        node(TONE, OscillatorWave::Saw, |wave| {
            Oscillator::new(*wave, Hz::new(110.0), Amplitude::new(0.02).unwrap())
        }),
        node(FILTER, Response::LowPass, |response| {
            Svf::new(ChannelMap::MONO, *response, Hz::new(400.0), Q::BUTTERWORTH)
        }),
        wire(TONE, FILTER),
        wire(FILTER, Speakers),
    ))?;

    println!("Type a cutoff in hertz, or an empty line to stop.");
    for line in io::stdin().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        match line.parse() {
            Ok(hertz) => session.controls(FILTER)?.cutoff.store(Hz::new(hertz)),
            Err(error) => println!("{error}"),
        }
    }
    Ok(())
}
