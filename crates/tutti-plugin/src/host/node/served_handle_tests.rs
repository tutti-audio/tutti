//! The plugin handle over a served plugin, against a hand-written mock
//! `plugin-server` on the wire: what the handle's round-trips carry and how it
//! answers a server that is silent, late or unsolicited. They live here because
//! the handle is `tutti-plugin-host`'s and the wire `tutti-plugin-ipc`'s, and
//! this crate holds both.

#[path = "../../../tests/support/param_reads.rs"]
mod param_reads;
use param_reads::ParamReads as _;
#[path = "../../../tests/support/param_list.rs"]
mod param_list;
use crate::testing::{
    PARAMS, Say, editor_wiring, flushed_writes, flushes, handle_with_scripted_server, rig, served,
    served_handle,
};
use param_list::ParamList as _;
use std::sync::Arc;
use tutti_fixtures::main_thread;
use tutti_plugin_host::PluginHandle;
use tutti_plugin_ipc::{ControlReply, ControlRequest, IpcEvent, IpcThread, News};
use tutti_plugin_types::{ParameterInfo, PluginTail, PluginWiring, Samples};
use tutti_rt::Mutex;
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::SampleRate;

/// Create a `PluginHandle` backed by a responsive mock server. The
/// `respond` callback is invoked for each inbound `ControlRequest`; returning
/// `Some(..)` sends that answer back, `None` silently drops.
fn handle_with_mock_server(
    respond: impl Fn(ControlRequest) -> Option<ControlReply> + Send + 'static,
) -> (PluginHandle, IpcThread, std::thread::JoinHandle<()>) {
    handle_with_mock_server_over(editor_wiring(), respond)
}

/// [`handle_with_mock_server`] for a plugin loaded as `loaded`.
fn handle_with_mock_server_over(
    loaded: PluginWiring,
    respond: impl Fn(ControlRequest) -> Option<ControlReply> + Send + 'static,
) -> (PluginHandle, IpcThread, std::thread::JoinHandle<()>) {
    let (handle, _bridge, bridge_thread, server_thread) =
        handle_with_scripted_server(loaded, move |request| {
            respond(request).map(Say::from).into_iter().collect()
        });
    (handle, bridge_thread, server_thread)
}

#[test]
fn trailing_unsolicited_events_dont_poison_next_reply() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Server scripts `ParameterList` reply *followed by* two unsolicited
    // events (`LatencyChanged`, `ParameterChanged`). Without the dispatch
    // helper, those trailing events would mis-route as the reply to the
    // next `GetParameter` request.
    let event_count = Arc::new(AtomicUsize::new(0));
    let events_for_server = Arc::clone(&event_count);

    let (handle, bridge, _bridge_thread, _server_thread) =
        handle_with_scripted_server(editor_wiring(), move |msg| match msg {
            ControlRequest::GetParameterList => vec![
                Say::from(ControlReply::ParameterList {
                    parameters: vec![ParameterInfo::new(ParamId::new(0), "Vol".to_string())],
                }),
                Say::from(News::LatencyChanged {
                    samples: Samples::new(256),
                }),
                Say::from(News::ParameterChanged {
                    edit: tutti_plugin_types::ParamEdit::change(
                        ParamId::new(7),
                        Normalized::of(0.42),
                    ),
                }),
            ],
            ControlRequest::GetParameter { param_id } if param_id == ParamId::new(0) => {
                vec![Say::from(ControlReply::ParameterValue {
                    value: Some(Normalized::of(0.5)),
                })]
            }
            ControlRequest::GetParameter { .. } => {
                vec![Say::from(ControlReply::ParameterValue { value: None })]
            }
            _ => {
                // Count any other request as a test failure signal.
                events_for_server.fetch_add(1, Ordering::Relaxed);
                vec![]
            }
        });

    let latency_seen = Arc::new(AtomicUsize::new(0));
    let param_seen = Arc::new(Mutex::new(None::<(u32, Normalized)>));

    {
        let latency_seen = Arc::clone(&latency_seen);
        let param_seen = Arc::clone(&param_seen);
        bridge
            .audio()
            .set_listener(Some(Arc::new(move |ev| match ev {
                IpcEvent::LatencyChanged { samples } => {
                    latency_seen.store(samples.get(), Ordering::Release);
                }
                IpcEvent::ParameterChanged { edit } => {
                    *param_seen.lock() = edit.value().map(|v| (edit.id().get(), v));
                }
                IpcEvent::TailChanged { .. }
                | IpcEvent::Resync(_)
                | IpcEvent::StateNotRestored { .. }
                | IpcEvent::WouldNotStop { .. }
                | IpcEvent::ServerLosses(_)
                | IpcEvent::IoLayout(_)
                | IpcEvent::Told(_)
                | IpcEvent::ProcessRequested
                | IpcEvent::TransportQueued
                | IpcEvent::MidiMapChanged { .. }
                | IpcEvent::Crashed { .. } => {}
            })));
    }

    // First request: receives `ParameterList`; the events that follow it are
    // read as they arrive.
    let params = handle.parameter_descriptors().unwrap();
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].name(), "Vol");

    // Second request: the helper must peel the two trailing events off
    // before returning the real `ParameterValue` reply.
    assert_eq!(
        handle.parameter_value(ParamId::new(0)),
        Some(Normalized::of(0.5))
    );

    // The bridge thread fires the listener after the dispatch that drained the
    // unsolicited queue: wait for both events.
    tutti_fixtures::wait_until(
        "the listener saw both events",
        tutti_fixtures::HANG_GUARD,
        || latency_seen.load(Ordering::Acquire) == 256 && param_seen.lock().is_some(),
    );
    assert_eq!(latency_seen.load(Ordering::Acquire), 256);
    assert_eq!(*param_seen.lock(), Some((7, Normalized::of(0.42))));
}

