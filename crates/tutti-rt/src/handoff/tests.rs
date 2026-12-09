use super::*;

/// Counts its drops, to show a value is dropped once and only where it should be.
struct Counted(std::rc::Rc<std::cell::Cell<u32>>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

// `Counted` holds an `Rc`, which is not `Send`; these tests stay on one thread
// and reach the ends' methods, which ask nothing of `T`.
fn pair<T>() -> (Handoff<T>, Rt<T>) {
    ends()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, tutti_derive::AtomicWord)]
enum Why {
    Rate,
    Restart,
}

/// **A recall's reason is read while the audio end holds nothing, from the
/// recall until the next lend.** None before any recall; the reason of a
/// recall of a held value (once returned) and of one that withdraws an
/// unlent offer; a lend clears it; a later recall replaces it.
#[test]
fn away_reads_the_last_recalls_reason_until_the_next_lend() {
    let (mut hand, mut rt) = ends::<u32, Why>();
    assert_eq!(rt.away(), None, "no recall yet");

    hand.lend(1).unwrap();
    assert_eq!(rt.away(), None, "a lend says nothing");
    assert_eq!(hand.recall(Why::Restart), Some(1), "withdrawn unlent");
    assert_eq!(rt.away(), Some(Why::Restart), "an unlent offer's recall");

    hand.lend(2).unwrap();
    assert_eq!(rt.away(), None, "the lend cleared it");
    assert_eq!(rt.poll(|_| {}).copied(), Some(2));
    assert_eq!(hand.recall(Why::Rate), None);
    assert_eq!(rt.away(), None, "the audio end still holds the value");
    assert_eq!(rt.poll(|_| {}), None, "returned");
    assert_eq!(rt.away(), Some(Why::Rate));
    assert_eq!(hand.take(), Some(Handback::Recalled(2)));
    assert_eq!(rt.away(), Some(Why::Rate), "owed until the next lend");
    assert_eq!(hand.recall(Why::Restart), None);
    assert_eq!(rt.away(), Some(Why::Restart), "the latest recall's");
}

/// **A relabel replaces the reason of a recall while the value is away, wherever
/// the value is, and does nothing otherwise**: not before any recall, not after
/// the lend that cleared the reason; it lends and recalls nothing.
#[test]
fn a_relabel_replaces_a_reason_only_while_the_value_is_away() {
    let (mut hand, mut rt) = ends::<u32, Why>();
    hand.relabel(Why::Restart);
    assert_eq!(rt.away(), None, "no recall to relabel");

    hand.lend(1).unwrap();
    assert_eq!(rt.poll(|_| {}).copied(), Some(1));
    assert_eq!(hand.recall(Why::Restart), None, "held by the audio end");
    hand.relabel(Why::Rate);
    assert_eq!(rt.poll(|_| {}), None, "returned, still recalled");
    assert_eq!(rt.away(), Some(Why::Rate), "relabelled while in flight");
    assert_eq!(hand.take(), Some(Handback::Recalled(1)));
    hand.relabel(Why::Restart);
    assert_eq!(rt.away(), Some(Why::Restart), "relabelled while held here");

    hand.lend(2).unwrap();
    assert_eq!(rt.away(), None, "the lend cleared it");
    hand.relabel(Why::Rate);
    assert_eq!(
        rt.away(),
        None,
        "a relabel never sets the mark after a lend"
    );
    assert_eq!(
        rt.poll(|_| unreachable!()).copied(),
        Some(2),
        "still on offer"
    );
}

/// **A stale recall cleared at a poll leaves its reason owed**: the
/// recall bit goes, the away bit stays until a lend.
#[test]
fn a_stale_recall_cleared_at_a_poll_leaves_its_reason_owed() {
    let (mut hand, mut rt) = ends::<u32, Why>();
    assert_eq!(hand.recall(Why::Restart), None);
    assert_eq!(rt.poll(|_| unreachable!()), None, "the stale recall clears");
    assert_eq!(rt.away(), Some(Why::Restart));
    hand.lend(4).unwrap();
    assert_eq!(rt.away(), None);
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(4));
}

/// A lend reaches the audio end at its poll, and a recall brings it back
/// through `take` after the next poll, with `last` run on it once.
#[test]
fn a_lent_value_comes_back_after_a_recall() {
    let (mut hand, mut rt): (Handoff<u32>, Rt<u32>) = handoff();
    hand.lend(7).unwrap();
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(7), "taken");
    assert_eq!(hand.take(), None, "nothing returned yet");
    assert_eq!(hand.recall(()), None, "held by the audio end");
    let mut stops = 0;
    assert_eq!(
        rt.poll(|v| {
            stops += 1;
            *v += 1;
        }),
        None,
        "returned"
    );
    assert_eq!(stops, 1);
    assert_eq!(
        hand.take(),
        Some(Handback::Recalled(8)),
        "back, after `last`"
    );
    assert_eq!(hand.take(), None, "once");
}

/// A recall before the audio end polled withdraws the offer at once, and the
/// audio end then finds nothing.
#[test]
fn a_recall_withdraws_an_offer_not_yet_taken() {
    let (mut hand, mut rt): (Handoff<u32>, Rt<u32>) = handoff();
    hand.lend(3).unwrap();
    assert_eq!(hand.recall(()), Some(3));
    assert_eq!(rt.poll(|_| unreachable!()), None);
    assert_eq!(hand.take(), None);
}

