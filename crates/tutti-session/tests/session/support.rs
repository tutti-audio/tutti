//! A node that puts out a number, one that adds a number, and a session to render them.

use tutti_dsp_interpolation::Offset;
use tutti_nodes_control::{Control, Ports};
use tutti_param::{Controls, Param};
use tutti_session::tutti_graph::{
    AudioInPlace, AudioOutput, ChannelMap, Declaration, Io, Node, PrepareContext, PrepareError,
    Processor, Samples,
};
use tutti_session::{Key, Offline, Patch, Session, node};
use tutti_units::Gain;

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
}

struct LevelProcessor {
    level: Control<Gain>,
    trim: Param<Gain>,
    out: AudioOutput,
}

impl Node<f32> for Level {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let mut ports = Ports::new();
        let range = Gain::new(-1_000.0)..=Gain::new(1_000.0);
        let level = Control::declare(&mut ports, self.0.level.clone(), Offset::Linear, range);
        let out = ports.audio_output(SPEAKERS);
        let trim = self.0.trim.clone();
        Ok(ports.finish(LevelProcessor { level, trim, out }))
    }
}

impl Processor<f32> for LevelProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, f32>) {
        let (inputs, mut outputs) = io.audio();
        let mut out = outputs.get_mut(self.out);
        for (frame, sample) in out.plane_mut(0).iter_mut().enumerate() {
            *sample = (self.level.value_at(&inputs, frame) + self.trim.load().get()) as f32;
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

impl Node<f32> for Add {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let mut declaration = Declaration::new();
        let port = declaration.audio_in_place(SPEAKERS);
        Ok((
            declaration,
            Box::new(AddProcessor(port, self.0.amount.clone())),
        ))
    }
}

impl Processor<f32> for AddProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, f32>) {
        let amount = self.1.load().get() as f32;
        for sample in io.audio_in_place(self.0).plane_mut(0) {
            *sample += amount;
        }
    }
}

pub(crate) const fn level(id: u32) -> Key<LevelControls, u32> {
    Key::new(id)
}

pub(crate) const fn add(id: u32) -> Key<AddControls, u32> {
    Key::new(id)
}

/// A [`Level`] at `level(id)` that starts at `value`.
pub(crate) fn level_node(id: u32, value: f64) -> Patch<u32> {
    node(level(id), value, |value| Level::new(*value))
}

/// An [`Add`] at `add(id)` of `amount`.
pub(crate) fn add_node(id: u32, amount: f64) -> Patch<u32> {
    node(add(id), amount, |amount| Add::new(*amount))
}

pub(crate) fn session() -> (Session<u32>, Offline<u32>) {
    let builder = Session::builder().speakers(SPEAKERS);
    builder.offline().unwrap()
}

/// Renders one block and returns the value of its frames, which are all the same.
pub(crate) fn heard(offline: &mut Offline<u32>) -> f32 {
    let mut frames = Vec::new();
    offline.render(Samples::new(64), |block| {
        frames.extend_from_slice(block.plane(0));
    });
    assert_eq!(frames.len(), 64);
    assert!(frames.iter().all(|frame| *frame == frames[0]), "{frames:?}");
    frames[0]
}
