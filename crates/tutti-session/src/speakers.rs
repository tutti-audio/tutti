//! The part of the graph behind the [`Speakers`](crate::Speakers).

use tutti_graph::port::AudioSink;
use tutti_graph::{AudioInput, ChannelMap, Declaration, Graph, NodeKey, Port, Wire};
use tutti_nodes_spatial::Fold;

/// The output of the graph with the channels of the speakers.
const STRAIGHT: NodeKey = NodeKey::new(0);
/// Gives a mono signal the channels of the speakers.
const FROM_MONO: NodeKey = NodeKey::new(1);
/// Gives what the speakers play to each of the outputs.
const SPLIT: NodeKey = NodeKey::new(2);
/// The conversions for devices with fewer channels, and the outputs with their sound.
const TO_STEREO: NodeKey = NodeKey::new(3);
const STEREO: NodeKey = NodeKey::new(4);
const TO_MONO: NodeKey = NodeKey::new(5);
const MONO: NodeKey = NodeKey::new(6);
/// The first key that is free for the nodes of a patch.
pub(crate) const FIRST_FREE: u64 = 7;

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
#[cfg_attr(
    not(feature = "cpal"),
    expect(dead_code, reason = "only a device chooses")
)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpeakerOutput {
    pub(crate) key: NodeKey,
    pub(crate) channels: usize,
}

/// Adds speakers with `channels` to the empty `graph`. If they are for a device, there are outputs with
/// fewer channels too.
pub(crate) fn add_speakers(
    graph: &mut Graph<f32>,
    channels: ChannelMap,
    for_device: bool,
) -> (SpeakerInputs, Vec<SpeakerOutput>) {
    let mut outputs = vec![SpeakerOutput {
        key: STRAIGHT,
        channels: channels.channels().count(),
    }];
    let straight = add_output(graph, STRAIGHT, channels);
    let mut speakers = straight.to_end();
    if for_device {
        let fewer = [
            (TO_STEREO, STEREO, ChannelMap::STEREO),
            (TO_MONO, MONO, ChannelMap::MONO),
        ];
        let is_fewer = |other: &ChannelMap| other.channels() < channels.channels();
        // Numbered channels have no place, so there is nothing to convert them by.
        let folds = fewer.into_iter().filter(|(.., other)| is_fewer(other));
        let folds = folds.filter_map(|(node, output, other)| {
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
                    channels: other.channels().count(),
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
