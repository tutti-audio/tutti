use super::*;
use tutti_rt::MainThread;
use vst3::Steinberg::Vst::RestartFlags_;
use vst3::Steinberg::kInvalidArgument;

fn marker() -> tutti_platform::MainThreadMarker {
    tutti_fixtures::main_thread()
}

/// The plugin's main thread, homed on the calling thread.
fn main_thread() -> Arc<MainThread> {
    Arc::new(MainThread::new(marker()))
}

/// A handler whose main thread is `main`.
fn homed_handler(main: &Arc<MainThread>) -> ComWrapper<ComponentHandler> {
    ComponentHandler::new(
        tutti_fixtures::panic_tally(),
        main.clone(),
        tutti_rt::tally().writer(),
    )
}

/// Everything queued so far, oldest first.
fn drain(handler: &ComponentHandler) -> Vec<PluginNotification> {
    std::iter::from_fn(|| handler.pop_notification()).collect()
}

/// The plugin's edit gestures must reach the host in order and carry their
/// operands: a DAW writes automation from `PerformEdit` and opens/closes an
/// undo transaction on the surrounding `Begin`/`EndEdit`.
/// Spec: vst3.IComponentHandler.beginEdit, vst3.IComponentHandler.performEdit, vst3.IComponentHandler.endEdit
#[test]
fn edit_gestures_forward_in_order_with_their_operands() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        assert_eq!(ptr.beginEdit(42), kResultOk);
        assert_eq!(ptr.performEdit(42, 0.75), kResultOk);
        assert_eq!(ptr.endEdit(42), kResultOk);
    }

    let got = drain(&handler);
    assert_eq!(got.len(), 3);
    assert!(matches!(
        got[0],
        PluginNotification::Edit(ParameterEditEvent::BeginEdit(42))
    ));
    assert!(matches!(
        got[1],
        PluginNotification::Edit(ParameterEditEvent::PerformEdit { param_id: 42, value })
            if (value - 0.75).abs() < 1e-3
    ));
    assert!(matches!(
        got[2],
        PluginNotification::Edit(ParameterEditEvent::EndEdit(42))
    ));
}

/// `restartComponent` carries every flag of the word through — swallowing or
/// masking one here would silently drop a latency or I/O change. It does not
/// occupy the notification queue.
/// Spec: vst3.IComponentHandler.restartComponent
#[test]
fn restart_component_forwards_the_raw_flag_word() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        assert_eq!(ptr.restartComponent(0b1010), kResultOk);
    }

    assert_eq!(
        handler.take_restart(),
        RestartFlags::IO_CHANGED | RestartFlags::LATENCY_CHANGED
    );
    assert!(handler.pop_notification().is_none());
}

/// Restart flags are cumulative: several requests between two takes reach
/// the host as their union, and a take leaves nothing behind for the next.
#[test]
fn restart_flags_merge_across_calls_and_reset_on_take() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        ptr.restartComponent(RestartFlags_::kLatencyChanged);
        ptr.restartComponent(RestartFlags_::kIoChanged);
        ptr.restartComponent(RestartFlags_::kLatencyChanged);
    }

    let flags = handler.take_restart();
    assert!(
        flags.contains(RestartFlags::LATENCY_CHANGED),
        "the earlier request survives"
    );
    assert!(
        flags.contains(RestartFlags::IO_CHANGED),
        "the later request lands too"
    );
    assert!(!flags.contains(RestartFlags::PARAM_VALUES_CHANGED));

    assert!(
        handler.take_restart().is_empty(),
        "a take consumes the flags"
    );

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe { ptr.restartComponent(RestartFlags_::kParamValuesChanged) };
    assert_eq!(
        handler.take_restart(),
        RestartFlags::PARAM_VALUES_CHANGED,
        "a request after a take starts from none"
    );
}

/// A full queue drops the newest notification and counts it; it neither
/// grows nor evicts what is already queued.
#[test]
fn overflow_is_counted_and_keeps_the_queued_events() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();

    let extra = 3;
    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        for i in 0..(NOTIFICATION_CAPACITY + extra) as u32 {
            ptr.performEdit(i, 0.5);
        }
    }

    assert_eq!(handler.dropped_notifications(), extra as u64);
    assert_eq!(handler.pending_notifications(), NOTIFICATION_CAPACITY);
    let got = drain(&handler);
    assert_eq!(got.len(), NOTIFICATION_CAPACITY);
    assert!(
        matches!(
            got[0],
            PluginNotification::Edit(ParameterEditEvent::PerformEdit { param_id: 0, .. })
        ),
        "the oldest event is kept; the overflow is the newest"
    );

    // Room again once drained; the count is cumulative, and a push that fits
    // does not move it.
    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe { ptr.endEdit(7) };
    assert_eq!(drain(&handler).len(), 1);
    assert_eq!(handler.dropped_notifications(), extra as u64);
}

