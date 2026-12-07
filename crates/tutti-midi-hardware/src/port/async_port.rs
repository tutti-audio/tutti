//! One hardware input port: the producer handle a driver callback pushes
//! through, and the port's entry in the list.
//!
//! [`HardwareMidiInput`] is the entry [`HardwareMidiInputs`] keeps;
//! the [`InputProducerHandle`] is the only way events enter.
//!
//! # Who owns what
//!
//! The handle owns the device's end of its inlet
//! ([`DeviceInput`]), is not `Clone`, and
//! pushes through `&mut self`: the borrow checker keeps an inlet to one
//! pusher. The entry holds a view of the inlet's counts and the active flag
//! the handle reads, so the control side reads and sets them without touching
//! the thread that pushes. A driver thread still pushing after its port was
//! retired pushes into an inlet nothing reads.
//!
//! [`HardwareMidiInputs`]: super::HardwareMidiInputs

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use tutti_platform::Instant;
use tutti_rt::Mutex;

use tutti_midi_device::{ClockHeard, JrReceiver};
use tutti_midi_runtime::{DeviceInput, InputId};
use tutti_rt::{
    Bell, Counter, CounterWriter, Overflow, PushError, RingReader, RingWriter, counter, ring,
};
use tutti_ump::{Message, MessageType, Ump, Utility};
use tutti_units::Losses;
use tutti_units::Resyncs;

use crate::InputTiming;

/// An [`InputTiming`] both ends of a port read: the control side sets it as the
/// device's configuration settles, and the driver thread follows it.
#[derive(Debug)]
struct SharedTiming(AtomicU8);

impl SharedTiming {
    fn new() -> Self {
        Self(AtomicU8::new(InputTiming::Arrival.to_raw()))
    }

    fn get(&self) -> InputTiming {
        // Only `set` stores, and it stores `to_raw`, so the `Arrival` fallback is unreachable.
        InputTiming::from_raw(self.0.load(Ordering::Acquire)).unwrap_or(InputTiming::Arrival)
    }

    fn set(&self, timing: InputTiming) {
        self.0.store(timing.to_raw(), Ordering::Release);
    }
}

/// What a port counts of its device's JR Clock messages: how many restarted
/// the sender's clock, and how many were ignored as late. The driver's
/// [`JrInput`] holds the writers; the port's entry holds the readers.
#[derive(Debug)]
struct JrCounts {
    restarted: Counter<Resyncs>,
    late: Counter<Losses>,
}

/// The writing ends of a port's [`JrCounts`].
#[derive(Debug)]
struct JrWriters {
    restarted: CounterWriter<Resyncs>,
    late: CounterWriter<Losses>,
}

impl JrCounts {
    fn new() -> (Self, JrWriters) {
        let (restarted_writer, restarted) = counter();
        let (late_writer, late) = counter();
        (
            Self { restarted, late },
            JrWriters {
                restarted: restarted_writer,
                late: late_writer,
            },
        )
    }
}

/// What the handle holds of a device that sends JR Timestamps: the sender's
/// clock on the host's and the timestamp the next events are under.
#[derive(Debug)]
struct JrInput {
    following: InputTiming,
    clock: JrReceiver,
    counts: JrWriters,
    /// The time the last event was placed at: events are rendered in the order
    /// they arrive (M2-104 §7.2.2.2), so none is placed before it, whichever
    /// timing times them.
    placed: Option<Instant>,
}

impl JrInput {
    fn new(counts: JrWriters) -> Self {
        Self {
            following: InputTiming::Arrival,
            clock: JrReceiver::new(),
            counts,
            placed: None,
        }
    }

    /// Follows `timing`: a change starts the sender's clock and timestamp
    /// over, since what was heard before it was not meant for this. The time
    /// of the last event is kept, so the events stay in order across it.
    fn follow(&mut self, timing: InputTiming) {
        if timing != self.following {
            self.clock.reset();
            self.following = timing;
        }
    }

    /// Takes a JR message. Whatever else it is, the caller keeps it from the
    /// graph.
    fn take(&mut self, utility: Utility, arrival: Instant) {
        if self.following != InputTiming::JitterReduction {
            return;
        }
        match utility {
            Utility::JrClock(ticks) => match self.clock.clock(ticks, arrival) {
                ClockHeard::Restarted => {
                    self.counts.restarted.add(Resyncs::new(1));
                }
                ClockHeard::Late => {
                    self.counts.late.add(Losses::late(1));
                }
                _ => {}
            },
            Utility::JrTimestamp(ticks) => self.clock.timestamp(ticks, arrival),
            _ => {}
        }
    }

