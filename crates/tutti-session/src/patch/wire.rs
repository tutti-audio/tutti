//! The wires of a patch as the patch keeps them: by the keys it declares and
//! the ports they join, with the options each was declared with.

use tutti_units::{Gain, Samples};

/// One wire of a patch by its ends: the keys it joins and which port of each,
/// of the one kind of wire the ends are. What a wire is identified by after
/// the patch, and what [`PatchError::Wire`](crate::PatchError::Wire) names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WireEnds<K> {
    /// A main bus into another node's main bus, or into the main output
    /// (`None`).
    Main(K, Option<K>),
    /// One output channel into one input channel. Of a declared instrument the
    /// output is its strip's.
    Channel(ChannelEnds<K>),
    /// One output channel of a declared instrument's own node (its sends, not
    /// its strip) into one input channel
    /// ([`InstrumentDecl::node_output`](crate::InstrumentDecl::node_output)).
    InstrumentNode(ChannelEnds<K>),
    /// An event output into an event input: the source, its output, the sink
    /// and its input.
    Event(K, u16, K, u16),
    /// An output bus into an input bus (the sink and its bus), or into the
    /// main output (`None`).
    Bus(K, u8, Option<(K, u8)>),
}

/// The ends of one channel wire: one output channel of the source into one
/// input channel of the sink. The ends of a wire whose gain is an
/// [`End::Gain`](crate::End::Gain).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChannelEnds<K> {
    /// The key the wire leaves from.
    pub source: K,
    /// The source's output channel.
    pub output: usize,
    /// The key the wire arrives at.
    pub sink: K,
    /// The sink's input channel.
    pub input: usize,
}

impl<K> WireEnds<K> {
    /// The key the wire leaves from.
    pub(crate) fn source(&self) -> &K {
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

    /// The key the wire arrives at, `None` for the main output.
    pub(crate) fn sink(&self) -> Option<&K> {
        match self {
            Self::Main(_, to) => to.as_ref(),
            Self::Channel(ends) | Self::InstrumentNode(ends) => Some(&ends.sink),
            Self::Event(_, _, to, _) => Some(to),
            Self::Bus(_, _, to) => to.as_ref().map(|(to, _)| to),
        }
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
    /// The key the wire leaves from.
    pub(crate) fn source(&self) -> &K {
        self.ends.source()
    }

    /// The key the wire arrives at, `None` for the main output.
    pub(crate) fn sink(&self) -> Option<&K> {
        self.ends.sink()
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
