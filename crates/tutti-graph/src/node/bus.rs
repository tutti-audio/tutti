//! [`Buses`]: how a node's audio ports group into buses.
//!
//! A [`Shape`](crate::Shape)'s `audio_in` and `audio_out` count channels, and
//! each channel is a port. A bus is a **grouping over those ports** that says
//! where its channels sit: bus `b` is the run of ports after the earlier
//! buses'. Nothing
//! about a port changes: a bus is what a fold between two declared layouts
//! is built from. The compiler reads buses only through
//! [`GraphSpec::lowered`](crate::GraphSpec::lowered), which turns a bus edge
//! into per-port edges; the executor never reads them.

use tutti_buffers::{ChannelLayout, ChannelTopology};

/// Most buses declared per side of one node: a main, a sidechain and two aux.
///
/// A node with more declares its first four; the rest are reachable by port.
pub const MAX_BUSES: usize = 4;

/// What a bus is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BusRole {
    /// The bus a node's signal path runs through.
    Main,
    /// An input the node reads to steer itself (a compressor's key), not to
    /// pass through.
    Sidechain,
    /// Any other bus: a plugin's extra outputs, or an input the format does
    /// not say is a sidechain.
    Aux,
}

/// A run of ports on one side of a node: a bus's, the ports past the buses, or
/// the main bus that [`Io::input`](crate::Io::input) and its kin cover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct PortSpan {
    /// The first port.
    pub(crate) first: u16,
    /// How many ports.
    pub(crate) width: u16,
}

impl PortSpan {
    /// Ports `first..first + width`.
    pub(crate) const fn new(first: usize, width: usize) -> Self {
        Self {
            first: first as u16,
            width: width as u16,
        }
    }

    /// The ports, as a range.
    pub(crate) const fn range(self) -> core::ops::Range<usize> {
        self.first as usize..(self.first + self.width) as usize
    }
}

/// An input bus of a node, from its [`Shape`](crate::Shape)
/// ([`input_bus`](crate::Shape::input_bus), [`spare_in`](crate::Shape::spare_in)):
/// the ports a node reads past its main bus through
/// [`Io::bus_input`](crate::Io::bus_input) or [`Inputs::bus`](crate::Inputs::bus), each a
/// view bounded to the bus. A node takes its handles once, from the shape it
/// declares, and keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InBus(pub(crate) PortSpan);

/// An output bus of a node: as [`InBus`], written through
/// [`Io::bus_output`](crate::Io::bus_output) or [`Outputs::bus`](crate::Outputs::bus).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutBus(pub(crate) PortSpan);

/// An event input of a node, from its [`Shape`](crate::Shape)
/// ([`event_input`](crate::Shape::event_input)): read through
/// [`Io::events`](crate::Io::events) or [`Io::sub_blocks`](crate::Io::sub_blocks).
///
/// A handle carries only its index, as [`InBus`] carries only its ports: one
/// taken from another node's shape reads that index here, and panics past
/// this node's count. A node takes its handles from the shape it declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InEvents(pub(crate) u16);

/// An event output of a node, from its [`Shape`](crate::Shape)
/// ([`event_output`](crate::Shape::event_output)): written through
/// [`Io::event_out`](crate::Io::event_out). As [`InEvents`], it carries only
/// its index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutEvents(pub(crate) u16);

impl InEvents {
    /// The port, as an index into the node's event inputs.
    pub(crate) const fn index(self) -> usize {
        self.0 as usize
    }
}

impl OutEvents {
    /// The port, as an index into the node's event outputs.
    pub(crate) const fn index(self) -> usize {
        self.0 as usize
    }
}

impl InBus {
    /// The bus's channels.
    #[must_use]
    pub const fn width(self) -> usize {
        self.0.width as usize
    }
}

impl OutBus {
    /// The bus's channels.
    #[must_use]
    pub const fn width(self) -> usize {
        self.0.width as usize
    }
}

/// One bus: where its channels sit, what it is for, and how many times it
/// repeats.
///
/// A bus is usually one copy of its topology. A crossover's outputs are its
/// input's speakers once per band, so they are one bus of `bands` copies,
/// band-major ([`bands`](Self::bands)): band 0 is the one a
/// [`Main`](BusRole::Main) bus's dry path and [`Io::output`](crate::Io::output)
/// see, and a bus edge names the band it reads ([`NodeBus::band`](crate::NodeBus)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bus {
    /// The speaker each channel of one band feeds, in channel order.
    pub topology: ChannelTopology,
    /// What the bus is for.
    pub role: BusRole,
    /// How many copies of `topology`, at least 1.
    bands: u8,
}

impl Bus {
    const NONE: Self = Self::new(ChannelTopology::EMPTY, BusRole::Aux);

    /// One copy of `topology`, for `role`.
    #[must_use]
    pub const fn new(topology: ChannelTopology, role: BusRole) -> Self {
        Self {
            topology,
            role,
            bands: 1,
        }
    }

    /// A [`Main`](BusRole::Main) bus of `topology`.
    #[must_use]
    pub const fn main(topology: ChannelTopology) -> Self {
        Self::new(topology, BusRole::Main)
    }

    /// `bands` copies of `topology`, band-major (a crossover's outputs), or
    /// `None` for no band.
    #[must_use]
    pub const fn banded(topology: ChannelTopology, role: BusRole, bands: u8) -> Option<Self> {
        if bands == 0 {
            return None;
        }
        Some(Self {
            topology,
            role,
            bands,
        })
    }

    /// How many copies of the topology the bus holds: 1 but for a split's
    /// bands.
    #[must_use]
    pub const fn bands(&self) -> usize {
        self.bands as usize
    }