    /// Where an event that arrived at `arrival` is placed: the time its JR
    /// Timestamp gives, rendered after the connection's jitter, or its arrival
    /// where it has no timestamp or the clock cannot map it; never before the
    /// event before it.
    fn place(&mut self, arrival: Instant) -> Instant {
        let at = match self.following {
            InputTiming::Arrival => arrival,
            InputTiming::JitterReduction => self.clock.resolve_held(arrival).render_at(arrival),
        };
        match self.placed {
            // Only a port that has been timed by JR keeps the order.
            Some(placed) => {
                let at = at.max(placed);
                self.placed = Some(at);
                at
            }
            None => {
                if self.following == InputTiming::JitterReduction {
                    self.placed = Some(at);
                }
                at
            }
        }
    }
}

/// The producer end of one port: the driver thread's. Owns the inlet's only
/// writer. It is `Send`, so it moves to the thread the OS delivers on, and
/// **not** `Clone`: [`push`](Self::push) takes `&mut self`, so an inlet has
/// exactly one pusher by construction. A driver callback that is an `FnMut`
/// (CoreMIDI's, ALSA's pump loop) owns its handle outright.
///
/// There is no second handle to a port. It cannot be cloned:
///
/// ```compile_fail,E0599
/// fn second(handle: tutti_midi_hardware::InputProducerHandle) {
///     let _ = handle.clone();
/// }
/// ```
///
/// and the list hands one out only from
/// [`open_input_port`](super::HardwareMidiInputs::open_input_port).
pub struct InputProducerHandle {
    input: DeviceInput,
    /// Whether the port delivers: shared with the port's entry.
    active: Arc<AtomicBool>,
    /// Where the device's UMP Stream messages go: not into the graph.
    stream: Box<dyn StreamEnd>,
    /// Where event times come from: shared with the port's entry.
    timing: Arc<SharedTiming>,
    jr: JrInput,
}

/// Where a port's UMP Stream messages go, by the kind of port: a device's
/// port keeps them in a ring for the control side ([`RingEnd`]), a virtual
/// input has no consumer for them and refuses each ([`NoStream`]).
pub(crate) trait StreamEnd: Send {
    /// Takes a Stream message; `false` when this end takes none.
    fn take(&mut self, message: Ump) -> bool;

    /// Offers a SysEx7 packet the graph also gets, for the control side that
    /// waits for an Identity Reply; an end that keeps no ring is offered none.
    fn copy(&mut self, packet: Ump);
}

/// A device port's stream end: the ring's writer, the flag that turns the
/// SysEx7 copy on, and the bell rung after a write.
pub(crate) struct RingEnd {
    ring: RingWriter<Ump>,
    /// Whether the control side wants a copy of the SysEx7 packets the device
    /// sends: shared with the port's [`StreamRing`].
    hear_sysex: Arc<AtomicBool>,
    bell: Option<Bell>,
}

impl RingEnd {
    #[inline]
    fn write(&mut self, message: Ump) {
        // A message the ring has no room for is counted by the ring.
        let _ = self.ring.push(message);
        if let Some(bell) = &self.bell {
            bell.ring();
        }
    }
}

impl StreamEnd for RingEnd {
    #[inline]
    fn take(&mut self, message: Ump) -> bool {
        self.write(message);
        true
    }

    #[inline]
    fn copy(&mut self, packet: Ump) {
        if self.hear_sysex.load(Ordering::Relaxed) {
            self.write(packet);
        }
    }
}

/// A virtual input's stream end: it has no ring, so it takes no message.
pub(crate) struct NoStream;

impl StreamEnd for NoStream {
    #[inline]
    fn take(&mut self, _message: Ump) -> bool {
        false
    }

    #[inline]
    fn copy(&mut self, _packet: Ump) {}
}

/// How many UMP Stream messages a port holds between two looks of the control
/// side. A discovery's replies are a few dozen packets (names are up to 98 and
/// 91 bytes, 14 and 13 to a packet, for up to 32 blocks); the control side
/// reads them at every update, and a reply lost to a full ring is asked for
/// again when its step times out.
pub(crate) const STREAM_CAPACITY: usize = 512;

impl core::fmt::Debug for InputProducerHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("InputProducerHandle")
            .field("port", &self.input.id())
            .finish_non_exhaustive()
    }
}

