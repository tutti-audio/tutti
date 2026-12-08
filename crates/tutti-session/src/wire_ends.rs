//! Wires in a patch: what a node's output is connected to, by keys and ports.
//!
//! A wire is the kind of wire its two ends are, as in the graph's wires: a
//! [`Mention`] or a `&`[`NodeDecl`] is a node's main bus
//! ([`MainBusWire`]), `output(i)` and `input(i)` are one channel
//! ([`ChannelWire`]), `bus_output(b)` and `bus_input(b)` a bus
//! ([`BusWire`]), `event_output(i)` and `event_input(i)` an event port
//! ([`EventWire`]). [`MainOutput`] ends the wires it does, and `MainOutput::input(i)` ends a channel wire at one
//! of its channels.
//!
//! `a.connect(b)` is one wire. Toward a node it is a [`Chain`], which goes on
//! from that node's main bus: `a.connect(&b).connect(&c)` is `a` into `b` and
//! `b` into `c`. Toward a port or `MainOutput` it is a [`Connected`], which
//! ends. Both are parts of a patch, and their options apply to the last wire
//! only.

use std::marker::PhantomData;

use tutti_units::{Gain, Samples};

use crate::key::{ChannelStart, WireJoin};
#[cfg(feature = "midi")]
use crate::patch::InstrumentDecl;
#[cfg(feature = "plugin")]
use crate::patch::PluginDecl;
use crate::patch::{
    ChannelEnds, Declarations, GainEnd, IntoPatch, NodeDecl, Owner, PatchTarget, SessionEnd,
    WireDecl,
};
use crate::session::Role;
use crate::{BusWire, ChannelWire, EventWire, MainBusWire, MainOutput, Weighted, Wire};

#[cfg(feature = "midi")]
pub(crate) mod midi;
#[cfg(feature = "midi")]
pub use midi::MidiSync;

pub(crate) mod sealed {
    /// What a start hands `connect`.
    pub(crate) mod start {
        use super::super::{Chain, OutputEnd};

        pub(crate) trait Sealed<K> {
            /// The kind of wire it starts.
            type Wire: crate::Wire;
            /// The wires made so far, and where the next one leaves from.
            fn start(self) -> (Chain<K>, OutputEnd<K, Self::Wire>);
        }
    }

    /// What a wire list hands its options.
    pub(crate) mod wires {
        use tutti_units::Samples;

        pub trait Sealed<K> {
            /// Sets the last wire's `unfaded`.
            fn set_unfaded(&mut self);
            /// Sets the last wire's feedback delay.
            fn set_delay(&mut self, delay: Samples);
        }
    }

    /// What an end hands `connect`.
    pub(crate) mod end {
        use super::super::{Chain, InputEnd};

        pub trait Sealed<K, W: crate::Wire> {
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
pub struct OutputEnd<K, W: Wire> {
    pub(crate) owner: Owner<K>,
    pub(crate) port: W::Start,
}

/// Where a wire of kind `W` arrives: a node and one of its inputs, or the
/// graph's main output.
#[derive(Clone, Debug)]
pub struct InputEnd<K, W: Wire> {
    pub(crate) owner: Owner<K>,
    pub(crate) port: W::End,
}

impl<K, W: Wire> OutputEnd<K, W> {
    pub(crate) fn of(owner: Owner<K>, port: W::Start) -> Self {
        Self { owner, port }
    }
}

impl<K, W: Wire> InputEnd<K, W> {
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

/// The wire from `from` into `to`: what every start's `connect` is.
fn connect<K, S, E>(from: S, to: E) -> <E as sealed::end::Sealed<K, S::Wire>>::Joined
where
    S: sealed::start::Sealed<K>,
    E: WireEnd<K, S::Wire>,
{
    let (mut chain, from) = from.start();
    let to = to.end();
    chain.wires.push(WireDecl {
        ends: <S::Wire as WireJoin>::join(from.owner, from.port, to.owner, to.port),
        unfaded: false,
        initial: None,
        delay: None,
    });
    E::joined(chain)
}

/// A value a wire of kind `W` can arrive at: a [`Mention`] or a
/// `&`[`NodeDecl`] (a main bus, `W = MainBusWire`), an [`InputEnd`] or
/// [`MainOutput`]. Sealed.
pub trait WireEnd<K, W: Wire>: sealed::end::Sealed<K, W> {}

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

/// A plugin's main bus as a start: it leaves from the strip when the plugin is
/// played ([`PluginDecl::instrument`]), and from the node when it is not.
#[cfg(feature = "plugin")]
impl<K: Clone> sealed::start::Sealed<K> for &PluginDecl<K> {
    type Wire = MainBusWire;
    fn start(self) -> (Chain<K>, OutputEnd<K, MainBusWire>) {
        (
            Chain::empty(),
            OutputEnd::of(Owner::App(self.key().clone()), ()),
        )
    }
}

impl<K, W: Wire> sealed::start::Sealed<K> for OutputEnd<K, W> {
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

impl<K, W: Wire> sealed::end::Sealed<K, W> for InputEnd<K, W> {
    type Joined = Connected<K, W, ToNode>;
    fn end(self) -> InputEnd<K, W> {
        self
    }
    fn joined(chain: Chain<K>) -> Connected<K, W, ToNode> {
        chain.ended()
    }
}

/// What ends the wires the main output ends (a
/// main bus and a bus edge). A trait of its own so that the main output names
/// nothing of the wire ends, only the blanket impls below do.
trait MainEnd {}

impl MainEnd for MainOutput {}

/// A kind of wire the main output ends: its end at the main output.
trait MainWire: Wire {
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
impl<K, W: Wire> WireEnd<K, W> for InputEnd<K, W> {}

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

/// The last wire of a wire list.
fn last<K>(wires: &mut [WireDecl<K>]) -> &mut WireDecl<K> {
    wires
        .last_mut()
        .expect("a chain's last wire is its first wire once connected")
}

/// A wire list, which an option applies the last wire of: [`Chain`] and
/// [`Connected`]. A trait of its own for the reason [`MainEnd`] is one.
trait WireList<K> {
    /// The last wire.
    fn last_wire(&mut self) -> &mut WireDecl<K>;
}

impl<K> WireList<K> for Chain<K> {
    fn last_wire(&mut self) -> &mut WireDecl<K> {
        last(&mut self.wires)
    }
}

impl<K, W: Wire, E> WireList<K> for Connected<K, W, E> {
    fn last_wire(&mut self) -> &mut WireDecl<K> {
        last(&mut self.wires)
    }
}

impl<K, L: WireList<K>> sealed::wires::Sealed<K> for L {
    fn set_unfaded(&mut self) {
        self.last_wire().unfaded = true;
    }