/// The point of this module: a plugin calling the handler from its
/// process thread must not allocate there. Every callback runs inside
/// `assert_no_alloc`, `IProgress::start` with a description past the
/// inline capacity included, as does a push into a full queue, and so
/// does the host's side (`take_restart`, `pop_notification`, and
/// dropping what it pops) — which is what the plugin server's restart
/// poll calls.
#[test]
fn callbacks_and_the_host_drain_do_not_allocate() {
    let handler = homed_handler(&main_thread());
    let edit = handler.to_com_ptr::<IComponentHandler>().unwrap();
    let edit2 = handler.to_com_ptr::<IComponentHandler2>().unwrap();
    let bus = handler
        .to_com_ptr::<IComponentHandlerBusActivation>()
        .unwrap();
    let progress = handler.to_com_ptr::<IProgress>().unwrap();
    let unit = handler.to_com_ptr::<IUnitHandler>().unwrap();
    let unit2 = handler.to_com_ptr::<IUnitHandler2>().unwrap();
    // Longer than the inline capacity, so `start` also truncates.
    let long: Vec<u16> = std::iter::repeat_n(u16::from(b'x'), 300)
        .chain([0])
        .collect();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    assert_no_alloc::assert_no_alloc(|| unsafe {
        let mut id: ID = 0;
        progress.start(0, long.as_ptr(), &mut id);
        // Three edits per pass: two thirds of them meet a full queue.
        for i in 0..NOTIFICATION_CAPACITY as u32 {
            edit.beginEdit(i);
            edit.performEdit(i, 0.25);
            edit.endEdit(i);
            edit.restartComponent(RestartFlags_::kLatencyChanged);
        }
        edit2.setDirty(1);
        edit2.startGroupEdit();
        edit2.finishGroupEdit();
        edit2.requestOpenEditor(std::ptr::null());
        bus.requestBusActivation(0, 0, 0, 1);
        progress.update(1, 0.5);
        progress.finish(1);
        unit.notifyUnitSelection(1);
        unit.notifyProgramListChange(2, -1);
        unit2.notifyUnitByBusChange();

        assert_eq!(handler.take_restart(), RestartFlags::LATENCY_CHANGED);
        let mut n = 0;
        while handler.pop_notification().is_some() {
            n += 1;
        }
        assert_eq!(n, NOTIFICATION_CAPACITY);
    });
    assert!(handler.dropped_notifications() > 0, "the full path ran");
}

/// Each flag is the bit `ivsteditcontroller.h` gives it (`kReloadComponent` is
/// bit 0, through `kParamIDMappingChanged` at bit 11).
/// Spec: vst3.IComponentHandler.restartComponent
#[test]
fn restart_flags_are_the_header_bits() {
    for (bit, flag) in [
        RestartFlags::RELOAD_COMPONENT,
        RestartFlags::IO_CHANGED,
        RestartFlags::PARAM_VALUES_CHANGED,
        RestartFlags::LATENCY_CHANGED,
        RestartFlags::PARAM_TITLES_CHANGED,
        RestartFlags::MIDI_CC_ASSIGNMENT_CHANGED,
        RestartFlags::NOTE_EXPRESSION_CHANGED,
        RestartFlags::IO_TITLES_CHANGED,
        RestartFlags::PREFETCHABLE_SUPPORT_CHANGED,
        RestartFlags::ROUTING_INFO_CHANGED,
        RestartFlags::KEYSWITCH_CHANGED,
        RestartFlags::PARAM_ID_MAPPING_CHANGED,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(flag.bits(), 1 << bit);
    }
}

/// A flag the SDK does not define is not carried: the word holds only the
/// flags it names.
#[test]
fn restart_component_drops_bits_the_sdk_does_not_define() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe { ptr.restartComponent(RestartFlags_::kIoChanged | (1 << 30)) };

    assert_eq!(handler.take_restart(), RestartFlags::IO_CHANGED);
}

