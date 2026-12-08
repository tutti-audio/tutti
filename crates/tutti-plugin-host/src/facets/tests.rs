//! The facet door over an in-process fake plugin: what a CLAP instance's host
//! built (`FakePlugin::with_transport_cells`) is what the facet takes.

use super::{ClapTransportControl, Facet};
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use tutti_plugin_types::fake::FakePlugin;
use tutti_plugin_types::{AbilityId, Absent, PluginFormat, TransportCells, TransportRequest};
use tutti_rt::Bells;
use tutti_units::{Beat, Losses};

use crate::PluginHandle;
use crate::test_fake::load_fake;

/// Bells over an executor that lives as long as they do: the set drops first.
fn bells() -> (Bells, tutti_platform::Executor) {
    let executor = tutti_platform::Executor::new();
    (Bells::new(&executor).expect("the bells start"), executor)
}

fn take(handle: &PluginHandle, bells: &Bells) -> Result<Facet<ClapTransportControl>, Absent> {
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
/// format, and one with no class answers `Unclassified`.**
/// Spec: tutti.ext-clap-transport-control.model#1
#[test]
fn a_plugin_of_another_format_gives_no_facet() {
    let (handle, _plugin, _client) = load_fake(|_| {});
    assert_eq!(
        take(&handle, &bells().0).unwrap_err(),
        Absent::Unclassified(AbilityId::ClapTransportControl)
    );
    let (au, _plugin, _client) = load_fake(FakePlugin::with_host_gestures);
    assert_eq!(
        take(&au, &bells().0).unwrap_err(),
        Absent::NotExpressible {
            ability: AbilityId::ClapTransportControl,
            format: PluginFormat::AudioUnit,
        }
    );
}

/// **A CLAP plugin whose hosting built no cells answers `Unbuilt`.**
#[test]
fn a_clap_plugin_with_no_cells_answers_unbuilt() {
    let (handle, _plugin, _client) = load_fake(FakePlugin::as_clap);
    assert_eq!(
        take(&handle, &bells().0).unwrap_err(),
        Absent::Unbuilt(AbilityId::ClapTransportControl)
    );
}

/// **One taker: a second facet while one lives is `Taken`, and after it drops
/// the facet is taken again.**
#[test]
fn a_second_facet_while_one_lives_is_taken() {
    let (handle, _plugin, _client) = load_fake(|plugin| {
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

/// A handle over a CLAP fake whose host built transport cells, with the cells.
fn clap_with_cells() -> (
    PluginHandle,
    TransportCells,
    crate::InProcessClient<tutti_plugin_types::fake::FakeLoaded, f32>,
) {
    let cells = std::cell::OnceCell::new();
    let (handle, _plugin, client) = load_fake(|plugin| {
        let _ = cells.set(plugin.with_transport_cells());
    });
    (handle, cells.into_inner().expect("built"), client)
}

/// **Requests come out in the order made, none merged; the 65th is refused, 64
/// are kept in order, and `overflow` counts the one.**
/// Spec: tutti.ext-clap-transport-control.model#2, tutti.ext-clap-transport-control.deliver#2, tutti.ext-clap-transport-control.counter#1
#[test]
fn requests_keep_their_order_and_the_65th_is_refused_and_counted() {
    let (handle, cells, _client) = clap_with_cells();
    let mut facet = take(&handle, &bells().0).expect("taken");
    let made = |i: usize| TransportRequest::Jump(Beat::new(i as f64));
    for i in 0..TransportCells::CAPACITY {
        assert_eq!(cells.push(made(i)), Ok(()));
    }
    assert!(cells.push(TransportRequest::Stop).is_err());
    let taken: Vec<_> = facet.by_ref().collect();
    assert_eq!(
        taken,
        (0..TransportCells::CAPACITY).map(made).collect::<Vec<_>>()
    );
    assert_eq!(facet.overflow(), Losses::refused(1));
}

/// **`changed` resolves once a request waits: one queued before the facet was
/// taken resolves it at once, and one a pump finds after rings its bell.**
/// Spec: tutti.ext-clap-transport-control.deliver#3
#[test]
fn changed_resolves_for_a_request_queued_before_and_one_made_after() {
    let (handle, cells, _client) = clap_with_cells();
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
    // The push alone rings nothing: the pump of the handle's tick finds it.
    handle.editor_idle(tutti_fixtures::main_thread());
    tutti_fixtures::wait_until(
        "the pump to wake the waiting future",
        tutti_fixtures::HANG_GUARD,
        || woken.0.load(Ordering::Acquire),
    );
    assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Ready(()));
}
