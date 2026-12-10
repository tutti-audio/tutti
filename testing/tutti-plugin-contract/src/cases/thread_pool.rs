//! The case the host's thread pool refuses a request by, and its oracle: the
//! figures of [`spec`] against what the plugin recorded of the host's answer.

use super::active_in;
use crate::spec::{self, Mode};
use crate::{Format, Hosting, PoolSeen, select_pool_on_load, transcript};

/// A plugin that asks the host's thread pool for its tasks outside the
/// instance's `process` call (here from a state load, on the thread that loads)
/// is answered false, with no `exec` run for it, and runs its tasks itself.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.thread_pool.host.request_exec, tutti.services.pool#2, tutti.ext-clap-thread-pool.header#4, tutti.ext-clap-thread-pool.header#5, tutti.ext-clap-thread-pool.model#4
pub fn a_thread_pool_request_outside_process_is_refused_and_the_plugin_runs_its_tasks<
    F: Format,
    H: Hosting<F>,
>() {
    let mut a = active_in::<F, H>(Mode::Tag);
    select_pool_on_load::<F, _>(&mut H::shell(a.controller_mut()));
    let t = transcript::<F, _>(&mut H::shell(a.controller_mut()));
    assert_eq!(
        t.calls, 0,
        "no block ran: the request came from outside one"
    );
    assert_eq!(
        t.pool(),
        PoolSeen {
            refused: 1,
            accepted: 0,
            exec_calls: 0,
            ran_itself: spec::POOL_TASKS,
        },
        "one request, refused, none run by the host, every task run by the plugin"
    );
}