impl InputProducerHandle {
    /// Pushes one event the OS delivered at `timestamp`: it is placed on the
    /// frame the engine's clock puts that time on, plus the inlets' lead
    /// ([`InputInlets`](tutti_midi_runtime::InputInlets)), so the order and
    /// spacing of the device's events are kept to the clock map's accuracy.
    ///
    /// A **UMP Stream message** (type `0xF`, M2-104 §7.1) is the device's talk
    /// about itself, not music: it never reaches the graph. It goes to the
    /// port's stream ring, which the control side reads
    /// (`HardwareMidiInputs::drain_stream`),
    /// and one the ring has no room for is counted
    /// ([`PortInfo::stream_overflowed`](super::PortInfo::stream_overflowed)) and is
    /// `Diverted` all the same: it was not lost from the inlet. A virtual
    /// input has no ring: each Stream message it is given is `Diverted` and
    /// counted in [`Losses::refused`] of
    /// [`InputReaders::driver_lost`](tutti_midi_runtime::InputReaders::driver_lost).
    ///
    /// A **SysEx7 packet** (type `0x3`) is music's too, and goes to the graph
    /// whatever else happens to it; but while the control side is waiting for a
    /// device to say what it is (`HardwareMidiInputs::hear_sysex`,
    /// an Identity Request is out, or MIDI-CI runs), a copy goes to the same stream ring. It is a
    /// copy, not a diversion, because the packets of a message are not
    /// recognisable one by one: whether a SysEx is an Identity Reply is known
    /// only once it is whole, and a patch dump that arrives meanwhile must still
    /// reach the graph.
    ///
    /// A **JR Clock or JR Timestamp** (type `0x0`, M2-104 §7.2.2) never reaches
    /// the graph either, and is `Diverted`. While the port is timed by the
    /// device's JR Timestamps (its configuration says it sends them, and the
    /// input was opened with [`InputTiming::JitterReduction`](crate::InputTiming)), a JR Clock feeds the sender's clock
    /// ([`JrReceiver`]) and a JR Timestamp is the time of the events after it,
    /// until the next: an event is then placed at the time the clock maps its
    /// timestamp to, plus the connection's jitter, instead of at `timestamp`.
    /// An event the clock cannot map (none heard yet, or lost) is placed at
    /// `timestamp`. Otherwise the JR messages are ignored and every event is
    /// placed at `timestamp`.
    ///
    /// Returns what became of it: [`Delivered::Sent`] into the graph's inlet, or
    /// [`Delivered::Diverted`] (not music, or the port is paused, so nothing was
    /// lost for want of room). An **inactive** port
    /// ([`set_port_active`](super::HardwareMidiInputs::set_port_active))
    /// discards the event and is `Diverted`. Lock-free and allocation-free, so
    /// it is safe to call from a driver callback.
    ///
    /// # Errors
    ///
    /// [`PushError::Disconnected`] once the inlet's node is gone (the port was
    /// removed): nothing is counted. [`PushError::Full`] when the device's inlet is full: the event is
    /// dropped, not queued, and counted in [`Losses::lost`]
    /// of the input's inlet
    /// ([`InputReaders::inlet`](tutti_midi_runtime::InputReaders::inlet)). A
    /// caller counts or logs it.
    #[inline]
    pub fn push(
        &mut self,
        event: impl Into<Ump>,
        timestamp: Instant,
    ) -> Result<Delivered, PushError> {
        let event = event.into();
        if !self.active.load(Ordering::Acquire) {
            return Ok(Delivered::Diverted);
        }
        if event.is_stream() {
            if !self.stream.take(event) {
                self.input.count_driver(Losses::refused(1));
            }
            return Ok(Delivered::Diverted);
        }
        self.jr.follow(self.timing.get());
        if event.is_jr() {
            if let Ok(Message::Utility(utility)) = event.decode() {
                self.jr.take(utility, timestamp);
            }
            return Ok(Delivered::Diverted);
        }
        if event.message_type() == MessageType::Sysex7 {
            self.stream.copy(event);
        }
        self.input
            .push(event, self.jr.place(timestamp))
            .map(|()| Delivered::Sent)
    }

    /// Counts one event the driver delivered that could not be read, so it never reached
    /// [`push`](Self::push): it is lost, in [`Losses::lost`] of
    /// [`InputReaders::driver_lost`](tutti_midi_runtime::InputReaders::driver_lost).
    /// Lock-free and allocation-free, like `push`.
    #[inline]
    pub fn count_lost(&mut self) {
        self.input.count_driver(Losses::lost(1));
    }

    /// The identity of the port this handle feeds: the key to pass to
    /// [`HardwareMidiInputs`](super::HardwareMidiInputs)' `set_port_active` or
    /// `remove_input_port`.
    #[must_use]
    pub fn port(&self) -> InputId {
        self.input.id()
    }
}

