use super::*;

/// Nothing published reads as unwritten, a begun write as busy, and a publish
/// names its sequence.
#[test]
fn state_follows_begin_and_publish() {
    let seq = BlockSeq::new();
    assert_eq!(seq.state(), SeqState::Unwritten);
    seq.begin();
    assert_eq!(seq.state(), SeqState::Busy);
    seq.publish(1);
    assert_eq!(seq.state(), SeqState::Published(1));
    seq.begin();
    assert_eq!(seq.state(), SeqState::Busy, "a rewrite is busy again");
    seq.publish(2);
    assert_eq!(seq.state(), SeqState::Published(2));
}

/// A busy block names no sequence: `sequence` reads 0 for it, so a peer asking
/// for `u64::MAX` never matches mid-write, and `publish` after it names its block.
#[test]
fn a_busy_slot_names_no_block() {
    let seq = BlockSeq::new();
    assert_eq!(seq.sequence(), 0, "unwritten");
    seq.begin();
    assert_eq!(seq.sequence(), 0, "busy reads as 0, not u64::MAX");
    seq.publish(7);
    assert_eq!(seq.sequence(), 7);
}

/// `recheck` holds for the sequence the word holds and for no other.
#[test]
fn recheck_holds_for_the_published_sequence_only() {
    let seq = BlockSeq::new();
    seq.begin();
    seq.publish(3);
    assert!(seq.recheck(3));
    assert!(!seq.recheck(2));
    seq.begin();
    assert!(!seq.recheck(3), "a rewrite in flight");
}

/// The unwritten and busy words are never a sequence: `publish` refuses them and
/// `recheck` never accepts them, in any state of the word.
#[test]
fn zero_and_the_busy_mark_are_never_a_sequence() {
    let seq = BlockSeq::new();
    assert!(!seq.recheck(0), "unwritten is no published block");
    seq.begin();
    assert!(!seq.recheck(u64::MAX), "busy is no published block");
    for bad in [0, u64::MAX] {
        let refused = std::panic::catch_unwind(|| BlockSeq::new().publish(bad));
        assert!(refused.is_err(), "publish({bad}) was accepted");
    }
}
