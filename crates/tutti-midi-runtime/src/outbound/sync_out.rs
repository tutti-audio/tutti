//! [`SyncOut`]: the transport sent to other gear (Beat Clock, MIDI Time Code
//! and MIDI Machine Control) as a graph node with one event output.
//!
//! It reads the transport at every piece of each block (`Env::segments`), so a
//! start, a stop or a locate inside a block is sent on its own frame, and what
//! follows it follows the transport from there. What it sends is the one
//! setting [`messages`](SyncOutControls::messages) (a [`SyncMessages`]),
//! read once per block; everything is off until a host sets it.
//!
//! - The Beat Clock and MTC are the clock's: Timing Clock, Start, Stop,
//!   Continue and Song Position, the MTC quarter-frames, and an MTC Full Message
//!   on every locate (a cue while stopped, a jump while playing, a loop wrap).
//! - Machine Control is [`MachineControlSender`]'s: PLAY, STOP and LOCATE (with
//!   DEFERRED PLAY while rolling) each on the frame the transport changes, so a
//!   start and a stop in one block both go. The first block after MMC is turned
//!   on only looks. A loop wrap inside a block is a locate on the next block's
//!   first frame, where the position is first seen to have moved: at most one
//!   block late, unlike the clock's and MTC's, which are on the wrap's own
//!   frame. A look sees only a position, so several wraps in one block can
//!   leave it where rolling would have, and then no Locate goes at all.
//! - Flex Data tempo, meter and metronome are the clock's too
//!   ([`SyncMessages::flex`], [`SyncMessages::metronome`]): the meter is the
//!   one the host lends the block (`Cx::project`); a host that lends none gets
//!   no Flex Data.
//! - **One stamp**: MTC and an MMC LOCATE state time codes from the project
//!   timecode the host lends the block (`Cx::project`), as one [`MtcStamp`]:
//!   its offset plus the transport's time, in whole frames, at its rate, so
//!   the two cannot disagree. A Full Message or LOCATE to a time before
//!   `00:00:00:00` or at `24:00:00:00` or later is counted refused and not
//!   sent; the quarter-frames roll over midnight. With no timecode, or at a frame
//!   rate MTC has no code for, no quarter-frame, Full Message or LOCATE goes
//!   and each is counted refused; PLAY and STOP still go.
//!
//! Wire its event output to a [`MidiOutNode`](crate::MidiOutNode) with an
//! ordinary edge; nothing about it is special to a tap. A message goes out as
//! packets in one run, whole or not at all: a block with no room for all of a
//! message's packets counts it lost, so an output never carries half a SysEx
//! run. A transport time no frame of the day holds is
//! counted refused and sends no MMC LOCATE ([`SyncOutControls::losses`]); a beat
//! the Song Position Pointer cannot name (before the start, or past its 14-bit
//! field, 4096 beats) is counted refused and sends no pointer.
//!
//! **The master sends the map the transport plays.** What it reads is the
//! block's segments, so while a follower steps the tempo map (a Flex tempo or a
//! Beat Clock), the map is the app's base up to the first step and the steps
//! after it, and a step is on the output on the frame the transport takes it:
//! the tick spacing is `60 / (24 * bpm)` seconds at the tempo played, changing
//! at the step's beat, and a step sends no Start, Continue or Song Position. A
//! device downstream lags the followed source by what the transport does. A
//! locate a follower makes is a locate of the transport, so it goes on as a Song
//! Position, an MTC Full Message and an MMC LOCATE. The node sends one clock,
//! the transport's: a host that also wires the followed input's clock bytes to
//! the output puts two on the cable.
//!
//! **The output wired back to the input a follower reads is a loop.** The
//! session ends such a follower (`UnfollowCause::Loop` in `tutti-session`):
//! a Start, Continue, Stop, Song Position, MTC Full Message, Machine Control
//! command or Flex Set Tempo this node sent and the followed input repeats within
//! [`EchoWatch::WINDOW`](crate::EchoWatch::WINDOW) is its own.
//!
//! **A follower and a sender on one machine forward**: a transport that a
//! follower moved is sent on like any other move. That is a relay; a device
//! that echoes the command back to the follower of the same machine ends it
//! as above.
//!
//! A fork (a bounce) runs: its events are data, and the output node it feeds
//! forks as a node that sends nothing.

