use super::*;

/// The state the audio lane's thread keeps, for a test that takes a flush's
/// frame as the lane would.
pub(super) fn lane_state() -> dispatch::AudioState {
    dispatch::AudioState::new(
        tutti_plugin_types::Timeouts::default().drain,
        channels::response_ring().0,
    )
}

/// A bridge with no lane thread: its commands stay in the queues for a test
/// to take, as the lane's thread would.
pub(super) fn bridge_without_a_lane() -> AudioBridge {
    let channels = Channels::new(SampleRate::SR_48K, Arc::default())
        .expect("the channels")
        .0;
    AudioBridge {
        payloads: PayloadPool::new(
            SampleRate::SR_48K,
            channels.refusal_writer(),
            channels.leak_writer(),
        ),
        channels,
        lifecycle: Lifecycle::new(Arc::new(ServerWatch::new()), Timeouts::default()),
        transport: tutti_plugin_types::TransportCells::new(),
        transport_bell: tutti_plugin_types::BellSlot::default(),
        listener: Arc::new(Mutex::new(None)),
        responses_lost: channels::response_ring().2,
        host_edits: Arc::default(),
        refresh: Arc::default(),
        gesture_outbox: std::sync::Arc::new(tutti_plugin_types::HostEdits::new()),
    }
}

/// **A change heard while a list request is out discards that request's
/// answer and asks again**: the old answer builds no table, the second
/// request's does, and the table then takes the new list's parameter and
/// refuses the old list's.
#[test]
fn a_change_heard_while_a_list_is_asked_is_read_again_and_the_old_answer_builds_nothing() {
    let bridge = bridge_without_a_lane();
    let asked = |bridge: &AudioBridge| {
        let mut asked = 0;
        while bridge.channels.pop_control().is_some() {
            asked += 1;
        }
        asked
    };
    let (old, new) = (ParamId::new(1), ParamId::new(2));
    let half = Normalized::of(0.5);
    bridge.declare_host_edits([old]);

    bridge.refresh_host_edits();
    assert_eq!(asked(&bridge), 1, "the change asks for the list");
    bridge.refresh_host_edits();
    assert_eq!(asked(&bridge), 0, "a change while one is out asks nothing");

    bridge.parameters_listed(Some(vec![ParameterInfo::new(old, "old")]));
    assert_eq!(
        bridge.write_parameter(old, half),
        Err(ParamWriteError::Unanswered(old)),
        "the old answer built no table"
    );
    assert_eq!(asked(&bridge), 1, "the stale answer asks again");

    bridge.parameters_listed(Some(vec![ParameterInfo::new(new, "new")]));
    assert_eq!(bridge.write_parameter(new, half), Ok(()));
    assert_eq!(
        bridge.write_parameter(old, half),
        Err(ParamWriteError::Undeclared(old))
    );
    assert_eq!(asked(&bridge), 0, "nothing more is asked");

    bridge.refresh_host_edits();
    assert_eq!(asked(&bridge), 1, "a change after the install asks again");
}

/// **A block submitted to an empty pool is refused and counted, nothing
/// queued and nothing allocated.** Every pooled payload is held out, as
/// when more are out than the queue and both threads can hold.
#[test]
fn a_block_submitted_to_an_empty_pool_is_refused_and_counted() {
    let bridge = bridge_without_a_lane();
    let mut held = Vec::new();
    while let Some(payload) = bridge.payloads.acquire() {
        held.push(payload);
    }
    let refusals = bridge.channels.commands_refused_cell();
    let before = refusals.get();
    let mut params = ParameterChanges::new();
    let submitted = assert_no_alloc::assert_no_alloc(|| {
        bridge.submit(
            1,
            64,
            MidiEventVec::new(),
            &mut params,
            Default::default(),
            Default::default(),
            TransportInfo::new(SampleRate::SR_48K),
            Default::default(),
        )
    });
    assert_eq!(submitted, Submitted::Refused);
    assert_eq!(refusals.get(), before + 1, "the refusal is counted");
    assert!(bridge.channels.pop_block().is_none(), "nothing queued");
}

