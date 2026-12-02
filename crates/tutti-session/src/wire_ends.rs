//! Wires in a patch: what a node's output is connected to, by keys and ports.
//!
//! A wire is the kind of wire its two ends are, as in [`Graph::connect`](crate::Graph::connect): a
//! [`Mention`] or a `&`[`NodeDecl`] is a node's main bus
//! ([`MainBusWire`]), `output(i)` and `input(i)` are one channel
//! ([`ChannelWire`]), `bus_output(b)` and `bus_input(b)` a bus
//! ([`BusWire`]), `event_output(i)` and `event_input(i)` an event port
//! ([`EventWire`]). [`MainOutput`] ends the wires it does as an
//! [`Inlet`](crate::Inlet), and `MainOutput::input(i)` ends a channel wire at one
//! of its channels.
//!
//! `a.connect(b)` is one wire. Toward a node it is a [`Chain`], which goes on
//! from that node's main bus: `a.connect(&b).connect(&c)` is `a` into `b` and
//! `b` into `c`. Toward a port or `MainOutput` it is a [`Connected`], which
//! ends. Both are parts of a patch, and their options apply to the last wire
//! only.

use std::marker::PhantomData;

use tutti_units::{Gain, Samples};

#[cfg(feature = "midi")]
use crate::patch::InstrumentDecl;
use crate::patch::{
    ChannelEnds, Declarations, GainEnd, IntoPatch, NodeDecl, Owner, PatchTarget, SessionEnd,
    WireDecl, WireEnds,
};
use crate::session::Role;
use crate::{BusWire, ChannelWire, EventWire, MainBusWire, MainOutput, Weighted, Wire};
use sealed::port::{ChannelStart, Ported};

#[cfg(feature = "midi")]
pub(crate) mod midi;
#[cfg(feature = "midi")]
pub use midi::MidiSync;

pub(crate) mod sealed {
    /// The ports of a kind of wire: where one of its ends is, and how its two
    /// ends make the wire.
    pub(crate) mod port {
        use crate::patch::{Owner, WireEnds};

        /// Where a channel wire leaves from: a channel of a node's strip, or of
        /// an instrument's own node (its sends, which have no strip).
        #[derive(Clone, Copy, Debug)]
        pub enum ChannelStart {
            Strip(usize),
            Node(usize),
        }

        pub trait Ported: crate::Wire {
            /// Where the wire leaves from, at its start's node.
            type Start: Copy + std::fmt::Debug;
            /// Where the wire arrives, at its end's node.
            type End: Copy + std::fmt::Debug;
            /// The wire between a start and an end.
            fn join<K>(
                source: Owner<K>,
                from: Self::Start,
                sink: Owner<K>,
                to: Self::End,
            ) -> WireEnds<K>;
        }
    }

    /// What a start hands `connect`.
    pub(crate) mod start {
        use super::super::{Chain, OutputEnd};

        pub trait Sealed<K> {
            /// The kind of wire it starts.
            type Wire: super::port::Ported;
            /// The wires made so far, and where the next one leaves from.
            fn start(self) -> (Chain<K>, OutputEnd<K, Self::Wire>);
        }
    }

    /// What an end hands `connect`.
    pub(crate) mod end {
        use super::super::{Chain, InputEnd};

        pub trait Sealed<K, W: super::port::Ported> {
            /// What the wire into this end gives: a chain toward a node, a
            /// connection toward a port or the main output.
            type Joined;
            fn end(self) -> InputEnd<K, W>;
            fn joined(wires: Chain<K>) -> Self::Joined;
        }
    }
}

/// Where a wire of kind `W` leaves from: a node and one of its outputs.
#[derive(Clone, Debug)]
pub struct OutputEnd<K, W: Ported> {
    pub(crate) owner: Owner<K>,
    pub(crate) port: W::Start,
}

/// Where a wire of kind `W` arrives: a node and one of its inputs, or the
/// graph's main output.
#[derive(Clone, Debug)]
pub struct InputEnd<K, W: Ported> {
    pub(crate) owner: Owner<K>,
    pub(crate) port: W::End,
}

impl<K, W: Ported> OutputEnd<K, W> {
    pub(crate) fn of(owner: Owner<K>, port: W::Start) -> Self {
        Self { owner, port }
    }
}

impl<K, W: Ported> InputEnd<K, W> {
    pub(crate) fn of(owner: Owner<K>, port: W::End) -> Self {
        Self { owner, port }
    }
}

