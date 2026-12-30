//! A node that puts out a number, one that adds a number, and a session to render them.

use std::cmp::Ordering as IdOrdering;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use tutti_dsp_interpolation::Offset;
use tutti_graph_controls::{Control, Ports};
use tutti_param::{Controls, Param};
use tutti_session::tutti_buffers::{AudioBuf, Sample as _};
use tutti_session::tutti_graph::{
    AudioInPlace, AudioInput, AudioOutput, ChannelMap, Declaration, Io, Latency, Node,
    PrepareContext, PrepareError, Processor, SampleRate, Samples,
};
use tutti_session::tutti_timeline::At;
use tutti_session::{
    ClipAudio, ClipConfig, ClipControls, ClipSound, Key, NoControls, Offline, Patch, Session,
    SessionBuilder, Speakers, clip, node, wire,
};
use tutti_units::Gain;

use crate::TestSample;

/// Returns a builder of sessions with the sample type of this test binary.
pub(crate) fn session_builder() -> SessionBuilder<TestSample> {
    Session::builder().sample_type()
}

/// Returns a mono sound of `values` in the sample type of this test binary.
pub(crate) fn mono_sound(sample_rate: SampleRate, values: &[f32]) -> AudioBuf<TestSample> {
    let values: Vec<TestSample> = values.iter().map(|&value| value as TestSample).collect();
    AudioBuf::from_mono(sample_rate, &values)
}

/// Returns rendered samples as `f32`, in which the tests give what they expect.
pub(crate) fn to_f32(samples: &[TestSample]) -> impl Iterator<Item = f32> + '_ {
    samples.iter().copied().map(as_f32)
}

/// Returns one rendered sample as an `f32`.
pub(crate) fn as_f32(sample: TestSample) -> f32 {
    sample.to_f64() as f32
}

pub(crate) const SPEAKERS: ChannelMap = ChannelMap::MONO;

/// Puts out its level. An input moves the level, and none moves the trim.
#[derive(Clone, Controls)]
pub(crate) struct LevelControls {
    pub(crate) level: Param<Gain>,
    pub(crate) trim: Param<Gain>,
}

pub(crate) struct Level(LevelControls);

impl Level {
    pub(crate) fn new(level: f64) -> (Self, LevelControls) {
        let controls = LevelControls {
            level: Param::new(Gain::new(level)),
            trim: Param::new(Gain::new(0.0)),
        };
        (Self(controls.clone()), controls)
    }

    /// A level whose `level` is a parameter of the caller's.
    pub(crate) fn with_level(level: Param<Gain>) -> (Self, LevelControls) {
        let trim = Param::new(Gain::new(0.0));
        let controls = LevelControls { level, trim };
        (Self(controls.clone()), controls)
    }
}

struct LevelProcessor {
    level: Control<Gain>,
    trim: Param<Gain>,
    out: AudioOutput,
}

impl Node<TestSample> for Level {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut ports = Ports::new();
        let range = Gain::new(-1_000.0)..=Gain::new(1_000.0);
        let level = Control::declare(&mut ports, self.0.level.clone(), Offset::Linear, range);
        let out = ports.audio_output(SPEAKERS);
        let trim = self.0.trim.clone();
        Ok(ports.finish(LevelProcessor { level, trim, out }))
    }
}

impl Processor<TestSample> for LevelProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let (inputs, mut outputs) = io.audio();
        let mut out = outputs.get_mut(self.out);
        for (frame, sample) in out.plane_mut(0).iter_mut().enumerate() {
            *sample = (self.level.value_at(&inputs, frame) + self.trim.load().get()) as TestSample;
        }
    }
}

/// Adds a number to the signal, in the same buffer.
#[derive(Clone, Controls)]
pub(crate) struct AddControls {
    pub(crate) amount: Param<Gain>,
}

pub(crate) struct Add(AddControls);

impl Add {
    pub(crate) fn new(amount: f64) -> (Self, AddControls) {
        let controls = AddControls {
            amount: Param::new(Gain::new(amount)),
        };
        (Self(controls.clone()), controls)
    }
}

struct AddProcessor(AudioInPlace, Param<Gain>);

impl Node<TestSample> for Add {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let port = declaration.audio_in_place(SPEAKERS);
        Ok((
            declaration,
            Box::new(AddProcessor(port, self.0.amount.clone())),
        ))
    }
}

impl Processor<TestSample> for AddProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let amount = self.1.load().get() as TestSample;
        for sample in io.audio_in_place(self.0).plane_mut(0) {
            *sample += amount;
        }
    }
}

/// Delays the signal, and says so.
pub(crate) struct Delay(pub(crate) usize);

struct DelayProcessor {
    port: (AudioInput, AudioOutput),
    delay_line: VecDeque<TestSample>,
}

impl Node<TestSample> for Delay {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let input = declaration.audio_input(SPEAKERS);
        let output = declaration.audio_output(SPEAKERS);
        declaration.set_latency(Latency::new(Samples::new(self.0)).unwrap());
        let mut delay_line = VecDeque::with_capacity(self.0 + 1);
        delay_line.extend(std::iter::repeat_n(0.0, self.0));
        let port = (input, output);
        Ok((declaration, Box::new(DelayProcessor { port, delay_line })))
    }
}

impl Processor<TestSample> for DelayProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let (inputs, mut outputs) = io.audio();
        let input = inputs.get(self.port.0);
        let mut output = outputs.get_mut(self.port.1);
        for (from, to) in input.plane(0).iter().zip(output.plane_mut(0)) {
            self.delay_line.push_back(*from);
            *to = self.delay_line.pop_front().expect("one was put in");
        }
    }
}

