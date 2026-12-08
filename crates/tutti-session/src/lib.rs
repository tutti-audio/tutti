#![doc = include_str!("../README.md")]
//! The tutti engine's API layer: the cross-crate composition.
//!
//! A [`Session`] is a graph (a `tutti-graph` editor, the nodes declared
//! into it by [`Session::patch`], their event feeds), its transport, and the
//! engine side it renders on, built by a [`SessionBuilder`]. Its type parameter is its
//! [`Clock`], what runs its blocks: [`Offline`] (the host pulls blocks with
//! [`Session::render`]), `DeviceClock` (`device`: a sound card's callback; the
//! `!Send` `Device` stays on the thread that opened it) or [`SystemClock`] (an
//! OS timer thread, for an app that plays MIDI); a call a clock cannot serve
//! is not a method of its session. One call, [`Session::update`], runs the
//! steps of a frame in [`PHASES`] order.
//!
//! ```
//! use tutti_buffers::MaxBlock;
//! use tutti_units::{Hz, SampleRate, Samples};
//! use tutti_buffers::ChannelLayout;
//! use tutti_buffers::InterleavedMut;
//! use tutti_graph_node::ForkByClone;
//! use tutti_nodes::testing::Osc;
//! use tutti_session::{MainOutput, Mention, NodeDecl, Session, WireStart};
//!
//! let mut s = Session::builder()
//!     .outputs_floor(ChannelLayout::MONO)
//!     .outputs(ChannelLayout::MONO).max_block(MaxBlock::of(Samples::new(512))).build()
//!     .unwrap();
//! s.patch((
//!     NodeDecl::new("osc", ForkByClone(Osc::sine(Hz::new(1_000.0)))),
//!     Mention::new("osc").connect(MainOutput),
//! ))
//! .unwrap();
//! s.update(); // commits the patch
//!
//! let mut block = vec![0.0f32; 512];
//! s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::MONO).unwrap());
//! assert!(block.iter().any(|&x| x > 0.9));
//! ```
//!
//! # The two loops
//!
//! The control thread owns the [`Session`]. Each frame it calls
//! [`Session::update`], which runs the [`Phase`]s of [`PHASES`] in order and
//! returns the [`SessionEvent`]s they raised: [`Phase::Collect`] lands what
//! the session's takes reported and frees what the audio thread retired,
//! [`Phase::Commit`] compiles and sends an edited graph, and the phases around
//! them serve plugins, modulation, MIDI and reclamation.
//!
//! The audio thread runs the other loop: every block it renders the newest
//! plan it has been handed, without waiting for the control thread.
//!
//! Between the two there are queues and no mutable state. A commit travels
//! to the audio thread over the editor's queue, retired values travel back
//! over its return queue, and a take's pump on the session's executor reports over a
//! channel that [`Phase::Collect`] drains. A [`Session::patch`] only stages
//! an edit, in the graph value the control thread holds; nothing reaches the audio
//! thread until an update's commit sends it.
//!
//! Like `tutti-graph`, every module is private: everything is
//! `tutti_session::Item`. The crate re-exports no crate whole (`cargo xtask check-session`).

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