impl<K> OutputEnd<K, ChannelWire> {
    /// The end's owner, the role its node plays at this end, and the output
    /// channel.
    pub(crate) fn channel(&self) -> (&Owner<K>, Role, usize) {
        match self.port {
            ChannelStart::Strip(i) => (&self.owner, Role::Strip, i),
            ChannelStart::Node(i) => (&self.owner, Role::Node, i),
        }
    }
}

impl Ported for MainBusWire {
    type Start = ();
    type End = ();
    fn join<K>(source: Owner<K>, (): (), sink: Owner<K>, (): ()) -> WireEnds<K> {
        WireEnds::Main(source, sink)
    }
}

/// A channel wire leaves a node's strip or an instrument's own node, and
/// arrives at a channel.
impl Ported for ChannelWire {
    type Start = ChannelStart;
    type End = usize;
    fn join<K>(source: Owner<K>, from: ChannelStart, sink: Owner<K>, input: usize) -> WireEnds<K> {
        let ends = |output| ChannelEnds {
            source,
            output,
            sink,
            input,
        };
        match from {
            ChannelStart::Strip(output) => WireEnds::Channel(ends(output)),
            ChannelStart::Node(output) => WireEnds::InstrumentNode(ends(output)),
        }
    }
}

impl Ported for EventWire {
    type Start = u16;
    type End = u16;
    fn join<K>(source: Owner<K>, output: u16, sink: Owner<K>, input: u16) -> WireEnds<K> {
        WireEnds::Event(source, output, sink, input)
    }
}

impl Ported for BusWire {
    type Start = u8;
    type End = u8;
    fn join<K>(source: Owner<K>, output: u8, sink: Owner<K>, input: u8) -> WireEnds<K> {
        WireEnds::Bus(source, output, sink, input)
    }
}

/// A node declared elsewhere in the patch, named by its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention<K>(pub(crate) K);

impl<K> Mention<K> {
    /// The node declared under `key`: its main bus, or a port through the
    /// methods below.
    pub fn new(key: K) -> Self {
        Self(key)
    }
}

impl<K: Clone> Mention<K> {
    /// Output channel `i`, as a start.
    #[must_use]
    pub fn output(&self, i: usize) -> OutputEnd<K, ChannelWire> {
        OutputEnd::of(Owner::App(self.0.clone()), ChannelStart::Strip(i))
    }

    /// Event output `i`, as a start.
    #[must_use]
    pub fn event_output(&self, i: u16) -> OutputEnd<K, EventWire> {
        OutputEnd::of(Owner::App(self.0.clone()), i)
    }

    /// Output bus `bus`, as a start.
    #[must_use]
    pub fn bus_output(&self, bus: u8) -> OutputEnd<K, BusWire> {
        OutputEnd::of(Owner::App(self.0.clone()), bus)
    }

    /// Input channel `i`, as an end.
    #[must_use]
    pub fn input(&self, i: usize) -> InputEnd<K, ChannelWire> {
        InputEnd::of(Owner::App(self.0.clone()), i)
    }

    /// Event input `i`, as an end.
    #[must_use]
    pub fn event_input(&self, i: u16) -> InputEnd<K, EventWire> {
        InputEnd::of(Owner::App(self.0.clone()), i)
    }

    /// Input bus `bus`, as an end (a sidechain).
    #[must_use]
    pub fn bus_input(&self, bus: u8) -> InputEnd<K, BusWire> {
        InputEnd::of(Owner::App(self.0.clone()), bus)
    }
}

impl<K: Clone, C> NodeDecl<K, C> {
    fn mention(&self) -> Mention<K> {
        Mention::new(self.key().clone())
    }

    /// Output channel `i`, as a start.
    #[must_use]
    pub fn output(&self, i: usize) -> OutputEnd<K, ChannelWire> {
        self.mention().output(i)
    }

    /// Event output `i`, as a start.
    #[must_use]
    pub fn event_output(&self, i: u16) -> OutputEnd<K, EventWire> {
        self.mention().event_output(i)
    }

    /// Output bus `bus`, as a start.
    #[must_use]
    pub fn bus_output(&self, bus: u8) -> OutputEnd<K, BusWire> {
        self.mention().bus_output(bus)
    }

    /// Input channel `i`, as an end.
    #[must_use]
    pub fn input(&self, i: usize) -> InputEnd<K, ChannelWire> {
        self.mention().input(i)
    }

    /// Event input `i`, as an end.
    #[must_use]
    pub fn event_input(&self, i: u16) -> InputEnd<K, EventWire> {
        self.mention().event_input(i)
    }

    /// Input bus `bus`, as an end (a sidechain).
    #[must_use]
    pub fn bus_input(&self, bus: u8) -> InputEnd<K, BusWire> {
        self.mention().bus_input(bus)
    }
}

