//! The part of the graph behind the [`Speakers`](crate::Speakers).

use crate::sample::SessionSample;
use tutti_audio_device::{GraphOutput, Routing};
use tutti_buffers::SoundSystem;
use tutti_graph::port::AudioSink;
use tutti_graph::{AudioInput, ChannelMap, Declaration, Graph, NodeKey, Port, Wire};
use tutti_nodes_spatial::Fold;

/// The output of the graph with the channels of the speakers.
const SPEAKERS_OUTPUT: NodeKey = NodeKey::new(0);
/// Gives a mono signal the channels of the speakers.
const MONO_MIXER: NodeKey = NodeKey::new(1);
/// Passes what the speakers play on to each of the outputs.
const OUTPUT_SPLITTER: NodeKey = NodeKey::new(2);
/// The layouts that the sound is mixed to for a device without the speakers of the session. The
/// first one that the device has is used, so each comes before those it contains.
const MIXED_LAYOUTS: [SoundSystem; 11] = [
    SoundSystem::Surround714,
    SoundSystem::Surround712,
    SoundSystem::Surround514,
    SoundSystem::Surround512,
    SoundSystem::Surround71,
    SoundSystem::Surround70,
    SoundSystem::Surround51,
    SoundSystem::Surround50,
    SoundSystem::Quad,
    SoundSystem::Stereo,
    SoundSystem::Mono,
];
/// The key of the first mixer to one of them. The key after each is that of its output.
const FIRST_MIXER_KEY: u64 = 3;
/// The first key that is free for the nodes of a patch.
pub(crate) const FIRST_NODE_KEY: u64 = FIRST_MIXER_KEY + 2 * MIXED_LAYOUTS.len() as u64;

/// Where the wires to the speakers end.
#[derive(Clone, Copy)]
pub(crate) struct SpeakerInputs {
    speakers_input: Port<AudioSink>,
    /// For a mono signal, if the speakers have other channels and a place for it.
    mono_input: Option<Port<AudioSink>>,
}

impl SpeakerInputs {
    /// Returns the input for a signal of `channels`.
    pub(crate) fn find_input(&self, channels: &ChannelMap) -> Port<AudioSink> {
        let mono_input = self.mono_input.filter(|_| *channels == ChannelMap::MONO);
        mono_input.unwrap_or(self.speakers_input)
    }
}

/// Adds speakers with `channels` to the empty `graph`. If they are for a device, there are outputs
/// for one without these speakers too. The best comes first.
pub(crate) fn add_speakers<F: SessionSample>(
    graph: &mut Graph<F>,
    channels: ChannelMap,
    is_for_device: bool,
) -> (SpeakerInputs, Vec<GraphOutput>) {
    let mut graph_outputs = vec![GraphOutput::new(SPEAKERS_OUTPUT, channels)];
    let mut speakers_input = add_output(graph, SPEAKERS_OUTPUT, channels).to_end();
    if is_for_device {
        let keys = (FIRST_MIXER_KEY..).step_by(2);
        let keys = keys.map(|key| (NodeKey::new(key), NodeKey::new(key + 1)));
        let layouts = keys.zip(MIXED_LAYOUTS.map(ChannelMap::from));
        // Where the speakers have their places, they play as they are.
        let layouts = layouts.filter(|(_, layout)| {
            Routing::by_speaker(SPEAKERS_OUTPUT, channels, *layout).is_none()
        });
        // Numbered and ambisonic channels are of no speaker, so there is nothing to mix them by.
        let mixers = layouts.filter_map(|((mixer_key, output_key), layout)| {
            let mixer = Fold::new(&channels, &layout).ok()?;
            Some((mixer_key, output_key, layout, mixer))
        });
        let mixers: Vec<_> = mixers.collect();
        if let Some(splitter) = Fold::new(&channels, &channels)
            .ok()
            .filter(|_| !mixers.is_empty())
        {
            let splitter = add_mixer(graph, OUTPUT_SPLITTER, splitter);
            connect(graph, splitter, speakers_input);
            speakers_input = splitter.input;
            for (mixer_key, output_key, layout, mixer) in mixers {
                let mixer = add_mixer(graph, mixer_key, mixer);
                connect(graph, splitter, mixer.input);
                let output = add_output(graph, output_key, layout).to_end();
                connect(graph, mixer, output);
                graph_outputs.push(GraphOutput::new(output_key, layout));
            }
        }
    }
    let mono_mixer = Fold::new(&ChannelMap::MONO, &channels).ok();
    let mono_mixer = mono_mixer.filter(|_| channels != ChannelMap::MONO);
    let mono_input = mono_mixer.map(|mixer| {
        let mixer = add_mixer(graph, MONO_MIXER, mixer);
        connect(graph, mixer, speakers_input);
        mixer.input
    });
    (
        SpeakerInputs {
            speakers_input,
            mono_input,
        },
        graph_outputs,
    )
}

/// The ports of a mixer in the graph.
#[derive(Clone, Copy)]
struct MixerPorts {
    input: Port<AudioSink>,
    output: Port<tutti_graph::AudioOutput>,
}

fn add_mixer<F: SessionSample>(graph: &mut Graph<F>, key: NodeKey, mixer: Fold<F>) -> MixerPorts {
    let added = graph.add(key, mixer).map_err(|error| error.to_string());
    let declaration: Declaration = added.expect("the key is free, and a mixer can be prepared");
    let [input] = declaration.audio_inputs().indices().expect("one input");
    let [output] = declaration.audio_outputs().indices().expect("one output");
    MixerPorts {
        input: Port::new(key, AudioSink::from(input)),
        output: Port::new(key, output),
    }
}

fn add_output<F: SessionSample>(
    graph: &mut Graph<F>,
    key: NodeKey,
    channels: ChannelMap,
) -> Port<AudioInput> {
    let output = graph.add_output(key, channels);
    output.expect("the key is free")
}

fn connect<F: SessionSample>(graph: &mut Graph<F>, from: MixerPorts, to: Port<AudioSink>) {
    let wire = Wire::audio(from.output, to);
    graph
        .connect(wire)
        .expect("both ends have the same channels");
}