/// A `TailChanged` message arriving on the control stream must reach a
/// listener as a `IpcEvent::TailChanged` carrying the same arm.
///
/// This is the client half of the runtime-tail path. The server half
/// (`a_clap_tail_change_reaches_the_event_list`, in `tutti-plugin-server`)
/// proves the notification becomes a message; this proves the message becomes
/// an event. `PluginClient` itself needs a live subprocess to build, so the
/// final hop — the listener storing into the cell the node's `Shape` tail reads
/// — is exercised by the plugin-server integration suite rather than here.
///
/// `Unbounded` is the arm under test deliberately: it is the one a count
/// cannot carry, so a regression that flattened the enum to a number on the
/// wire would still pass with `Finite`.
#[test]
fn a_tail_change_reaches_the_listener() {
    let (handle, bridge, _bridge_thread, _server_thread) =
        handle_with_scripted_server(editor_wiring(), move |msg| match msg {
            ControlRequest::GetParameterList => vec![
                Say::from(ControlReply::ParameterList {
                    parameters: vec![ParameterInfo::new(ParamId::new(0), "Vol".to_string())],
                }),
                Say::from(News::TailChanged {
                    tail: PluginTail::Unbounded,
                }),
            ],
            ControlRequest::GetParameter { .. } => {
                vec![Say::from(ControlReply::ParameterValue {
                    value: Some(Normalized::of(0.5)),
                })]
            }
            _ => vec![],
        });

    let tail_seen = Arc::new(Mutex::new(None::<PluginTail>));
    {
        let tail_seen = Arc::clone(&tail_seen);
        bridge.audio().set_listener(Some(Arc::new(move |ev| {
            if let IpcEvent::TailChanged { tail } = ev {
                *tail_seen.lock() = Some(tail);
            }
        })));
    }

    // First request takes the reply; the trailing event waits in the socket
    // buffer until the next `recv_reply` drains it.
    assert_eq!(handle.parameter_descriptors().unwrap().len(), 1);
    assert_eq!(
        handle.parameter_value(ParamId::new(0)),
        Some(Normalized::of(0.5))
    );

    tutti_fixtures::wait_until(
        "the listener saw the tail change",
        tutti_fixtures::HANG_GUARD,
        || tail_seen.lock().is_some(),
    );
    assert_eq!(
        *tail_seen.lock(),
        Some(PluginTail::Unbounded),
        "the tail change did not reach the listener as an unbounded tail"
    );
}

#[test]
fn handle_save_state_roundtrip() {
    let (handle, _bridge, _bridge_handle, _server_thread) =
        handle_with_scripted_server(editor_wiring(), |msg| match msg {
            ControlRequest::SaveState { .. } => vec![Say::State(vec![0xDE, 0xAD, 0xBE, 0xEF])],
            _ => Vec::new(),
        });

    let state =
        futures_lite::future::block_on(handle.save_state(tutti_plugin_types::StateUse::Project))
            .expect("the mock answered");
    assert_eq!(
        state.expect("mock answered").bytes,
        vec![0xDE, 0xAD, 0xBE, 0xEF]
    );
}