/// **A full command queue is `Busy`, not a crash**. A bridge
/// whose queue nothing drains (no thread) refuses a state request once
/// the queue is full; the plugin is not dead and a retry is reasonable.
/// Once the bridge is crashed, the same refusal is `PluginCrashed`.
#[test]
fn a_full_queue_is_busy_not_a_crash() {
    let bridge = bridge_without_a_lane();
    while bridge
        .channels
        .push_control(ControlCommand::tell(crate::CloseEditor))
        .is_ok()
    {}

    assert_eq!(
        waited_state(bridge.save_state(tutti_plugin_types::StateUse::Project)),
        Err(StateError::Busy)
    );
    assert_eq!(
        bridge
            .load_state(&[1, 2, 3], tutti_plugin_types::StateUse::Project)
            .and_then(waited_state),
        Err(StateError::Busy)
    );
    bridge.lifecycle.mark_crashed(PluginFailure::StreamClosed);
    assert_eq!(
        bridge
            .load_state(&[1, 2, 3], tutti_plugin_types::StateUse::Project)
            .and_then(waited_state),
        Err(StateError::PluginCrashed)
    );
}

/// **A query the full queue refused is an error, not the plugin's empty
/// answer**: an app must not read a request that was never asked as the
/// plugin's "none".
#[test]
fn a_refused_ask_is_an_error_and_is_not_read_as_an_empty_answer() {
    let bridge = bridge_without_a_lane();
    while bridge
        .channels
        .push_control(ControlCommand::tell(crate::CloseEditor))
        .is_ok()
    {}
    assert!(
        matches!(
            futures_lite::future::block_on(bridge.parameters_answer()),
            Some(Err(ParamAskError::Busy))
        ),
        "the refusal is Busy, not an empty list and not Stalled"
    );
    assert!(
        matches!(
            bridge.load_preset(PresetId::Location("/x".into())),
            Err(PresetError::Busy)
        ),
        "a preset load says Busy at the call"
    );
}

/// **The host's wait outlasts the bridge's deadline by the margin, so a bridge
/// that answers at its own deadline is still heard.** The bridge gives up on
/// the server at `Timeouts::param` and replies into the `ask` then (a late
/// answer or its `None`); the host's wait is `param_wait`, a margin longer.
/// The rule is the pure `param_wait`, and an answer already in the `ask`
/// is heard whatever the wait.
#[test]
fn the_hosts_wait_outlasts_the_bridges_deadline_by_the_margin() {
    let timeouts = {
        let mut t = Timeouts::default();
        t.param = Duration::from_millis(100);
        t.reply_margin = Duration::from_millis(200);
        t
    };
    assert_eq!(
        timeouts.param_wait(),
        timeouts.param + timeouts.reply_margin
    );
    let (waiting, reply) = ask::ask::<u8>();
    reply.send(7);
    assert_eq!(await_reply(waiting, timeouts.param_wait()), Ok(7));
}

/// The wait is still bounded: a bridge that never answers is given up on.
#[test]
fn a_bridge_that_never_answers_is_given_up_on() {
    let timeouts = {
        let mut t = Timeouts::default();
        t.param = Duration::from_millis(50);
        t.reply_margin = Duration::from_millis(50);
        t
    };
    let (waiting, _reply) = ask::ask::<u8>();
    assert_eq!(
        await_reply(waiting, timeouts.param_wait()),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
}

/// The negotiated rate is stored once and read live.
///
/// The audio thread never waits, so it sizes nothing from the period. The
/// *bridge* thread does — its reply timeout in `dispatch` reads exactly this
/// cell — so the storage has to keep working. The test goes through the real
/// `Channels` rather than a local atomic, so it fails if that plumbing is
/// disconnected.
#[test]
fn the_sample_rate_is_stored_and_updated_live() {
    let channels = Channels::new(SampleRate::SR_48K, Arc::default())
        .expect("the channels")
        .0;
    assert_eq!(channels.sample_rate(), SampleRate::SR_48K);

    channels.set_sample_rate(SampleRate::SR_192K);
    assert_eq!(channels.sample_rate(), SampleRate::SR_192K);
}