use std::sync::Arc;
use tutti_buffers::Float;

use tutti_graph_node::{
    Cx, Event, ForkCause, ForkSource, Forked, HostValues, Initials, IntoNode, Io, Node, NodeConfig,
    NodeParts, Offset, OutEvents, Prepare, RenderMode, Shape, Status, UmpAt, declare_params,
};
use tutti_midi_protocol::Recipient;
use tutti_rt::{AtomicCell, Counter, CounterWriter, RtVec, counter};
use tutti_ump::{MidiGroup, Sysex7Packets, Sysex7Payload};
use tutti_units::{Beat, Losses, SampleRate};

use super::clock_master::ClockMaster;
use super::machine_control_out::MachineControlSender;
use super::mtc_stamp::MtcStamp;
use super::sync_messages::SyncMessages;
use crate::live::order::{in_offset_order, offset_of};

/// The most events a [`SyncOut`] sends in one block, its declared event
/// capacity. At 300 BPM and 30 fps an 8 192-frame block at 44.1 kHz holds about
/// 23 ticks and 23 quarter-frames; a block holds at most nine pieces, each at
/// most one Machine Control message of two packets (a LOCATE and a DEFERRED
/// PLAY are 12 bytes with their header).
///
/// A loop wrap in the block adds a Song Position, a tick on the loop's start
/// when it is on one and the pieces its restarted grid sends, so a short loop
/// in a long block adds that per wrap. A loop of a sixteenth of a beat (1 500
/// frames at 120 BPM and 48 kHz, 600 at 300 BPM) wraps about 14 times in an
/// 8 192-frame block, well under the cap; it takes a loop of about sixty frames
/// (a millisecond) to reach it. Past it the events of later passes are refused
/// and counted ([`SyncOutControls::losses`]).
pub const SYNC_OUT_EVENT_CAPACITY: usize = 256;

const SYNC_OUT_PORT_CAPACITY: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(SYNC_OUT_EVENT_CAPACITY as u32).unwrap();

/// The Group's clock before the graph's rate arrives with `prepare`.
const UNPREPARED_RATE: SampleRate = SampleRate::SR_48K;

/// A [`SyncOut`]'s cells: what the control side sets and reads, what the node
/// counts. Shared as an `Arc`, the node's controls ([`IntoNode`]).
#[derive(Debug)]
pub struct SyncOutControls {
    /// What is sent: read once per block, set through
    /// [`messages`](Self::messages).
    messages: AtomicCell<SyncMessages>,
    losses: Counter<Losses>,
}

declare_params!([] SyncOutControls, settings SyncSettings {
    messages: SyncMessages = SyncMessages::OFF,
});

impl SyncOutControls {
    /// What the node could not send, since it was made. `refused` counts the
    /// events a block produced past [`SYNC_OUT_EVENT_CAPACITY`], the looks
    /// at a transport that moved to a time no time code names
    /// ([`NoTimeCode`](crate::NoTimeCode)), the Song Position Pointers
    /// of a beat their field cannot hold (past 4096 beats or before the
    /// start) and the MTC time codes (a Full Message, a cycle's quarter-frames,
    /// a Locate) of a project with no [`MtcStamp`] or a time no frame
    /// count holds; `lost` counts the Machine Control
    /// messages the block had no room for. A host polls it: nonzero means a
    /// receiver missed something and should be resynced.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.losses.get()
    }
}

/// The transport sent to other gear, as a graph node with one event output.
/// See the module docs.
#[derive(Debug)]
pub struct SyncOut {
    clock: ClockMaster,
    sender: MachineControlSender,
    group: MidiGroup,
    controls: Arc<SyncOutControls>,
    /// The writer of [`SyncOutControls::losses`].
    losses: CounterWriter<Losses>,
    /// Where a block's events are gathered, to go out in offset order. Capped
    /// at the port's capacity: past it an event is refused and counted, never
    /// grown into.
    pending: RtVec<UmpAt, SYNC_OUT_EVENT_CAPACITY>,
}

