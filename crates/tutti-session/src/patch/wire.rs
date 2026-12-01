//! The wires of a patch as the patch keeps them: by the keys it declares and
//! the ports they join, with the options each was declared with.

use tutti_units::{Gain, Samples};

/// A wire's end: a node the app declared under a key, or one the session owns.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner<K> {
    /// The node declared under this key.
    App(K),
    /// A node the session owns, which has no key.
    Session(SessionEnd),
}

impl<K> Owner<K> {
    /// The key, when the end is a node the app declared.
    pub(crate) fn app(&self) -> Option<&K> {
        match self {
            Self::App(key) => Some(key),
            Self::Session(_) => None,
        }
    }
}

/// A node the session owns, which a wire can leave from or arrive at without
/// a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum SessionEnd {
    /// The graph's main output ([`MainOutput`](crate::MainOutput)), an end.
    MainOutput,
    /// The metronome ([`Click`](crate::Click)), a start.
    Click,
}

/// One wire of a patch by its ends: the nodes it joins and which port of each,
/// of the one kind of wire the ends are. What a wire is identified by after
/// the patch, and what [`PatchError::Wire`](crate::PatchError::Wire) names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WireEnds<K> {
    /// A main bus into another node's main bus, or into the main output.
    Main(Owner<K>, Owner<K>),
    /// One output channel into one input channel. Of a declared instrument the
    /// output is its strip's.
    Channel(ChannelEnds<K>),
    /// One output channel of a declared instrument's own node (its sends, not
    /// its strip) into one input channel
    /// ([`InstrumentDecl::node_output`](crate::InstrumentDecl::node_output)).
    InstrumentNode(ChannelEnds<K>),
    /// An event output into an event input: the source, its output, the sink
    /// and its input.
    Event(Owner<K>, u16, Owner<K>, u16),
    /// An output bus into an input bus: the source and its bus, the sink and
    /// its bus. The main output has the one bus, `0`.
    Bus(Owner<K>, u8, Owner<K>, u8),
}

/// The ends of one channel wire: one output channel of the source into one
/// input channel of the sink. The ends of a wire whose gain is an
/// [`End::Gain`](crate::End::Gain).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChannelEnds<K> {
    /// The end the wire leaves from.
    pub source: Owner<K>,
    /// The source's output channel.
    pub output: usize,
    /// The end the wire arrives at.
    pub sink: Owner<K>,
    /// The sink's input channel.
    pub input: usize,
}

impl<K> WireEnds<K> {
    /// The end the wire leaves from.
    pub(crate) fn source(&self) -> &Owner<K> {
        match self {
            Self::Channel(ends) | Self::InstrumentNode(ends) => &ends.source,
            Self::Main(from, _) | Self::Event(from, ..) | Self::Bus(from, ..) => from,
        }
    }

    /// The channel ends, when the wire joins channels.
    pub(crate) fn channel(&self) -> Option<&ChannelEnds<K>> {
        match self {
            Self::Channel(ends) | Self::InstrumentNode(ends) => Some(ends),
            _ => None,
        }
    }

    /// The end the wire arrives at.
    pub(crate) fn sink(&self) -> &Owner<K> {
        match self {
            Self::Main(_, to) | Self::Event(_, _, to, _) | Self::Bus(_, _, to, _) => to,
            Self::Channel(ends) | Self::InstrumentNode(ends) => &ends.sink,
        }
    }

    /// The keys the wire's ends name: the ends the app declared.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        [self.source(), self.sink()]
            .into_iter()
            .filter_map(Owner::app)
    }
}

/// What a patch identifies a wire by: its ends and its delay (`None` for a
/// direct wire). A wire declared with another delay is another wire.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WireId<K> {
    pub(crate) ends: WireEnds<K>,
    pub(crate) delay: Option<Samples>,
}

impl<K: PartialEq> WireId<K> {
    /// Whether the wire is the channel wire with these ends, of any delay.
    pub(crate) fn is_channel(&self, ends: &ChannelEnds<K>) -> bool {
        matches!(&self.ends, WireEnds::Channel(own) if own == ends)
    }
}

impl<K> WireId<K> {
    /// The end the wire arrives at.
    pub(crate) fn sink(&self) -> &Owner<K> {
        self.ends.sink()
    }

    /// The keys the wire's ends name.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.ends.keys()
    }
}

/// One wire of a patch, with its options.
#[derive(Clone, Debug)]
pub(crate) struct WireDecl<K> {
    pub(crate) ends: WireEnds<K>,
    pub(crate) unfaded: bool,
    pub(crate) initial: Option<Gain>,
    /// The feedback delay, `None` for a direct wire.
    pub(crate) delay: Option<Samples>,
}

impl<K: Clone> WireDecl<K> {
    pub(crate) fn id(&self) -> WireId<K> {
        WireId {
            ends: self.ends.clone(),
            delay: self.delay,
        }
    }
}
