//! The in-process host's pass over what a plugin wants waited on: where the
//! plugin server's main loop blocks, a host without a loop of its own looks
//! without waiting, each frame, and hands the plugin what fired
//! ([`EditorWindow::wake`](tutti_plugin_types::EditorWindow::wake)).
//!
//! The look at the descriptors is the platform's, chosen at the `mod` lines
//! below: unix polls (through the process edge's one OS layer), elsewhere no
//! plugin has a descriptor and the pass is timers alone.

use tutti_platform::Instant;

use tutti_plugin_ipc_ffi::Ready;
use tutti_plugin_types::Wakeups;

#[cfg(unix)]
#[path = "wakeups/unix.rs"]
mod sys;
#[cfg(not(unix))]
#[path = "wakeups/other.rs"]
mod sys;

thread_local! {
    /// The buffers [`service_now`] reuses, so a plugin with descriptors costs no
    /// allocation per pass. Main thread only: `service_now` takes the token.
    static SCRATCH: std::cell::Cell<Option<Box<(Wakeups, Vec<Ready>)>>> =
        const { std::cell::Cell::new(None) };
}

/// One non-blocking pass over what a plugin wants waited on: asks it
/// (`describe`, filling the [`Wakeups`] it is given), looks at its descriptors
/// and the clock without waiting, and hands it what fired (`wake`, with the
/// ready descriptors and the time).
///
/// The handle's `editor_idle` calls it each frame. Cheap when the plugin has
/// nothing registered: one empty description and no clock read.
pub fn service_now(describe: impl FnOnce(&mut Wakeups), wake: impl FnOnce(&[Ready], Instant)) {
    // Taken out for the pass, so a handler that re-enters finds it empty and
    // works on a fresh pair.
    let mut scratch = SCRATCH.take().unwrap_or_default();
    let (wakeups, ready) = &mut *scratch;
    wakeups.clear();
    describe(wakeups);
    if !wakeups.is_empty() {
        sys::poll_now(wakeups, ready);
        let now = Instant::now();
        if !ready.is_empty() || wakeups.is_due(now) {
            wake(ready, now);
        }
    }
    SCRATCH.set(Some(scratch));
}

// Descriptors are POSIX's: the tests are one `cfg` on this module.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tutti_plugin_ipc_ffi::{FdId, Interest};

    /// A plugin that asks for one descriptor and a timer, and records what it
    /// is woken with.
    struct Asks {
        fd: FdId,
        deadline: Instant,
        woken: Vec<(Vec<Ready>, Instant)>,
    }

    impl Asks {
        fn pass(&mut self) {
            let (fd, deadline) = (self.fd, self.deadline);
            let woken = &mut self.woken;
            service_now(
                |out| {
                    out.watch(fd, Interest::READ);
                    out.due_at(deadline);
                },
                |ready, now| woken.push((ready.to_vec(), now)),
            );
        }
    }

    /// **A pass wakes the plugin when a descriptor it asked for is readable
    /// or its timer is due, and only then.**
    #[test]
    fn a_pass_wakes_the_plugin_with_what_fired_and_not_otherwise() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (reader, mut writer) = std::io::pipe().unwrap();
        let mut plugin = Asks {
            fd: FdId::new(reader.as_raw_fd()).unwrap(),
            deadline: Instant::now() + Duration::from_secs(3600),
            woken: Vec::new(),
        };
        plugin.pass();
        assert!(plugin.woken.is_empty(), "nothing readable, nothing due");
        writer.write_all(b"x").unwrap();
        plugin.pass();
        let (ready, _) = &plugin.woken[0];
        assert_eq!(
            ready,
            &[Ready {
                fd: plugin.fd,
                events: Interest::READ
            }]
        );
        // Drained, and its timer due: it is woken with nothing ready.
        let mut byte = [0u8; 1];
        std::io::Read::read_exact(&mut &reader, &mut byte).unwrap();
        plugin.pass();
        assert_eq!(plugin.woken.len(), 1, "drained and not due");
        plugin.deadline = Instant::now();
        plugin.pass();
        assert_eq!(plugin.woken.len(), 2, "a due timer wakes it too");
        assert!(plugin.woken[1].0.is_empty());
    }
}
