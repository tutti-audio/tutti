//! A hosted plugin's diagnostics and buses: the counts and
//! figures a host shows, whichever hosting runs the plugin, and the graph's bus
//! handles for wiring it.
//!
//! CLAP over the reference plugin in a real `plugin-server` (an aux bus needs
//! its aux-bus port layout; the server's pid and its termination); VST2 over
//! the reference plugin in process (a count that is the same figure in both
//! hostings: lost MIDI).

use crate::loading::OpenPlugin as _;
use crate::loading::Spec;
use tutti_buffers::InterleavedMut;
use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_plugin_types::PluginRef;
use tutti_session::{MainOutput, Mention, PluginDecl, Session, WireStart as _};
use tutti_units::{Latency, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 512;

fn offline() -> Session {
    Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds")
}

fn render_block(s: &mut Session) {
    let mut out = vec![0.0f32; BLOCK * 2];
    s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
}

#[cfg(feature = "clap")]
mod clap {
    use super::*;
    use crate::support::clap_probe;
    use tutti_graph::BusError;
    use tutti_graph_node::ForkByClone;
    use tutti_nodes::testing::Const;
    use tutti_session::{AnyPlugin, Key, LoadedPlugin, NodeDecl};
    use tutti_session::{ConnectError, PatchError, SessionEvent};

    /// The reference plugin loaded in a session, declared nowhere.
    fn open(layout: Option<&str>) -> (Session, LoadedPlugin) {
        // The plugin's file is probed before its variables are set.
        crate::loading::prime(&PluginRef::file(clap_probe()));
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        if let Some(layout) = layout {
            tutti_fixtures::set_env("TUTTI_CLAP_PROBE_PORT_LAYOUT", layout);
        }
        let s = offline();
        let loaded = s
            .open_plugin(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(clap_probe())),
            )
            .expect("the reference CLAP plugin loads");
        (s, loaded)
    }

    /// The plugin declared under `"plugin"` and wired to the main output.
    fn on_main(s: &mut Session, loaded: &LoadedPlugin) -> Key<AnyPlugin> {
        s.patch((
            PluginDecl::new("plugin", loaded.clone()),
            Mention::new("plugin").connect(MainOutput),
        ))
        .expect("declares");
        let _ = s.update();
        s.plugin_key(&"plugin").expect("declared")
    }

    fn loaded(layout: Option<&str>) -> (Session, Key<AnyPlugin>) {
        let (mut s, loaded) = open(layout);
        let node = on_main(&mut s, &loaded);
        (s, node)
    }

    /// **A plugin's buses are the graph's bus handles.** The probe with a mono aux
    /// input beside its stereo main: `main_input` is bus 0 and the aux input is
    /// bus 1 through `input(1)`,
    /// the same handle `key.bus_input(1)` names; the output buses likewise; a
    /// source's bus connects into it and the commit is accepted; a bus the
    /// plugin lacks is not a handle and the patch refuses it as a bus the node
    /// does not declare. (The edge itself is pinned in-crate by
    /// `wiring_tests`.)
    #[test]
    fn the_buses_handle_names_the_bus_a_wire_reached() {
        let (mut s, loaded) = open(Some("1"));
        let kick_into = |bus: u8| {
            (
                PluginDecl::new("plugin", loaded.clone()),
                NodeDecl::new("kick", ForkByClone(Const::mono(0.5))),
                Mention::new("kick")
                    .bus_output(0)
                    .connect(Mention::new("plugin").bus_input(bus)),
            )
        };
        let refused = s.patch(kick_into(2)).unwrap_err();
        assert!(
            matches!(
                refused,
                PatchError::Wire {
                    cause: ConnectError::Bus(BusError::NoSuchBus { .. }),
                    ..
                }
            ),
            "a bus past the plugin's own is no input: {refused:?}"
        );
        s.patch(kick_into(1))
            .expect("a mono source feeds the mono aux input");
        let events = s.update();
        assert!(
            events.iter().any(|e| matches!(e, SessionEvent::Committed))
                && !events
                    .iter()
                    .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
            "the aux wire commits: {events:?}"
        );
        let key = s.plugin_key(&"plugin").expect("declared");
        let buses = s.plugin_view(key).unwrap().buses();
        assert_eq!(buses.main_input(), Some(key.bus_input(0)));
        assert_eq!(buses.input(1), Some(key.bus_input(1)));
        assert_eq!(buses.output(0), Some(key.bus_output(0)));
        assert_eq!(buses.output(1), Some(key.bus_output(1)));
        assert_eq!((buses.input_count(), buses.output_count()), (2, 2));
        assert_eq!(buses.output(2), None);
        assert_eq!(buses.input(2), None);
    }

    /// A plugin with one bus per side has no second input, and its main bus is 0.
    #[test]
    fn a_plugin_with_one_input_bus_has_no_second_input() {
        let (s, node) = loaded(None);
        let buses = s.plugin_view(node).unwrap().buses();
        assert!(buses.input(1).is_none());
        assert!(buses.main_input().is_some());
        assert_eq!(buses.input_count(), 1);
    }

    /// **The server is named, its termination is the plugin's death, and its
    /// process ends.** `server_pid` is a live process; `terminate(Hung { .. })` ends it,
    /// and the view reads `Died` with the cause `Terminated { reason: Hung }`.
    #[cfg(target_os = "linux")]
    #[test]
    fn terminate_ends_the_server_and_the_plugin_reads_died() {
        use tutti_plugin_types::{PluginFailure, TerminationReason};
        use tutti_session::PluginHealth;

        let (mut s, node) = loaded(None);
        let pid = s
            .plugin_view(node)
            .unwrap()
            .diagnostics()
            .server_pid()
            .expect("an out-of-process plugin has a server");
        assert!(
            std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the server is a live process"
        );

        s.plugin_view(node)
            .unwrap()
            .diagnostics()
            .terminate(TerminationReason::Hung {
                blocks: 16,
                held: std::time::Duration::from_secs(5),
            });

        let mut died = None;
        tutti_fixtures::wait_until(
            "the plugin to read Died",
            tutti_fixtures::HANG_GUARD,
            || {
                if let PluginHealth::Died { cause } = s.plugin_view(node).unwrap().health() {
                    died = Some(cause);
                    return true;
                }
                render_block(&mut s);
                false
            },
        );
        let cause = died.expect("the wait ended on Died");
        assert!(
            matches!(
                cause,
                PluginFailure::Terminated {
                    reason: TerminationReason::Hung { .. }
                }
            ),
            "{cause:?}"
        );
    }

    /// **A plugin's latency is one reading of three figures.** Served, the
    /// plugin's own is the probe's report, the hosting's is the one chunk its
    /// pipeline holds, and the graph compensates their sum, none of it past
    /// the limit. The tail is the probe's `clap.tail`. (A report that moves is
    /// `plugin_latency.rs`'s.)
    ///
    /// Spec: tutti.timing.model#1, tutti.timing.read#1
    #[test]
    fn a_latency_reading_is_the_plugins_the_hostings_and_the_graphs() {
        let (s, node) = loaded(None);
        let diag = s.plugin_view(node).unwrap().diagnostics();
        let own = tutti_clap_test_plugin::REPORTED_LATENCY_SAMPLES as usize;
        let reading = diag.latency_reading();
        assert_eq!(reading.plugin, Latency::new(Samples::new(own)));
        assert_eq!(reading.hosting, Latency::new(Samples::new(BLOCK)));
        assert_eq!(reading.compensated, Latency::new(Samples::new(own + BLOCK)));
        assert!(!reading.past_limit);
        assert_eq!(
            diag.tail(),
            tutti_units::Tail::Finite(Samples::new(8191)),
            "the tail the probe's `clap.tail` reports, as the graph holds it"
        );
    }
}