#[macro_use]
mod tuples;
#[cfg(feature = "analyze")]
mod analyze;
mod apply;
mod background;
#[cfg(feature = "export")]
mod bounce;
mod builder;
#[cfg(feature = "plugin")]
mod bypass;
#[cfg(feature = "device")]
mod callback_size;
mod clock;
#[cfg(feature = "export")]
mod destination;
#[cfg(feature = "device")]
mod device;
#[cfg(feature = "plugin")]
mod editor;
mod error;
#[cfg(feature = "export")]
mod fork;
mod format;
#[cfg(feature = "soundfont")]
mod general_midi;
mod graph;
#[cfg(feature = "plugin")]
mod hang;
#[cfg(feature = "capture")]
mod input;
mod key;
#[cfg(any(feature = "capture", feature = "midi"))]
mod latency;
#[cfg(all(feature = "sampler", codec))]
mod load_audio;
#[cfg(feature = "soundfont")]
mod load_soundfont;
mod loaded;
#[cfg(feature = "midi")]
mod midi;
#[cfg(feature = "midi-hardware")]
mod midi_ci;
#[cfg(feature = "midi")]
mod midi_event;
#[cfg(feature = "midi")]
mod midi_follow;
#[cfg(feature = "midi")]
mod midi_held;
#[cfg(feature = "midi-hardware")]
mod midi_link;
#[cfg(feature = "midi")]
mod midi_load;
// Where UDP sockets exist and the feature is on; its twin is empty of them.
mod handled;
#[cfg(feature = "midi")]
#[cfg_attr(
    all(feature = "midi-network", not(target_arch = "wasm32")),
    path = "midi_network.rs"
)]
#[cfg_attr(
    not(all(feature = "midi-network", not(target_arch = "wasm32"))),
    path = "midi_network_none.rs"
)]
mod midi_network;
#[cfg(feature = "midi")]
mod midi_policy;
#[cfg(feature = "midi-hardware")]
mod midi_port;
#[cfg(all(feature = "midi", not(feature = "midi-hardware")))]
#[path = "midi_port_none.rs"]
mod midi_port;
#[cfg(feature = "midi")]
mod midi_record;
#[cfg(feature = "midi")]
mod midi_sink;
#[cfg(feature = "midi-hardware")]
mod midi_virtual;
mod modulation;
mod node_facts;
mod params;
mod patch;
mod peer;
#[cfg(any(feature = "plugin", feature = "midi-hardware"))]
mod peer_state;
#[cfg(feature = "plugin")]
mod plugin;
#[cfg(feature = "plugin")]
mod plugin_diagnostics;
#[cfg(feature = "plugin")]
mod plugin_params;
#[cfg(feature = "plugin")]
mod plugin_presets;
mod policy;
mod preroll;
#[cfg(feature = "record")]
mod recorder;
#[cfg(feature = "plugin")]
mod recovery;
mod rt_log;
#[cfg(feature = "sampler")]
mod sampler;
mod session;
#[cfg(all(feature = "analyze", feature = "sampler"))]
mod signal_windows;
#[cfg(any(feature = "capture", feature = "plugin"))]
mod single_use;
#[cfg(feature = "device")]
mod switch;
#[cfg(feature = "capture")]
mod take;
#[cfg(feature = "capture")]
mod take_writer;
#[cfg(all(feature = "midi", feature = "analyze"))]
mod transcribe;
mod transport_handle;
#[cfg(any(
    feature = "sampler",
    feature = "analyze",
    feature = "midi",
    feature = "soundfont",
    feature = "export"
))]
mod unblocked;
mod wire_ends;
#[cfg(feature = "midi")]
pub use wire_ends::MidiSync;
pub use wire_ends::{
    Chain, Click, Connected, FeedbackWires, InputEnd, MainChannel, Mention, OutputEnd, ToNode,
    ToOutput, WireEnd, WireStart, Wires,
};
mod value;
#[cfg(feature = "device")]
mod watch;

#[cfg(feature = "analyze")]
pub use analyze::{
    Analyze, AnalyzeError, Analyzer, AnalyzerError, Analyzing, Audio, AudioContext, AudioInput,
    MeterBindError,
};
pub use apply::Apply;

