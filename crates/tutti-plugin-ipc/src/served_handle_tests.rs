//! The plugin handle over a served plugin, against a hand-written mock
//! `plugin-server` on the wire: what the handle's round-trips carry and how it
//! answers a server that is silent, late or unsolicited. They live here because
//! the wire is this crate's, and `tutti-plugin-host`, which holds the handle,
//! names no hosting.

#[path = "../../tutti-plugin-host/tests/support/param_reads.rs"]
mod param_reads;
use param_reads::ParamReads as _;
#[path = "../../tutti-plugin-host/tests/support/param_list.rs"]
mod param_list;
use crate::AudioSlab;
use crate::PluginBridge;
use crate::SlabLayout;
use crate::transport::broker_pair;
use crate::{AudioRequest, ControlFrame, ControlReply, ControlRequest, Framed, News, Request};
use crate::{IpcEvent, IpcThread};
use param_list::ParamList as _;
use std::sync::Arc;
use tutti_buffers::FloatWidth;
use tutti_fixtures::main_thread;
use tutti_plugin_host::PluginHandle;
use tutti_plugin_types::{
    ChannelLayout, Features, ParameterInfo, PluginBus, PluginDescriptor, PluginTail, PluginWiring,
    Samples,
};
use tutti_plugin_types::{EditorPresence, PluginClass};
use tutti_rt::Mutex;
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::SampleRate;

/// The editor loader of a plugin that has none to load: every load fails by name.
fn no_editor(
    _: tutti_plugin_types::MainThreadMarker,
    _: &tutti_plugin_types::MainWorkHandle,
    plugin: &tutti_plugin_types::PluginRef,
    _: tutti_plugin_types::PluginFormat,
) -> tutti_plugin_types::IpcResult<Box<dyn tutti_plugin_types::Editor>> {
    Err(tutti_plugin_types::IpcError::LoadFailed {
        path: Some(plugin.path().to_path_buf()),
        stage: tutti_plugin_types::LoadStage::Opening,
        reason: "no editor in these tests".into(),
    })
}

/// A handle over `bridge` as a served plugin's control serves it, with a guard
/// that owns no subprocess.
fn handle_over(
    bridge: Arc<PluginBridge>,
    slab: crate::SlabWriter,
    replies: crate::Replies,
    descriptor: PluginDescriptor,
    loaded: PluginWiring,
) -> PluginHandle {
    let guard = Arc::new(crate::ProcessGuard::for_test());
    let ipc = crate::Ipc::new(crate::IpcParts {
        bridge,
        guard,
        descriptor: descriptor.clone(),
        loaded: loaded.clone(),
        format: FloatWidth::F32,
        ceiling: 512,
        slab,
        replies,
        rate: SampleRate::SR_48K,
        parameters: Vec::new(),
        presets: Vec::new(),
        timeout: std::time::Duration::from_secs(5),
        origin: None,
    });
    PluginHandle::out_of_process(
        Arc::new(ipc.controller()),
        Arc::new(NoLifecycle),
        descriptor,
        loaded,
        Default::default(),
    )
}

/// The lifecycle of a plugin these tests do not announce a render mode to.
struct NoLifecycle;

impl tutti_plugin_host::ModeAnnouncer for NoLifecycle {
    fn announce(
        &self,
        _mode: tutti_plugin_types::RenderMode,
        _tell: &dyn Fn(tutti_plugin_types::RenderMode) -> bool,
    ) -> bool {
        false
    }
}

/// Waits until `seen` holds, polling: a hang guard of a minute, not a speed claim.
fn eventually(what: &str, mut seen: impl FnMut() -> bool) {
    let guard = tutti_platform::Instant::now() + std::time::Duration::from_secs(60);
    while !seen() {
        assert!(
            tutti_platform::Instant::now() < guard,
            "never happened: {what}"
        );
        std::thread::yield_now();
    }
}

/// Read a request from an interprocess socket (blocking).
fn recv_host_msg<T: Framed>(stream: &interprocess::local_socket::Stream) -> T {
    use std::io::Read;
    let mut stream = stream;
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).unwrap();
    postcard::from_bytes(&buf).unwrap()
}