/// `IProgress::start` mints the id the plugin then quotes back on
/// `update`/`finish`, so the id must be returned through the out-param
/// *and* carried on the event — a host that loses it cannot match a
/// progress bar to its completion.
/// Spec: vst3.IProgress.start, vst3.IProgress.update, vst3.IProgress.finish
#[test]
fn progress_start_mints_an_id_that_update_and_finish_quote_back() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IProgress>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    let out_id = unsafe {
        let mut out_id: ID = 0;
        let desc: [u16; 5] = [b'T' as u16, b'e' as u16, b's' as u16, b't' as u16, 0];
        assert_eq!(ptr.start(1, desc.as_ptr(), &mut out_id), kResultOk);
        assert_ne!(out_id, 0, "start must mint a non-zero id");

        assert_eq!(ptr.update(out_id, 0.5), kResultOk);
        assert_eq!(ptr.finish(out_id), kResultOk);
        out_id
    };

    let mut got = drain(&handler).into_iter();
    match got.next() {
        Some(PluginNotification::Progress(ProgressEvent::Started {
            id,
            progress_type,
            description,
        })) => {
            assert_eq!(id, out_id);
            assert_eq!(progress_type, ProgressKind::UiBackgroundTask);
            assert_eq!(description.as_str(), "Test");
        }
        other => panic!("expected Started, got {other:?}"),
    }
    match got.next() {
        Some(PluginNotification::Progress(ProgressEvent::Updated { id, progress })) => {
            assert_eq!(id, out_id);
            assert!((progress - 0.5).abs() < 1e-3);
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert!(matches!(
        got.next(),
        Some(PluginNotification::Progress(ProgressEvent::Finished { id })) if id == out_id
    ));
}

/// A description longer than the inline capacity is cut at the last whole
/// character that fits, never mid-character; unpaired surrogates become
/// U+FFFD rather than ending the decode.
#[test]
fn a_long_progress_description_is_truncated_at_a_char_boundary() {
    // An unpaired high surrogate, then 'é' (2 bytes) and '€' (3 bytes)
    // repeated well past the capacity.
    let mut utf16: Vec<u16> = vec![0xD800, u16::from(b'a')];
    for _ in 0..100 {
        utf16.push(0x00E9);
        utf16.push(0x20AC);
    }
    utf16.push(0);
    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    let d = unsafe { ProgressDescription::from_utf16_nul(utf16.as_ptr()) };
    assert!(d.as_str().starts_with("\u{FFFD}a\u{e9}\u{20ac}"));
    assert!(d.len() <= PROGRESS_DESCRIPTION_CAPACITY);
    // Byte budget 128: "\u{FFFD}a" is 4, then 5-byte pairs. 4 + 24*5 = 124,
    // and the next 'é' (2) fits at 126 while '€' (3) would reach 129.
    assert_eq!(d.len(), 126, "filled to the last whole character");
    assert!(d.as_str().ends_with('\u{e9}'));
}

/// A null description is legal per the interface (`optionalDescription`);
/// the handler must read it as empty rather than dereferencing it.
#[test]
fn progress_start_accepts_a_null_description() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IProgress>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        let mut out_id: ID = 0;
        assert_eq!(ptr.start(0, std::ptr::null(), &mut out_id), kResultOk);
    }

    match handler.pop_notification() {
        Some(PluginNotification::Progress(ProgressEvent::Started { description, .. })) => {
            assert_eq!(description.as_str(), "")
        }
        other => panic!("expected Started, got {other:?}"),
    }
}

/// Spec: vst3.IUnitHandler.notifyUnitSelection, vst3.IUnitHandler.notifyProgramListChange
#[test]
fn unit_selection_and_program_list_changes_forward_their_ids() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IUnitHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        assert_eq!(ptr.notifyUnitSelection(5), kResultOk);
        assert_eq!(ptr.notifyProgramListChange(10, 3), kResultOk);
    }

    let got = drain(&handler);
    assert!(matches!(
        got[0],
        PluginNotification::Unit(UnitEvent::UnitSelected(5))
    ));
    match got[1] {
        PluginNotification::Unit(UnitEvent::ProgramListChanged {
            list_id,
            program_index,
        }) => {
            assert_eq!(list_id, 10);
            assert_eq!(program_index, 3);
        }
        ref other => panic!("expected ProgramListChanged, got {other:?}"),
    }
}