#[cfg(feature = "export")]
pub use bounce::{
    Bounce, BounceConfigError, BounceError, BounceHandle, BounceJob, BounceLatency, BounceRendered,
    BounceTail, Bounced, Bouncing, Destination, ExportClock, NoMainOutput, PrepareEdit,
    PreparedGraph, Range, Stem, StemGain, StemKey,
};
pub use builder::{BlockConfig, SessionBuilder, Workers, main_output_width};
#[cfg(feature = "device")]
pub use clock::DeviceClock;
pub use clock::{
    Clock, Offline, OfflineSession, RealTime, SessionFloat, SystemClock, SystemSession,
};
#[cfg(feature = "export")]
pub use destination::{ToMemory, ToSink};
#[cfg(feature = "device")]
pub use device::{
    Device, DeviceEvent, DeviceLatency, DeviceRestart, DeviceRestarted, LiveSession, RestartError,
    RestartOutcome,
};
#[cfg(feature = "plugin")]
pub use editor::{Editor, EditorCallError, Opened};
#[cfg(feature = "midi")]
pub use error::MidiError;
pub use error::{
    BackgroundWork, ConnectError, DeclarationError, Error, InletError, NoSuchNode, RemoveError,
    Result, SetRateError,
};
#[cfg(feature = "soundfont")]
pub use general_midi::GeneralMidi;
pub use graph::{
    Committed, Graph, LIVE_MAX_BLOCK, MainOutputReader, NotReopened, Reopened, ReplaceRefused,
};
#[cfg(feature = "capture")]
pub use input::{
    Capture, Input, InputConfig, InputDecl, InputFollowConfig, InputKind, InputOpener, OpenedInput,
};
pub use key::{
    BusInputPort, BusWire, ChannelEdge, ChannelWire, EventEdge, EventWire, InputPort, Key,
    MainBusWire, MainOutput, MainOutputDeclaration, MainSink, OutputPort, Removal, Weighted, Wire,
};
#[cfg(any(feature = "capture", feature = "midi"))]
pub use latency::{Start, TakeLatency, Trim};
#[cfg(all(feature = "sampler", codec))]
pub use load_audio::{AudioData, LoadAudio, LoadedAudio, LoadingAudio, Tier};
#[cfg(feature = "soundfont")]
pub use load_soundfont::{LoadSoundFont, LoadedSoundFont, LoadingSoundFont};
#[cfg(any(
    feature = "sampler",
    feature = "midi",
    feature = "soundfont",
    feature = "plugin"
))]
pub use loaded::LoadError;
#[cfg(feature = "midi")]
pub use midi::{Midi, MidiRouteRule, Stamping};
#[cfg(feature = "midi-hardware")]
pub use midi_ci::{
    ChannelProfile, ListedPeer, ListedProfile, ListedResource, PeFailure, PeerReply, ProfilePeer,
    ReportPeer, ResourcePeer, RestorePeerState, SavePeerState, Subscription, SubscriptionCause,
    SwitchRefusal, WholeProfile,
};
#[cfg(feature = "midi")]
pub use midi_follow::{
    ClockKind, ClockOffset, FollowClock, FollowKind, FollowMachineControl, FollowTempo,
    FollowedInput, UnfollowCause,
};
#[cfg(feature = "midi")]
pub use midi_held::HeldReader;
#[cfg(feature = "midi")]
pub use midi_load::{
    LoadMidi, LoadReport, LoadedMidi, LoadedTrack, LoadingMidi, NoCommonTimelineError, TrackError,
    Unplayed,
};
#[cfg(feature = "midi-hardware")]
pub use midi_port::{
    MidiInput, MidiInputInfo, MidiOpenError, MidiOutput, MidiOutputInfo, MidiPortError,
    OpenedMidiInput, OpenedMidiOutput, OpeningMidiInput, OpeningMidiOutput, PortCause,
};
pub use tutti_graph::{EventInputPort, EventOutputPort, EventTapPort};
#[cfg(any(
    feature = "sampler",
    feature = "analyze",
    feature = "midi",
    feature = "soundfont",
    feature = "export"
))]
pub use unblocked::{Unanswered, Unblocked};
// Everything public in the module: it has no items on a target with no sockets
// but `NetworkEvent`, which `MidiEvent` names.
#[cfg(feature = "sampler")]
pub use handled::Handled;
#[cfg(feature = "midi")]
pub use midi_event::MidiEvent;
#[cfg(feature = "midi-network")]
pub use midi_network::*;
#[cfg(feature = "midi")]
pub use midi_sink::{MidiSink, OpenMidiSink, SinkId};
#[cfg(feature = "midi-hardware")]
pub use midi_virtual::{
    OpenVirtualEndpoint, OpenedVirtualMidiInput, OpeningVirtualMidiInput, VirtualInputId,
    VirtualMidiInput,
};
pub use modulation::{AutomationTake, ModState, Problem};
pub use peer::{Peer, PeerError, PeerEvent, PeerResourceId, Presence, Resource, ResourceFact};
#[cfg(any(feature = "plugin", feature = "midi-hardware"))]
pub use peer_state::{OtherPeer, PeerState, SavedPeer};
#[cfg(feature = "plugin")]
pub use plugin::{
    AnyPlugin, IntoPeerError, LoadInProcess, LoadOutOfProcess, LoadPlugin, LoadedPlugin,
    LoadingPlugin, Plugin, PluginCall, PluginCause, PluginChange, PluginEvent, PluginHealth,
    PluginInfo, PluginInstance, PluginPorts, PortsRefusal, PresetStartError, SaveState, Saved,
    StateRestore, StateStartError, StateView, SwapPluginError,
};

// The plugin abilities `Plugin::facet` takes and answers with.
#[cfg(feature = "plugin")]
pub use tutti_plugin_host::{Ability, ClapTransportControl, Door, Facet};
#[cfg(feature = "plugin")]
pub use tutti_plugin_types::{AbilityId, Absent, TransportRequest};