    /// The channels of one band.
    #[must_use]
    pub const fn band_width(&self) -> usize {
        self.topology.width().count() as usize
    }

    /// The channel count: every band's.
    #[must_use]
    pub const fn width(&self) -> usize {
        self.band_width() * self.bands as usize
    }
}

/// The buses of one side (input or output) of a node, in port order: up to
/// [`MAX_BUSES`], held inline so a [`Shape`](crate::Shape) stays `Copy`.
///
/// They cover a **prefix** of the side's ports, so
/// [`width`](Self::width) is at most the side's channel count. Equal to it for
/// a node whose every channel is in a bus (every node but a plugin with more
/// than [`MAX_BUSES`] buses, or a bus wider than
/// [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS)): the ports past the
/// buses are reached by port, not by bus.
///
/// ```
/// use tutti_graph::{Bus, BusRole, Buses};
/// use tutti_buffers::{ChannelTopology, ChannelLayout, Speaker};
///
/// let stereo = ChannelTopology::new([Speaker::FrontLeft, Speaker::FrontRight]).unwrap();
/// let key = ChannelTopology::unassigned(ChannelLayout::MONO).unwrap();
/// let buses = Buses::NONE
///     .with(Bus::main(stereo)).unwrap()
///     .with(Bus::new(key, BusRole::Sidechain)).unwrap();
/// assert_eq!(buses.width(), 3);
/// assert_eq!(buses.first_port(1), Some(2));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Buses {
    len: u8,
    buses: [Bus; MAX_BUSES],
}

impl Buses {
    /// No buses: a node with no audio on this side, or one whose channels are
    /// reached by port alone.
    pub const NONE: Self = Self {
        len: 0,
        buses: [Bus::NONE; MAX_BUSES],
    };

    /// One [`Main`](BusRole::Main) bus of `topology`.
    #[must_use]
    pub const fn main(topology: ChannelTopology) -> Self {
        let mut buses = Self::NONE;
        buses.buses[0] = Bus::main(topology);
        buses.len = 1;
        buses
    }

    /// One [`Main`](BusRole::Main) bus of `width` channels that name no
    /// speaker ([`Unassigned`](tutti_buffers::Speaker::Unassigned)): unplaced, said
    /// so. [`NONE`](Self::NONE) for a width of 0.
    ///
    /// # Panics
    ///
    /// Past [`MAX_CHANNELS`](tutti_buffers::MAX_CHANNELS) (in a `const`
    /// context, at compile time): a wider side is
    /// [`Shape::through_unassigned`](crate::Shape::through_unassigned) and its
    /// kin, or several buses.
    #[must_use]
    pub const fn unassigned(width: ChannelLayout) -> Self {
        assert!(
            width.count() as usize <= tutti_buffers::MAX_CHANNELS,
            "an unassigned bus wider than a bus holds"
        );
        Self::unplaced(width)
    }

    /// [`unassigned`](Self::unassigned), or [`NONE`](Self::NONE) past a bus's
    /// width, whose channels are then ports with no bus.
    pub(crate) const fn unplaced(width: ChannelLayout) -> Self {
        match ChannelTopology::unassigned(width) {
            Some(topology) if width.count() > 0 => Self::main(topology),
            _ => Self::NONE,
        }
    }

    /// These buses and one more after them, or `None` past [`MAX_BUSES`].
    #[must_use]
    pub const fn with(mut self, bus: Bus) -> Option<Self> {
        if self.len as usize == MAX_BUSES {
            return None;
        }
        self.buses[self.len as usize] = bus;
        self.len += 1;
        Some(self)
    }

    /// The buses of `list`, or `None` past [`MAX_BUSES`].
    #[must_use]
    pub fn new(list: &[Bus]) -> Option<Self> {
        list.iter()
            .try_fold(Self::NONE, |buses, &bus| buses.with(bus))
    }

    /// How many buses.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bus `index`, in port order.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Bus> {
        self.as_slice().get(index)
    }

    /// The buses, in port order.
    #[must_use]
    pub fn as_slice(&self) -> &[Bus] {
        &self.buses[..usize::from(self.len)]
    }

    /// The buses, in port order.
    pub fn iter(&self) -> core::slice::Iter<'_, Bus> {
        self.as_slice().iter()
    }

    /// The first [`Main`](BusRole::Main) bus and its index.
    #[must_use]
    pub fn main_bus(&self) -> Option<(usize, &Bus)> {
        self.iter()
            .enumerate()
            .find(|(_, b)| b.role == BusRole::Main)
    }

    /// The first port and the width of the [`Main`](BusRole::Main) bus: where
    /// the main channels start on the side these buses describe.
    #[must_use]
    pub fn main_span(&self) -> Option<(usize, usize)> {
        let (index, bus) = self.main_bus()?;
        Some((self.first_port(index)?, bus.width()))
    }

    /// The channels the buses hold between them: the ports they cover.
    #[must_use]
    pub const fn width(&self) -> usize {
        let mut total = 0;
        let mut i = 0;
        while i < self.len as usize {
            total += self.buses[i].width();
            i += 1;
        }
        total
    }

    /// The port bus `index`'s first channel is, on the side these buses
    /// describe: the widths of the buses before it.
    #[must_use]
    pub fn first_port(&self, index: usize) -> Option<usize> {
        (index < self.len()).then(|| self.as_slice()[..index].iter().map(Bus::width).sum())
    }
}

impl<'a> IntoIterator for &'a Buses {
    type Item = &'a Bus;
    type IntoIter = core::slice::Iter<'a, Bus>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
