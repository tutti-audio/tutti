//! The synth as a graph node: MIDI arrives
//! on an event input port, on its frame, from whatever feeds it — a
//! `MidiClipNode` (`tutti-midi-runtime`), an arpeggiator, a
//! hardware source — in the same block it was written.
//!
//! A keyboard reaches it the same way: through an event inlet
//! (`tutti_graph::EventInletNode`) wired to its input. Driven by hand (a test, a bench), its events are handed to it
//! the same way, through `tutti_node_contract::{drive_input, Direct}`.
//!
//! Its controls are its `ParamSet`, the rows its [`SynthConfig`](super::SynthConfig)
//! declares: the master volume and, when the config has a unison stack, its detune and
//! stereo spread, by `UnitParam`. The derive on the config writes the node's
//! `ParamNode`, so a fork carries no sounding voice and starts from the values last set
//! through the set.

use tutti_buffers::ChannelTopology;
use tutti_graph_node::{Chase, Cx, InEvents, Io, Node, Prepare, Shape, Status};
use tutti_rt::Param;
use tutti_units::{Amplitude, CentsSpan, Spread, UnitParam};
use tutti_voicing::VoiceAllocator;

use super::PolySynth;
use crate::lane::SynthFloat;

/// The most oscillator lanes (`polyphony` × unison sub-voices) a synth
/// may render and still declare [`Cost::Moderate`](tutti_graph_node::Cost).
///
/// The voice bank renders each SIMD group of lanes that holds a sounding
/// voice, so at full polyphony the synth costs what its lane count does.
/// Measured with a saw, every voice held:
/// 18–21 ns per frame and channel at 8 lanes, 74 at 32 (65 at 8 voices ×
/// 4 unison), about 2.2 more per lane, against `SvfFilterNode`'s 7.2
/// (`Moderate`'s reference) and `Heavy`'s 256. 16 lanes come to about
/// 38 ns, under the two classes' geometric middle (45); 20 would be over.
pub(super) const MODERATE_LANES: usize = 16;

impl<F: SynthFloat> PolySynth<F> {
    /// The ports every shape declares: stereo out and the MIDI event input.
    const PORTS: Shape = Shape::source(ChannelTopology::STEREO).events(1, 0);
    const EVENTS: InEvents = Self::PORTS
        .event_input(0)
        .expect("declared one event input");

    /// What the synth declares to the cost model: `Moderate` up to
    /// [`MODERATE_LANES`] oscillator lanes, `Heavy` past them.
    ///
    /// The editor reads it at every insert and re-prepare. The lane count
    /// is fixed when the synth is built, so every read agrees.
    pub(crate) fn cost(&self) -> tutti_graph_node::Cost {
        if self.config.polyphony.get() * usize::from(self.unison_voice_count().get())
            <= MODERATE_LANES
        {
            tutti_graph_node::Cost::Moderate
        } else {
            tutti_graph_node::Cost::Heavy
        }
    }
}

impl<F: SynthFloat> Node<F> for PolySynth<F> {
    /// No audio in, stereo out, one MIDI event input; the release as its
    /// tail. Events land on their frame ([`Resolution::Sample`](tutti_graph_node::Resolution::Sample)).
    fn shape(&self) -> Shape {
        // The unison engine is built with the synth or never (`&mut`
        // setters only), so every read of the shape declares the same ports.
        Self::PORTS
            .tail(self.release_tail())
            .cost(self.cost())
            .param_ports(self.declared_ports())
            // The channel state it hands the synth that replaces it (`chase`).
            .chase(VoiceAllocator::CHASE_MESSAGES as u32)
    }

    fn prepare(&mut self, p: &Prepare) {
        self.set_rate(p.sample_rate());
    }

    /// Always [`Status::Modified`]: the synth sounds after its input's last
    /// event (its release), so the executor must never park it.
    fn process(&mut self, _cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let frames = io.frames();
        if frames == 0 {
            return Status::Modified;
        }
        // A lane's value is any float: the span and the spread saturate it. A row the config
        // does not declare has no lane and no cell, and the engine keeps what it has.
        let detune = self
            .declared_param::<{ UnitParam::Detune as u16 }, _>(&io)
            .last_frame()
            .map(CentsSpan::clamped)
            .or_else(|| self.cells.detune.as_ref().map(Param::load));
        let spread = self
            .declared_param::<{ UnitParam::StereoSpread as u16 }, _>(&io)
            .last_frame()
            .map(Spread::new_clamped)
            .or_else(|| {
                let cell = self.cells.stereo_spread.as_ref()?;
                Some(Spread::new_clamped(cell.load().get()))
            });
        if let Some(unison) = &mut self.unison {
            unison.sync(detune, spread);
        }
        let blocks = io.sub_blocks(Self::EVENTS);
        let volume = self
            .declared_param::<{ UnitParam::Volume as u16 }, _>(&io)
            .last_frame()
            .map_or_else(
                || {
                    let cell = self.cells.volume.load();
                    if cell.get().is_finite() {
                        self.last_volume = cell;
                    }
                    self.last_volume
                },
                Amplitude::new,
            );
        let volume = Self::clamp_volume(volume);
        let (_, mut outputs) = io.split();
        let mut channels = outputs.iter_mut();
        let (Some(left), right) = (channels.next(), channels.next()) else {
            return Status::Modified;
        };
        match right {
            Some(right) => self.render_events(blocks, volume, &mut |i, l, r| {
                left[i] = l;
                right[i] = r;
            }),
            None => self.render_events(blocks, volume, &mut |i, l, _| left[i] = l),
        }
        Status::Modified
    }

    fn reset(&mut self) {
        self.reset_voices();
    }

    /// Hands the instrument that replaces this one every channel's
    /// controllers, pedals, pitch wheel, pressure and registered controllers,
    /// as MIDI 2.0 messages in the synth's Group (`VoiceAllocator::chase`): what a
    /// performer set survives a swap, whatever the successor is. The sounding
    /// notes are not carried (nothing re-strikes a held key), nor the
    /// per-note controllers or the key a portamento glides from. A synth has
    /// no program or bank.
    fn chase(&self, out: &mut Chase<'_>) {
        self.allocator.chase(self.config.group, |ump| {
            out.push(ump);
        });
    }

    fn param_base(&self, k: usize) -> Option<f64> {
        self.declared_base(k)
    }
}

/// The synth is an instrument in any width it renders in: MIDI on event input 0, its
/// stereo pair on outputs 0 and 1.
impl<F: SynthFloat> tutti_graph_node::InstrumentNode<F> for PolySynth<F> {}

#[cfg(test)]
mod tests;