/// The ends of a declared instrument: its audio leaves from its strip, and
/// its event input is the node's own, beside its queue.
#[cfg(feature = "midi")]
impl<K: Clone, C> InstrumentDecl<K, C> {
    fn mention(&self) -> Mention<K> {
        Mention::new(self.key().clone())
    }

    /// Output channel `i` of the strip, as a start.
    #[must_use]
    pub fn output(&self, i: usize) -> OutputEnd<K, ChannelWire> {
        self.mention().output(i)
    }

    /// Output bus `bus` of the strip, as a start.
    #[must_use]
    pub fn bus_output(&self, bus: u8) -> OutputEnd<K, BusWire> {
        self.mention().bus_output(bus)
    }

    /// Output channel `i` of the instrument's own node, as a start: its
    /// outputs beyond the strip's pair (a SoundFont unit's effect sends). A
    /// wire from it has no gain end.
    #[must_use]
    pub fn node_output(&self, i: usize) -> OutputEnd<K, ChannelWire> {
        OutputEnd::of(Owner::App(self.key().clone()), ChannelStart::Node(i))
    }

    /// Event input `i` of the instrument's node, as an end.
    #[must_use]
    pub fn event_input(&self, i: u16) -> InputEnd<K, EventWire> {
        self.mention().event_input(i)
    }
}

/// The wire between two ends of one kind.
fn join<K, W: Ported>(from: OutputEnd<K, W>, to: InputEnd<K, W>) -> WireEnds<K> {
    W::join(from.owner, from.port, to.owner, to.port)
}

/// A value a wire can leave from: a [`Mention`], a `&`[`NodeDecl`] (a main
/// bus), an [`OutputEnd`] or a [`Chain`]. Sealed.
pub trait WireStart<K>: sealed::start::Sealed<K> + Sized {
    /// A wire from this start into `to`, an end of the same kind of wire.
    fn connect<E>(self, to: E) -> <E as sealed::end::Sealed<K, Self::Wire>>::Joined
    where
        E: WireEnd<K, Self::Wire>,
    {
        let (mut chain, from) = self.start();
        chain.wires.push(WireDecl {
            ends: join(from, to.end()),
            unfaded: false,
            initial: None,
            delay: None,
        });
        E::joined(chain)
    }
}

/// A value a wire of kind `W` can arrive at: a [`Mention`] or a
/// `&`[`NodeDecl`] (a main bus, `W = MainBusWire`), an [`InputEnd`] or
/// [`MainOutput`]. Sealed.
pub trait WireEnd<K, W: Ported>: sealed::end::Sealed<K, W> {}

impl<K> sealed::start::Sealed<K> for Mention<K> {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        (Chain::empty(), OutputEnd::of(Owner::App(self.0), ()))
    }
}

impl<K: Clone, C> sealed::start::Sealed<K> for &NodeDecl<K, C> {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        (
            Chain::empty(),
            OutputEnd::of(Owner::App(self.key().clone()), ()),
        )
    }
}

#[cfg(feature = "midi")]
impl<K: Clone, C> sealed::start::Sealed<K> for &InstrumentDecl<K, C> {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        (
            Chain::empty(),
            OutputEnd::of(Owner::App(self.key().clone()), ()),
        )
    }
}

impl<K, W: Ported> sealed::start::Sealed<K> for OutputEnd<K, W> {
    type Wire = W;
    fn start(self) -> (Chain<K>, OutputEnd<K, W>) {
        (Chain::empty(), self)
    }
}

impl<K: Clone> sealed::start::Sealed<K> for Chain<K> {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        let tail = self
            .wires
            .last()
            .map(|last| last.ends.sink().clone())
            .expect("a chain's last wire arrives at a node");
        (self, OutputEnd::of(tail, ()))
    }
}

/// The session's metronome, as a start: its main bus. A value of its own, as
/// [`MainOutput`] is: `Click.connect(MainOutput)` is a wire of a patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Click;

impl<K> sealed::start::Sealed<K> for Click {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        (
            Chain::empty(),
            OutputEnd::of(Owner::Session(SessionEnd::Click), ()),
        )
    }
}

impl<K> WireStart<K> for Mention<K> {}
impl<K> WireStart<K> for Click {}
impl<K: Clone, C> WireStart<K> for &NodeDecl<K, C> {}
#[cfg(feature = "midi")]
impl<K: Clone, C> WireStart<K> for &InstrumentDecl<K, C> {}
impl<K, W: Ported> WireStart<K> for OutputEnd<K, W> {}
impl<K: Clone> WireStart<K> for Chain<K> {}