/// A second lend while the first is still on offer is refused with its value;
/// so is one while a returned value waits to be taken.
#[test]
fn a_lend_into_a_full_slot_is_refused() {
    let (mut hand, mut rt): (Handoff<u32>, Rt<u32>) = handoff();
    hand.lend(1).unwrap();
    assert_eq!(hand.lend(2), Err(2), "an offer is waiting");
    rt.poll(|_| {});
    assert_eq!(hand.recall(()), None);
    rt.poll(|_| {});
    assert_eq!(hand.lend(3), Err(3), "a return is waiting");
    assert_eq!(hand.take(), Some(Handback::Recalled(1)));
    hand.lend(3).unwrap();
    assert_eq!(rt.poll(|_| {}).copied(), Some(3));
}

/// A lend while a recall is raised is refused: the audio end may still hold
/// the value the recall is for (Core's review of #494: lend A, the audio end
/// takes it, recall, lend B; clearing the bit there left A running with
/// nothing asking for it). That value then comes back at the next poll.
#[test]
fn a_lend_is_refused_while_a_recall_is_raised() {
    let (mut hand, mut rt): (Handoff<u32>, Rt<u32>) = handoff();
    hand.lend(1).unwrap();
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(1));
    assert_eq!(hand.recall(()), None);
    assert_eq!(hand.lend(2), Err(2), "the recall is pending");
    assert_eq!(rt.poll(|_| {}), None, "returned");
    assert_eq!(hand.take(), Some(Handback::Recalled(1)));
    hand.lend(2).unwrap();
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(2));
}

/// A recall with nothing lent is stale: the audio end clears it at its next
/// poll, and a lend after that is taken and kept, not sent straight back.
#[test]
fn the_audio_end_clears_a_stale_recall() {
    let (mut hand, mut rt): (Handoff<u32>, Rt<u32>) = handoff();
    assert_eq!(hand.recall(()), None);
    assert_eq!(hand.lend(5), Err(5), "refused until the audio end polls");
    assert_eq!(rt.poll(|_| unreachable!()), None);
    hand.lend(5).unwrap();
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(5));
    assert_eq!(rt.poll(|_| unreachable!()).copied(), Some(5), "kept");
}

/// A value left in the slot drops with the last end, once; one the audio end
/// holds outlives that end and drops with the last end too.
#[test]
fn a_value_in_the_slot_drops_with_the_last_end() {
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    let (mut hand, rt) = pair::<Counted>();
    assert!(hand.lend(Counted(drops.clone())).is_ok());
    drop(rt);
    assert_eq!(drops.get(), 0, "the hand still shares the slot");
    drop(hand);
    assert_eq!(drops.get(), 1);

    let (mut hand, mut rt) = pair::<Counted>();
    assert!(hand.lend(Counted(drops.clone())).is_ok());
    assert!(rt.poll(|_| {}).is_some());
    drop(hand);
    assert_eq!(drops.get(), 1, "the audio end holds it");
    drop(rt);
    assert_eq!(
        drops.get(),
        2,
        "returned to nobody: freed with the last end"
    );
}

/// The audio end dropped while it holds a value hands it back as it is: the
/// control end takes it, `last` not run, and nothing was destroyed.
#[test]
fn a_dropped_audio_end_returns_what_it_holds() {
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    let (mut hand, mut rt) = pair::<(Counted, bool)>();
    assert!(hand.lend((Counted(drops.clone()), false)).is_ok());
    assert!(rt.poll(|v| v.1 = true).is_some());
    assert!(!hand.borrower_gone());
    drop(rt);
    assert!(hand.borrower_gone());
    assert_eq!(drops.get(), 0, "the drop destroys nothing");
    let Some(Handback::Dropped(back)) = hand.take() else {
        panic!("the held value comes back as dropped");
    };
    assert!(!back.1, "as it was: `last` is the control end's to run");
    assert!(hand.take().is_none(), "once");
    drop(back);
    assert_eq!(drops.get(), 1);
    drop(hand);
    assert_eq!(drops.get(), 1, "taken, so the last end frees nothing more");
}

/// Once the audio end is gone a lend is refused with the value, and an offer
/// made before it went is withdrawn by a recall.
#[test]
fn a_lend_is_refused_once_the_audio_end_is_gone() {
    let (mut hand, rt) = pair::<u32>();
    assert!(hand.lend(1).is_ok());
    drop(rt);
    assert_eq!(hand.take(), None, "it held nothing");
    assert_eq!(hand.recall(()), Some(1), "the offer nobody took");
    assert_eq!(hand.lend(2), Err(2));
}

/// The holder that wants the value destroyed takes it out: it does not go back.
#[test]
fn a_value_taken_out_of_the_audio_end_does_not_go_back() {
    let drops = std::rc::Rc::new(std::cell::Cell::new(0));
    let (mut hand, mut rt) = pair::<Counted>();
    assert!(hand.lend(Counted(drops.clone())).is_ok());
    assert!(rt.poll(|_| {}).is_some());
    drop(rt.take_held());
    assert_eq!(drops.get(), 1);
    drop(rt);
    assert!(hand.take().is_none());
    drop(hand);
    assert_eq!(drops.get(), 1);
}

/// The audio end is control-side state: a debug build panics when it drops
/// inside an audio block.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "Rt<u32> dropped on the audio thread")]
fn the_audio_end_dropped_in_a_block_panics() {
    let (_hand, rt): (Handoff<u32>, Rt<u32>) = handoff();
    let _inside = crate::RtScope::enter();
    drop(rt);
}