#[cfg(feature = "vst2")]
mod vst2 {
    use super::*;

    use crate::loading::LoadKeyed as _;
    use tutti_fixtures::midi;
    use tutti_graph::EventCapacity;
    use tutti_session::EventInletDecl;
    use tutti_ump::MidiChannel;
    use tutti_units::Losses;

    /// **A plugin's latency is one reading of three figures, in process too.**
    /// The probe declares 90 frames; the reading's plugin figure is read through
    /// the node's lent cell, there is no pipeline so the hosting adds nothing,
    /// and the graph compensates the plugin's figure.
    ///
    /// Spec: tutti.timing.model#1, tutti.timing.read#1
    #[test]
    fn a_latency_reading_is_the_plugins_the_hostings_and_the_graphs() {
        const OWN: usize = 90;
        let mut env = tutti_fixtures::ScopedEnv::new();
        env.set("TUTTI_VST2_PROBE_LATENCY", OWN.to_string());
        let mut s = offline();
        let (_plugin, node) = s
            .load_plugin_keyed(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(tutti_fixtures::vst2_probe().to_path_buf())),
                "fx",
            )
            .expect("the in-process VST2 loads");
        let _ = s.update();
        let reading = s.plugin_view(node).unwrap().diagnostics().latency_reading();
        assert_eq!(reading.plugin, Latency::new(Samples::new(OWN)));
        assert_eq!(reading.hosting, Latency::ZERO);
        assert_eq!(reading.compensated, Latency::new(Samples::new(OWN)));
        assert!(!reading.past_limit);
    }

    /// **MIDI past the plugin node's declared input bound is the graph's dropped
    /// events, not the plugin's loss.** A block with 300 notes is cut by the
    /// graph to the bound (`MIDI_STACK_BOUND`, 256) before the plugin runs: the
    /// 44 past it are reported once as `EventsDropped` at the node with no
    /// port, the plugin's own `losses()` stay empty, and a block within the
    /// bound drops nothing more. The same view reports a plugin that runs in
    /// this process with no server and no pipeline.
    #[test]
    fn midi_past_the_nodes_input_bound_is_reported_as_dropped_events() {
        use tutti_session::SessionEvent;
        let mut s = offline();
        let loaded = s
            .open_plugin(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(tutti_fixtures::vst2_probe().to_path_buf())),
            )
            .expect("the in-process VST2 loads");
        s.patch((
            PluginDecl::new("vst2", loaded),
            Mention::new("vst2").connect(MainOutput),
            EventInletDecl::new("inlet", EventCapacity::of(512)),
            Mention::new("inlet")
                .event_output(0)
                .connect(Mention::new("vst2").event_input(0)),
        ))
        .expect("declares");
        let node = s.plugin_key(&"vst2").expect("declared");
        let mut writer = s.event_inlet_writer(&"inlet").expect("an event inlet");
        let _ = s.update();

        let diag = || s.plugin_view(node).unwrap().diagnostics();
        let losses = || s.plugin_view(node).unwrap().losses();
        assert_eq!(losses(), Losses::NONE, "nothing sent yet");
        assert_eq!(diag().server_pid(), None, "no server in process");
        assert_eq!(
            diag().chunks().missed,
            tutti_units::Chunks::ZERO,
            "no pipeline in process"
        );
        assert!(diag().follows_project_meter());
        assert_eq!(
            diag().tail(),
            tutti_units::Tail::None,
            "the VST2 probe reports no tail"
        );

        let notes =
            |n: usize| (0..n).map(|i| midi::note_on(MidiChannel::FIRST, (i % 128) as u8, 0xFFFF));
        let cut = 300 - u64::from(tutti_plugin_types::MIDI_STACK_BOUND.get());
        let dropped = |events: Vec<SessionEvent>| {
            events
                .into_iter()
                .filter_map(|e| match e {
                    SessionEvent::EventsDropped {
                        key: "vst2",
                        port: None,
                        count,
                        ..
                    } => Some(count),
                    _ => None,
                })
                .sum::<u64>()
        };
        writer.push_all(notes(300).map(|n| (tutti_session::Stamp::NextBlock, n)));
        render_block(&mut s);
        assert_eq!(dropped(s.update()), cut, "the graph's cut, reported once");
        assert_eq!(
            s.plugin_view(node).unwrap().losses(),
            Losses::NONE,
            "not the plugin's loss"
        );
        writer.push_all(notes(10).map(|n| (tutti_session::Stamp::NextBlock, n)));
        render_block(&mut s);
        assert_eq!(
            dropped(s.update()),
            0,
            "a block within the bound drops nothing"
        );
        assert_eq!(s.plugin_view(node).unwrap().losses(), Losses::NONE);
    }
}