#[test]
fn handle_get_parameter_list() {
    let (handle, _bridge_handle, _server_thread) = handle_with_mock_server(|msg| match msg {
        ControlRequest::GetParameterList => Some(ControlReply::ParameterList {
            parameters: vec![
                ParameterInfo::new(ParamId::new(0), "Volume".to_string()),
                ParameterInfo::new(ParamId::new(1), "Pan".to_string()),
                ParameterInfo::new(ParamId::new(2), "Cutoff".to_string()),
            ],
        }),
        _ => None,
    });

    let params = handle.parameter_descriptors().unwrap();
    assert_eq!(params.len(), 3);
    assert_eq!(params[0].name(), "Volume");
    assert_eq!(params[1].name(), "Pan");
    assert_eq!(params[2].name(), "Cutoff");
}

#[test]
fn handle_get_parameter_value() {
    let (handle, _bridge_handle, _server_thread) = handle_with_mock_server(|msg| match msg {
        // The mirror's read lists the parameters, then asks for each value.
        ControlRequest::GetParameterList => Some(ControlReply::ParameterList {
            parameters: vec![ParameterInfo::new(ParamId::new(42), "Gain".to_string())],
        }),
        ControlRequest::GetParameter { param_id } if param_id == ParamId::new(42) => {
            Some(ControlReply::ParameterValue {
                value: Some(Normalized::of(0.75)),
            })
        }
        ControlRequest::GetParameter { .. } => Some(ControlReply::ParameterValue { value: None }),
        _ => None,
    });

    assert_eq!(
        handle.parameter_value(ParamId::new(42)),
        Some(Normalized::of(0.75))
    );
}

/// **A served plugin's read is filled by the control lane's replies.** The mirror's
/// read lists the parameters and asks each value; the one the server does not answer
/// (`None`) reads as its declared default, and the answered one as the server's value.
#[test]
fn a_served_read_resolves_through_the_control_lane_and_defaults_an_unanswered_value() {
    let (handle, _bridge_handle, _server_thread) = handle_with_mock_server(|msg| match msg {
        ControlRequest::GetParameterList => Some(ControlReply::ParameterList {
            parameters: vec![
                ParameterInfo::new(ParamId::new(1), "Answered".to_string()),
                ParameterInfo::new(ParamId::new(2), "Silent".to_string())
                    .with_normalized_default(0.25),
            ],
        }),
        ControlRequest::GetParameter { param_id } if param_id == ParamId::new(1) => {
            Some(ControlReply::ParameterValue {
                value: Some(Normalized::of(0.75)),
            })
        }
        ControlRequest::GetParameter { .. } => Some(ControlReply::ParameterValue { value: None }),
        _ => None,
    });

    let (mut mirror, read) = tutti_plugin_host::PluginParamValues::start(&handle);
    let snapshot = futures_lite::future::block_on(std::future::IntoFuture::into_future(read))
        .expect("the server lists its parameters");
    mirror.land(snapshot);
    assert_eq!(
        mirror.get(ParamId::new(1)),
        Some(Some(Normalized::of(0.75)))
    );
    assert_eq!(
        mirror.get(ParamId::new(2)),
        Some(Some(Normalized::of(0.25))),
        "an unanswered value reads as the declared default (0.25), not 0"
    );
}

/// **A served plugin's question is answered with the server's figure, with
/// `Unsupported` when the server has none, and with `Lost` when its reply is not
/// the question's kind**: the text, the plain value and the parse, each over the
/// control lane, none waiting on the caller's thread.
#[test]
fn a_served_question_answers_the_servers_figure_or_why_there_is_none() {
    use tutti_plugin_types::ParamAskError;
    let gain = ParamId::new(42);
    let (handle, _bridge_handle, _server_thread) = handle_with_mock_server(move |msg| match msg {
        ControlRequest::GetParameterText { param_id, .. } if param_id == gain => {
            Some(ControlReply::ParameterText {
                text: Some("-6 dB".to_owned()),
            })
        }
        ControlRequest::GetParameterText { .. } => Some(ControlReply::ParameterText { text: None }),
        ControlRequest::GetParameterPlain { param_id, value } if param_id == gain => {
            Some(ControlReply::ParameterPlain {
                plain: Some(-60.0 + 72.0 * value.get()),
            })
        }
        // A reply of another kind than the question's.
        ControlRequest::GetParameterPlain { .. } => {
            Some(ControlReply::ParameterValue { value: None })
        }
        ControlRequest::GetParameterValueFromText { .. } => {
            Some(ControlReply::ParameterValueFromText { value: None })
        }
        _ => None,
    });
    let half = Normalized::of(0.5);
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_text(gain, half)),
        Some(Ok("-6 dB".to_owned()))
    );
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_text(ParamId::new(7), half)),
        Some(Err(ParamAskError::Unsupported))
    );
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_plain(gain, half)),
        Some(Ok(-24.0))
    );
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_plain(ParamId::new(7), half)),
        Some(Err(ParamAskError::Lost)),
        "a reply that is not a plain value is a server at fault"
    );
    assert_eq!(
        futures_lite::future::block_on(handle.parameter_value_from_text(gain, "?")),
        Some(Err(ParamAskError::Unsupported))
    );
}