impl<K> sealed::end::Sealed<K, MainBusWire> for Mention<K> {
    type Joined = Chain<K>;
    fn end(self) -> InputEnd<K, MainBusWire> {
        InputEnd::of(Owner::App(self.0), ())
    }
    fn joined(chain: Chain<K>) -> Chain<K> {
        chain
    }
}

impl<K: Clone, C> sealed::end::Sealed<K, MainBusWire> for &NodeDecl<K, C> {
    type Joined = Chain<K>;
    fn end(self) -> InputEnd<K, MainBusWire> {
        InputEnd::of(Owner::App(self.key().clone()), ())
    }
    fn joined(chain: Chain<K>) -> Chain<K> {
        chain
    }
}

impl<K, W: Ported> sealed::end::Sealed<K, W> for InputEnd<K, W> {
    type Joined = Connected<K, W, ToNode>;
    fn end(self) -> InputEnd<K, W> {
        self
    }
    fn joined(chain: Chain<K>) -> Connected<K, W, ToNode> {
        chain.ended()
    }
}

/// What ends the wires the main output is an [`Inlet`](crate::Inlet) of (a
/// main bus and a bus edge). A trait of its own so that the main output names
/// nothing of the wire ends, only the blanket impls below do.
trait MainEnd {}

impl MainEnd for MainOutput {}

/// A kind of wire the main output ends: its end at the main output.
trait MainWire: Ported {
    /// The main output's port for this kind: the main bus, or its one bus 0.
    const END: Self::End;
}

impl MainWire for MainBusWire {
    const END: () = ();
}

impl MainWire for BusWire {
    const END: u8 = 0;
}

impl<K, W: MainWire, T: MainEnd> sealed::end::Sealed<K, W> for T {
    type Joined = Connected<K, W, ToOutput>;
    fn end(self) -> InputEnd<K, W> {
        InputEnd::of(Owner::Session(SessionEnd::MainOutput), W::END)
    }
    fn joined(chain: Chain<K>) -> Connected<K, W, ToOutput> {
        chain.ended()
    }
}

impl<K, W: MainWire, T: MainEnd> WireEnd<K, W> for T {}

/// One channel of the main output, as an end: `MainOutput::input(i)`. A wire
/// from an output channel ends here as a [`Connected`] toward [`ToOutput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MainChannel(pub(crate) usize);

impl MainOutput {
    /// Main output channel `index`, as the end of a declared channel wire:
    /// `Mention::new(a).output(0).connect(MainOutput::input(1))`. As
    /// [`Mention::input`](crate::Mention::input), it names the channel by index.
    #[must_use]
    pub const fn input(index: usize) -> MainChannel {
        MainChannel(index)
    }
}

/// What ends a channel wire at a channel of the main output. A trait of its own
/// for the reason [`MainEnd`] is one.
trait MainChannelEnd {
    /// The main output channel the wire arrives at.
    fn channel(&self) -> usize;
}

impl MainChannelEnd for MainChannel {
    fn channel(&self) -> usize {
        self.0
    }
}

impl<K, T: MainChannelEnd> sealed::end::Sealed<K, ChannelWire> for T {
    type Joined = Connected<K, ChannelWire, ToOutput>;
    fn end(self) -> InputEnd<K, ChannelWire> {
        InputEnd::of(Owner::Session(SessionEnd::MainOutput), self.channel())
    }
    fn joined(chain: Chain<K>) -> Connected<K, ChannelWire, ToOutput> {
        chain.ended()
    }
}

impl<K, T: MainChannelEnd> WireEnd<K, ChannelWire> for T {}
impl<K> WireEnd<K, MainBusWire> for Mention<K> {}
impl<K: Clone, C> WireEnd<K, MainBusWire> for &NodeDecl<K, C> {}
impl<K, W: Ported> WireEnd<K, W> for InputEnd<K, W> {}

/// Wires made so far toward a node, which may go on from that node's main
/// bus: `a.connect(&b)` is a chain, and `.connect(&c)` adds `b` into `c`. A
/// part of a patch.
#[must_use = "a wire is part of a patch only once `Session::patch` takes it"]
#[derive(Clone, Debug)]
pub struct Chain<K> {
    wires: Vec<WireDecl<K>>,
}

/// Wires that end at a port or at the main output, the last of kind `W` and
/// arriving at `E` ([`ToNode`] or [`ToOutput`]). A part of a patch.
#[must_use = "a wire is part of a patch only once `Session::patch` takes it"]
#[derive(Clone, Debug)]
pub struct Connected<K, W: Wire, E> {
    wires: Vec<WireDecl<K>>,
    kind: PhantomData<fn() -> (W, E)>,
}

