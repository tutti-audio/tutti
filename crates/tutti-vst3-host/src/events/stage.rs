//! Staging a block's input events into a plugin's `IEventList`, and reading
//! back what the plugin wrote.

use super::OutputStream;
use tutti_graph_node::UmpAt;
use tutti_plugin_types::Window;
use tutti_plugin_types::{
    NoteExpressionIntValue, NoteExpressionValue, RtMidiEvents, group_of_port, push_sysex,
};
use tutti_ump::{GroupSpan, SysexStep};
use tutti_units::Samples;
use tutti_vst3_ffi::{EventList, NOTE_EXPRESSION_ROOM, Staging};

use super::{
    Event, EventExt, MidiEncoder, Payload, ToEvent, Utf16Chord, Utf16Scale, Utf16Text,
    sample_offset,
};

/// Borrowed bundle of every input event stream staged into a VST3 plugin's event
/// list for one block: MIDI plus the five per-note-expressive families.
#[derive(Clone, Copy, Default, Debug)]
pub struct InputEvents<'a> {
    /// UMP MIDI for the block, in ascending frame-offset order.
    pub midi: &'a [UmpAt],
    /// Continuous per-note expression values, addressed by note id.
    pub note_expressions: &'a [NoteExpressionValue],
    /// Chord context changes (root, bass, degree mask) for chord-aware plugins.
    pub chords: &'a [Utf16Chord],
    /// Scale/key context changes (root plus a 12-bit degree mask).
    pub scales: &'a [Utf16Scale],
    /// Per-note text annotations; the strings are copied into the event list's
    /// UTF-16 arena during staging.
    pub expr_texts: &'a [Utf16Text],
    /// Stepped per-note expressions carrying an `i64` rather than a normalized
    /// `f64`.
    pub expr_ints: &'a [NoteExpressionIntValue],
}

impl InputEvents<'_> {
    /// True when no stream carries an event this block, so staging can be
    /// skipped entirely.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.midi.is_empty()
            && self.note_expressions.is_empty()
            && self.chords.is_empty()
            && self.scales.is_empty()
            && self.expr_texts.is_empty()
            && self.expr_ints.is_empty()
    }

    /// How many events there are, of every stream.
    fn len(&self) -> usize {
        self.midi.len()
            + self.note_expressions.len()
            + self.expr_ints.len()
            + self.chords.len()
            + self.scales.len()
            + self.expr_texts.len()
    }

    /// How many events, of every stream, `window` holds.
    fn count_in(&self, window: Window) -> usize {
        let held = |at: i32| usize::from(window.sample_offset(at).is_some());
        self.midi
            .iter()
            .filter(|(at, _)| window.offset(*at).is_some())
            .count()
            + self
                .note_expressions
                .iter()
                .map(|e| held(e.sample_offset))
                .sum::<usize>()
            + self
                .expr_ints
                .iter()
                .map(|e| held(e.sample_offset))
                .sum::<usize>()
            + self
                .chords
                .iter()
                .map(|e| held(e.sample_offset))
                .sum::<usize>()
            + self
                .scales
                .iter()
                .map(|e| held(e.sample_offset))
                .sum::<usize>()
            + self
                .expr_texts
                .iter()
                .map(|e| held(e.sample_offset))
                .sum::<usize>()
    }
}

/// Fills a plugin's input [`EventList`] from [`InputEvents`], keeping the
/// MIDI stream's state across blocks ([`MidiEncoder`]).
#[derive(Debug)]
pub struct Stager {
    /// `None` for a plugin with no event input bus: nothing is encoded.
    encoder: Option<MidiEncoder>,
    /// Events offered to a plugin with no event input bus.
    unrouted: u64,
}

impl Default for Stager {
    /// A stager for a plugin with one event input bus.
    fn default() -> Self {
        Self::new(GroupSpan::of(1))
    }
}

impl Stager {
    /// A stager for a plugin with `buses` event input buses: a UMP Group is
    /// the bus of its number ([`MidiEncoder::new`]). Allocates: off the audio
    /// thread.
    #[must_use]
    pub fn new(buses: GroupSpan) -> Self {
        Self {
            encoder: Some(MidiEncoder::new(buses)),
            unrouted: 0,
        }
    }

    /// A stager for a plugin with no event input bus: it takes no events, so
    /// every event offered is dropped and counted
    /// ([`groups_dropped`](Self::groups_dropped)), and the list stays empty.
    #[must_use]
    pub fn without_buses() -> Self {
        Self {
            encoder: None,
            unrouted: 0,
        }
    }