/// The three kinds share one queue, so their relative order survives: a
/// unit change the plugin made *before* an edit is read before it.
#[test]
fn notifications_keep_their_order_across_kinds() {
    let handler = homed_handler(&main_thread());
    let edit = handler.to_com_ptr::<IComponentHandler>().unwrap();
    let progress = handler.to_com_ptr::<IProgress>().unwrap();
    let unit = handler.to_com_ptr::<IUnitHandler>().unwrap();

    // SAFETY: the test calls a COM method on a live object it owns, with arguments valid for
    // the call.
    unsafe {
        unit.notifyUnitSelection(1);
        progress.update(9, 0.5);
        edit.performEdit(3, 0.1);
    }

    let got = drain(&handler);
    assert!(matches!(got[0], PluginNotification::Unit(_)));
    assert!(matches!(got[1], PluginNotification::Progress(_)));
    assert!(matches!(got[2], PluginNotification::Edit(_)));
}

/// The handler is shared with the plugin's GUI thread as a bare COM
/// pointer, so concurrent `performEdit` calls must all land: an event
/// dropped under contention is an automation write the DAW never sees.
#[test]
#[cfg_attr(miri, ignore = "threaded stress test")]
fn concurrent_edits_all_reach_the_host() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();
    let ptr_addr = ptr.as_ptr() as usize;

    let handles: Vec<_> = (0..4)
        .map(|i| {
            // SAFETY: the test calls a COM method on a live object it owns, with arguments
            // valid for the call.
            std::thread::spawn(move || unsafe {
                let r = vst3::ComRef::<IComponentHandler>::from_raw_unchecked(ptr_addr as *mut _);
                for j in 0..10 {
                    r.performEdit(i as u32, j as f64 * 0.1);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(drain(&handler).len(), 40);
    assert_eq!(handler.dropped_notifications(), 0);

    drop(ptr);
    drop(handler);
}

/// **A plugin's `performEdit` value reaches the host inside `0..=1`.** The
/// event documents a normalized value and a host writes automation from it, so
/// a plugin's `f64` is clamped at the edge, as `addPoint`'s is.
#[test]
fn an_edit_value_is_clamped_to_the_unit_interval() {
    let handler = homed_handler(&main_thread());
    let ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();
    // SAFETY: COM calls on a live object the test owns, with valid arguments.
    unsafe {
        ptr.performEdit(1, 7.5);
        ptr.performEdit(2, -3.0);
    }
    let values: Vec<f64> = drain(&handler)
        .into_iter()
        .filter_map(|n| match n {
            PluginNotification::Edit(ParameterEditEvent::PerformEdit { value, .. }) => Some(value),
            _ => None,
        })
        .collect();
    assert_eq!(values, [1.0, 0.0]);
}

/// **A bus activation request names a defined media type and direction, or it
/// is refused and not forwarded.** The request is typed now (`MediaType`,
/// `BusDirection`), so a value the SDK does not define has no bus to name:
/// `kInvalidArgument`, nothing queued. A defined pair is forwarded typed.
/// Spec: vst3.IComponentHandlerBusActivation.requestBusActivation
#[test]
fn an_undefined_bus_activation_is_refused_and_not_forwarded() {
    let handler = homed_handler(&main_thread());
    let bus = handler
        .to_com_ptr::<IComponentHandlerBusActivation>()
        .unwrap();
    // SAFETY: COM calls on a live object the test owns, with valid arguments.
    unsafe {
        assert_eq!(bus.requestBusActivation(99, 0, 0, 1), kInvalidArgument);
        assert_eq!(bus.requestBusActivation(0, 99, 0, 1), kInvalidArgument);
    }
    assert!(drain(&handler).is_empty(), "nothing was forwarded");

    // SAFETY: as above.
    unsafe {
        assert_eq!(
            bus.requestBusActivation(
                crate::MediaType::Event.raw(),
                crate::BusDirection::Output.raw(),
                3,
                1
            ),
            kResultOk
        );
    }
    assert!(matches!(
        drain(&handler).as_slice(),
        [PluginNotification::Edit(
            ParameterEditEvent::RequestBusActivation {
                media_type: crate::MediaType::Event,
                direction: crate::BusDirection::Output,
                index: 3,
                state: true,
            }
        )]
    ));
}

/// **`IProgress::start` keeps what kind of operation it is**: the two SDK
/// values name their variants and any other is carried as `Other`.
#[test]
fn a_progress_kind_names_the_sdk_values_and_carries_the_rest() {
    assert_eq!(
        ProgressKind::from_raw(0),
        ProgressKind::AsyncStateRestoration
    );
    assert_eq!(ProgressKind::from_raw(1), ProgressKind::UiBackgroundTask);
    assert_eq!(ProgressKind::from_raw(77), ProgressKind::Other(77));
}

/// Every spec-tagged `main` callback of the handler, once.
///
/// # Safety
///
/// `handler` is a live object and the arguments are valid for each call.
unsafe fn tagged_calls(handler: &ComponentHandler, param: ParamID) {
    // SAFETY: the caller's contract; the out-parameter is a live local.
    unsafe {
        handler.beginEdit(param);
        handler.performEdit(param, 0.5);
        handler.endEdit(param);
        handler.restartComponent(RestartFlags_::kLatencyChanged);
        handler.requestOpenEditor(std::ptr::null());
        let mut id: ID = 0;
        handler.start(0, std::ptr::null(), &mut id);
        handler.update(id, 0.5);
        handler.finish(id);
        handler.notifyUnitSelection(2);
        handler.notifyProgramListChange(3, 0);
        handler.notifyUnitByBusChange();
        assert!(
            handler
                .createContextMenu(std::ptr::null_mut(), std::ptr::null())
                .is_null()
        );
    }
}

/// **A spec-tagged `main` callback that arrives off the main thread is counted
/// once on its handler and kept**: each of the twelve counts 1 from another
/// thread and 0 from the main one, edits still reach the host in order, and the
/// menu is still null.
/// Spec: tutti.fund.context#9, tutti.fund.counter#3, tutti.ext-vst3-progress.deliver#3, tutti.ext-vst3-units.op#6, tutti.ext-vst3-editor-extras.op#5, tutti.ext-vst3-context-menu.op#7
#[test]
fn a_tagged_callback_off_the_main_thread_is_counted_once_and_kept() {
    let handler = homed_handler(&main_thread());
    // SAFETY: a live handler; the arguments are valid for each call.
    unsafe { tagged_calls(&handler, 1) };
    assert_eq!(handler.off_context_calls().get(), 0, "from main");
    drain(&handler);
    handler.take_restart();

    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: as above.
            unsafe { tagged_calls(&handler, 7) };
        });
    });
    assert_eq!(handler.off_context_calls().get(), 12);
    let got = drain(&handler);
    assert!(matches!(
        got[..3],
        [
            PluginNotification::Edit(ParameterEditEvent::BeginEdit(7)),
            PluginNotification::Edit(ParameterEditEvent::PerformEdit { param_id: 7, .. }),
            PluginNotification::Edit(ParameterEditEvent::EndEdit(7)),
        ]
    ));
    assert_eq!(got.len(), 10, "edits, open-editor, progress and unit news");
    assert_eq!(handler.take_restart(), RestartFlags::LATENCY_CHANGED);
}