/// What [`InputProducerHandle::push`] did with an event that was not lost:
/// the `Ok` of its `Result`, whose `Err` ([`PushError::Full`]) is a lost event
/// a caller counts or logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Delivered {
    /// The event went into the device's inlet, for the graph.
    Sent,
    /// The event was kept out of the graph on purpose (a UMP Stream message,
    /// a JR message, or any event of a paused port): nothing was lost.
    Diverted,
}

/// The UMP Stream messages of one port, drained as they are read
/// (`HardwareMidiInputs::drain_stream`):
/// one ring lock per step, none held across the caller's work.
#[derive(Debug)]
pub struct StreamDrain {
    ring: Option<Arc<StreamRing>>,
}

impl StreamDrain {
    pub(super) fn new(ring: Option<Arc<StreamRing>>) -> Self {
        Self { ring }
    }
}

impl Iterator for StreamDrain {
    type Item = Ump;

    fn next(&mut self) -> Option<Ump> {
        self.ring.as_ref()?.pop()
    }
}

/// A hardware **input** port in the list: its name, whether it delivers, and
/// the counts of its inlet. There is no output counterpart here: outbound MIDI
/// rides an event tap to a [`MidiOut`](tutti_midi_runtime::MidiOut) sink.
pub(crate) struct HardwareMidiInput {
    name: String,
    active: Arc<AtomicBool>,
    timing: Arc<SharedTiming>,
    jr_counts: JrCounts,
    /// What the driver delivered that the input did not take: the shared
    /// [`InputReaders::driver_lost`](tutti_midi_runtime::InputReaders::driver_lost).
    driver_lost: Counter<Losses>,
}

/// The reading end of a device port's stream ring: control side, one reader at
/// a time. A virtual input has none.
#[derive(Debug)]
pub(crate) struct StreamRing {
    reader: Mutex<RingReader<Ump>>,
    hear_sysex: Arc<AtomicBool>,
}

impl StreamRing {
    /// A ring of [`STREAM_CAPACITY`] and the end that writes it, ringing `bell`
    /// after each write.
    pub(crate) fn new(bell: Option<Bell>) -> (Self, Box<dyn StreamEnd>) {
        let (writer, reader) = ring(STREAM_CAPACITY, Overflow::DropNewest);
        let hear_sysex = Arc::new(AtomicBool::new(false));
        (
            Self {
                reader: Mutex::new(reader),
                hear_sysex: Arc::clone(&hear_sysex),
            },
            Box::new(RingEnd {
                ring: writer,
                hear_sysex,
                bell,
            }),
        )
    }

    /// How many Stream messages the ring had no room for.
    pub(crate) fn overflowed(&self) -> Losses {
        Losses::lost(self.reader.lock().lost())
    }

    /// Whether the ring also takes a copy of the SysEx7 packets.
    pub(crate) fn set_hear_sysex(&self, hear: bool) {
        self.hear_sysex.store(hear, Ordering::Relaxed);
    }

    /// The oldest Stream message held, if any.
    pub(crate) fn pop(&self) -> Option<Ump> {
        self.reader.lock().pop()
    }
}

impl HardwareMidiInput {
    /// A port named `name` over `input`, and the producer handle for it, whose
    /// Stream messages go to `stream`.
    pub(crate) fn new(
        name: impl Into<String>,
        input: DeviceInput,
        stream: Box<dyn StreamEnd>,
    ) -> (Self, InputProducerHandle) {
        let active = Arc::new(AtomicBool::new(true));
        let timing = Arc::new(SharedTiming::new());
        let (jr_counts, jr_writers) = JrCounts::new();
        (
            Self {
                name: name.into(),
                active: Arc::clone(&active),
                timing: Arc::clone(&timing),
                jr_counts,
                driver_lost: input.driver_lost(),
            },
            InputProducerHandle {
                input,
                active,
                stream,
                timing,
                jr: JrInput::new(jr_writers),
            },
        )
    }

    /// How many JR Clock messages restarted the sender's clock.
    pub(crate) fn jr_restarted(&self) -> Resyncs {
        self.jr_counts.restarted.get()
    }

    /// What the driver delivered that the input did not take: the cell the
    /// session reads too.
    pub(crate) fn losses(&self) -> Losses {
        self.driver_lost.get()
    }

    /// The JR Clock messages ignored as late.
    pub(crate) fn jr_late(&self) -> Losses {
        self.jr_counts.late.get()
    }

    /// Where the port's event times come from from now on.
    pub(crate) fn set_timing(&self, timing: InputTiming) {
        self.timing.set(timing);
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }
}

impl core::fmt::Debug for HardwareMidiInput {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HardwareMidiInput")
            .field("name", &self.name)
            .finish()
    }
}