    /// Events dropped because no call is handed them: MIDI messages of a Group
    /// past the plugin's event input buses ([`MidiEncoder::groups_dropped`]),
    /// for a plugin with no event input bus at all every event offered of any
    /// kind, and the events of a block at a frame the block does not have
    /// (a frame outside the block, counted once per block).
    #[must_use]
    pub fn groups_dropped(&self) -> u64 {
        self.unrouted + self.encoder.as_ref().map_or(0, MidiEncoder::groups_dropped)
    }

    /// MIDI messages dropped because VST3 has no event for them
    /// ([`MidiEncoder::unsendable_dropped`]).
    #[must_use]
    pub fn unsendable_dropped(&self) -> u64 {
        self.encoder
            .as_ref()
            .map_or(0, MidiEncoder::unsendable_dropped)
    }

    /// The plugin was stopped or reset: it forgot its notes
    /// ([`MidiEncoder::reset`]).
    pub fn reset(&mut self) {
        if let Some(encoder) = &mut self.encoder {
            encoder.reset();
        }
    }

    /// Counts the events of `src` no call is handed as dropped, once per block
    /// however many calls it takes or whether they all run: for a plugin with
    /// no event input bus every event, otherwise those `block` holds none of (a
    /// frame past its end, or before its start); the block's pieces are
    /// windows of it (see [`groups_dropped`](Self::groups_dropped)).
    pub(crate) fn count_unheld(&mut self, src: &InputEvents<'_>, block: Window) {
        let held = if self.encoder.is_some() {
            src.count_in(block)
        } else {
            0
        };
        self.unrouted += (src.len() - held) as u64;
    }

    /// Stages the events of `src` that `window` holds into `list`, replacing the
    /// previous call's, each at its frame counted from the window's start.
    ///
    /// An event belongs to the window that holds its frame, so a block cut in
    /// pieces stages each event once, in its own piece, and the MIDI state
    /// ([`MidiEncoder`]'s notes and selections, a SysEx open across a cut)
    /// carries from one piece to the next. An event outside every window is never
    /// staged; the block's one count of it is made before its pieces are staged.
    ///
    /// MIDI is transcoded ([`MidiEncoder`]) and a multi-packet SysEx stages as
    /// one message at its `END` packet's frame. A dimension VST3 cannot encode
    /// is skipped, not coerced and not counted. Past [`NOTE_EXPRESSION_ROOM`]
    /// expression values, or the list's room in all, the rest are dropped and
    /// counted, except that a note-off takes the place of an event staged before
    /// it. Text for chords, scales and annotations is interned into the arena
    /// after the room check, so a dropped event spends none of it. Events end up
    /// in frame order, stably: on one frame they keep the order of the sources
    /// above and each source's own. Never allocates.
    ///
    /// A plugin thread inside a call on `list` leaves it unstaged, counted
    /// ([`EventList::busy`]), never waited on, and this returns `false`: the
    /// list still holds the last block, so the caller must not hand it to the
    /// plugin.
    #[must_use = "a list that was not staged still holds the last block"]
    pub fn stage(&mut self, list: &EventList, src: &InputEvents<'_>, window: Window) -> bool {
        let Some(mut stage) = list.try_begin() else {
            return false;
        };
        if self.encoder.is_none() {
            stage.finish();
            return true;
        }
        // In frame order, so a per-note bend sensitivity applies to the bends after it.
        for &(at, ump) in src.midi {
            if let Some(at) = window.offset(at) {
                self.stage_midi(&mut stage, &(at, ump));
            }
        }
        // The budget keeps the harmony kinds staged after the expressions their room.
        let mut expressions = 0;
        for event in src
            .note_expressions
            .iter()
            .filter_map(|e| moved_into(window, e.to_event()?))
        {
            if expressions < NOTE_EXPRESSION_ROOM {
                expressions += 1;
                stage.push(event);
            } else {
                stage.count_dropped(1);
            }
        }
        for event in src
            .expr_ints
            .iter()
            .filter_map(|e| moved_into(window, e.to_event()?))
        {
            stage.push(event);
        }
        for chord in src.chords {
            stage_with_text(&mut stage, window, chord.sample_offset, |s| {
                chord.to_event(s)
            });
        }
        for scale in src.scales {
            stage_with_text(&mut stage, window, scale.sample_offset, |s| {
                scale.to_event(s)
            });
        }
        for text in src.expr_texts {
            stage_with_text(&mut stage, window, text.sample_offset, |s| text.to_event(s));
        }
        stage.finish();
        true
    }