/// Send a reply to an interprocess socket (blocking).
fn send_bridge_msg<T: Framed>(stream: &interprocess::local_socket::Stream, msg: &T) {
    let mut stream = stream;
    crate::write_frame(&mut stream, msg).unwrap();
}

/// What a scripted server says for a request: its answer, or news.
enum Say {
    Reply(ControlReply),
    News(News),
    /// A state: its `StateReady` frame and the object that follows it.
    State(Vec<u8>),
}

impl From<ControlReply> for Say {
    fn from(reply: ControlReply) -> Self {
        Self::Reply(reply)
    }
}

impl From<News> for Say {
    fn from(news: News) -> Self {
        Self::News(news)
    }
}

/// Serves the server's end of the control connection on its own thread with
/// `lane`. The audio connection is read and not answered. The returned handle is
/// the audio lane's, which ends with the host.
fn serve_lanes(
    audio: interprocess::local_socket::Stream,
    control: interprocess::local_socket::Stream,
    lane: impl Fn(&interprocess::local_socket::Stream) + Send + Sync + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mock-plugin-server-control".to_string())
        .spawn(move || lane(&control))
        .unwrap();
    std::thread::Builder::new()
        .name("mock-plugin-server".to_string())
        .spawn(move || {
            while std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recv_host_msg::<AudioRequest>(&audio)
            }))
            .is_ok()
            {}
        })
        .unwrap()
}

/// Create a `PluginHandle` backed by a responsive mock server. The
/// `respond` callback is invoked for each inbound `ControlRequest`; returning
/// `Some(..)` sends that answer back, `None` silently drops.
fn handle_with_mock_server(
    respond: impl Fn(ControlRequest) -> Option<ControlReply> + Send + 'static,
) -> (PluginHandle, IpcThread, std::thread::JoinHandle<()>) {
    let ((audio_stream, audio), (control_stream, control)) = (broker_pair(), broker_pair());

    // The test writes no audio: the slab is kept for the served plugin it builds.
    let (slab, _handle) = AudioSlab::create(SlabLayout {
        slots: crate::RING_SLOTS as u32,
        samples_per_channel: 512,
        format: FloatWidth::F32,
        inputs: vec![ChannelLayout::STEREO],
        outputs: vec![ChannelLayout::STEREO],
    })
    .unwrap();
    let (bridge, bridge_thread, replies) = PluginBridge::new(
        tutti_fixtures::executor(),
        audio_stream,
        control_stream,
        tutti_plugin_types::PluginRef::file("test.vst3"),
        tutti_plugin_types::PluginFormat::Vst3,
        false,
        Some(crate::EditorLoader::new(
            no_editor,
            tutti_fixtures::detached_work(),
        )),
        SampleRate::SR_48K,
        Arc::new(crate::ServerWatch::new()),
        tutti_plugin_types::Timeouts::default(),
    )
    .unwrap();

    let respond = Mutex::new(respond);
    let server_thread = serve_lanes(audio, control, move |stream| {
        loop {
            let msg = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recv_host_msg::<Request>(stream)
            })) {
                Ok(msg) => msg,
                Err(_) => break,
            };
            let response = (respond.lock())(msg.body);
            if let Some(reply) = response
                && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    send_bridge_msg(stream, &ControlFrame::Reply { id: msg.id, reply })
                }))
                .is_err()
            {
                break;
            }
        }
    });

    let descriptor = PluginDescriptor {
        name: "Test Plugin".into(),
        vendor: String::new(),
        version: tutti_plugin_types::PluginVersion::Absent,
        class: PluginClass::Unknown,
        editor: EditorPresence::Present,
        measured: None,
        widths: None,
    };
    let loaded = PluginWiring {
        inputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        outputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        latency_samples: Samples::ZERO,
        tail: PluginTail::Unknown,
        features: Features::EDITOR,
        probed: Features::EDITOR,
        ..PluginWiring::default()
    };
    let plugin_handle = handle_over(bridge, slab, replies, descriptor, loaded);

    (plugin_handle, bridge_thread, server_thread)
}