    fn set_delay(&mut self, delay: Samples) {
        self.last_wire().delay = Some(delay);
    }
}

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

/// The last wire of a wire list, which an option applies to: [`Chain`] and
/// [`Connected`]. Sealed.
pub trait Wires<K>: sealed::wires::Sealed<K> + Sized {
    /// Makes the last wire connect, and later disconnect, with no
    /// fade: at the next block boundary. An event wire is never
    /// faded, so it changes nothing there.
    fn unfaded(mut self) -> Self {
        self.set_unfaded();
        self
    }
}

impl<K> Wires<K> for Chain<K> {}
impl<K, W: Wire, E> Wires<K> for Connected<K, W, E> {}

/// The wires that can close a cycle: a main bus into a node, a channel or an
/// event port into a port of a node. A bus wire has no delayed edge and a
/// wire into the main output is never a cycle, so neither has it. Sealed.
///
/// ```
/// # use tutti_session::{ChannelWire, Connected, FeedbackWires, ToNode};
/// # fn feedback<K, W: FeedbackWires<K>>() {}
/// feedback::<&str, Connected<&str, ChannelWire, ToNode>>();
/// ```
///
/// A wire into the main output has none:
///
/// ```compile_fail
/// # use tutti_session::{ChannelWire, Connected, FeedbackWires, ToOutput};
/// # fn feedback<K, W: FeedbackWires<K>>() {}
/// feedback::<&str, Connected<&str, ChannelWire, ToOutput>>();
/// ```
///
/// Nor has a bus wire:
///
/// ```compile_fail
/// # use tutti_session::{BusWire, Connected, FeedbackWires, ToNode};
/// # fn feedback<K, W: FeedbackWires<K>>() {}
/// feedback::<&str, Connected<&str, BusWire, ToNode>>();
/// ```
pub trait FeedbackWires<K>: Wires<K> {
    /// Makes the last wire a feedback wire: its sink reads the
    /// source `delay` frames late, which lets the wire close a cycle.
    /// `delay` is part of the wire's identity: a patch that changes
    /// it makes the wire again. A delay shorter than the graph's
    /// largest block is [`PatchError::FeedbackTooShort`](crate::PatchError::FeedbackTooShort).
    fn feedback(mut self, delay: Samples) -> Self {
        self.set_delay(delay);
        self
    }
}

impl<K> FeedbackWires<K> for Chain<K> {}
impl<K> FeedbackWires<K> for Connected<K, ChannelWire, ToNode> {}
impl<K> FeedbackWires<K> for Connected<K, EventWire, ToNode> {}

impl<K> Chain<K> {
    /// Gives the last wire a gain lane at `gain`: an initial, as a config's
    /// is. A patch that changes it writes the new value, and a `set` on the
    /// wire's [`GainKind`](crate::GainKind) ([`Session::gain`](crate::Session::gain))
    /// wins until then.
    pub fn initial_gain(mut self, gain: Gain) -> Self {
        self.last_wire().initial = Some(gain);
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
    /// wire's [`GainKind`](crate::GainKind) ([`Session::gain`](crate::Session::gain))
    /// wins until then.
    pub fn initial_gain(mut self, gain: Gain) -> Self {
        self.last_wire().initial = Some(gain);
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

impl<K> Mention<K> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

impl Click {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<K, E>(self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

impl<K: Clone, C> NodeDecl<K, C> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(&self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

#[cfg(feature = "midi")]
impl<K: Clone, C> InstrumentDecl<K, C> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(&self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

#[cfg(feature = "plugin")]
impl<K: Clone> PluginDecl<K> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(&self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

impl<K, W: Wire> OutputEnd<K, W> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(self, to: E) -> <E as sealed::end::Sealed<K, W>>::Joined
    where
        E: WireEnd<K, W>,
    {
        connect(self, to)
    }
}

impl<K: Clone> Chain<K> {
    /// A wire from this start into `to`, an end of the same kind of wire.
    pub fn connect<E>(self, to: E) -> <E as sealed::end::Sealed<K, MainBusWire>>::Joined
    where
        E: WireEnd<K, MainBusWire>,
    {
        connect(self, to)
    }
}

#[cfg(test)]
mod tests;