#[test]
fn handle_open_editor_errors_for_missing_plugin() {
    // open_editor loads the plugin GUI in-process (not via IPC), so with
    // no editor to load it must surface a structured error rather than panic.
    let (handle, _bridge_handle, _server_thread) = handle_with_mock_server(|_| None);
    assert!(
        handle
            .open_editor(
                main_thread(),
                tutti_fixtures::StandInWindow.handle(),
                tutti_plugin_types::ContentScale::IDENTITY
            )
            .is_err()
    );
}

/// **A served plugin claims no property bypass: that write is lost and the read
/// is `None`.** A bypass that is a parameter is the parameter write, which a
/// plugin that listed no such parameter refuses.
#[test]
fn an_out_of_process_bypass_is_the_parameter_write_and_never_a_property() {
    use tutti_plugin_types::{BypassWrite, OwnBypass};
    for (site, written) in [
        (OwnBypass::Parameter(ParamId::new(9)), BypassWrite::Refused),
        (OwnBypass::Property, BypassWrite::Lost),
    ] {
        let loaded = PluginWiring {
            own_bypass: Some(site),
            ..editor_wiring()
        };
        let (handle, _bridge_handle, _server_thread) =
            handle_with_mock_server_over(loaded, |_| None);
        assert_eq!(handle.set_bypassed(true), written, "{site:?}");
        assert_eq!(handle.bypassed(), None, "{site:?}");
    }
}

/// **A served plugin's parameter bypass is the parameter write: the handle sends
/// the bypass parameter's value, 1.0 on and 0.0 off, which the plugin is sent
/// at the next flush.**
#[test]
fn an_out_of_process_parameter_bypass_sends_the_write_to_the_plugin() {
    use tutti_plugin_types::{BypassWrite, EditPasses as _, OwnBypass};
    let bypass = ParamId::new(PARAMS[1]);
    let mut rig = rig();
    rig.loaded.own_bypass = Some(OwnBypass::Parameter(bypass));
    let record = Arc::clone(&rig.seen);
    let (ipc, _record, _threads) = served(rig);
    let mut controller = ipc.controller();
    let handle = served_handle(&ipc);
    // The activated lane is what sends a flush.
    let prepare = tutti_plugin_types::Prepare::new(
        SampleRate::SR_48K,
        tutti_plugin_types::MaxBlock::of(Samples::new(ipc.ceiling())),
    );
    let _activation = ipc
        .activate_anywhere(prepare)
        .unwrap_or_else(|_| panic!("the mock activates"));
    for (bypassed, value, flush) in [(true, 1.0, 1), (false, 0.0, 2)] {
        assert_eq!(handle.set_bypassed(bypassed), BypassWrite::Sent);
        controller.flush_edits(main_thread());
        tutti_fixtures::wait_until(
            "the server to be sent the bypass write",
            std::time::Duration::from_secs(60),
            || flushes(&record) >= flush,
        );
        assert_eq!(flushed_writes(&record), [(bypass, value)]);
    }
}