/// **A callback the spec does not tag `main` never counts**: `setDirty`, the
/// group edits and `requestBusActivation` off the main thread leave the count
/// at 0 and are kept.
/// Spec: tutti.fund.context#9
#[test]
fn an_untagged_callback_off_the_main_thread_is_never_counted() {
    let handler = homed_handler(&main_thread());
    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: a live handler; the arguments are valid for each call.
            unsafe {
                handler.setDirty(1);
                handler.startGroupEdit();
                handler.finishGroupEdit();
                handler.requestBusActivation(
                    crate::MediaType::Audio.raw(),
                    crate::BusDirection::Input.raw(),
                    0,
                    1,
                );
            }
        });
    });
    assert_eq!(handler.off_context_calls().get(), 0);
    assert_eq!(drain(&handler).len(), 4, "all four were kept");
}

/// **The count is per handler**: a call off the main thread on one handler
/// leaves another's at 0.
/// Spec: tutti.fund.counter#3
#[test]
fn two_handlers_count_apart() {
    let (one, other) = (homed_handler(&main_thread()), homed_handler(&main_thread()));
    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: a live handler.
            unsafe { one.performEdit(1, 0.5) };
        });
    });
    assert_eq!(one.off_context_calls().get(), 1);
    assert_eq!(other.off_context_calls().get(), 0);
}

/// **The count follows the main thread**: after a thread holding a marker
/// rehomes the shared cell, the handler counts the old thread's calls and not
/// the new one's.
/// Spec: tutti.fund.context#9
#[test]
fn a_rehomed_main_thread_is_counted_against_the_new_thread() {
    let main = main_thread();
    let handler = homed_handler(&main);
    std::thread::scope(|s| {
        s.spawn(|| {
            main.rehome(marker());
            // SAFETY: a live handler.
            unsafe { handler.performEdit(1, 0.5) };
            assert_eq!(handler.off_context_calls().get(), 0, "the new main thread");
        });
    });
    // SAFETY: a live handler.
    unsafe { handler.performEdit(1, 0.5) };
    assert_eq!(handler.off_context_calls().get(), 1, "the old thread");
}
