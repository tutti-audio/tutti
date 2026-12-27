//! A session in a page that nobody has clicked on.
#![cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "cpal",
    feature = "wasm-bindgen"
))]

use std::future::poll_fn;
use std::pin::Pin;

use futures_core::Stream;
use tutti_session::{ChangeResult, Event, OutputState, Patch, Session};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

/// Nothing polls the driver, so that nothing of the session runs on after the panic.
#[wasm_bindgen_test]
#[should_panic(expected = "a web page cannot wait: use the future or the stream instead")]
fn waiting_for_a_patch_panics() {
    let (session, _driver) = Session::builder().build::<u32>().unwrap();
    let applied = session.patch(Patch::new()).unwrap().applied;
    let _ = applied.wait();
}

#[wasm_bindgen_test]
#[should_panic(expected = "a web page cannot wait: start the session")]
fn running_the_driver_panics() {
    let (_session, driver) = Session::builder().build::<u32>().unwrap();
    driver.run();
}

#[wasm_bindgen_test]
async fn a_started_session_runs_by_itself_and_waits_for_a_click() {
    let session = Session::builder().start::<u32>().unwrap();
    // It is open when `start` returns, so that a click lets it play.
    assert!(matches!(
        session.output_state(),
        OutputState::WaitingForUser { .. }
    ));
    let mut events = session.events();
    assert!(matches!(
        events.try_next(),
        Some(Event::OutputWaitingForUser { .. })
    ));

    // Nothing is heard before the click, and an app that waits for this must not wait for that. Only
    // the timer of the session finishes it.
    let applied = session.patch(Patch::new()).unwrap().applied;
    assert_eq!(applied.await.unwrap(), ChangeResult::NotHeard);

    drop(session);
    let end = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
    assert_eq!(end, None);
}