impl SyncOut {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .event_capacity(SYNC_OUT_PORT_CAPACITY)
        // Event-only: a few pulses a block, nothing per frame (measured
        // about 0.3 µs a block at any length; a gain's 256 frames, 0.2).
        .cost(tutti_graph_node::Cost::Light)
        .no_note_events();
    const OUT: OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

/// What a [`SyncOut`] is made from: the [`MidiGroup`] it sends on and what it
/// sends from its first block. The Group is structure (the node's clock and
/// Machine Control state are the Group's), so a config on another Group makes
/// another node. The messages are a setting, which has no address, so nothing writes them to a
/// running node: a config with other messages makes another node too. A running
/// node's messages change live through [`SyncOutControls::messages`].
///
/// ```
/// use tutti_graph_node::IntoNode as _;
/// use tutti_midi_protocol::Recipient;
/// use tutti_midi_runtime::{SyncMessages, SyncOut, SyncOutConfig};
/// use tutti_ump::MidiGroup;
///
/// // An f32 graph's node; any float format takes the same.
/// let (_node, controls): (Box<dyn tutti_graph_node::Node<f32>>, _) =
///     SyncOut::from(SyncOutConfig::new(MidiGroup::masked(2)).sending(SyncMessages {
///         clock: true,
///         mmc: Some(Recipient::AllCall),
///         ..SyncMessages::OFF
///     }))
///     .into_node();
/// assert!(controls.messages().load().clock);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct SyncOutConfig {
    group: MidiGroup,
    settings: SyncSettings,
}

impl SyncOutConfig {
    /// The config of a node on `group` that sends no message
    /// ([`SyncMessages::OFF`]).
    #[must_use]
    pub fn new(group: MidiGroup) -> Self {
        Self {
            group,
            settings: SyncSettings::new(),
        }
    }

    /// What the node sends from its first block.
    #[must_use]
    pub fn sending(mut self, messages: SyncMessages) -> Self {
        self.settings = self.settings.messages(messages);
        self
    }
}

impl From<SyncOutConfig> for SyncOut {
    /// Control thread.
    fn from(config: SyncOutConfig) -> Self {
        let (losses, reader) = counter();
        Self {
            clock: ClockMaster::new(config.group, UNPREPARED_RATE),
            sender: MachineControlSender::new(Recipient::AllCall),
            group: config.group,
            controls: Arc::new(SyncOutControls {
                messages: AtomicCell::new(config.settings.messages),
                losses: reader,
            }),
            losses,
            pending: RtVec::new(),
        }
    }
}

impl<F: Float> NodeConfig<F> for SyncOutConfig {
    type Node = SyncOut;

    fn build(&self, _host: &HostValues) -> SyncOut {
        SyncOut::from(*self)
    }

    /// The Group and the messages: nothing writes either to a running node.
    fn same_structure(&self, other: &Self) -> bool {
        self.group == other.group && self.settings.messages == other.settings.messages
    }

    /// None: the one setting, `messages`, has no address.
    fn initials(&self) -> Initials {
        Initials::new()
    }
}

/// Adds one Machine Control message's packets to `pending`, at `at`, whole or
/// not at all: a message with no room is counted lost, one that cannot be
/// packed refused.
fn push_message(
    pending: &mut RtVec<UmpAt, SYNC_OUT_EVENT_CAPACITY>,
    losses: &mut CounterWriter<Losses>,
    group: MidiGroup,
    at: Offset,
    payload: &[u8],
) {
    // A payload the sender built is seven-bit and short.
    let Ok(payload) = Sysex7Payload::try_from(payload) else {
        losses.add(Losses::refused(1));
        return;
    };
    let packets = Sysex7Packets::from_payload(group, payload);
    if packets.len() > SYNC_OUT_EVENT_CAPACITY.saturating_sub(pending.len()) {
        losses.add(Losses::lost(1));
        return;
    }
    for packet in packets {
        let _ = pending.push((at, packet));
    }
}