pub(crate) const DELAY: Key<NoControls, TestId> = Key::new(TestId::Other(2));

pub(crate) fn delay_node(latency: usize) -> Patch<TestId, TestSample> {
    node(DELAY, latency, |latency| (Delay(*latency), NoControls))
}

/// Puts out silence, and counts the blocks it runs in.
pub(crate) struct BlockCounter(pub(crate) Arc<AtomicU32>);

struct BlockCounterProcessor(Arc<AtomicU32>, AudioOutput);

impl Node<TestSample> for BlockCounter {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(SPEAKERS);
        Ok((
            declaration,
            Box::new(BlockCounterProcessor(self.0.clone(), out)),
        ))
    }
}

impl Processor<TestSample> for BlockCounterProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        self.0.fetch_add(1, Ordering::Relaxed);
        io.audio_output(self.1).plane_mut(0).fill(0.0);
    }
}

/// Adds its second input to its port in place, and puts ten times the second input out.
pub(crate) struct AllPorts;

struct AllPortsProcessor(AudioInput, AudioInPlace, AudioOutput);

impl Node<TestSample> for AllPorts {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let input = declaration.audio_input(SPEAKERS);
        let output = declaration.audio_output(SPEAKERS);
        let in_place_port = declaration.audio_in_place(SPEAKERS);
        let processor = AllPortsProcessor(input, in_place_port, output);
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<TestSample> for AllPortsProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let input = io.audio_input(self.0).plane(0)[0];
        for sample in io.audio_in_place(self.1).plane_mut(0) {
            *sample += input;
        }
        io.audio_output(self.2).plane_mut(0).fill(10.0 * input);
    }
}

/// The ids of the nodes in the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) enum TestId {
    Level(u32),
    Add(u32),
    Other(u32),
}

pub(crate) const fn level(id: u32) -> Key<LevelControls, TestId> {
    Key::new(TestId::Level(id))
}

pub(crate) const fn add(id: u32) -> Key<AddControls, TestId> {
    Key::new(TestId::Add(id))
}

/// A [`Level`] at `level(id)` that starts at `value`.
pub(crate) fn level_node(id: u32, value: f64) -> Patch<TestId, TestSample> {
    node(level(id), value, |value| Level::new(*value))
}

/// An [`Add`] at `add(id)` of `amount`.
pub(crate) fn add_node(id: u32, amount: f64) -> Patch<TestId, TestSample> {
    node(add(id), amount, |amount| Add::new(*amount))
}

pub(crate) fn session() -> (Session<TestId, TestSample>, Offline<TestId, TestSample>) {
    let builder = session_builder().speakers(SPEAKERS);
    builder.offline().unwrap()
}

/// Renders one block and returns the value of its frames, which are all the same.
pub(crate) fn render_value(offline: &mut Offline<TestId, TestSample>) -> f32 {
    let mut frames = Vec::new();
    offline.render(Samples::new(64), |block| {
        frames.extend(to_f32(block.plane(0)));
    });
    assert_eq!(frames.len(), 64);
    assert!(frames.iter().all(|frame| *frame == frames[0]), "{frames:?}");
    frames[0]
}

/// Plays 1 on its first channel, 2 on the second, and so on.
struct ChannelNumbers(ChannelMap);

struct ChannelNumbersProcessor(AudioOutput);

impl Node<TestSample> for ChannelNumbers {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let output = declaration.audio_output(self.0);
        Ok((declaration, Box::new(ChannelNumbersProcessor(output))))
    }
}

impl Processor<TestSample> for ChannelNumbersProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let mut output = io.audio_output(self.0);
        for channel in 0..output.channels().count() {
            output.plane_mut(channel).fill((channel + 1) as TestSample);
        }
    }
}

pub(crate) const fn numbers(id: u32) -> Key<NoControls, TestId> {
    Key::new(TestId::Other(id))
}

pub(crate) fn numbers_node(id: u32, channels: ChannelMap) -> Patch<TestId, TestSample> {
    node(numbers(id), channels, |channels| {
        (ChannelNumbers(*channels), NoControls)
    })
}

/// Returns the frames of a sound that is in memory.
pub(crate) fn loaded(sound: &ClipSound<TestSample>) -> &AudioBuf<TestSample> {
    match sound.audio() {
        Some(ClipAudio::Float(audio)) => audio,
        _ => panic!("{sound:?} is not in memory"),
    }
}

/// Plays `sound` as `config` says for a moment, in a session of its own.
pub(crate) fn play_once(sound: &ClipSound<TestSample>, config: &ClipConfig) {
    let (session, mut offline) = session_builder().offline::<u32>().unwrap();
    let key: Key<ClipControls<TestSample>> = Key::new(1);
    let patch = (
        clip(key, sound.clone(), config.clone()),
        wire(key, Speakers),
    );
    session.patch(patch).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    offline.render(Samples::new(64), |_| {});
}

/// An id that is ordered, and so equal, by its name alone, but hashes by its salt.
#[derive(Clone, Debug)]
pub(crate) struct Salted {
    pub(crate) name: u32,
    pub(crate) salt: u32,
}

impl PartialEq for Salted {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Salted {}

impl PartialOrd for Salted {
    fn partial_cmp(&self, other: &Self) -> Option<IdOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for Salted {
    fn cmp(&self, other: &Self) -> IdOrdering {
        self.name.cmp(&other.name)
    }
}

impl Hash for Salted {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.salt.hash(hasher);
    }
}