/// What a [`Connected`] arrives at: a port of a node.
#[derive(Clone, Copy, Debug)]
pub struct ToNode;

/// What a [`Connected`] arrives at: the main output, which no feedback wire
/// ends at.
#[derive(Clone, Copy, Debug)]
pub struct ToOutput;

impl<K> Chain<K> {
    /// The start of a chain: no wire yet, which `connect` makes the first.
    fn empty() -> Self {
        Self { wires: Vec::new() }
    }

    /// The chain's wires, ended by a wire of kind `W`.
    fn ended<W: Wire, E>(self) -> Connected<K, W, E> {
        Connected {
            wires: self.wires,
            kind: PhantomData,
        }
    }
}

/// The options of a wire's last wire, shared by [`Chain`] and [`Connected`].
macro_rules! last_wire_options {
    ([$($g:tt)*] $ty:ty) => {
        impl<$($g)*> $ty {
            /// Makes the last wire connect, and later disconnect, with no
            /// fade: at the next block boundary. An event wire is never
            /// faded, so it changes nothing there.
            pub fn unfaded(mut self) -> Self {
                self.last().unfaded = true;
                self
            }

            fn last(&mut self) -> &mut WireDecl<K> {
                self.wires.last_mut().expect("a wire has its first wire")
            }
        }
    };
}

last_wire_options!([K] Chain<K>);
last_wire_options!([K, W: Wire, E] Connected<K, W, E>);

/// `feedback`, on the wires that can close a cycle: a main bus into a node, a
/// channel or an event port into a port of a node. A bus wire has no delayed
/// edge and a wire into the main output is never a cycle, so neither has it.
macro_rules! feedback_option {
    ([$($g:tt)*] $ty:ty) => {
        impl<$($g)*> $ty {
            /// Makes the last wire a feedback wire: its sink reads the
            /// source `delay` frames late, which lets the wire close a cycle.
            /// `delay` is part of the wire's identity: a patch that changes
            /// it makes the wire again. A delay shorter than the graph's
            /// largest block is [`PatchError::FeedbackTooShort`](crate::PatchError::FeedbackTooShort).
            pub fn feedback(mut self, delay: Samples) -> Self {
                self.last().delay = Some(delay);
                self
            }
        }
    };
}

feedback_option!([K] Chain<K>);
feedback_option!([K] Connected<K, ChannelWire, ToNode>);
feedback_option!([K] Connected<K, EventWire, ToNode>);

impl<K> Chain<K> {
    /// Gives the last wire a gain lane at `gain`: an initial, as a config's
    /// is. A patch that changes it writes the new value, and a `set` on the
    /// wire's [`GainTarget`](crate::GainTarget) wins until then.
    pub fn initial_gain(mut self, gain: Gain) -> Self {
        self.last().initial = Some(gain);
        self
    }
}

impl<K: Clone, E> Connected<K, ChannelWire, E> {
    /// The gain of the last wire, as an end a route can drive:
    /// `a.output(0).connect(b.input(0)).gain()`. A route into it needs a
    /// [`RangeDecl`](crate::RangeDecl).
    #[must_use]
    pub fn gain(&self) -> GainEnd<K> {
        GainEnd::of(self.last_ends().clone())
    }

    /// The ends of the last wire: `join` makes a `ChannelWire`'s of channels.
    fn last_ends(&self) -> &ChannelEnds<K> {
        let last = self.wires.last().expect("a wire has its first wire");
        last.ends.channel().expect("a channel wire joins channels")
    }
}

impl<K, W: Weighted, E> Connected<K, W, E> {
    /// Gives the last wire a gain lane at `gain`: an initial, as a config's
    /// is. A patch that changes it writes the new value, and a `set` on the
    /// wire's [`GainTarget`](crate::GainTarget) wins until then.
    pub fn initial_gain(mut self, gain: Gain) -> Self {
        self.last().initial = Some(gain);
        self
    }
}

impl<K, G: PatchTarget> IntoPatch<K, G> for Chain<K> {
    fn add_to(self, patch: &mut Declarations<K, G>, _: crate::patch::Sealed) {
        patch.wires.extend(self.wires);
    }
}

impl<K, W: Wire, E, G: PatchTarget> IntoPatch<K, G> for Connected<K, W, E> {
    fn add_to(self, patch: &mut Declarations<K, G>, _: crate::patch::Sealed) {
        patch.wires.extend(self.wires);
    }
}
