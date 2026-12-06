//! A session with one instrument in it, played and rendered a block at a time.

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_buffers::MaxBlock;
use tutti_graph_node::{NodeConfig, NodeKey};
use tutti_midi_runtime::MidiKeys;
use tutti_session::WireStart;
use tutti_session::{
    Graph, InstrumentDecl, IntoPatch, LoadedPlugin, MainOutput, PluginDecl, Session,
};
use tutti_ump::Ump;
use tutti_units::Moment;
use tutti_units::{Amplitude, SampleRate, Samples};

pub(crate) const RATE: SampleRate = SampleRate::SR_48K;
/// The frames a render call hands over; also the session's largest block.
pub(crate) const BLOCK: usize = 128;

/// The key an instrument is declared under.
pub(crate) const KEY: &str = "instrument";

pub(crate) struct Rig {
    pub session: Session,
    /// The key the instrument's node is declared under.
    pub key: &'static str,
    pub node: NodeKey,
    /// The key of the hosted plugin the instrument is, when it is one.
    pub plugin: Option<tutti_session::Key<tutti_session::AnyPlugin>>,
    /// The keys that play the instrument.
    keys: MidiKeys,
    /// Declares the instrument again with another strip gain.
    regain: Box<dyn Fn(&mut Session, Amplitude)>,
    /// Left channel of everything rendered, from frame 0.
    pub left: Vec<f32>,
    /// Right channel.
    pub right: Vec<f32>,
    /// The first frame a case looks at: what came before is warm-up.
    pub origin: usize,
}

pub(crate) fn offline_session() -> Session {
    Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds")
}

impl Rig {
    /// A rig over an instrument declared from `config` under one key, its
    /// strip wired to the main output.
    pub(crate) fn declared<C>(mut session: Session, config: C) -> Self
    where
        C: NodeConfig<f32>,
        InstrumentDecl<&'static str, C>: IntoPatch<&'static str, Graph<f32>>,
    {
        let patch = move |gain: Amplitude| {
            let instrument = InstrumentDecl::new(KEY, config.clone()).initial_gain(gain);
            let wire = (&instrument).connect(MainOutput);
            (instrument, wire)
        };
        session
            .patch(patch(Amplitude::UNITY))
            .expect("an instrument declares");
        let node = session.key::<C>(&KEY).expect("declared").erase();
        Self::played(session, node, move |session, gain| {
            session.patch(patch(gain)).expect("the gain is a value");
        })
    }

    /// A rig over the plugin `loaded`, declared as an instrument under one key
    /// with its strip at `gain`, wired to the main output. A re-declaration of
    /// the same plugin (a clone of the load) moves the gain.
    pub(crate) fn plugin(mut session: Session, loaded: LoadedPlugin, gain: Amplitude) -> Self {
        let patch = move |gain: Amplitude| {
            let plugin = PluginDecl::new(KEY, loaded.clone()).initial_gain(gain);
            let wire = (&plugin).connect(MainOutput);
            (plugin, wire)
        };
        session
            .patch(patch(gain))
            .expect("a plugin declares as an instrument");
        let node = session.plugin_key(&KEY).expect("declared");
        let mut rig = Self::played(session, node.into(), move |session, gain| {
            let patched = session.patch(patch(gain)).expect("the gain is a value");
            assert!(
                patched.rebuilt.is_empty() && patched.readded.is_empty(),
                "a gain is written to the strip, the plugin's node stays: {patched:?}"
            );
        });
        rig.plugin = Some(node);
        rig
    }

    /// A rig over the instrument declared under `KEY`, whose node is `node`:
    /// takes its keys, and `regain` declares it again with another strip gain.
    pub(crate) fn played(
        mut session: Session,
        node: NodeKey,
        regain: impl Fn(&mut Session, Amplitude) + 'static,
    ) -> Self {
        let keys = session.take_keys(&KEY).expect("an instrument has keys");
        let _ = session.update();
        Self {
            session,
            key: KEY,
            node,
            plugin: None,
            keys,
            regain: Box::new(regain),
            left: Vec::new(),
            right: Vec::new(),
            origin: 0,
        }
    }