impl<F: Float> Node<F> for SyncOut {
    /// No audio; one event output of [`SYNC_OUT_EVENT_CAPACITY`].
    fn shape(&self) -> Shape {
        Self::SHAPE
    }

    fn prepare(&mut self, p: &Prepare) {
        self.clock.set_sample_rate(p.sample_rate());
    }

    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let block_len = cx.env.block_len;
        let messages = self.controls.messages.load();
        // One stamp for the block, however many segments it has: the project
        // timecode is lent once.
        let stamp = MtcStamp::try_from(cx.project.timecode);
        self.pending.clear();
        let mut dropped = 0u64;
        for (start, seg) in cx.env.segments() {
            let base = start.get();
            let pending = &mut self.pending;
            self.clock.tick(
                messages,
                cx.project.meter,
                stamp,
                &seg.transport,
                seg.block_len,
                &mut |(at, ump): UmpAt| {
                    // Never grows on the audio thread: past the capacity the
                    // rest are refused, as the port would refuse them, and
                    // counted for the host. A segment's events lie inside
                    // it, so inside the block.
                    let at = Offset::clamped(base.saturating_add(at.get()), block_len);
                    if !pending.push((at, ump)) {
                        dropped += 1;
                    }
                },
            );
            let refused = self.clock.take_losses();
            if refused != Losses::NONE {
                self.losses.add(refused);
            }
            let at = Offset::clamped(base, block_len);
            match messages.mmc {
                None => self.sender.reset(),
                Some(to) => {
                    self.sender.retarget(to);
                    // The transport's time is its beat at its tempo from beat
                    // 0, the timeline the clock's MTC runs on.
                    let seconds =
                        (seg.transport.beat() - Beat::new(0.0)).to_seconds(seg.transport.tempo);
                    let look = self.sender.observe(
                        stamp,
                        seg.transport.playing,
                        seconds,
                        seg.frame,
                        cx.env.sample_rate,
                    );
                    if let Some(payload) = look.payload {
                        push_message(
                            &mut self.pending,
                            &mut self.losses,
                            self.group,
                            at,
                            &payload,
                        );
                    }
                    if look.refused.is_some() {
                        self.losses.add(Losses::refused(1));
                    }
                }
            }
        }
        if dropped > 0 {
            self.losses.add(Losses::refused(dropped));
        }
        in_offset_order(self.pending.as_mut_slice());
        let out = io.event_out(Self::OUT);
        for e in &self.pending {
            let _ = out.push(Event::midi(offset_of(e, block_len), e.1));
        }
        Status::Modified
    }

    /// Forgets what it saw: the previous tick, the MTC grid, the Flex
    /// statements and the last Machine Control look, so the next block states
    /// where the transport stands afresh. The messages, the rate and the Group
    /// are kept. Allocates nothing.
    fn reset(&mut self) {
        self.clock.reset();
        self.sender.reset();
        self.pending.clear();
    }
}

/// A [`SyncOut`]'s fork: a node of its own over the group and the messages
/// the live one sent at the fork, sharing no cell with it.
struct SyncFork {
    group: MidiGroup,
    controls: Arc<SyncOutControls>,
}

impl<F: Float> ForkSource<F> for SyncFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked<F>, ForkCause> {
        let node =
            SyncOut::from(SyncOutConfig::new(self.group).sending(self.controls.messages.load()));
        Ok(Forked::new(Box::new(node)))
    }
}

impl<F: Float> IntoNode<F> for SyncOut {
    /// What it sends, and what it could not.
    type Controls = Arc<SyncOutControls>;

    fn into_parts(self) -> NodeParts<Arc<SyncOutControls>, F> {
        let controls = Arc::clone(&self.controls);
        let fork = SyncFork {
            group: self.group,
            controls: Arc::clone(&controls),
        };
        NodeParts::new(Box::new(self), controls, Some(Box::new(fork)), None)
    }
}
