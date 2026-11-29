//! A CoreMIDI virtual source and destination under one name, kept alive for the browser suite
//! (`tests/browser`): a message sent to the destination is published again on the source, so
//! Chrome lists the name as an output and as an input and a note sent out comes back in.
//!
//! It prints `ready` once both endpoints exist, then runs until it is killed. A client or an
//! endpoint CoreMIDI refuses ends it with a failure status and no `ready`.

/// The name the browser suite looks for (`tests/browser/main.rs`).
#[cfg(target_os = "macos")]
const NAME: &str = "tutti web test loopback";

#[cfg(target_os = "macos")]
fn run() -> Result<(), String> {
    use std::sync::Arc;
    use std::task::Poll;
    use tutti_coremidi_ffi::{StartClient, UmpDestination, UmpSource};
    use tutti_platform::Instant;
    use tutti_ump::Protocol;

    let mut start = StartClient::new("tutti-web-test", |_| {}, Instant::now(), None)
        .map_err(|e| format!("CoreMIDI client: {e}"))?;
    let client = loop {
        if let Poll::Ready(client) = start.poll(Instant::now()) {
            break client.map_err(|e| format!("CoreMIDI client: {e}"))?;
        }
        let wait = start.deadline().saturating_duration_since(Instant::now());
        std::thread::sleep(wait);
    };
    let source = Arc::new(
        UmpSource::new(client, NAME, Protocol::Midi1).map_err(|e| format!("source: {e}"))?,
    );
    let echo = Arc::clone(&source);
    let _destination = UmpDestination::new(client, NAME, Protocol::Midi1, move |_, ump| {
        // A refused send drops the message; the suite's assertion on the echo reports it.
        let _ = echo.send(&ump);
    })
    .map_err(|e| format!("destination: {e}"))?;
    println!("ready");
    loop {
        std::thread::park();
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    if let Err(message) = run() {
        eprintln!("virtual_loopback: {message}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("virtual_loopback: CoreMIDI exists on macOS only");
        std::process::exit(1);
    }
}
