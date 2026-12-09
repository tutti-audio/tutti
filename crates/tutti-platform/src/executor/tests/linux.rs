use tutti_fixtures::EventCount;

use super::*;
use crate::{PriorityOutcome, PriorityRequest};

/// The nice value of the calling thread, from `/proc/thread-self/stat` (field 19;
/// `comm` is parenthesised and may hold spaces).
fn nice() -> i64 {
    let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    rest.split_whitespace()
        .nth(19 - 3)
        .unwrap()
        .parse()
        .unwrap()
}

/// The request reaches the dedicated thread: granted, it is nice -10; refused, the
/// thread keeps the nice an unrequested dedicated thread has.
#[test]
#[cfg_attr(miri, ignore = "reads /proc and calls the OS scheduler")]
fn spawn_dedicated_passes_the_priority_request_to_its_thread() {
    let executor = Executor::new();
    let plain = wait(
        executor
            .spawn_dedicated("tutti-test-plain", None, async { nice() })
            .unwrap(),
    );
    let raised = wait(
        executor
            .spawn_dedicated("tutti-test-raised", Some(PriorityRequest::Raised), async {
                nice()
            })
            .unwrap(),
    );
    // What the OS grants is the host's choice (an unprivileged run is refused); the
    // thread's own outcome decides which arm holds.
    let outcome = thread::spawn(|| crate::request_priority(PriorityRequest::Raised))
        .join()
        .unwrap();
    match outcome {
        PriorityOutcome::Granted { .. } => assert_eq!(raised, -10),
        PriorityOutcome::Refused { .. } => assert_eq!(raised, plain),
    }
}

/// An OS that refuses the priority gets one warning, and the thread still runs and
/// `spawn_dedicated` still returns `Ok`; one that grants it logs nothing. An unprivileged
/// run is refused `Highest` (nice -20), so the refused arm is the usual one.
#[test]
#[cfg_attr(miri, ignore = "reads /proc and calls the OS scheduler")]
fn a_refused_dedicated_priority_warns_once_and_the_thread_runs() {
    let executor = Executor::new();
    let warns = EventCount::new().only(tracing::Level::WARN);
    let task = tracing::subscriber::with_default(warns.clone(), || {
        executor.spawn_dedicated(
            "tutti-test-refused",
            Some(PriorityRequest::Highest),
            async { 7 },
        )
    });
    assert_eq!(wait(task.expect("a refused priority is not an error")), 7);
    let outcome = thread::spawn(|| crate::request_priority(PriorityRequest::Highest))
        .join()
        .unwrap();
    let expected = usize::from(!outcome.is_granted());
    assert_eq!(warns.count(), expected);
}