/// Variant that (1) returns the `PluginBridge` so tests can install a
/// listener, and (2) lets `respond` emit zero-or-more messages per
/// request — which is what allows scripting trailing unsolicited events.
fn handle_with_multi_reply_server(
    respond: impl Fn(ControlRequest) -> Vec<Say> + Send + 'static,
) -> (
    PluginHandle,
    Arc<PluginBridge>,
    IpcThread,
    std::thread::JoinHandle<()>,
) {
    let ((audio_stream, audio), (control_stream, control)) = (broker_pair(), broker_pair());

    // The test writes no audio: the slab is kept for the served plugin it builds.
    let (slab, _handle) = AudioSlab::create(SlabLayout {
        slots: crate::RING_SLOTS as u32,
        samples_per_channel: 512,
        format: FloatWidth::F32,
        inputs: vec![ChannelLayout::STEREO],
        outputs: vec![ChannelLayout::STEREO],
    })
    .unwrap();
    let (bridge, bridge_thread, replies) = PluginBridge::new(
        tutti_fixtures::executor(),
        audio_stream,
        control_stream,
        tutti_plugin_types::PluginRef::file("test.vst3"),
        tutti_plugin_types::PluginFormat::Vst3,
        false,
        Some(crate::EditorLoader::new(
            no_editor,
            tutti_fixtures::detached_work(),
        )),
        SampleRate::SR_48K,
        Arc::new(crate::ServerWatch::new()),
        tutti_plugin_types::Timeouts::default(),
    )
    .unwrap();

    let respond = Mutex::new(respond);
    let server_thread = serve_lanes(audio, control, move |stream| {
        loop {
            let msg = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recv_host_msg::<Request>(stream)
            })) {
                Ok(msg) => msg,
                Err(_) => break,
            };
            let replies = (respond.lock())(msg.body);
            for said in replies {
                let (frame, object) = match said {
                    Say::Reply(reply) => (ControlFrame::Reply { id: msg.id, reply }, None),
                    Say::News(news) => (ControlFrame::News(news), None),
                    Say::State(bytes) => {
                        let object = tutti_plugin_ipc_ffi::Blob::create(&bytes).unwrap();
                        let reply = ControlReply::StateReady {
                            len: bytes.len() as u64,
                            blob: object.wire(),
                            pending: Vec::new(),
                        };
                        (ControlFrame::Reply { id: msg.id, reply }, Some(object))
                    }
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    send_bridge_msg(stream, &frame);
                    if let Some(object) = object {
                        let _lease = object.send(crate::transport::connection(stream)).unwrap();
                    }
                }))
                .is_err()
                {
                    return;
                }
            }
        }
    });

    let descriptor = PluginDescriptor {
        name: "Test Plugin".into(),
        vendor: String::new(),
        version: tutti_plugin_types::PluginVersion::Absent,
        class: PluginClass::Unknown,
        editor: EditorPresence::Present,
        measured: None,
        widths: None,
    };
    let loaded = PluginWiring {
        inputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        outputs: vec![PluginBus::main(ChannelLayout::STEREO)],
        latency_samples: Samples::ZERO,
        tail: PluginTail::Unknown,
        features: Features::EDITOR,
        probed: Features::EDITOR,
        ..PluginWiring::default()
    };
    let plugin_handle = handle_over(Arc::clone(&bridge), slab, replies, descriptor, loaded);

    (plugin_handle, bridge, bridge_thread, server_thread)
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
        handle_with_multi_reply_server(move |msg| match msg {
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
                | IpcEvent::MidiMapChanged { .. }
                | IpcEvent::Transport { .. }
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
    eventually("the listener saw both events", || {
        latency_seen.load(Ordering::Acquire) == 256 && param_seen.lock().is_some()
    });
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
        handle_with_multi_reply_server(move |msg| match msg {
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

    eventually("the listener saw the tail change", || {
        tail_seen.lock().is_some()
    });
    assert_eq!(
        *tail_seen.lock(),
        Some(PluginTail::Unbounded),
        "the tail change did not reach the listener as an unbounded tail"
    );
}

#[test]
fn handle_save_state_roundtrip() {
    let (handle, _bridge, _bridge_handle, _server_thread) =
        handle_with_multi_reply_server(|msg| match msg {
            ControlRequest::SaveState { .. } => vec![Say::State(vec![0xDE, 0xAD, 0xBE, 0xEF])],
            _ => Vec::new(),
        });

    let state = crate::client::audio::waited_state(
        handle.save_state(tutti_plugin_types::StateUse::Project),
    );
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
