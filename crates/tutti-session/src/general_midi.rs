//! A General MIDI setup of a SoundFont unit: the unit, then its chorus and
//! reverb, then the sum of the three.
//!
//! A [`SoundFontUnit`](tutti_soundfont::SoundFontUnit) has no effect inside it.
//! It has five outputs (the dry pair, the chorus send pair and the reverb
//! send), and a synthesizer with the sound of a General MIDI one needs what its
//! sends were for. [`GeneralMidi`] declares them: the chorus is a `ModDelayNode`
//! with [`ModDelayConfig::general_midi_chorus`] (wet only), the reverb a
//! [`FreeverbConfig`], the graph sums the dry pair and both effects' pairs into
//! one stereo mix (each of the fader's two inputs has three sources), and a
//! [`BusStripConfig`] after the sum is the setup's fader, whose output is the
//! strip key's. The sends are post-fader, as a mixer channel's are: the
//! strip's gain and its [`NodeMode`](tutti_graph::NodeMode) act on the whole
//! mix, effects included.
//!
//! Nothing else is needed to hear it; nothing here is required either: a host
//! that wants a different reverb, two units into one chorus or no chorus
//! declares the unit's [`node_output`](crate::InstrumentDecl::node_output)s
//! itself.

use tutti_buffers::ChannelTopology;
use tutti_nodes::{BusStripConfig, FreeverbConfig, ModDelayConfig};
use tutti_soundfont::SoundFontConfig;

use crate::patch::{Declarations, IntoPatch, PatchTarget, Sealed};
use crate::{InstrumentDecl, NodeDecl, WireStart};

/// A SoundFont unit declared with its chorus and reverb, and the fader that
/// sums the three: four keys of the app's own, one part of a patch.
///
/// The unit is an [`InstrumentDecl`]: MIDI is sent through its
/// [keys](crate::Session::take_keys), and its [`initial_gain`](InstrumentDecl::initial_gain)
/// is the **dry level** (a strip on the dry pair only, before the sum). The
/// setup's own fader, the `strip` key, is after the sum and so takes the
/// effects with it; so does muting it. The mix is the strip key's output
/// channels 0 and 1 (left and right). It is not wired to the main output:
/// that is the app's (`Mention::new(strip).connect(MainOutput)`), since a
/// second setup must not take the first's place. A send's level is the
/// font's and the channel's (CC 91 and CC 93), not a gain's.
///
/// Each effect declares its own tail, so an export that ends at the last
/// note-off keeps the release and then the room's ring-out.
#[must_use = "a declaration is part of a patch only once `Session::patch` takes it"]
#[derive(Debug)]
pub struct GeneralMidi<K> {
    unit: InstrumentDecl<K, SoundFontConfig>,
    chorus: K,
    reverb: K,
    strip: K,
}

impl<K> GeneralMidi<K> {
    /// The unit with a chorus under `chorus`, a reverb under `reverb` and the
    /// fader under `strip`.
    pub fn new(unit: InstrumentDecl<K, SoundFontConfig>, chorus: K, reverb: K, strip: K) -> Self {
        Self {
            unit,
            chorus,
            reverb,
            strip,
        }
    }
}

/// The unit, its effects, the fader and the wires between them.
impl<K, G> IntoPatch<K, G> for GeneralMidi<K>
where
    K: Clone,
    G: PatchTarget,
    InstrumentDecl<K, SoundFontConfig>: IntoPatch<K, G>,
    NodeDecl<K, ModDelayConfig>: IntoPatch<K, G>,
    NodeDecl<K, FreeverbConfig>: IntoPatch<K, G>,
    NodeDecl<K, BusStripConfig>: IntoPatch<K, G>,
{
    fn add_to(self, patch: &mut Declarations<K, G>, sealed: Sealed) {
        let Self {
            unit,
            chorus,
            reverb,
            strip,
        } = self;
        let chorus = NodeDecl::new(
            chorus,
            ModDelayConfig::general_midi_chorus(ChannelTopology::STEREO),
        );
        let reverb = NodeDecl::new(reverb, FreeverbConfig::new());
        let strip = NodeDecl::new(strip, BusStripConfig::new(ChannelTopology::STEREO));
        // The unit's outputs: dry L/R (its strip's), chorus send L/R, reverb
        // send.
        let sends = (
            unit.node_output(2).connect(chorus.input(0)),
            unit.node_output(3).connect(chorus.input(1)),
            unit.node_output(4).connect(reverb.input(0)),
        );
        // The fader's inputs sum the dry pair, the chorus and the reverb, each
        // stereo, left on port 0 and right on port 1.
        let sum = [0, 1].map(|channel| {
            (
                unit.output(channel).connect(strip.input(channel)),
                chorus.output(channel).connect(strip.input(channel)),
                reverb.output(channel).connect(strip.input(channel)),
            )
        });
        unit.add_to(patch, sealed);
        chorus.add_to(patch, sealed);
        reverb.add_to(patch, sealed);
        strip.add_to(patch, sealed);
        sends.add_to(patch, sealed);
        sum.add_to(patch, sealed);
    }
}
