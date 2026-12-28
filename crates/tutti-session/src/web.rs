//! Keeps a session running in a web page, which has no threads.

use std::time::Duration;

use js_sys::{Function, Promise, Reflect};
use tutti_audio_device::web_time::Instant;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::driver::Driver;
use crate::key::NodeId;

/// Runs `driver` on the timers of the page until it is over.
pub(crate) fn run_in_page<Id: NodeId, F: crate::sample::SessionSample>(mut driver: Driver<Id, F>) {
    // Now and not in the future, which begins later: some browsers let a page play only while they
    // handle a click. The first poll opens the device and the second starts it.
    driver.poll(Instant::now());
    driver.poll(Instant::now());
    spawn_local(async move {
        while let Some(next_poll) = driver.poll(Instant::now()) {
            sleep(next_poll.saturating_duration_since(Instant::now())).await;
        }
    });
}

/// Calls `job` between the other work of the page until it breaks.
#[cfg(feature = "export")]
pub(crate) fn run_job_in_page(mut job: crate::worker::Job) {
    spawn_local(async move {
        while job().is_continue() {
            sleep(Duration::ZERO).await;
        }
    });
}

async fn sleep(time: Duration) {
    // A timer cuts off what is less than a millisecond, and would be early.
    let milliseconds = time.as_secs_f64() * 1000.0;
    let promise = Promise::new(&mut |resolve, _| {
        // Every page has it, and workers do too.
        let global = js_sys::global();
        let set_timeout = Reflect::get(&global, &"setTimeout".into());
        if let Ok(set_timeout) = set_timeout.map(Function::from) {
            let _ = set_timeout.call2(&global, &resolve, &milliseconds.ceil().into());
        }
    });
    let _ = JsFuture::from(promise).await;
}