    /// Stages one MIDI event: a SysEx7 packet through the reassembler (a
    /// completed message stages as one event), anything else through the
    /// encoder, whose events for one packet stage all or none (an RPN's select
    /// and data, a bank and its program: a bank is not sent without its
    /// program).
    fn stage_midi(&mut self, stage: &mut Staging<'_>, event: &UmpAt) {
        let (at, ump) = event;
        match stage.reassemble(ump) {
            SysexStep::NotSysex => {
                let Some(encoder) = &mut self.encoder else {
                    return;
                };
                let events = encoder.encode(event);
                // One event is the list's own to place or count (a note-off
                // takes the place of an event staged before it); several are
                // all or none.
                if events.len() > 1 && stage.room() < events.len() {
                    stage.count_dropped(events.len() as u64);
                    return;
                }
                for &event in events {
                    stage.push(event);
                }
            }
            SysexStep::Held => {}
            SysexStep::Complete(bytes) => {
                stage.push(Event::at(sample_offset(at.get()), Payload::SysEx(bytes)));
            }
        }
    }
}

/// `event` at its frame counted from `window`'s start, or `None` outside it.
fn moved_into(window: Window, mut event: Event) -> Option<Event> {
    event.header.sample_offset = window.sample_offset(event.sample_offset())?;
    Some(event)
}

/// Stages a text-bearing event of frame `at` (`make` interns its text) if
/// `window` holds it, or drops it, counted, without touching the arena when
/// the list has no room for it.
fn stage_with_text(
    stage: &mut Staging<'_>,
    window: Window,
    at: i32,
    make: impl FnOnce(&mut Staging<'_>) -> Event,
) {
    let Some(at) = window.sample_offset(at) else {
        return;
    };
    if stage.room() > 0 {
        let mut event = make(stage);
        event.header.sample_offset = at;
        stage.push(event);
    } else {
        stage.count_dropped(1);
    }
}

/// Drains the plugin's emitted MIDI from its output `list` onto the end of
/// `out`, each event on the Group of its event bus, MIDI 1.0 through `stream`,
/// at its frame plus `start`: the frames of the block that precede the call
/// that wrote it. The caller clears `out` once per block, so a block rendered
/// in several calls collects them in order. Never grows `out`: events past its cap are dropped
/// (`out.is_overflowed()` reports it), a SysEx that does not fit is dropped
/// whole and counted on the stream ([`OutputStream::sysex_dropped`]). Every event
/// is read through `stream` whether or not `out` has room, so its translator and
/// note table see the whole output; an event on a bus past the sixteen Groups is
/// counted on the stream ([`OutputStream::buses_dropped`]).
///
/// A parameter run (select, Data Entry MSB) with no Data Entry LSB waits for
/// one: the stream's translator never flushes a live output, which has no end
/// (M2-104 Appendix D.3.3).
pub fn drain_midi(
    list: &EventList,
    stream: &mut OutputStream,
    out: &mut RtMidiEvents,
    start: Samples,
) {
    let start = u32::try_from(start.get()).unwrap_or(u32::MAX);
    let read = list.try_with_events(|staged| {
        for event in staged.events {
            // A bus past the sixteen Groups names none: the event is dropped and
            // counted on the stream, SysEx included.
            let Some(group) = u16::try_from(event.header.bus_index)
                .ok()
                .and_then(group_of_port)
            else {
                stream.count_bus_dropped();
                continue;
            };
            if let Payload::SysEx(message) = event.payload {
                let frame = u32::try_from(event.sample_offset())
                    .unwrap_or(0)
                    .saturating_add(start);
                if !push_sysex(out, group, frame, &staged.sysex[message.range()]) {
                    stream.count_sysex_dropped();
                }
            } else if let Some(mut midi) = event.to_midi(stream) {
                midi.offset = midi.offset.saturating_add(start);
                // Every event goes through the stream whether or not `out` has
                // room, so its translator and note table see the whole output;
                // what does not fit is dropped and latches `out`'s overflow.
                if !out.push(midi) {
                    stream.count_full_dropped();
                }
            }
        }
    });
    if read.is_none() {
        // A plugin thread holds the list (counted in the list's `busy`): what it
        // wrote this block is unreadable, at least one event.
        stream.count_list_busy();
    }
}

/// Tests build SDK structs and counts by hand, so they repeat the bounded
/// narrowings the production code justifies; one that overflows fails on its
/// own assertion, and the deny stays tight where the ABI is crossed.
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
#[cfg(test)]
mod tests;
