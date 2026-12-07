//! The facet door over an in-process fake plugin: what a CLAP instance's host
//! built (`FakePlugin::with_transport_cells`) is what the facet takes.

use super::{ClapTransportControl, ClapTransportFacet};
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use tutti_plugin_types::fake::{FakeLoaded, FakePlugin};
use tutti_plugin_types::{AbilityId, Absent, InProcess, TransportCells, TransportRequest};
use tutti_rt::Bells;
use tutti_units::{Losses, SampleRate};

use crate::{InProcessClient, PluginHandle};

/// A handle over a fake plugin, loaded in process after `configure` set what its
/// host built; the client is kept so the plugin stays loaded.
fn loaded(configure: impl FnOnce(&FakePlugin)) -> (PluginHandle, InProcessClient<FakeLoaded, f32>) {
    let (plugin, loaded) = FakePlugin::new();
    configure(&plugin);
    let (client, handle) = crate::load_client::<FakeLoaded, f32>(
        tutti_fixtures::main_thread(),
        &tutti_fixtures::pumped_work(),
        InProcess::origin(&loaded),
        SampleRate::SR_48K,
    )
    .unwrap_or_else(|e| panic!("in-process load of the fake: {e:?}"));
    (handle, client)
}

/// Bells over an executor that lives as long as they do: the set drops first.
fn bells() -> (Bells, tutti_platform::Executor) {
    let executor = tutti_platform::Executor::new();
    (Bells::new(&executor).expect("the bells start"), executor)
}

fn take(handle: &PluginHandle, bells: &Bells) -> Result<ClapTransportFacet, Absent> {
    handle.facet::<ClapTransportControl>(&bells.handle())
}

/// A waker that says it was woken.
#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

/// **A plugin whose class is not CLAP answers `NotExpressible`, naming its
/// format.**
/// Spec: tutti.ext-clap-transport-control.model#1
#[test]
fn a_plugin_of_another_format_gives_no_facet() {
    let (handle, _client) = loaded(|_| {});
    assert_eq!(
        take(&handle, &bells().0).unwrap_err(),
        Absent::NotExpressible {
            ability: AbilityId::ClapTransportControl,
            format: "unknown"
        }
    );
    let (au, _client) = loaded(FakePlugin::with_host_gestures);
    assert_eq!(
        take(&au, &bells().0).unwrap_err(),
        Absent::NotExpressible {
            ability: AbilityId::ClapTransportControl,
            format: "au"
        }
    );
}

/// **A CLAP plugin whose hosting built no cells answers `Unbuilt`.**
#[test]
fn a_clap_plugin_with_no_cells_answers_unbuilt() {
    let (handle, _client) = loaded(FakePlugin::as_clap);
    assert_eq!(
        take(&handle, &bells().0).unwrap_err(),
        Absent::Unbuilt(AbilityId::ClapTransportControl)
    );
}

/// **One taker: a second facet while one lives is `Taken`, and after it drops
/// the facet is taken again.**
#[test]
fn a_second_facet_while_one_lives_is_taken() {
    let (handle, _client) = loaded(|plugin| {
        plugin.with_transport_cells();
    });
    let (bells, _executor) = bells();
    let first = take(&handle, &bells).expect("the first is taken");
    assert_eq!(
        take(&handle, &bells).unwrap_err(),
        Absent::Taken(AbilityId::ClapTransportControl)
    );
    drop(first);
    assert!(take(&handle, &bells).is_ok(), "given back at the drop");
}

/// **Requests come out in the order made, none merged; the 65th is refused, 64
/// are kept in order, and `overflow` counts the one.**
/// Spec: tutti.ext-clap-transport-control.model#2, tutti.ext-clap-transport-control.deliver#2, tutti.ext-clap-transport-control.counter#1
#[test]
fn requests_keep_their_order_and_the_65th_is_refused_and_counted() {
    let cells = std::cell::OnceCell::new();
    let (handle, _client) = loaded(|plugin| {
        let _ = cells.set(plugin.with_transport_cells());
    });
    let cells = cells.into_inner().expect("built");
    let mut facet = take(&handle, &bells().0).expect("taken");
    for i in 0..TransportCells::CAPACITY {
        let request = if i % 2 == 0 {
            TransportRequest::TogglePlay
        } else {
            TransportRequest::ToggleLoop
        };
        assert_eq!(cells.push(request), Ok(()));
    }
    assert!(cells.push(TransportRequest::Stop).is_err());
    let taken: Vec<_> = facet.by_ref().collect();
    assert_eq!(taken.len(), TransportCells::CAPACITY);
    assert!(
        taken
            .chunks(2)
            .all(|pair| pair == [TransportRequest::TogglePlay, TransportRequest::ToggleLoop]),
        "the order made, none merged"
    );
    assert_eq!(facet.overflow(), Losses::refused(1));
}

/// **`changed` resolves once a request waits: one queued before the facet was
/// taken resolves it at once, and one made after rings its bell.**
/// Spec: tutti.ext-clap-transport-control.deliver#3
#[test]
fn changed_resolves_for_a_request_queued_before_and_one_made_after() {
    let cells = std::cell::OnceCell::new();
    let (handle, _client) = loaded(|plugin| {
        let _ = cells.set(plugin.with_transport_cells());
    });
    let cells = cells.into_inner().expect("built");
    assert_eq!(cells.push(TransportRequest::Start), Ok(()));
    let (bells, _executor) = bells();
    let mut facet = take(&handle, &bells).expect("taken");

    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    assert_eq!(
        pin!(facet.changed()).poll(&mut cx),
        Poll::Ready(()),
        "a request queued before the take"
    );
    assert_eq!(facet.next(), Some(TransportRequest::Start));

    let mut waiting = pin!(facet.changed());
    assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(cells.push(TransportRequest::Stop), Ok(()));
    tutti_fixtures::wait_until(
        "the push to wake the waiting future",
        tutti_fixtures::HANG_GUARD,
        || woken.0.load(Ordering::Acquire),
    );
    assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Ready(()));
}
