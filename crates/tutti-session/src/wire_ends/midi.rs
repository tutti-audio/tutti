//! The session's MIDI nodes as ends of wires: [`MidiSync`], a start; an input
//! port's or a network peer's Group and channel, starts; and an output port, a
//! sink or a network's output, ends. An end holds the node's id, never its
//! handle, so a declared wire does not keep a port open.

#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
use tutti_graph::NodeKey;
#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
use tutti_midi_runtime::MidiInputPorts;
#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
use tutti_ump::{MidiChannel, MidiGroup};

use super::{Chain, Connected, EventWire, In, InputEnd, Out, OutputEnd, ToNode, WireEnd, sealed};
use crate::{MidiSink, Owner, SessionEnd};

/// The session's sync node (Beat Clock, MTC and Machine Control), as a start:
/// its event output. A value of its own, as [`Click`](crate::Click) is:
/// `MidiSync.event_output()` is the end a wire or an event tap names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MidiSync;

impl MidiSync {
    /// The sync node's event output, as a start.
    #[must_use]
    pub fn event_output<K>(self) -> OutputEnd<K, EventWire> {
        OutputEnd::of(Owner::Session(SessionEnd::MidiSync), Out::Event(0))
    }
}

#[cfg(any(feature = "midi-hardware", feature = "midi-network"))]
/// The start of an input node's event output for `group`, and `channel` or, with
/// none, the Group's messages that have no channel. A Group the node does not
/// hear is a port it does not have: the patch refuses the wire.
pub(crate) fn heard<K>(
    end: SessionEnd,
    group: MidiGroup,
    channel: Option<MidiChannel>,
) -> OutputEnd<K, EventWire> {
    let layout = MidiInputPorts::through(MidiGroup::LAST);
    let node = NodeKey(0);
    let port = match channel {
        Some(channel) => layout.channel(node, group, channel),
        None => layout.channelless(node, group),
    };
    let port = port.expect("a layout through the last Group hears every Group");
    OutputEnd::of(Owner::Session(end), Out::Event(port.port()))
}

/// A node of the session that takes events at its one event input.
pub(crate) trait EventSink {
    /// The end naming it.
    fn end(&self) -> SessionEnd;
}

impl EventSink for MidiSink {
    fn end(&self) -> SessionEnd {
        SessionEnd::MidiSink(self.id())
    }
}

#[cfg(feature = "midi-hardware")]
impl EventSink for crate::MidiOutput {
    fn end(&self) -> SessionEnd {
        SessionEnd::MidiPort(crate::Resource::id(self))
    }
}

impl<K, T: EventSink> sealed::end::Sealed<K, EventWire> for &T {
    type Joined = Connected<K, EventWire, ToNode>;
    fn end(self) -> InputEnd<K, EventWire> {
        InputEnd::of(Owner::Session(EventSink::end(self)), In::Event(0))
    }
    fn joined(chain: Chain<K>) -> Self::Joined {
        chain.ended()
    }
}

impl<K, T: EventSink> WireEnd<K, EventWire> for &T {}

#[cfg(feature = "midi-hardware")]
impl crate::midi_follow::sealed::FollowedInput for crate::MidiInput {
    fn end(&self) -> SessionEnd {
        SessionEnd::MidiPort(crate::Resource::id(self))
    }
}

#[cfg(feature = "midi-hardware")]
impl crate::MidiInput {
    /// The start of the events of `channel` in `group` this input port hears.
    /// A Group the session's input layout
    /// ([`SessionBuilder::midi_groups`](crate::SessionBuilder::midi_groups)) does
    /// not hear is refused by the patch that wires it.
    #[must_use]
    pub fn channel<K>(&self, group: MidiGroup, channel: MidiChannel) -> OutputEnd<K, EventWire> {
        heard(
            crate::midi_follow::sealed::FollowedInput::end(self),
            group,
            Some(channel),
        )
    }

    /// The start of the messages of `group` this input port hears that have no
    /// channel (System, SysEx, Flex).
    #[must_use]
    pub fn channelless<K>(&self, group: MidiGroup) -> OutputEnd<K, EventWire> {
        heard(
            crate::midi_follow::sealed::FollowedInput::end(self),
            group,
            None,
        )
    }
}
