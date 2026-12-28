//! A session in a page that nobody has clicked on.
#![cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "cpal",
    feature = "wasm-bindgen"
))]

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_core::Stream;
use tutti_session::tutti_buffers::AudioBuf;
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_stream::MemorySource;
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::{
    ChangeResult, ClipConfig, ClipControls, Event, Key, LoadError, Patch, Session, clip,
};
use tutti_session::{ConnectionEvent, ConnectionState};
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
        Some(ConnectionState::WaitingForUser(_))
    ));
    let mut events = session.events();
    assert!(matches!(
        events.try_next(),
        Some(Event::Output(ConnectionEvent::Opened(_)))
    ));
    let next = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
    assert!(matches!(
        next,
        Some(Event::Output(ConnectionEvent::WaitingForUser(_)))
    ));

    // Nothing is heard before the click, and an app that waits for this must not wait for that. Only
    // the timer of the session finishes it.
    let applied = session.patch(Patch::new()).unwrap().applied;
    assert_eq!(applied.await.unwrap(), ChangeResult::NotHeard);

    drop(session);
    let end = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
    assert!(end.is_none());
}

/// There are no threads, so the timer of the session does it, a part at a time.
#[wasm_bindgen_test]
async fn a_page_loads_sounds() {
    let session = Session::builder().start::<u32>().unwrap();
    let load = |frames| {
        let audio = AudioBuf::from_mono(SampleRate::HZ_44100, &vec![0.0; frames]);
        session.load(MemorySource::new(audio))
    };
    let long_task = load(441_000);
    let short_task = load(1);
    assert!(!long_task.is_finished());
    let long_sound = long_task.await.unwrap();
    let rate = long_sound.sample_rate().get();
    assert_eq!(long_sound.frames(), Samples::new((10.0 * rate) as usize));
    assert!(short_task.await.is_ok());

    let late_task = load(441_000);
    drop(session);
    assert!(matches!(late_task.await, Err(LoadError::Closed)));
}

/// Nothing plays before a click, so only a failure can be seen here: it shows that the timer reads.
#[wasm_bindgen_test]
async fn a_page_reads_streamed_sounds() {
    const CLIP: Key<ClipControls> = Key::new(1);

    let session = Session::builder().start::<u32>().unwrap();
    let mut events = session.events();
    let rate = session.load(MemorySource::new(AudioBuf::from_mono(
        SampleRate::HZ_44100,
        &[0.0],
    )));
    let rate = rate.await.unwrap().sample_rate();
    let open_count = AtomicUsize::new(0);
    let open = move || {
        if open_count.fetch_add(1, Ordering::Relaxed) > 0 {
            return Err(io::Error::other("the file is gone"));
        }
        Ok(MemorySource::new(AudioBuf::from_mono(rate, &[0.0; 100])))
    };
    let sound = session.stream(open).await.unwrap();
    // The sound keeps the source it was looked at with for the first clip. One that is not heard
    // takes it, so that the next one opens the file itself.
    let (other, mut offline) = Session::builder().offline::<u32>().unwrap();
    let first = ClipConfig::new(sound.clone(), Beat::ZERO);
    other.patch(clip(CLIP, first)).unwrap();
    other.transport().play(At::NextBlock).unwrap();
    offline.render(Samples::new(64), |_| {});
    session
        .patch(clip(CLIP, ClipConfig::new(sound, Beat::ZERO)))
        .unwrap();
    loop {
        let event = poll_fn(|cx| Pin::new(&mut events).poll_next(cx)).await;
        if let Event::NodeFailed {
            id: clip, error, ..
        } = event.unwrap()
        {
            assert_eq!(clip, Some(1));
            assert_eq!(error.to_string(), "the file is gone");
            break;
        }
    }
    let fault = session.controls(CLIP).unwrap().now().fault();
    assert!(fault.is_some());
}
