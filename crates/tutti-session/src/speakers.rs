//! The part of the graph behind the [`Speakers`](crate::Speakers).

use tutti_audio_device::Routing;
use tutti_buffers::SoundSystem;
use tutti_graph::port::AudioSink;
use tutti_graph::{AudioInput, ChannelMap, Declaration, Graph, NodeKey, Port, Wire};
use tutti_nodes_spatial::Fold;

/// The output of the graph with the channels of the speakers.
const STRAIGHT: NodeKey = NodeKey::new(0);
/// Gives a mono signal the channels of the speakers.
const FROM_MONO: NodeKey = NodeKey::new(1);
/// Gives what the speakers play to each of the outputs.
const SPLIT: NodeKey = NodeKey::new(2);
/// The channels that the sound is mixed to for a device without the speakers of the session. The
/// first one that the device has is used, so each comes before those it contains.
const OTHERS: [SoundSystem; 11] = [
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
/// The first key of the conversions to them. Each is followed by the output with its sound.
const FIRST_OTHER: u64 = 3;
/// The first key that is free for the nodes of a patch.
pub(crate) const FIRST_FREE: u64 = FIRST_OTHER + 2 * OTHERS.len() as u64;

/// Where the wires to the speakers end.
#[derive(Clone, Copy)]
pub(crate) struct SpeakerInputs {
    speakers: Port<AudioSink>,
    /// For a mono signal, if the speakers have other channels and a place for it.
    mono: Option<Port<AudioSink>>,
}

impl SpeakerInputs {
    /// Returns the input for a signal of `channels`.
    pub(crate) fn find(&self, channels: &ChannelMap) -> Port<AudioSink> {
        let mono = self.mono.filter(|_| *channels == ChannelMap::MONO);
        mono.unwrap_or(self.speakers)
    }
}

/// An output of the graph that a device can play.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpeakerOutput {
    pub(crate) key: NodeKey,
    pub(crate) channels: ChannelMap,
}

/// Adds speakers with `channels` to the empty `graph`. If they are for a device, there are outputs for
/// one without these speakers too. The best comes first.
pub(crate) fn add_speakers(
    graph: &mut Graph<f32>,
    channels: ChannelMap,
    for_device: bool,
) -> (SpeakerInputs, Vec<SpeakerOutput>) {
    let mut outputs = vec![SpeakerOutput {
        key: STRAIGHT,
        channels,
    }];
    let straight = add_output(graph, STRAIGHT, channels);
    let mut speakers = straight.to_end();
    if for_device {
        let keys = (FIRST_OTHER..).step_by(2);
        let keys = keys.map(|key| (NodeKey::new(key), NodeKey::new(key + 1)));
        let others = keys.zip(OTHERS.map(ChannelMap::from));
        // Where the speakers have their places, they play as they are.
        let others =
            others.filter(|(_, other)| Routing::by_speaker(STRAIGHT, channels, *other).is_none());
        // Numbered and ambisonic channels are of no speaker, so there is nothing to mix them by.
        let folds = others.filter_map(|((node, output), other)| {
            Some((node, output, other, Fold::new(&channels, &other).ok()?))
        });
        let folds: Vec<_> = folds.collect();
        if let Some(split) = Fold::new(&channels, &channels)
            .ok()
            .filter(|_| !folds.is_empty())
        {
            let split = add_fold(graph, SPLIT, split);
            connect(graph, split, speakers);
            speakers = split.input;
            for (node, output, other, fold) in folds {
                let fold = add_fold(graph, node, fold);
                connect(graph, split, fold.input);
                let end = add_output(graph, output, other).to_end();
                connect(graph, fold, end);
                outputs.push(SpeakerOutput {
                    key: output,
                    channels: other,
                });
            }
        }
    }
    let mono = Fold::new(&ChannelMap::MONO, &channels).ok();
    let mono = mono.filter(|_| channels != ChannelMap::MONO).map(|fold| {
        let fold = add_fold(graph, FROM_MONO, fold);
        connect(graph, fold, speakers);
        fold.input
    });
    let inputs = SpeakerInputs { speakers, mono };
    (inputs, outputs)
}

/// A fold in the graph.
#[derive(Clone, Copy)]
struct Placed {
    input: Port<AudioSink>,
    output: Port<tutti_graph::AudioOutput>,
}

fn add_fold(graph: &mut Graph<f32>, key: NodeKey, fold: Fold<f32>) -> Placed {
    let added = graph.add(key, fold).map_err(|error| error.to_string());
    let declaration: Declaration = added.expect("the key is free, and a fold can be prepared");
    let [input] = declaration.audio_inputs().indices().expect("one input");
    let [output] = declaration.audio_outputs().indices().expect("one output");
    Placed {
        input: Port::new(key, AudioSink::from(input)),
        output: Port::new(key, output),
    }
}

fn add_output(graph: &mut Graph<f32>, key: NodeKey, channels: ChannelMap) -> Port<AudioInput> {
    let output = graph.add_output(key, channels);
    output.expect("the key is free")
}

fn connect(graph: &mut Graph<f32>, from: Placed, to: Port<AudioSink>) {
    let wire = Wire::audio(from.output, to);
    graph
        .connect(wire)
        .expect("both ends have the same channels");
}