    /// The keys that play the instrument.
    pub(crate) fn keys(&self) -> &MidiKeys {
        &self.keys
    }

    /// The keys, to send with.
    pub(crate) fn keys_mut(&mut self) -> &mut MidiKeys {
        &mut self.keys
    }

    /// Sets the strip's gain.
    pub(crate) fn set_gain(&mut self, gain: Amplitude) {
        (self.regain)(&mut self.session, gain);
    }

    /// Frames rendered so far: the position of the next block in this rig's
    /// own count. After a rate change it is not the engine's clock (see
    /// [`Rig::clock_of`]).
    pub(crate) fn frame(&self) -> usize {
        self.left.len()
    }

    /// Renders one block.
    pub(crate) fn block(&mut self) {
        let mut buf = vec![0.0f32; BLOCK * 2];
        self.session
            .render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        let _ = self.session.update();
        // A hosted plugin answers a chunk in real time, and a block rendered before
        // the answer reads back silence: wait for the chunk in flight.
        if let Some(plugin) = self.plugin {
            tutti_fixtures::wait_until(
                "the plugin's server to answer the chunk in flight",
                tutti_fixtures::HANG_GUARD,
                || {
                    self.session
                        .plugin_view(plugin)
                        .expect("the plugin is hosted")
                        .diagnostics()
                        .chunk_in_flight_answered()
                },
            );
        }
        for f in buf.as_chunks::<2>().0 {
            self.left.push(f[0]);
            self.right.push(f[1]);
        }
    }

    /// Renders until `frame` frames exist.
    pub(crate) fn render_to(&mut self, frame: usize) {
        while self.frame() < frame {
            self.block();
        }
    }

    /// Renders the blocks a re-prepare takes to land (each block's update
    /// runs its second commit), and one more so the instrument's queue has
    /// run on the new clock.
    pub(crate) fn settle(&mut self) {
        for _ in 0..4 {
            self.block();
        }
    }

    /// `at` frames past the origin: where a case stamps.
    pub(crate) fn t(&self, at: usize) -> usize {
        self.origin + at
    }

    /// The engine's clock at this rig's frame `frame` (ahead of what is
    /// rendered), as a [`Moment`]. The clock counts frames at the current rate
    /// and a re-prepare at another rate moves it to the same wall-clock time, so
    /// it is not this rig's count: the two differ by what the rescale dropped.
    /// The queue's clock is the origin a frame is measured from.
    pub(crate) fn clock_of(&self, frame: usize) -> Moment {
        assert!(frame >= self.frame(), "frame {frame} is already rendered");
        self.keys()
            .clock()
            .expect("the queue is prepared")
            .after(Samples::new(frame - self.frame()))
    }

    /// Plays `ump` on this rig's frame `frame`, an absolute position on the
    /// engine's clock.
    pub(crate) fn at(&mut self, frame: usize, ump: Ump) {
        let moment = self.clock_of(frame);
        self.keys_mut()
            .push(moment, ump)
            .expect("the queue has room");
    }

    /// First frame at or after `from` whose left or right sample is above
    /// `1e-6`.
    pub(crate) fn onset(&self, from: usize) -> Option<usize> {
        (from..self.left.len()).find(|&i| self.left[i].abs() > 1e-6 || self.right[i].abs() > 1e-6)
    }

    /// Largest absolute sample in `range` of either channel.
    pub(crate) fn peak(&self, range: std::ops::Range<usize>) -> f32 {
        range
            .map(|i| self.left[i].abs().max(self.right[i].abs()))
            .fold(0.0, f32::max)
    }

    /// Last frame whose sample is above `1e-4`, if any.
    pub(crate) fn last_audible(&self) -> Option<usize> {
        (0..self.left.len())
            .rev()
            .find(|&i| self.left[i].abs() > 1e-4 || self.right[i].abs() > 1e-4)
    }
}