#[cfg(feature = "plugin")]
use hang::HangDetector;
#[cfg(feature = "plugin")]
pub use hang::HangPolicy;
#[cfg(feature = "midi")]
pub use midi_policy::{MidiPolicy, MidiPolicyError, MidiPolicyKind, NoHardware};
pub use node_facts::NodeFacts;
#[cfg(feature = "midi-network")]
pub use patch::PeerEnd;
pub use patch::{
    AudioFeed, AutomateDecl, ChannelEnds, Declarations, End, Ends, EventInletDecl, GainEnd,
    InletDecl, IntoPatch, KeyError, MixEnd, ModEnd, ModProblem, Modulation, ModulatorDecl,
    NodeDecl, Owner, ParamEnd, PatchTarget, RangeDecl, Section, SessionEnd, WireEnds,
};
#[cfg(feature = "midi")]
pub use patch::{InstrumentDecl, MidiRoutes, RouteSource};
#[cfg(feature = "plugin")]
pub use patch::{PluginDecl, PluginParamEnd};
#[cfg(feature = "plugin")]
pub use plugin_diagnostics::{Diagnostics, LatencyReading, PluginBuses};
#[cfg(feature = "plugin")]
pub use plugin_params::{PluginParam, PluginParams};
#[cfg(feature = "plugin")]
pub use plugin_presets::{ListedPreset, PluginPresets};
pub use policy::{DimTargets, OutputPolicy, OutputPolicyError, OutputTargets, Policy};
pub use preroll::PrerollTable;
#[cfg(feature = "record")]
pub use recorder::{FinalizeError, PumpLoop, PumpLoopError, PumpPass};
#[cfg(feature = "plugin")]
pub use recovery::{
    GiveUp, PortCounts, Recovery, RecoveryAction, RecoveryEvent, RecoveryFailure, RecoveryPolicy,
    ReloadCause,
};
#[cfg(feature = "sampler")]
pub use sampler::{OpenStream, OpenStreamError, OpenedStream, OpeningStream, SamplerError};
#[cfg(feature = "midi")]
pub use session::LeaseError;
#[cfg(feature = "plugin")]
pub use session::PluginPatchError;
pub use session::{
    AppKey, EventTapEnd, InletLeaseError, MainOutputTopologyStatus, ModTargetError, PHASES,
    PatchError, Patched, Phase, PhaseCx, Session, SessionEvent, TapEndError,
};
#[cfg(all(feature = "analyze", feature = "sampler"))]
pub use signal_windows::windows_from_signal;
#[cfg(feature = "device")]
pub use switch::ClockError;
#[cfg(feature = "capture")]
pub use take::{
    Armed, CountIn, Finishing, InFlight, Punch, PunchError, Record, Recorded, Rolling, Take,
    TakeEnd, TakeError, TakePlacement, Window,
};
#[cfg(all(feature = "midi", feature = "analyze"))]
pub use transcribe::{LevelVelocity, NoteCents, NoteMapping, clip_from_notes, harmony_from_chords};
pub use transport_handle::TransportHandle;
#[cfg(any(feature = "record", feature = "export"))]
pub use tutti_dsp::DitherShape;
pub use tutti_engine::{BlockDates, OutputPlacement, Playhead};
#[cfg(feature = "export")]
pub use tutti_export::{
    BufferKey, Done, DoneError, EventLossPolicy, FileKey, Normalize, Outcome, Progress, Stage,
    Written,
};
pub use tutti_graph::{BusError, BusOutputPort, MissingSource};
pub use tutti_graph::{CloseError, CommitError, EventCapacity, NodeMode, PassError, Stamp};
pub use tutti_graph_node::{Buses, HasParam, HasParams, ParamValue, Scalar};
pub use tutti_graph_node::{Mask, Wired, WiredTag};
#[cfg(feature = "capture")]
pub use tutti_timeline::TakeId;
#[cfg(feature = "midi")]
pub use tutti_ump::{MidiChannel, MidiGroup};
#[cfg(feature = "midi-hardware")]
pub use value::Mpe11Kind;
pub use value::{
    AnyAssign, AnyTarget, AppliedReading, Assign, AutomationTarget, ClickTargets, ClickVolumeKind,
    CurveKind, DepthKind, DimEngagedKind, DimGainKind, Effective, GainKind, GainTargetError, Info,
    IntoAssign, IntoRead, LoopKind, MeterKind, MixKind, ModeKind, Modify, Modulatable,
    OutputGainKind, OutputMuteKind, OutputPolicyKind, OutputSoloKind, ParamTarget, PolarityKind,
    RangeTarget, Reading, ScalarTarget, SetRefusal, SettingTarget, SlotKind, SlotTarget, Target,
    TargetInfo, TempoKind, TimecodeKind, Tracked, ValueError, ValueErrorKind, Values,
};
pub use value::{
    Change, ChangedBy, EditLog, EditMark, Gesture, GestureId, GestureState, IntoTargets,
    IntoWatched, SavedValues, Watchable, Watcher,
};
#[cfg(feature = "plugin")]
pub use value::{
    MidiMap, PluginAutomationModeKind, PluginMidiMapTarget, PluginParamRefusal, PluginParamTarget,
    PluginTrackInfoKind, PluginUnit, UnitError,
};
#[cfg(feature = "midi")]
pub use value::{MpeModeKind, OutputLatencyKind};
#[cfg(feature = "device")]
pub use watch::{Backoff, DevicePolicy, DeviceWatch, Follow, FollowEvent};