/// **A served plugin's transport requests reach the facet in the order the
/// server told them, and its `overflow` is the client's refusals plus the
/// server's told `transport_refused`.** The server tells 65 requests: the facet
/// holds 64 in order and has refused 1. The server then tells it refused 3 more
/// at its own queue, and `overflow` reads 4. (The rig forwards the server's told
/// losses to the counters as the node's event route does.)
/// Spec: tutti.ext-clap-transport-control.deliver#2, tutti.ext-clap-transport-control.deliver#3, tutti.ext-clap-transport-control.hosting#1, tutti.ext-clap-transport-control.counter#1
#[test]
fn a_served_plugins_transport_requests_reach_the_facet_in_order_and_are_counted() {
    use tutti_plugin_host::ClapTransportControl;
    use tutti_plugin_types::{TransportCells, TransportRequest};
    use tutti_units::Losses;

    let server_refused = 3;
    let rows = TransportCells::CAPACITY + 1;
    let request = |i: usize| TransportRequest::Jump(tutti_units::Beat::new(i as f64));
    let (handle, _bridge, _bridge_thread, _server_thread) =
        handle_with_scripted_server(editor_wiring(), move |msg| match msg {
            ControlRequest::GetParameterList => (0..rows)
                .map(|i| {
                    Say::from(News::TransportRequested {
                        request: request(i),
                    })
                })
                .chain([Say::from(News::ServerLosses {
                    commands_refused: 0,
                    edits_refused: 0,
                    off_context_calls: tutti_units::Calls::new(0),
                    detached_tasks: 0,
                    lanes_lost: 0,
                    nonfinite_blocks: tutti_units::Blocks::new(0),
                    flushes_failed: tutti_units::Calls::new(0),
                    panicked_callbacks: tutti_units::Calls::new(0),
                    log_lines_lost: 0,
                    transport_refused: server_refused,
                })])
                .chain([Say::from(ControlReply::ParameterList {
                    parameters: Vec::new(),
                })])
                .collect(),
            _ => Vec::new(),
        });
    let executor = tutti_platform::Executor::new();
    let bells = tutti_rt::Bells::new(&executor).expect("the bells start");
    let mut facet = handle
        .facet::<ClapTransportControl>(&bells.handle())
        .expect("a CLAP handle gives its facet");

    assert!(handle.parameter_descriptors().is_some());
    futures_lite::future::block_on(facet.changed());
    tutti_fixtures::wait_until(
        "the 65th request to be refused",
        tutti_fixtures::HANG_GUARD,
        || facet.overflow() == Losses::refused(1 + server_refused),
    );
    let taken: Vec<_> = facet.by_ref().collect();
    assert_eq!(
        taken,
        (0..TransportCells::CAPACITY)
            .map(request)
            .collect::<Vec<_>>()
    );
}

/// **A served plugin's facet holds no link to the plugin's server: dropping the
/// handle releases the bridge and the process guard behind it, as an in-process
/// facet holds no plugin, and `overflow` still reads.** The rig's returned bridge
/// is held by the handle's link alone beside the test.
/// Spec: tutti.ext-clap-transport-control.hosting#1
#[test]
fn a_served_plugins_facet_does_not_keep_its_link_alive() {
    use tutti_plugin_host::ClapTransportControl;
    use tutti_units::Losses;

    let (handle, bridge, _bridge_thread, _server_thread) =
        handle_with_scripted_server(editor_wiring(), |_| Vec::new());
    let executor = tutti_platform::Executor::new();
    let bells = tutti_rt::Bells::new(&executor).expect("the bells start");
    let facet = handle
        .facet::<ClapTransportControl>(&bells.handle())
        .expect("a CLAP handle gives its facet");
    assert!(
        Arc::strong_count(&bridge) > 1,
        "the handle's link holds the bridge"
    );
    drop(handle);
    assert_eq!(
        Arc::strong_count(&bridge),
        1,
        "the facet holds nothing of the link"
    );
    assert_eq!(facet.overflow(), Losses::NONE);
}

/// **`changed` of a served plugin's facet wakes when the server tells a
/// request after it was polled and found nothing.**
/// Spec: tutti.ext-clap-transport-control.deliver#3
#[test]
fn a_served_plugins_changed_wakes_for_a_request_told_after_it_waited() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use tutti_plugin_host::ClapTransportControl;
    use tutti_plugin_types::TransportRequest;

    #[derive(Default)]
    struct Woken(AtomicBool);
    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (handle, _bridge, _bridge_thread, _server_thread) =
        handle_with_scripted_server(editor_wiring(), |msg| match msg {
            ControlRequest::GetParameterList => vec![
                Say::from(News::TransportRequested {
                    request: TransportRequest::Start,
                }),
                Say::from(ControlReply::ParameterList {
                    parameters: Vec::new(),
                }),
            ],
            _ => Vec::new(),
        });
    let executor = tutti_platform::Executor::new();
    let bells = tutti_rt::Bells::new(&executor).expect("the bells start");
    let mut facet = handle
        .facet::<ClapTransportControl>(&bells.handle())
        .expect("a CLAP handle gives its facet");

    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    let mut waiting = std::pin::pin!(facet.changed());
    assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Pending);
    assert!(handle.parameter_descriptors().is_some());
    tutti_fixtures::wait_until(
        "the bridge's ring to wake the waiting future",
        tutti_fixtures::HANG_GUARD,
        || woken.0.load(Ordering::Acquire),
    );
    assert_eq!(waiting.as_mut().poll(&mut cx), Poll::Ready(()));
}
