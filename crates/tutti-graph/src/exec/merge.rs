//! The merge of several sorted event sources into one port's events.

use tutti_rt::CappedVec;

use tutti_graph_node::{Event, Offset, ParamEvent};

/// Merge `sources` (each sorted by offset) into `out`, ordered by
/// `(offset, source index)`. At most `out`'s room lands; the rest are counted.
///
/// A k-way merge rather than concatenate-and-sort: the stable sort that would
/// give the same order allocates, and the unstable one does not give it.
///
/// When the sources hold more than `cap`, the note-offs keep their room: the
/// others are cut (the later ones first) so that every note-off lands, up to
/// the room. Order is that of the merge either way. A merge slot holds all its
/// sources unless the merge is a node's input under its declared bound
/// (`Shape::event_input_capacity`), which is the one merge that cuts (it walks
/// the sources itself, with [`merge_walk`]); the caller charges the returned
/// count.
pub(crate) fn merge_into(sources: &[&[Event]], out: &mut CappedVec<Event>) -> u32 {
    let room = out.remaining();
    // One source holding anything is its own merge: a bulk copy. Only when it
    // fits whole: past the room the note-offs keep theirs (below), which the
    // walk decides.
    let mut held = sources.iter().filter(|s| !s.is_empty());
    if let (Some(only), None) = (held.next(), held.next())
        && only.len() <= room
    {
        out.extend_from_slice(only);
        return 0;
    }
    merge_walk(sources, room, |_, e| {
        out.push(e);
    })
}

/// Merge the param events of `sources` (each sorted by offset) into `out`,
/// ordered by `(offset, source index)`: the merge of [`merge_into`] with no
/// note-off to keep. At most `out`'s room lands; the rest are counted, the
/// later ones first.
pub(crate) fn merge_params(sources: &[&[ParamEvent]], out: &mut CappedVec<ParamEvent>) -> u32 {
    let room = out.remaining();
    // One source holding anything is its own merge: the first `room` of it
    // land, as the walk below keeps them, and the rest are counted.
    let mut held = sources.iter().filter(|s| !s.is_empty());
    if let (Some(only), None) = (held.next(), held.next()) {
        let kept = only.len().min(room);
        out.extend_from_slice(&only[..kept]);
        return u32::try_from(only.len() - kept).unwrap_or(u32::MAX);
    }
    let mut heads = [0usize; 2 * tutti_graph_node::MAX_PORTS];
    let heads = &mut heads[..sources.len()];
    let (mut kept, mut dropped) = (0usize, 0u32);
    loop {
        let mut best: Option<(Offset, usize)> = None;
        for (i, src) in sources.iter().enumerate() {
            if let Some(e) = src.get(heads[i]) {
                // Strict `<`: on a tie the lower source index keeps it.
                if best.is_none_or(|(o, _)| e.offset < o) {
                    best = Some((e.offset, i));
                }
            }
        }
        let Some((_, i)) = best else { break };
        let e = sources[i][heads[i]];
        heads[i] += 1;
        if kept < room {
            kept += 1;
            out.push(e);
        } else {
            dropped += 1;
        }
    }
    dropped
}

/// Walks `sources` (each sorted by offset) in `(offset, source index)` order
/// and calls `keep(source index, event)` for each of the first `room` that
/// land, with the note-off rule of [`merge_into`]. Returns how many it
/// dropped. At most [`tutti_graph_node::MAX_PORTS`] `* 3` sources.
pub(crate) fn merge_walk(
    sources: &[&[Event]],
    room: usize,
    mut keep: impl FnMut(usize, Event),
) -> u32 {
    let total: usize = sources.iter().map(|s| s.len()).sum();
    // How many events that are not note-offs may land: all of them while all
    // fit, else what the note-offs leave of the room.
    let mut others = usize::MAX;
    if total > room {
        let offs: usize = sources
            .iter()
            .map(|s| s.iter().filter(|e| e.is_note_off()).count())
            .sum();
        others = room.saturating_sub(offs);
    }
    let mut heads = [0usize; 3 * tutti_graph_node::MAX_PORTS];
    let heads = &mut heads[..sources.len()];
    let (mut kept, mut dropped) = (0usize, 0u32);
    loop {
        let mut best: Option<(Offset, usize)> = None;
        for (i, src) in sources.iter().enumerate() {
            if let Some(e) = src.get(heads[i]) {
                // Strict `<`: on a tie the lower source index keeps it.
                if best.is_none_or(|(o, _)| e.offset < o) {
                    best = Some((e.offset, i));
                }
            }
        }
        let Some((_, i)) = best else { break };
        let e = sources[i][heads[i]];
        heads[i] += 1;
        let fits = kept < room;
        let lands = if e.is_note_off() {
            fits
        } else {
            fits && others > 0
        };
        if lands {
            if !e.is_note_off() {
                others = others.saturating_sub(1);
            }
            kept += 1;
            keep(i, e);
        } else {
            dropped += 1;
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_graph_node::{EventKind, ParamSegment};
    use tutti_ump::{Message, MidiChannel, NoteNumber, U7, Ump, Voice1};
    use tutti_units::Samples;

    /// The block length the test offsets are in: past the largest offset any
    /// test uses.
    const BLOCK: Samples = Samples::new(64);

    fn at(offset: u32) -> Offset {
        Offset::of(Samples::new(offset as usize), BLOCK)
    }

    fn ev(offset: u32, tag: u32) -> Event {
        Event::midi(at(offset), Ump([tag, 0, 0, 0]))
    }

    fn off(offset: u32) -> Event {
        Event::midi(
            at(offset),
            Message::midi1(
                MidiChannel::FIRST,
                Voice1::note_off(NoteNumber::of(60), U7::of(0)),
            ),
        )
    }

    /// Ties go to the earlier source; otherwise offset order.
    #[test]
    fn merge_orders_by_offset_then_source() {
        let a = [ev(0, 1), ev(3, 2), ev(9, 3)];
        let b = [ev(3, 10), ev(4, 11)];
        let mut out = CappedVec::with_capacity(8);
        let dropped = merge_into(&[&a, &b], &mut out);
        assert_eq!(dropped, 0);
        let tags: Vec<u32> = out
            .iter()
            .map(|e| match e.kind {
                EventKind::Midi(Ump(w)) => w[0],
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(tags, vec![1, 2, 10, 11, 3]);
    }

    /// The merge refuses past capacity and says how many it refused.
    #[test]
    fn merge_counts_what_did_not_fit() {
        let a = [ev(0, 1), ev(1, 2), ev(2, 3)];
        let b = [ev(0, 4), ev(5, 5)];
        let mut out = CappedVec::with_capacity(3);
        assert_eq!(merge_into(&[&a, &b], &mut out), 2);
        assert_eq!(out.len(), 3);
    }

    /// A merge that must cut keeps the note-offs and cuts the others, later
    /// ones first, and keeps the merge order. Sources `a = [on@0, on@1,
    /// off@2]` and `b = [on@0, off@3]` into room for 3: both note-offs land
    /// (2), leaving one other, which is the first in merge order (`a`'s
    /// note-on at 0). The three others cut are counted: 2.
    #[test]
    fn a_merge_that_must_cut_keeps_its_note_offs() {
        let a = [ev(0, 1), ev(1, 2), off(2)];
        let b = [ev(0, 3), off(3)];
        let mut out = CappedVec::with_capacity(3);
        let dropped = merge_into(&[&a, &b], &mut out);
        assert_eq!(dropped, 2);
        assert_eq!(out.as_slice(), [ev(0, 1), off(2), off(3)]);
    }

    /// A merge that fits is the plain merge, note-offs or not.
    #[test]
    fn a_merge_that_fits_cuts_nothing() {
        let a = [ev(0, 1), off(2)];
        let b = [off(1), ev(3, 3)];
        let mut out = CappedVec::with_capacity(4);
        assert_eq!(merge_into(&[&a, &b], &mut out), 0);
        assert_eq!(out.as_slice(), [ev(0, 1), off(1), off(2), ev(3, 3)]);
    }

    /// One source holding anything merges as itself, in order: whole at exactly
    /// the room, with the empty sources around it changing nothing.
    #[test]
    fn a_lone_source_at_the_exact_room_is_copied_whole() {
        let a: Vec<Event> = (0..8).map(|i| ev(i, 100 + i)).collect();
        let mut out = CappedVec::with_capacity(8);
        assert_eq!(merge_into(&[&[], &a, &[]], &mut out), 0);
        assert_eq!(out.as_slice(), &a[..]);
    }

    /// One event past the room: the walk's rule, not a cut slice. A lone source
    /// of two note-ons and a note-off into a room of two keeps the note-off and
    /// the first note-on, in order, and counts the one it cut.
    #[test]
    fn a_lone_source_one_over_the_room_keeps_its_note_off() {
        let a = [ev(1, 1), ev(2, 2), off(5)];
        let mut out = CappedVec::with_capacity(2);
        assert_eq!(merge_into(&[&a, &[]], &mut out), 1);
        assert_eq!(out.as_slice(), &[a[0], a[2]]);
    }

    /// One source of param events keeps the first of what the room takes and
    /// counts the rest, as the walk does.
    #[test]
    fn a_lone_param_source_keeps_the_first_the_room_takes() {
        let p = |n: u32| {
            ParamEvent::segment(
                at(n),
                ParamSegment::by_id(tutti_units::ParamId::new(1), 0.0, 1.0, Samples::new(8)),
            )
        };
        let a: Vec<ParamEvent> = (0..5).map(p).collect();
        let mut out = CappedVec::with_capacity(3);
        assert_eq!(merge_params(&[&[], &a], &mut out), 2);
        assert_eq!(out.as_slice(), &a[..3]);
        let mut out = CappedVec::with_capacity(5);
        assert_eq!(merge_params(&[&a, &[]], &mut out), 0);
        assert_eq!(out.as_slice(), &a[..]);
    }
}
