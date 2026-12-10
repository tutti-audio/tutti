#![doc = include_str!("../README.md")]
//! The Tutti real-time audio engine behind one dependency.
//!
//! Tutti is a set of focused crates: a graph compiler and executor, a transport,
//! a device layer, DSP nodes, samplers and synths, MIDI, plugin hosting, offline
//! export. This crate names the part an application uses, and cargo features turn
//! subsystems on. A program that wires the pieces itself (a backend that drives
//! an engine per block, a node library, a codec tool) depends on the crate that
//! owns them.
//!
//! ```toml
//! [dependencies]
//! tutti = { version = "0.0.1", features = ["device", "decode-wav"] }
//! ```
//!
//! ## Quick start
//!
//! A [`Session`] holds a graph, its transport and the engine that renders it. An
//! offline session needs no device: [`Session::render`] does what the audio
//! callback does once per buffer.
//!
//! ```rust
//! use tutti::modulation::LfoShape;
//! use tutti::nodes::LfoConfig;
//! use tutti::{ChannelLayout, Hz, InterleavedMut, MainOutput, Mention, NodeDecl, SampleRate, Session, SessionEvent};
//!
//! let mut session = Session::builder().sample_rate(SampleRate::SR_48K).build().expect("a session builds");
//!
//! // A 440 Hz sine into the session's output, declared as one patch.
//! session
//!     .patch((
//!         NodeDecl::new("tone", LfoConfig::new(LfoShape::Sine).rate(Hz::new(440.0))),
//!         Mention::new("tone").connect(MainOutput),
//!     ))
//!     .expect("both ends exist");
//!
//! // An update commits the patch; it lands at the start of the next block, and
//! // reports the plan it sent, and a fault or a dropout, as events.
//! let events = session.update();
//! assert!(matches!(events.as_slice(), [SessionEvent::Committed]), "one plan sent");
//!
//! // One interleaved stereo block.
//! let mut out = vec![0.0f32; 256 * 2];
//! session.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
//! assert!(out.iter().any(|&s| s != 0.0), "the sine is audible");
//! ```
//!
//! To play through a sound card, turn on `device` and build a
//! `SessionBuilder::<DeviceClock>`: it opens the device and builds the graph at
//! the rate the device reports, and hands back a `LiveSession`, the `Session` on
//! the sound card's clock (dropping it stops the stream).
//! `examples/headless_engine.rs` plays a tone in under twenty lines. To write a
//! file instead, turn on `export` and bounce the session: a `Bounce` names a
//! range and a main output, and optionally stems, and `Session::bounce` renders it
//! (`examples/headless_export.rs`). `examples/song_bounce.rs` is the whole common
//! path from one `use tutti::{..}`: a placed sample into a filter into a
//! reverb, an LFO on the cutoff, `Session::play`, and eight beats bounced to a
//! WAV, with `?` through the one `tutti::Error`.
//!
//! ## Where a name lives
//!
//! Every item is reachable at one path. What an application writes is at the
//! crate's root, so one `use tutti::{Session, SessionEvent, MainOutput, Samples};`
//! covers a program: the root is the shrink-only list `xtask/umbrella-root.txt`, held
//! by `cargo xtask check-umbrella`, and a name joins it when a program writes it. The
//! rest is in a module that groups it by what it is, each item listed by name:
//!
//! | module | what it holds | feature |
//! |---|---|---|
//! | `tutti::nodes` | the node catalogue an app names: oscillators, filters, delays, dynamics, reverbs, mixing, panners, automation lanes, with their configs, nodes, enums and errors | always |
//! | `tutti::nodes::kernel` | writing a node over the kernels: `Kernel`, `KernelNode`, each node's kernel, control set and controls | always |
//! | `tutti::dsp` | the algorithms the nodes are built from: filters and their designs, banks, envelopes, delay lines, convolvers | always |
//! | `tutti::types` | the unit vocabulary and edge traits not at the root: `Moment`, `Note`, `Param`, `Tail`, `Latency`, `Source`, `Sink`, `Pull`, `PushError`, layouts, channel folds | always |
//! | `tutti::tempo` | the project's tempo map and the pieces it is built from | always |
//! | `tutti::graph` | what a node author names: `Node`, `Shape`, `Io`, `Prepare`, `Env`, `ForkByClone`, `Unforkable`, `declare_params!`; the taps, inlets and transport values a session hands out (`TapId`, `InletNode`, `NodeMode`, `LoopRegion`) | always |
//! | `tutti::session` | the session's host plumbing: phases, recovery, main-thread plugin sessions, the value targets and readings (`Assign`, `Reading`, the `*Kind` markers), the wiring ends and declarations a patch is built from, handles and errors a host reads | `session` |
//! | `tutti::midi` | the common MIDI path: files, messages, keys, routes, devices, profiles | `midi` |
//! | `tutti::codec` | audio file settings: `Spec`, `FlacLevel`, `IntPcm`, `IntDepth`, `AnyWave` and the decode errors | `codec` |
//! | `tutti::sampler` | sample playback voices and loops | `sampler` |
//! | `tutti::measure` | the analyses `Session::analyze` runs: loudness, peaks, silence, onsets, spectrum, chroma, the vectorscope, notes, pitch, tempo, beats, chords, key, alignment | `analyze` |
//! | `tutti::modulation` | modulation sources, curves and their errors | always |
//! | `tutti::polysynth` | the polyphonic synth node and its configs | `synth` |
//! | `tutti::voicing` | the note logic instruments are played by | `synth` |
//! | `tutti::soundfont` | the SoundFont playback node and its config | `soundfont` |
//! | `tutti::plugin` | hosting settings, the main-thread proof, the plugin catalog and the state, preset and failure types a plugin call reports | `plugin` + a format |
//!
//! `cargo xtask check-umbrella` holds the rule: no crate is re-exported whole,
//! and no item is exported twice.
//! Every type in the signature of an exported item is nameable somewhere in the
//! umbrella, not necessarily at the root, bar the internals of the engine, the
//! graph compiler and the plugin host that a few items still name;
//! `cargo xtask umbrella-api` lists them for their owners.
//!
//! ## Features
//!
//! `session` is on by default.
//!
//! - `full` — everything below except `jack` and the plugin features.
//! - `device` — the sound card: `SessionBuilder::<DeviceClock>`, `AudioHost`,
//!   `DeviceId`. Off by default so an offline render, a CI job or a server builds
//!   without ALSA or CoreAudio headers.
//! - `jack` — JACK output through `tutti-cpal` (links libjack; implies `device`).
//! - `decode-wav`, `decode-aiff`, `decode-flac`, `decode-mp3`, `decode-ogg` — audio file decoders (each implies `codec` and
//!   turns on the same decoder in `tutti-codec`; a sampler decodes through it).
//! - `encode-wav`, `encode-flac`, `encode-aiff` — the encoders
//!   a `Format` names (each implies `codec`; none implies `export`).
//! - `codec` — `tutti::codec`, `Wave`. Implied by every decode and encode feature.
//! - `record` — the session's pump loop, device-free. Implied by `capture`.
//! - `capture` — live audio input from the sound card: `Session::open_input`, `InputDecl`, takes, mic capture
//!   (implies `device` and `record`).
//! - `export` — `Bounce` and its results (implies `encode-wav`).
//! - `midi` — `tutti::midi`. `crates/tutti/examples/midi_all.rs` uses every piece together, offline.
//! - `midi-hardware` — OS MIDI I/O in `tutti::midi`, Web MIDI in the browser (implies `midi`).
//! - `midi-network` — Network MIDI 2.0 in `tutti::midi::network` (implies `midi`; not on the web).
//! - `synth`, `soundfont`, `sampler` — the matching module.
//!   `synth` and `soundfont` imply `midi`; `sampler` implies no decoder.
//! - `analyze` — `Session::analyze` and `tutti::measure` (implies `session`).
//! - `plugin` — `tutti::plugin` (implies `midi`), with one or more formats:
//!   `vst2`, `vst3`, `clap`, `au`. Each format links its SDK, which is why none
//!   is in `full`. The out-of-process plugin server is a separate binary,
//!   `tutti-plugin-server`, built on its own.
//!
//! ## This crate holds no code
//!
//! Every item is a `pub use` of another crate, and the crate's own test enforces
//! it. A convenience constructor or wrapper belongs in the crate that owns the
//! thing it wires, where it is available to every consumer.
#![deny(missing_docs)]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// --- the application's names, at the root ----------------------------------
//
// What a program writes, listed here by name, so it imports from one place:
// `use tutti::{Session, SessionEvent, MainOutput, Samples};`. There is no prelude and
// no glob. A name is here when an example, the book or a test writes it, or when a
// program authors a binding or signature over it; the host plumbing and the types
// only a signature reaches are in the modules below. Each group is behind the feature
// that gates it. `xtask/umbrella-root.txt` lists the names, and `check-umbrella` holds
// the list. A name here is in no module below. `Result`, `Sample` and `Unit` are not
// here: each would shadow a name a program already has.

#[cfg(feature = "codec")]
pub use tutti_buffers::Wave;
pub use tutti_buffers::{ChannelLayout, ChannelTopology, Interleaved, InterleavedMut, MaxBlock};
#[cfg(feature = "codec")]
pub use tutti_codec::{Format, Pcm};
pub use tutti_graph::{EventCapacity, Stamp, TapReader};
pub use tutti_music::{Meter, MeterMap};
#[cfg(feature = "plugin")]
pub use tutti_plugin_db::Catalog;
#[cfg(feature = "plugin")]
pub use tutti_plugin_types::{PluginRef, StateUse};
#[cfg(all(feature = "session", feature = "export"))]
pub use tutti_session::{Bounce, Range, ToMemory, Written};
#[cfg(feature = "session")]
pub use tutti_session::{
    Declarations, Error, Key, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session,
    SessionEvent, Target, Wires,
};
#[cfg(all(feature = "session", feature = "plugin"))]
pub use tutti_session::{
    LoadPlugin, LoadedPlugin, PeerState, PluginDecl, PluginEvent, Saved, SavedPeer,
};
pub use tutti_timeline::{MotionCommand, TransportCommand};
pub use tutti_units::{
    Amplitude, At, BarNumber, Beat, Bipolar, Bpm, Cents, Db, Frame, Hz, ParamId, Q, SampleRate,
    Samples, Seconds,
};
// What a bounce writes a file with.
#[cfg(any(
    feature = "encode-wav",
    feature = "encode-flac",
    feature = "encode-aiff"
))]
pub use tutti_codec::{Encoding, ToFile};

// --- the modules ------------------------------------------------------------

/// The node catalogue (`tutti-nodes`) an application names: each node's `*Config`
/// and `*Node`, the value, range and enum types a config takes, and each config's
/// `*Error`. A node is declared with a `NodeDecl` and inserted by `Session::patch`. The algorithms
/// behind the nodes are in `tutti::dsp`, and what a node author writes a node over is
/// in `tutti::nodes::kernel`.
///
/// A linear-phase equalizer from bands, designed in `tutti::dsp` and run by a node:
///
/// ```
/// use tutti::dsp::{LinearPhaseDesign, MatchedBell, Tilt};
/// use tutti::nodes::{ConvolverConfig, ConvolverNode, ConvolverPaths};
/// use tutti::{ChannelTopology, Db, Hz, Q, SampleRate};
///
/// let rate = SampleRate::SR_48K;
/// let bands = [
///     MatchedBell::new(Q::new(1.0), Db::new(6.0)).design(Hz::new(1_000.0), rate).unwrap(),
///     Tilt::new(Db::new(-3.0)).design(Hz::new(4_000.0), rate).unwrap(),
/// ];
/// let fir = LinearPhaseDesign::new(Hz::new(100.0)).design(rate, &bands).unwrap();
/// let latency = 512 + (fir.len().get() - 1) / 2;
/// let node = ConvolverNode::<f32>::from(ConvolverConfig::new(
///     ConvolverPaths::fir(ChannelTopology::STEREO, std::sync::Arc::new(fir)).unwrap(),
/// ));
/// assert_eq!(node.latency_samples().get(), latency);
/// ```
pub mod nodes {
    pub use tutti_nodes::automation::{
        AutomationLaneConfig, AutomationLaneNode, AutomationRecorder, ControlLaneNode, ForeignLane,
        ForeignLaneConfig, LaneKind, PortLane, RecordMode, RecordingConfig, Trajectory,
        UnitLaneConfig,
    };
    pub use tutti_nodes::{
        AdditiveConfig, AdditiveNode, AmbisonicDecoderConfig, AmbisonicDecoderNode,
        AmbisonicEncoderConfig, AmbisonicEncoderNode, AmbisonicRotatorConfig, AmbisonicRotatorNode,
        Antialiasing, AutoPanConfig, AutoPanNode, BAND_PARAMS, BellFilterConfig, BellFilterNode,
        BitCrusherConfig, BitCrusherNode, BrickwallLimiterConfig, BrickwallLimiterNode,
        BusStripConfig, BusStripNode, ChannelOutOfRange, ChannelTimes, ChannelTimesError,
        ClickConfig, ClickLevel, ClickLevelError, ClickNode, ClickNodeConfig, ClickSettings,
        ClickState, CombFilterConfig, CombFilterNode, CompressorConfig, CompressorNode,
        ConvolverConfig, ConvolverError, ConvolverNode, ConvolverPaths, CrossoverConfig,
        CrossoverError, CrossoverNode, CutAlignment, CutFilterConfig, CutFilterNode,
        DcBlockerConfig, DcBlockerNode, Decoding, DecorrelatorConfig, DecorrelatorNode,
        DelayConfig, DelayLayout, DelayLayoutBuilder, DelayLayoutError, DelayNode,
        DiodeClipperConfig, DiodeClipperNode, DistanceConfig, DistanceNode, DistortionConfig,
        DistortionNode, DynamicEqConfig, DynamicEqNode, DynamicMode, EarlyReflectionsConfig,
        EarlyReflectionsNode, EnvelopeFilterConfig, EnvelopeFilterNode, EnvelopeFollowerConfig,
        EnvelopeFollowerNode, EqBandConfig, EqBandNode, FdnConfig, FdnLayout, FdnNode,
        FeedbackRouting, FeedbackRoutingBuilder, FeedbackRoutingError, FmConfig, FmNode,
        FreeverbConfig, FreeverbNode, FrequencyShifterConfig, FrequencyShifterNode, GateConfig,
        GateNode, GranularConfig, GranularError, GranularNode, GranularSource, GraphicBands,
        GraphicEqConfig, GraphicEqNode, HrtfBinauralConfig, HrtfBinauralNode, HysteresisConfig,
        HysteresisNode, ImpulseResponses, InletFollowConfig, InletFollowControls, InletFollowNode,
        InterpolationMode, IrLayout, KarplusStrongConfig, KarplusStrongNode, KeySource,
        LadderFilterConfig, LadderFilterNode, LadderType, LevellerConfig, LevellerNode, LfoConfig,
        LfoNode, LfoSync, LimiterConfig, LimiterNode, MatrixLayout, MetronomeMode, MidSideConfig,
        MidSideNode, ModDelayConfig, ModDelayLayout, ModDelayLayoutBuilder, ModDelayNode,
        ModalBankConfig, ModalBankNode, MultibandBands, MultibandCompressorConfig,
        MultibandCompressorNode, NoiseColour, NoiseConfig, NoiseNode, NoteEnvelopeConfig,
        NoteEnvelopeNode, NoteTimes, NoteTimesError, OscillatorConfig, OscillatorNode,
        OscillatorWave, PanLaw, PhaserConfig, PhaserNode, PitchShifterConfig, PitchShifterNode,
        PlateReverbConfig, PlateReverbNode, PolarityConfig, PolarityError, PolarityNode,
        RingModConfig, RingModNode, SOURCE_EVENT_CAPACITY, SecondOrderShape, ShapeKind,
        ShimmerConfig, ShimmerLayout, ShimmerNode, SourceNode, SourcePorts, SpringLayout,
        SpringReverbConfig, SpringReverbNode, SpringStages, SpringStagesError, Stages, StagesError,
        Stagger, StaggerError, StereoWidthConfig, StereoWidthNode, SvfFilterConfig, SvfFilterNode,
        SvfType, Sweep, SweepBuilder, SweepError, SweepRange, SweepRangeError, TiltFilterConfig,
        TiltFilterNode, TransientShaperConfig, TransientShaperNode, TremoloConfig, TremoloNode,
        TubeStageConfig, TubeStageNode, VbapPannerConfig, VbapPannerNode, WaveguideStringConfig,
        WaveguideStringNode, Waveshape, WavetableConfig, WavetableNode,
    };

    /// Writing a node over the kernels (`tutti-nodes`): the `Kernel` and `KernelNode`
    /// that adapt a kernel to the graph, each node's `*Kernel`, its `*Set` of controls
    /// and `*Controls` handle, and the `HasControl` and `Control*` traits that connect
    /// them. An application that only inserts nodes does not name these.
    pub mod kernel {
        pub use tutti_nodes::automation::{ForeignLaneControls, LaneControls};
        pub use tutti_nodes::{
            AdditiveKernel, AdditiveSet, AmbisonicDecoderKernel, AmbisonicDecoderSet,
            AmbisonicEncoderKernel, AmbisonicRotatorKernel, AutoPanControls, AutoPanKernel,
            AutoPanSet, BellFilterControls, BellFilterKernel, BellFilterSet, BitCrusherControls,
            BitCrusherKernel, BitCrusherSet, BrickwallKernel, BrickwallSet, CombFilterKernel,
            CombFilterSet, CompressorControls, CompressorKernel, CompressorSet, Control,
            ControlRead, ControlSet, ControlSignals, ControlValid, CrossoverControls,
            CrossoverKernel, CrossoverSet, CutFilterControls, CutFilterKernel, CutFilterSet,
            DcBlockerControls, DcBlockerKernel, DcBlockerSet, DecorrelatorKernel, DelayControls,
            DelayKernel, DelaySet, DiodeClipperControls, DiodeClipperKernel, DiodeClipperSet,
            DirectionSet, DistanceKernel, DistanceSet, DistortionKernel, DistortionSet,
            DynamicEqControls, DynamicEqKernel, DynamicEqSet, EarlyReflectionsKernel,
            EnvelopeFilterControls, EnvelopeFilterKernel, EnvelopeFilterSet, EqControls, EqKernel,
            FdnControls, FdnKernel, FdnKind, FdnNodeControls, FdnSet, FmKernel, FmSet,
            FreeverbControls, FreeverbKernel, FreeverbSet, FreezeControls, FrequencyShifterKernel,
            FrequencyShifterSet, GateControls, GateKernel, GateSet, GraphicEqControls,
            GraphicEqKernel, GraphicEqSet, HasControl, HysteresisControls, HysteresisKernel,
            HysteresisSet, KarplusStrongKernel, KarplusStrongSet, Kernel, KernelConfig, KernelNode,
            LadderControls, LadderKernel, LadderSet, LevellerControls, LevellerKernel, LevellerSet,
            LimiterControls, LimiterKernel, LimiterSet, ModDelayControls, ModDelayKernel,
            ModDelaySet, ModalBankKernel, ModalBankSet, MultibandControls, NoControls,
            PhaserControls, PhaserKernel, PhaserSet, PitchShifterKernel, PitchShifterSet,
            PlateControls, PlateKernel, PlateSet, Ring, RingModControls, RingModKernel, RingModSet,
            ShimmerControls, ShimmerSet, SpringControls, SpringReverbKernel, SpringReverbSet,
            StereoWidthKernel, StereoWidthSet, SvfControls, SvfKernel, SvfSet, TiltFilterControls,
            TiltFilterKernel, TiltFilterSet, TransientControls, TransientShaperKernel,
            TransientShaperSet, TremoloControls, TremoloKernel, TremoloSet, TubeStageControls,
            TubeStageKernel, TubeStageSet, WaveguideStringKernel, WaveguideStringSet,
            WidthControls,
        };
    }
}

/// The algorithms (`tutti-dsp`): filters and their designs, banks, envelopes, delay
/// lines, convolvers and the other processors the nodes are built from, over
/// `tutti::types` buffers. A program that renders a block itself, or that takes a
/// type a node's config names (a filter design, a band), names it here.
pub mod dsp {
    pub use tutti_dsp::{
        Absorption, AdditiveBank, AdditiveControls, Algorithm, AlgorithmError, AllPass,
        AllPassFilter, AllPassForm, AmbisonicDecoder, AmbisonicEncoder, AmbisonicRotator, Band,
        BandAbsorption, BedLayout, Biquad, BlockMismatch, BlockTooLong, BrickwallControls,
        Butterworth, ButterworthOrder, ButterworthOrderError, ChebyshevI, ChebyshevII, ChunkSize,
        ClipperDrive, ClipperDriveError, CombBank, CombControls, CombDelay, CombDelayError,
        CombFilter, CombForm, Cookbook, CutResponse, DISTANCE_GLIDE, DecayTime, Decorrelator,
        Distance, DistanceControls, DistanceSpec, EarlyReflections, EarlyReflectionsError,
        Elliptic, EllipticTolerances, Envelope, EnvelopeCurve, EnvelopeDesign, EnvelopeLeg,
        EnvelopePace, EnvelopeStage, EnvelopeStages, EnvelopeStep, Fdn, FillController, Fir,
        FirError, FirSummary, FmControls, FmPatch, FmVoice, FrequencyShifterBank,
        FrequencyShifterControls, Full, Gains, GainsLengthMismatch, GrainScheduler, GrainSettings,
        GrainStart, Granular, HarmonicNormalization, Harmonics, HrirMeasurement, HrirSphere,
        HrtfBinauralError, HysteresisDrive, HysteresisDriveError, Inline, KarplusStrong,
        KarplusStrongBank, KarplusStrongControls, LadderSaturation, Lerp, Line, LineModulation,
        LinearPhaseDesign, LinkwitzRiley, Lookahead, LookaheadError, LoopBandwidth,
        LoopBandwidthError, LowestPitch, LowestPitchError, Lti, MAX_GRID, MAX_MODES, MAX_OPERATORS,
        MAX_PARTIALS, MAX_TAP_DELAY, MatchedBell, Matrix, MatrixConvolver, MatrixConvolverConfig,
        MatrixConvolverError, MatrixResponses, MaxDecay, MaxDecayError, MaxDelay, MaxDelayError,
        MaxGrains, MaxGrainsError, ModalBank, ModalControls, Mode, ModeCount, ModeCountError,
        Modes, ModulationRate, ModulationRateError, Network, NetworkOutputMap, NetworkStage,
        Operator, OperatorCount, OperatorCountError, OperatorError, OperatorFrequency,
        OperatorSpec, Oversampler, Oversampling, OversamplingFactor, OversamplingPlan, Partial,
        PartialCount, PartialCountError, Partials, Passband, PassbandError, PassbandRipple,
        PassbandRippleError, PeakDetection, PhaseVocoder, PhaseVocoderControls, QUADRATURE_ERROR,
        ReferenceDistance, ReferenceDistanceError, ReflectionOrder, ResampleError, Rotation, Route,
        SectionDesign, ShoeboxConfig, ShoeboxError, ShoeboxRoom, SimdLanes, Sos, SosError,
        SpeakerGeometryError, SpeakerLayout, SpringLength, SpringLengthError, StopbandAttenuation,
        StopbandAttenuationError, StreamCounts, System, TableSize, TableSizeError, Tap, TapSet,
        Tilt, TransientDetector, TransientThreshold, TransientThresholdError, TransientTime,
        TransientTimeError, TransientTimes, TransientTimesError, TubeDrive, TubeDriveError,
        VariableRate, VariableRateError, VariableResampler, VelvetDensity, VelvetDensityError,
        VelvetLength, VelvetLengthError, VelvetNoise, VelvetNoiseError, VelvetPulse, Wall,
        WaveguideBank, WaveguideControls, WaveguidePositions, WaveguideString, WaveshaperControls,
        Wavetable, WavetableError, WavetableOscillator, WavetableStep, quadrature_band,
        spectral_bandwidth, spectral_crest, spectral_slope,
    };
}

/// The shared vocabulary (units, music types, buffers and the param cells: `tutti-units`,
/// `tutti-music`, `tutti-buffers`, `tutti-rt`) a program names less
/// often than the root's units: moments and notes, the parameter cell and its
/// addresses, shape terms (`Tail`, `Latency`), the edge traits (`Source`,
/// `Sink`, `Pull`), channel folds and the range errors.
pub mod types {
    pub use tutti_buffers::ChannelSet;
    pub use tutti_buffers::{
        AmbisonicFormat, AmbisonicNormalization, AmbisonicOrder, AmbisonicOrderOutOfRange,
        AmbisonicOrdering, Bed, ChannelIndex, ChannelIndexOutOfRange, InvalidMaxBlock, LayoutError,
        MAX_CHANNELS, Placement, Speaker, Speakers, TopologyError,
    };
    pub use tutti_buffers::{
        BlockMut, BlockSide, ByWidth, Frames, FramesMut, InputOutput, Mono, MonoMut, PlaneIter,
        PlaneIterMut, Planes, PlanesMut,
    };
    pub use tutti_buffers::{
        BufferError, Float, FloatWidth, Fold, FoldEnd, FoldError, FoldLevel, FoldLevels, FoldSpec,
        NotAFloat, OverFloat, Pull, ReadsAs, Sample, SampleFormat, Sink, SinkFailed, Source,
        StereoPlanes, Stop,
    };
    pub use tutti_curve::Breakpoint;
    pub use tutti_curve::DECLICK;
    pub use tutti_curve::{
        Curvature, CurvatureError, Exponent, ExponentError, FrameProgress, Law, Piece,
    };
    pub use tutti_music::TimeSignature;
    pub use tutti_music::{
        Adsr, BarPosition, BeatsPerBar, ClockPass, ClockPassEnd, FRAME_TOLERANCE, FrameClock,
        InvalidBeatsPerBar, InvalidNoteValue, LoopRange, LoopRangeError, MeterChange,
        NotTimecodeHours, NotTimecodeMinutes, NotTimecodeSeconds, Note, NoteDuration, NoteModifier,
        NoteValue, PitchClass, SegmentOrigin, SmpteFrameRate, SmpteTimecode, TimecodeHours,
        TimecodeMinutes, TimecodeSeconds, TimelineSegment, beats_per_sample,
        first_frame_at_or_after, snap_to_whole_frame,
    };
    pub use tutti_music::{CONTROL_GRID, PlayGrid};
    pub use tutti_platform::{
        Asset, FileStamp, Identity, InPlace, Instant, NamedTempFile, Open, Panicked,
        PriorityRequest, ReadSeek, Staged, StagedCommitError, StagedFile, StagedKeep, WriteTarget,
        temp_beside,
    };
    pub use tutti_rt::PushError;
    pub use tutti_rt::{
        Adopt, AtomicCell, AtomicWord, Collector, Count, Counter, CounterWriter, Drained, Gauge,
        GaugeWord, GaugeWriter, LevelSpan, PosFrame, Reclaim, RingFloat, RingSample, Tally,
        TallyWriter, Words,
    };
    pub use tutti_rt::{Mint, Param, ParamCell};
    pub use tutti_units::{
        ArcDegrees, ArcRange, Azimuth, Balance, BalanceOutOfRange, Ballistics, BarCount,
        BeatDuration, BeatsPerCycle, BeatsPerCycleOutOfRange, BipolarOutOfRange, BitDepth,
        BitDepthOutOfRange, BpmOutOfRange, CentsSpan, CentsSpanOutOfRange, CompressionRatio,
        Confidence, Correlation, CountInBeats, CountInBeatsOutOfRange, CountInSeconds,
        CountInSecondsOutOfRange, DelaySync, Direction, Drive, Elevation, ElevationOutOfRange,
        Feedback, FeedbackOutOfRange, FramesPerBeat, FramesPerBeatOutOfRange, FrequencyRatio,
        FrequencyRatioOutOfRange, Gain, HoldFactor, HoldFactorOutOfRange, Interval, KeyFilter,
        Latency, LineBounds, LineRange, Metres, MetresOutOfRange, Mix, MixOutOfRange,
        ModulationIndex, ModulationIndexOutOfRange, Moment, NormalizedOutOfRange, Pan,
        PanOutOfRange, ParamAddr, ParamKey, ParamRange, PhaseIncrement, PhaseStep, PlayReading,
        PlaybackRate, PlaybackRateOutOfRange, Radians, ReadPosition, ReadRate, Resonance,
        ResonanceOutOfRange, RunningPhase, SamplePosition, SampleRateOutOfRange, SampleSpan,
        SampleSpanOutOfRange, Speed, SpeedOutOfRange, Spread, SpreadOutOfRange, SrcRatio,
        StereoBalance, StereoWidth, StereoWidthOutOfRange, StretchFactor, Tail, TimecodeFrames,
        Unit, UnitAddr, UnitParam, UnitParamOutOfRange, Velocity,
    };
    pub use tutti_units::{
        Blocks, Calls, Chunks, Messages, Phase, Quantity, Real, Resyncs, UndoSteps,
    };
    pub use tutti_units::{GainRefused, Losses, Normalized, Semitones, TextError};
}

/// The project's tempo (`tutti-tempo`): `TempoMap`, the points and builder it is
/// made from, and the `TempoView` a reader walks it with. What
/// the tempo target takes.
pub mod tempo {
    pub use tutti_tempo::{Cell, CellGrid, CellGridError, FromBeatsError, TempoError};
    pub use tutti_tempo::{TempoMap, TempoMapBuilder, TempoPoint, TempoView, Transition};
    pub use tutti_timeline::{ProjectMeter, ProjectTimecode, TempoReader};
}

/// What a node author names (`tutti-graph`): the `Node` contract and the
/// shape, io and prepare values it takes, the wrappers that insert a node
/// (`ForkByClone`, `Unforkable`) and the param declaration (`declare_params!`,
/// `ParamNode`), and with `export` the offline `GraphBuilder` and its
/// `Renderer`. The graph's compiler, editor and executor are the session's;
/// a program that builds one directly depends on `tutti-graph`.
pub mod graph {
    #[cfg(feature = "device")]
    pub use tutti_cpal::{AudioHost, DeviceId};
    pub use tutti_graph::{
        CompileError, CycleEdge, Edge, EffectiveCell, GraphInvalid, Pass, PortSource, VerifyError,
    };
    pub use tutti_graph::{EdgeGain, EventTapReader, FeedbackFrom, Invalid, NodeMix};
    pub use tutti_graph::{
        EventInletNode, EventInletWriter, EventTapId, EventTapOptions, Fade, InletNode, InletRing,
        Level, MeterReader, NodeMode, PlanTap, ReaderGone, TapAlign, TapEvent, TapId, TapOptions,
        TapWriter,
    };
    pub use tutti_graph::{FADE_CAPACITY, QUEUE_CAPACITY};
    #[cfg(feature = "export")]
    pub use tutti_graph::{GraphBuilder, Renderer};
    pub use tutti_graph_node::FadeLaw;
    pub use tutti_graph_node::RangeView;
    pub use tutti_graph_node::{
        Bus, BusRole, Buses, Cost, Cx, DeclaredUnit, Env, ErasedPublished, ForkByClone, HasParam,
        HasParams, HasPublished, Helpers, HostValues, InBus, InEvents, Initials, Inputs, IntoNode,
        Io, Node, NodeConfig, OutBus, OutEvents, Outputs, ParamFork, ParamNode, ParamSet,
        ParamSetBuilder, ParamValue, Params, Prepare, ProjectValues, Published, PublishedInitial,
        PublishedKind, RtLevel, RtRecord, RtTarget, RtValue, SampleRates, Scalar, SetError,
        SettingCell, Shape, Shared, Status, Unforkable, declare_params, param_parts,
    };
    pub use tutti_graph_node::{
        BusInput, BusOutput, Channel, Chase, ConstantTag, Continuity, Due, Event, EventKind,
        EventOrderError, EventRejected, EventWriter, ForkBuild, ForkCause, ForkFaultKind,
        ForkHealth, ForkSource, Forked, Harmony, HarmonyKind, InPlaceTag, Mask, NodeParts, Offset,
        ParamEvent, ParamInput, ParamKind, ParamPorts, ParamPortsError, ParamRamp, ParamRangeCell,
        ParamRangeReader, ParamSegment, PlayClock, RenderMode, Resolution, SilenceTag,
        SortedEvents, SubBlocks, TransportChange, TransportChangeRejected, TransportChanges,
        TransportHistory, TransportPosition, UmpAt, Wake, WiredTag,
    };
    pub use tutti_graph_node::{
        MAX_BUSES, MAX_EVENT_PORT_CAPACITY, MAX_NODE_LATENCY, MAX_NODE_TAIL, MAX_PORTS,
        MAX_TRANSPORT_CHANGES, MIN_EVENT_PORT_CAPACITY,
    };
    pub use tutti_timeline::{AfterLocate, FadeOut, LoopRegion, MotionState};
}

/// The session's host plumbing (`tutti-session`): what a host that runs the
/// phases itself or a plugin editor names, rather than an application
/// that calls `Session::update`, with the types only a `Session` signature names. What an
/// application writes is at the root.
#[cfg(feature = "session")]
pub mod session {
    #[cfg(feature = "device")]
    pub use tutti_cpal::DeviceError;
    #[cfg(feature = "capture")]
    pub use tutti_cpal::MicConfig;
    #[cfg(feature = "device")]
    pub use tutti_cpal::{
        DeviceChange, DeviceDirection, DeviceHost, DeviceListing, DeviceRoster, DeviceSelector,
        OutputConfig, PollInterval, PollIntervalTooShort, Snapshot, SnapshotSource,
        SupportedConfig,
    };
    pub use tutti_engine::{
        BackendErrorKind, CallbackFrames, CallbackSpan, GraphEngineError, LOAD_MEAN_TIME_CONSTANT,
        Lagging, OpenedOutput, OutputMap, OutputMapError, OutputQuantum, OutputSpec,
        QuantumOutOfRange, Routing, RoutingError, StartError, StreamFault, StreamFaultKind,
        StreamFaults, StreamLatency, TimerError,
    };
    #[cfg(feature = "export")]
    pub use tutti_export::{
        ConfigError, DoneError, JobError, RenderError, TargetError, Unmeasured,
    };
    pub use tutti_graph::{
        BusError, BusOutputPort, CloseError, CommitError, EdgeGainError, Inserted, MissingSource,
        MixError, MixIn, ModeError, NotEditable, ParamRangeError, PassError, RangedInput,
        ReplaceError, Rewired, Unwired,
    };
    pub use tutti_graph::{
        BusFeed, BusFold, BusSide, EdgeFade, EdgeId, EventCapacityError, ForkError, InletCounts,
        MainOutputError, MainOutputId, MeterId, NodeBus, ParamIn,
    };
    pub use tutti_graph_node::InstrumentNode;
    pub use tutti_graph_node::Wired;
    #[cfg(any(
        feature = "plugin",
        feature = "soundfont",
        feature = "sampler",
        feature = "midi"
    ))]
    pub use tutti_session::LoadError;
    pub use tutti_session::{Apply, PrerollTable};
    pub use tutti_session::{
        BackgroundWork, BlockConfig, BusInputPort, BusWire, ChannelWire, Committed,
        DeclarationError, EventEdge, EventTapPort, EventWire, Graph, InletError, LIVE_MAX_BLOCK,
        MainBusWire, MainOutputDeclaration, MainOutputReader, MainOutputTopologyStatus,
        NotReopened, OutputPlacement, OutputPolicy, OutputPolicyError, PHASES, Peer, PeerError,
        PeerEvent, PeerResourceId, Phase as UpdatePhase, PhaseCx, Policy, Presence, Removal,
        RemoveError, Reopened, ReplaceRefused, Resource, ResourceFact, SetRateError, Weighted,
        Wire, main_output_width,
    };
    #[cfg(feature = "device")]
    pub use tutti_session::{ClockError, DeviceClock, LiveSession};
    pub use tutti_timeline::{
        AudioTaken, LoopEdit, OfflineTimeline, OfflineTimelineConfig, OfflineTransport, TimedError,
        Timeline,
    };

    #[cfg(feature = "export")]
    pub use tutti_dsp::FftFloat;
    pub use tutti_engine::{BlockCounts, Load};
    pub use tutti_graph::{EventInputPort, EventOutputPort};
    pub use tutti_graph_node::NodeKey;
    #[cfg(feature = "sampler")]
    pub use tutti_session::SamplerError;
    #[cfg(all(feature = "analyze", feature = "sampler"))]
    pub use tutti_session::windows_from_signal;
    #[cfg(feature = "analyze")]
    pub use tutti_session::{
        Analyze, AnalyzeError, Analyzer, AnalyzerError, Analyzing, Audio, AudioContext, AudioInput,
        MeterBindError,
    };
    pub use tutti_session::{
        AnyAssign, AnyTarget, AppKey, AppliedReading, Assign, AudioFeed, AutomateDecl,
        AutomationTarget, BlockDates, Chain, Change, ChangedBy, ChannelEdge, ChannelEnds, Click,
        ClickTargets, ClickVolumeKind, Clock, ConnectError, Connected, CurveKind, DepthKind,
        DimEngagedKind, DimGainKind, DimTargets, EditLog, EditMark, Effective, End, Ends,
        EventInletDecl, EventTapEnd, FeedbackWires, GainEnd, GainKind, GainTargetError, Gesture,
        GestureId, GestureState, Info, InletDecl, InletLeaseError, InputEnd, InputPort, IntoAssign,
        IntoPatch, IntoRead, IntoTargets, IntoWatched, KeyError, LoopKind, MainChannel, MeterKind,
        MixEnd, MixKind, ModEnd, ModProblem, ModTargetError, ModeKind, Modify, Modulatable,
        Modulation, NoSuchNode, NodeFacts, Offline, OfflineSession, OutputEnd, OutputGainKind,
        OutputMuteKind, OutputPolicyKind, OutputPort, OutputSoloKind, OutputTargets, Owner,
        ParamEnd, ParamTarget, PatchError, PatchTarget, Patched, Playhead, PolarityKind,
        RangeTarget, Reading, RealTime, SavedValues, ScalarTarget, Section, SessionBuilder,
        SessionEnd, SessionFloat, SetRefusal, SettingTarget, SlotKind, SlotTarget, SystemClock,
        SystemSession, TapEndError, TargetInfo, TempoKind, TimecodeKind, ToNode, ToOutput, Tracked,
        TransportHandle, ValueError, ValueErrorKind, Values, Watchable, Watcher, WireEnd, WireEnds,
        Workers,
    };
    #[cfg(feature = "plugin")]
    pub use tutti_session::{
        AnyPlugin, Diagnostics, IntoPeerError, LatencyReading, ListedPreset, LoadInProcess,
        LoadOutOfProcess, LoadingPlugin, MidiMap, Opened, OtherPeer, Plugin,
        PluginAutomationModeKind, PluginBuses, PluginCall, PluginChange, PluginHealth, PluginInfo,
        PluginInstance, PluginMidiMapTarget, PluginParamEnd, PluginParamRefusal, PluginParamTarget,
        PluginParams, PluginPatchError, PluginPresets, PluginTrackInfoKind, PluginUnit, PortCounts,
        PresetStartError, SaveState, StateStartError, SwapPluginError, UnitError,
    };
    #[cfg(feature = "capture")]
    pub use tutti_session::{
        Armed, InFlight, InputOpener, OpenedInput, PunchError, Rolling, TakeEnd, TakePlacement,
        Window,
    };
    #[cfg(feature = "export")]
    pub use tutti_session::{
        BounceConfigError, BounceHandle, BounceJob, BounceRendered, Bouncing, BufferKey,
        Destination, Done, EventLossPolicy, ExportClock, FileKey, NoMainOutput, Normalize, Outcome,
        PrepareEdit, PreparedGraph, Progress, Stage, StemKey,
    };
    #[cfg(any(feature = "capture", feature = "midi"))]
    pub use tutti_session::{Start, TakeLatency, Trim};
    #[cfg(any(
        feature = "sampler",
        feature = "analyze",
        feature = "midi",
        feature = "soundfont",
        feature = "export"
    ))]
    pub use tutti_session::{Unanswered, Unblocked};
    #[cfg(feature = "capture")]
    pub use tutti_timeline::TakeId;
    // `load_audio` decodes a file, so it needs a decoder.
    #[cfg(feature = "midi")]
    pub use tutti_session::MidiPolicyKind;
    #[cfg(feature = "midi-hardware")]
    pub use tutti_session::Mpe11Kind;
    #[cfg(all(
        feature = "sampler",
        any(
            feature = "decode-wav",
            feature = "decode-aiff",
            feature = "decode-flac",
            feature = "decode-mp3",
            feature = "decode-ogg"
        )
    ))]
    pub use tutti_session::{AudioData, LoadAudio, LoadedAudio, LoadingAudio, Tier};
    pub use tutti_session::{AutomationTake, ModState, Problem};
    #[cfg(feature = "device")]
    pub use tutti_session::{
        Backoff, DeviceLatency, DevicePolicy, DeviceRestart, DeviceRestarted, DeviceWatch, Follow,
        FollowEvent, Rerate, RestartError, RestartOutcome,
    };
    #[cfg(feature = "export")]
    pub use tutti_session::{
        BounceError, BounceLatency, BounceTail, Bounced, Stem, StemGain, ToSink,
    };
    #[cfg(feature = "capture")]
    pub use tutti_session::{
        Capture, CountIn, Finishing, Input, InputConfig, InputDecl, InputFollowConfig, InputKind,
        Punch, Record, Recorded, Take, TakeError,
    };
    #[cfg(feature = "device")]
    pub use tutti_session::{Device, DeviceEvent};
    #[cfg(feature = "plugin")]
    pub use tutti_session::{
        Editor, EditorCallError, GiveUp, GoodState, HangPolicy, PluginCause, PluginParam,
        PluginPorts, PortsRefusal, Recovery, RecoveryAction, RecoveryEvent, RecoveryFailure,
        RecoveryPolicy, ReloadCause, StateRestore, StateView,
    };
    #[cfg(feature = "record")]
    pub use tutti_session::{FinalizeError, PumpLoop, PumpLoopError, PumpPass};
    #[cfg(feature = "soundfont")]
    pub use tutti_session::{GeneralMidi, LoadSoundFont, LoadedSoundFont, LoadingSoundFont};
    #[cfg(feature = "sampler")]
    pub use tutti_session::{Handled, OpenStream, OpenStreamError, OpenedStream, OpeningStream};
    #[cfg(all(feature = "midi", feature = "analyze"))]
    pub use tutti_session::{
        LevelVelocity, NoteCents, NoteMapping, clip_from_notes, harmony_from_chords,
    };
    #[cfg(feature = "midi")]
    pub use tutti_session::{MpeModeKind, OutputLatencyKind};
}

/// Audio file settings (`tutti-codec`): the `Spec` a file is written with, the
/// bit depth and FLAC level a `Format` takes, and the decode errors. `Encoding` and
/// `ToFile`, what a bounce writes a file with, are at the root.
/// The decoders, encoders and `FileIn`/`EncoderSink` are `tutti-codec`'s. Feature
/// `codec`.
#[cfg(feature = "codec")]
pub mod codec {
    pub use tutti_buffers::{AnyWave, I24, I24OutOfRange, WrongFormat};
    pub use tutti_codec::{Codec, EncodeError, Kept, Unfinished};
    #[cfg(any(
        feature = "encode-wav",
        feature = "encode-flac",
        feature = "encode-aiff"
    ))]
    pub use tutti_codec::{Converter, Landed, Resample, encode, write};
    pub use tutti_codec::{
        DecodeError, FlacLevel, IntDepth, IntPcm, Spec, SpecError, can_decode, decodable_extensions,
    };
    #[cfg(any(
        feature = "decode-wav",
        feature = "decode-aiff",
        feature = "decode-flac",
        feature = "decode-mp3",
        feature = "decode-ogg"
    ))]
    pub use tutti_codec::{WaveMetadata, read_any, read_wave, read_wave_metadata};
    // The noise shape an `IntPcm` names.
    pub use tutti_dsp::DitherShape;
}

/// Sample playback (`tutti-sampler`): voices and their loops, the placement
/// and send errors. Feature `sampler`.
#[cfg(feature = "sampler")]
pub mod sampler {
    pub use tutti_sampler::{
        Block, FreeRunning, GUARD_FRAMES, OpenError, PlayDirection, RefusedStreamStart,
        SamplerFloat, StreamFailure, StreamFile, StreamHandle, StreamHold, StreamId, StreamPhase,
        StreamReader, StreamStart, StreamStatus, VoiceNodeControls,
    };
    // The pool a `Session` reading (`Session::pool_drops`, `Session::stream_hold`) is keyed by, and what it reads.
    pub use tutti_sampler::{DirectionKind, LoopingKind, SpeedKind, WindowKind};
    pub use tutti_sampler::{
        DiskVoice, DiskVoiceControls, Free, MemorySource, MemorySourceConfig, Placed, PoolDrops,
        Row, Streamed, TableError, VoiceCount, VoiceCountOutOfRange, VoiceDrive, VoiceNodeConfig,
        VoicePool, VoicePoolConfig, VoicePoolControls, VoiceTable,
    };
    // A file's probe needs a decoder.
    pub use tutti_sampler::{
        ControlCell, GainError, Loop, LoopError, PlaceError, Playback, SlotId, StreamerStartError,
        VoiceNodeError, VoiceWindow,
    };
    #[cfg(any(
        feature = "decode-wav",
        feature = "decode-aiff",
        feature = "decode-flac",
        feature = "decode-mp3",
        feature = "decode-ogg"
    ))]
    pub use tutti_sampler::{SampleFacts, SampleProbeError};
}

/// Audio measurement (`tutti-measure`): the analyses `Session::analyze` runs.
/// Each is a config (`PeakConfig`, `OnsetConfig`, `LoudnessConfig`, ...) that is
/// a `Measure`, whose meter folds chunks into a result: loudness, peaks,
/// silence, onsets, spectrum, chroma, the vectorscope, notes, pitch, tempo,
/// beats, chords, key and take alignment. Feature `analyze`.
#[cfg(feature = "analyze")]
pub mod measure {
    pub use tutti_measure::{
        AboveNyquist, EmptyFrequencyRange, FramingError, Measure, MeterError, StreamMeter,
        TooManyFrames,
    };
    // Silence and onsets.
    pub use tutti_measure::{
        DetectionFunction, FiniteLevel, FiniteLevelError, Framing, Novelty, Onset, OnsetConfig,
        OnsetGap, OnsetGapError, OnsetMeter, OnsetSensitivity, OnsetSensitivityError,
        OnsetThreshold, OnsetThresholdError, Region, SilenceConfig, SilenceMeter, TransientConfig,
        TransientMeter, detect_transients,
    };
    // Spectrum and chroma.
    pub use tutti_measure::{
        BandCount, BandCountError, Banding, BandsPerOctave, BandsPerOctaveError, Chroma,
        ChromaConfig, ChromaFrame, ChromaMeter, ChromaSummary, FrequencyBand, HarmonicCount,
        HarmonicCountError, HarmonicDecay, HarmonicDecayError, PeakDecay, PeakDecayError,
        PeakFloor, PeakFloorError, Smoothing, SpectrumConfig, SpectrumFloor, SpectrumFloorError,
        SpectrumMeter, SpectrumTime, SpectrumTimeError, TuningOffset, TuningOffsetError,
        TuningReference,
    };
    // Notes and pitch.
    pub use tutti_measure::{
        NoteConfig, NoteError, NoteEvent, NoteMeter, NoteSpan, NoteSpanError, PitchError, PitchHop,
        PitchHopError, PitchSplit, PitchSplitError, PyinConfig, PyinFrame, PyinMeter, PyinSwitch,
        PyinSwitchError, PyinThresholdMean, PyinThresholdMeanError, PyinTransitionWidth,
        PyinTransitionWidthError, VelocityRange, pyin_track, transcribe,
    };
    // Tempo and beats.
    pub use tutti_measure::{
        Alternatives, AlternativesError, BeatConfig, BeatGrid, BeatMeter, EmptyTempoRange,
        PriorSpread, PriorSpreadError, Tempo, TempoCandidate, TempoConfig, TempoEstimateError,
        TempoMeter, TempoRange, Tightness, TightnessError, estimate_tempo, track_beats,
    };
    // Chords and key.
    pub use tutti_measure::{
        ChordConfig, ChordError, ChordMeter, ChordQuality, ChordSpan, KeyConfig, KeyEstimate,
        KeyEstimateError, KeyMeter, KeyProfile, SelfTransition, SelfTransitionError, Sharpness,
        SharpnessError, detect_chords, estimate_key,
    };
    // A key and its mode, named apart from the session's `Key` and the dsp `Mode`.
    pub use tutti_measure::{Key as MusicalKey, Mode as KeyMode};
    // Alignment and cross-correlation.
    pub use tutti_measure::{
        AlignConfig, AlignError, AlignMeter, AlignTo, Alignment, CorrelationPeak, CrossCorrelation,
        cross_correlate,
    };
    // Spectral shape and cepstrum, over the magnitudes of a short-time transform.
    pub use tutti_measure::{
        MfccConfig, MfccError, SpectralFeatures, StftConfig, StftMagnitude, mfcc,
        spectral_features, stft_magnitude,
    };
    // Loudness, waveform blocks and the vectorscope.
    pub use tutti_measure::{
        ChannelBlock, Loudness, LoudnessConfig, LoudnessMeter, PeakBlock, PeakBlocks, PeakConfig,
        PeakMeter, ScopePoint, TruePeakConfig, TruePeakMeter, VectorscopeConfig, VectorscopeMeter,
        WindowedLoudnessConfig, WindowedMeter, WindowedReading,
    };
    // The dsp types `Error`, the spectrum and `Chroma` name.
    pub use tutti_dsp::{
        BinCount, BinIndex, ChannelWeight, ChannelWeightError, ChannelWeights, ColaGeometry,
        CosineWindow, FrameCount, FrameIndex, Grid, HopSize, HopSizeError, MelBandCount,
        MelBandCountError, MelError, MelNorm, MelScale, StftError, StftGeometry, TooManyOutputs,
        WindowLength, WindowLengthError,
    };
}

/// Modulation (`tutti-modulation`): the sources and curves an application
/// declares, and the `Lfo` and `LevelFollower` that read them.
pub mod modulation {
    pub use tutti_modulation::{
        Amount, ControlSource, Corners, Curve, CurveSegment, DepthBy, LevelFollower, Lfo, LfoRate,
        Macro, NoteAdsr, NoteEnvelope, Polarity, ProgramCompileError, ProgramError, SignalKind,
        TargetDecl, TimeSource,
    };
    pub use tutti_modulation::{
        ControlProgram, InputLayer, Layer, LfoShape, Parts, PeriodPoint, SignalSource, SourceId,
        Waveform,
    };
    pub use tutti_modulation::{
        DepthSnapshot, LayerClock, LayerId, Leg, ProgramTime, RateAnchor, RouteKey, SignalKey,
        TargetKey, TimeKey,
    };
}

/// The polyphonic subtractive synth node (`tutti-polysynth`): the node, its
/// config and the voice, unison and portamento settings, and the instrument that plays
/// modal, waveguide, Karplus-Strong and additive voices. Feature `synth`.
#[cfg(feature = "synth")]
pub mod polysynth {
    pub use tutti_polysynth::{
        AdditiveVoice, AdditiveVoiceConfig, FilterModConfig, FilterType, GlideTime, GlideTimeError,
        InstrumentConfig, InstrumentVoice, KarplusVoice, KarplusVoiceConfig, Lane, ModalVoice,
        ModalVoiceConfig, NoteInstrument, OscillatorType, PolySynth, PortamentoConfig,
        PortamentoMode, ReferencePitch, ReferencePitchOutOfRange, Strike, SvfMode, SvfQ,
        SvfQOutOfRange, SynthConfig, SynthFloat, Tuning, TuningError, UnisonConfig, UnisonVoices,
        UnisonVoicesError, VoiceMode, WaveguideVoice, WaveguideVoiceConfig,
    };
}

/// The note logic an instrument is played by (`tutti-voicing`): the voice configuration and
/// steal rule, and the voice a note-playing instrument implements.
/// Feature `synth`.
#[cfg(feature = "synth")]
pub mod voicing {
    pub use tutti_voicing::{
        ChannelState, Glide, Holds, MasterGain, Mode as VoicingMode, NoSuchTuning, NoteControl,
        NoteStart, NoteVoice, Order, Patch, Phase as VoicePhase, Release, Retrigger, Steal,
        TuningCapacity, TuningCount, TuningCountOutOfRange, VoiceCommand, VoiceConfig, VoiceId,
        VoiceSpec,
    };
}

/// SoundFont (.sf2) playback (`tutti-soundfont`): the unit and its settings.
/// Feature `soundfont`.
#[cfg(feature = "soundfont")]
pub mod soundfont {
    pub use tutti_sf2::{
        Bank, BankError, Error, GeneratorType, Instrument, InstrumentGenerator, InstrumentRegion,
        LoopMode, Pcm24, Preset, PresetGenerator, PresetRegion, SampleHeader, SamplePool, Side,
        SoundFont, SoundFontInfo, SoundFontVersion, SummedGenerator, WrongLevelGenerator,
    };
    pub use tutti_soundfont::{
        Error as SoundFontUnitError, MissingPresets, Polyphony, PolyphonyError, SoundFontConfig,
        SoundFontUnit,
    };
}

/// Plugin hosting (`tutti-plugin`): the main-thread proof, the bridge and
/// automation settings, the plugin catalog, and the faults a load or an editor
/// reports. Feature `plugin`; a format feature (`clap`, `vst3`, `au`, `vst2`)
/// decides which plugins load.
///
/// The sandbox's server, `tutti-plugin-server`, is a separate binary the host
/// spawns; build it with `cargo build -p tutti-plugin-server`.
#[cfg(feature = "plugin")]
pub mod plugin {
    pub use tutti_plugin_db::{
        BeforeEpoch, BlacklistedFile, CrashRecoveryFailure, FileFacts, FileFailure,
        FileFailureCause, FileRow, FileState, FilesError, Mtime, PedalError, PluginEntry,
        ProbeFailure, Recovered, RowChange, ScanBusy, ScanOutcome, ScanProgress, ScannedFile,
        UnmeasuredInFile,
    };
    pub use tutti_plugin_db::{BindError, BlacklistView, Loadable, PersistError, Resolved};
    pub use tutti_plugin_host::{BlockLosses, RebindError};
    pub use tutti_plugin_ipc::{IpcConfig, PluginRenderFault};
    pub use tutti_plugin_types::PresetSupport;
    pub use tutti_plugin_types::bundle::ModuleKind;
    pub use tutti_plugin_types::features::{FeatureReport, Features};
    pub use tutti_plugin_types::{
        AuComponentType, AutomationModeError, Axis, BridgeLosses, Cacheability, ChunkOutcomes,
        ClapFeature, ContentScale, ControlRole, EditOutcome, EditorPresence, EmptyVersionText,
        Helper, InvalidContentScale, IpcError, IpcResult, KeyEvent, KeyUse, LatencyVerdict,
        LinearRange, Listing, Locator, Measured, NotChecked, ParamFlags, ParamRole, ParamSteps,
        ParamUnit, ParameterInfo, PipelineCounts, PlainMap, PlainUnit, PluginClass, PluginError,
        PluginFormat, PluginParamRange, PluginTooWide, PluginVersion, ProbeConfig, ProbeListing,
        ServerLosses, StateError, StateHash, TailVerdict, UnknownExtension, Verdict, VersionText,
        Vst2Category, Vst3PlugType, Vst3SubCategories,
    };
    pub use tutti_plugin_types::{
        AutomationMode, MainThreadMarker, MainWork, MainWorkHandle, MidiAssignment, MidiSource,
        NoteName, ParamGroup, PluginPreset, TrackInfo, TrackKind,
    };
    pub use tutti_plugin_types::{
        EditorError, EditorMirrorError, EditorOpened, EditorSize, LoadStage, NoEditorHost,
        NotAnEditorSize, RateRefusal, RateRefusalCause, ServerError, TerminationReason,
    };
    pub use tutti_plugin_types::{
        FrameTooLarge, ResultError, SampleWidthMismatch, SlabAccessError, SlabError,
        SlabLayoutError,
    };
    // What a `ProbeFailure` and a `ProbeListing` hold.
    pub use tutti_plugin_types::{
        MeasureFailure, ProbeDeath, ProbeError, ProbeExit, ProbeRefusal, UnmeasuredPlugin,
    };
    pub use tutti_plugin_types::{Timeouts, ZeroTimeout};

    pub use tutti_plugin_db::Hosting;
    // What `Plugin::facet` takes and answers with.
    pub use tutti_plugin_host::{Ability, ClapTransportControl, Door, Facet};
    pub use tutti_plugin_types::{AbilityId, Absent, TransportRequest};
    pub use tutti_plugin_types::{
        ParamAskError, PluginFailure, PluginState, PresetError, PresetId,
    };

    /// The plugin catalog: scanning, the database and the descriptors it
    /// holds.
    pub mod catalog {
        pub use tutti_plugin::catalog::ResolvedHosting;
        pub use tutti_plugin_db::{
            CatalogConfig, FormatMismatch, PluginDb, Probed, SaveCatalog, ScanError, ScanFuture,
            ScanPlugins, ScanProgressReader, ScanReport, ScannedPlugins, StaleScan,
            StandardLocations,
        };
        pub use tutti_plugin_ipc::AudioConfig;
        pub use tutti_plugin_types::{
            Described, FourCc, PluginDescriptor, PluginId, PluginIdError, PluginRole, Uid, Widths,
        };
    }
}

/// The names of the common MIDI path in one place:
/// a file (`MidiFile`, which is a `StandardMidiFile` or a `ClipFile`; `Track`, `Tick`), a message (`Message`, `Ump`,
/// `MidiChannel`, `MidiGroup`, `NoteNumber`, `NoteVelocity`, `Voice1`, `SysexAssembler`, `Midi1Parser`), a timed event, the keys
/// that play an instrument or a live input (`MidiKeys`),
/// the session's MIDI (`Midi`, `InstrumentDecl` and its `LeaseError`), its route rule, events and
/// errors (`MidiRoutes`, `MidiRouteRule`, `MidiEvent`, `MidiError`), its
/// followers (`FollowTempo`, `FollowClock`, `FollowMachineControl`), the
/// sync node that sends the transport (`SyncOut`, `SyncMessages`), a host's own output (`MidiSink`, `OpenMidiSink`, `Stamping`), and under `midi-hardware` a device (`MidiDeviceId`,
/// `DeviceInfo`), the ports a session opens for them
/// (`MidiInput`, `MidiOutput`), an endpoint the app publishes (`VirtualSpec`, `VirtualEndpoint`, with the session's end of it, `VirtualMidiInput`) and what an open one said of itself (`Learned`, `SavedDevice`, `Match`), and the Profiles
/// its MIDI-CI peers support and how to switch one (`PeerProfiles`,
/// `ListedProfile`, `SwitchRefusal`, `ProfilesChange`). The translation layer
/// (`Midi2Translator`, `Midi1Translator`), the runtime's clock sync and the MIDI-CI codec
/// belong to `tutti-midi-protocol`, `tutti-midi-runtime` and `tutti-midi-device`.
/// Feature `midi`.
#[cfg(feature = "midi")]
pub mod midi {
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_ci::{
        ChannelControllers, ChannelsDetail, CiCategories, CiPeer, DataControl, DeviceBody,
        DiscoveryData, EnabledMpeZones, InquiryTarget, LengthField, ManufacturerProfile,
        MaxSysexSize, MessageText, NakStatus, NotADataControl, NotADeviceId, NotASysexSize,
        NotProfileChannels, NoteData, ProcessError, ProcessFeatures, ProfileChange,
        ProfileDataError, ProfileEntry, ProfileOutcome, ProfileRequest, ProfileRequestError,
        ProfileState, ProfileTable, ReplyData, ReplyVersion2, ReportRequest, ReportScope,
        SevenBitData, StandardProfile, StatusCode, StatusMessage, SystemMessages,
    };
    pub use tutti_midi_ci::{CiDeviceId, OfferError, ProfileOffer, ProfileOfferEntry};
    pub use tutti_midi_ci::{
        CountedVersion, NotCountedVersion, NotSetProfileOn, ProfileChannels, ProfileFormat,
        ProfileId, ProfileOnRequest, ProfileTarget,
    };
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_ci::{Muid, NotAMuid};
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_device::EndpointId;
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_device::{OsEndpointIdentity, PortDirection, WinMmDevice};
    pub use tutti_midi_file::{
        Altered, Converted, DropReason, Dropped, Layout, Lead, LeadRepair, LeadTrack, LyricChange,
        MalformedMeta, MetricalSequence, MetricalSequences, MetricalView, MicrosPerQuarter,
        MicrosPerQuarterOutOfRange, MidiFileKind, Moved, OtherMetaKind, OtherMetaKindOutOfRange,
        OtherSmfFormat, OtherSmfFormatOutOfRange, OutOfOrder, PairedNote, Pattern, ReadRepair,
        RefusedTimeSignature, SmfDivision, SmfPart, SmfTicksPerFrame, SmfTicksPerFrameOutOfRange,
        SmfTicksPerQuarter, SmfTicksPerQuarterOutOfRange, SmfTimeline, SmpteFractionalFrames,
        SmpteFractionalFramesOutOfRange, SmpteOffset, SmpteSequence, SmpteSequences, SmpteView,
        SysEx, TextKind, Timebase, TimelineDrop,
    };
    pub use tutti_midi_file::{
        ClipBuildError, ClipFile, ClipFileError, ClipHeader, ClipPart, ClipReadError, ClipRefusal,
        ClipSequence, ClipTimeline, ReadError, SmfParseError, SmfReadError, StandardMidiFile,
        ToClipError, TracksError, WriteError,
    };
    pub use tutti_midi_file::{Meta, MidiFile, SmfEvent, SmfFormat, Tick, Track};
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_hardware::MidiHardwareError;
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_hardware::{
        InputTiming, NotAChannelCount, ProcessChange, ReportAsk, Reporter, WatchFailure,
    };
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_hardware::{MidiThread, NotFound, SeedError, StartFailed};
    pub use tutti_midi_protocol::{
        ChannelResponse, ControllerSupport, InvalidMpeZones, Mcm, MemberCount, MmcSegmentCount,
        MmcSegmentError, Mpe11Zone, Mpe11Zones, MpeExpression, MpeFeatures, MpeLayout, MpeMode,
        MpeZone, MtcRate, NoMtcRate, NotMemberCount, NotMmcSegmentCount, NotSysexDeviceId,
        PitchBendSensitivity, PitchBendSupport, ProfileZone, ProfileZones, SysexDeviceId,
    };
    pub use tutti_midi_runtime::{
        ClipEvents, ClipEventsKind, ClipNote, HarmonyChanges, HarmonyChangesError,
        HarmonyChangesKind, HarmonyConfig, HarmonyControls, HarmonyNode, MidiClipConfig,
        MidiClipControls, MidiClipNode, MidiInputPorts, OffsetOutOfRange, OutputLatency,
        OutputOffset, OutputTerms, SegmentFault, SyncMessages, SyncOut, SyncOutConfig,
        SyncOutControls, TimedHarmony,
    };
    pub use tutti_midi_runtime::{MidiKeys, MidiOut, Outgoing, SendAt, Taken, TimedMidiEvent};
    #[cfg(feature = "midi-hardware")]
    pub use tutti_ump::NoMidi1Form;
    pub use tutti_ump::{
        Accidental, Alteration, AlterationKind, ArticulationAttribute, Attribute, Bank, BarAccents,
        BendValue, BlockDirection, BlockFilter, BlockSelect, ChordBass, ChordName, ChordPitch,
        ChordType, ControlValue, Data128, DeltaTicks, DiscoveryFilter, EndpointInfoNotification,
        Field, FirstGroup, Flex, FlexAddress, FlexTextKind, FlexTimeSignature, Form, Framed,
        FunctionBlockCount, FunctionBlockId, FunctionBlockInfo, FunctionBlocks, GroupChannelIndex,
        GroupSpan, KeySignature, Letter, ManufacturerBytesError, MdsChunk, MdsChunkSize, MdsChunks,
        MdsIdentity, MessageType, Metronome, Midi1Bytes, Midi1Port, MixedDataHeader, MpeChannels,
        MpeOverlap, MpeZoneSet, MpeZoneSpan, NotChunkSize, NotManufacturerId, NoteKey,
        NoteKeyEvent, PerNoteManagement, Pitch, RegisteredData, RegisteredPerNoteController,
        Reserved, ReservedAccents, ReservedAttribute, Rpn, SharpsFlats, StateValue, Stream,
        SyllableError, Sysex7Packet, Sysex7Packets, Sysex7Payload, Sysex8Packet, Sysex8Packets,
        Sysex8Stream, Sysex8StreamCount, Sysex8StreamId, Sysex8StreamIds, SysexError, SysexMessage,
        SysexPart, SysexRef, SysexStatus, SysexStep, System, U4, UiHint, UmpVersion, Unknown,
        Utility, Voice2,
    };
    pub use tutti_ump::{
        Address, CCNumber, DeviceIdentity, ExtremeValues, FunctionBlockSet, ManufacturerId,
        Message, Midi1Parser, MidiChannel, MidiGroup, MidiSet, NoteNumber, NoteVelocity, Protocol,
        StreamConfig, SysexAssembler, TicksPerQuarterNote, U7, U14, U28, Ump, Voice1,
    };
    pub use tutti_ump::{
        Articulation, ArticulationError, Classification, ColorSound, CoreSound,
        CustomClassification, EffectSound, GestureSound, IntervallicTrill, MuteAmount, MuteError,
        MuteMessage, MuteState, MuteType, NoteArticulation, NoteEnding, NoteOffArticulation,
        PlayingPosition, ReleaseTime, ReservedMuteType, RunSound, SameNoteSound, ShortSound,
        StringAssignment, Stroke,
    };
    pub use tutti_ump::{
        CCNumberOutOfRange, ChordTypeOutOfRange, DeltaTicksOutOfRange, FirstGroupOutOfRange,
        FunctionBlockCountOutOfRange, FunctionBlockIdOutOfRange, GroupChannelIndexOutOfRange,
        GroupSpanOutOfRange, MidiChannelOutOfRange, MidiGroupOutOfRange, MpeChannelsOutOfRange,
        NotOnMidiScale, NoteNumberOutOfRange, SharpsFlatsOutOfRange, TicksPerQuarterNoteOutOfRange,
        U4OutOfRange, U7OutOfRange, U14OutOfRange, U28OutOfRange,
    };
    pub use tutti_ump::{CiVersion, FlexTempo, JrTicks, NotAVersion};
    pub use tutti_ump::{
        FlexTextError, LyricKind, NotASoftwareRevision, PlainTextKind, SoftwareRevision,
    };
    pub use tutti_ump::{Held, HeldControllers, KeyBitset};
    pub use tutti_ump::{Join, PacketSpan, Spans};

    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_hardware::{
        OpeningVirtualEndpoint, VirtualEndpoint, VirtualProtocol, VirtualSender, VirtualSpec,
    };
    /// The session's one MIDI error: each cause (hardware, send) is its
    /// source.
    #[cfg(feature = "session")]
    pub use tutti_session::MidiError;
    #[cfg(feature = "session")]
    pub use tutti_session::{
        ClockKind, ClockOffset, FollowClock, FollowKind, FollowMachineControl, FollowTempo,
        FollowedInput, HeldReader, InstrumentDecl, LeaseError, LoadMidi, LoadReport, LoadedMidi,
        LoadedTrack, LoadingMidi, Midi, MidiEvent, MidiRouteRule, MidiRoutes, MidiSink, MidiSync,
        NoCommonTimelineError, OpenMidiSink, RouteSource, SinkId, Stamping, TrackError,
        UnfollowCause, Unplayed,
    };
    #[cfg(all(feature = "session", feature = "midi-hardware"))]
    pub use tutti_session::{
        MidiInput, MidiOpenError, MidiOutput, OpenVirtualEndpoint, OpenedMidiInput,
        OpenedMidiOutput, OpenedVirtualMidiInput, OpeningMidiInput, OpeningMidiOutput,
        OpeningVirtualMidiInput, VirtualInputId, VirtualMidiInput,
    };

    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_ci::Whole;
    pub use tutti_midi_device::MidiIdentity;
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_device::{
        BlockError, BlockField, DeviceInfo, FunctionBlock, FunctionBlockBuilder, Learned, Match,
        MidiDeviceId, SavedDevice,
    };
    #[cfg(feature = "midi-hardware")]
    pub use tutti_midi_hardware::{
        ChannelCount, ChannelSwitcher, CiChange, CiPeerInfo, Errno, ErrnoOutOfRange, InputFault,
        MidiHardwareConfig, PeerId, PeerProfiles, PeerRef, PeerRequestError, ProfileError,
        ProfileSwitch, ProfilesChange, Switcher, WholeSwitcher,
    };
    #[cfg(all(feature = "session", feature = "midi-hardware"))]
    pub use tutti_session::{
        ChannelProfile, ListedPeer, ListedProfile, MidiInputInfo, MidiOutputInfo, MidiPortError,
        PeerReply, PortCause, ProfilePeer, ReportPeer, RestorePeerState, SavePeerState,
        SwitchRefusal, WholeProfile,
    };
    #[cfg(all(feature = "session", feature = "midi"))]
    pub use tutti_session::{MidiPolicy, MidiPolicyError, NoHardware};
    pub use tutti_ump::{
        BlockName, EndpointName, InstanceIdError, Name, NameError, ProductInstanceId,
    };
    /// Network MIDI 2.0 (M2-124) as the session's MIDI: a Client or a Host bound by
    /// `Midi::open_network_client` and `open_network_host`, its peers' input nodes and its output node, and the
    /// Hosts found by mDNS. Not on the web, which has no UDP sockets. Feature
    /// `midi-network`.
    ///
    /// ```
    /// use tutti::midi::network::EndpointIdentity;
    /// use tutti::midi::{EndpointName, ProductInstanceId};
    ///
    /// let identity = EndpointIdentity::new(
    ///     EndpointName::new("Studio").unwrap(),
    ///     ProductInstanceId::new("HOST-1").unwrap(),
    /// );
    /// assert!(identity.is_some());
    /// ```
    #[cfg(all(feature = "midi-network", not(target_arch = "wasm32")))]
    pub mod network {
        pub use tutti_midi_network::{
            Admission, Advertisement, AuthFailure, AuthMethods, Browser, ByeReason, Client,
            Credentials, DiscoveryError, EndedBy, EndpointIdentity, Fec, FoundHost, Host,
            HostEvent, IdleInterval, IdleIntervalOutOfRange, InstanceName, InstanceNameError,
            PendingHosts, Requests, Retransmit, SessionConfig, Timer, TimerOutOfRange, Username,
        };
        #[cfg(feature = "session")]
        pub use tutti_session::{
            MidiNetwork, NetworkError, NetworkEvent, NetworkId, OpenClient, OpenHost, PeerEnd,
            PeerSource,
        };
    }

    /// Universal System Exclusive messages: what `Universal` reads and `Addressed`
    /// sends (device control, MTC full message and set-up, General MIDI on and off,
    /// the MIDI Machine Control commands and responses) and what a session's
    /// `follow_machine_control` reports.
    pub mod universal {
        pub use tutti_midi_protocol::{
            Addressed, Addressee, BadChecksum, GeneralMidiMode, GeneratorAction, GeneratorSetUp,
            GeneratorTally, Heard, JamMode, JamReference, McpSuccess, McsSuccess, MmcArithmetic,
            MmcAudioTrack, MmcBytes, MmcBytesRefused, MmcChaseMode, MmcCodeStatus, MmcCommand,
            MmcCommandReassembler, MmcCommandSuccess, MmcCommands, MmcControlDisable, MmcDevices,
            MmcDirection, MmcErrorCode, MmcErrorCommand, MmcErrorFlags, MmcErrorKind,
            MmcErrorReport, MmcEvent, MmcEventDirection, MmcEventFlags, MmcEventResponse,
            MmcExtension, MmcFastMode, MmcFields, MmcFragment, MmcGlobalMonitor, MmcGroup,
            MmcInfoField, MmcItem, MmcItems, MmcLifterDefeat, MmcLocate, MmcMantissa,
            MmcMaskedWrite, MmcMove, MmcName, MmcNames, MmcOtherField, MmcPayload,
            MmcPlaySpeedReference, MmcPosition, MmcProcedure, MmcProcedureResponse, MmcReassembler,
            MmcRecordActivity, MmcRecordMode, MmcRecordMonitor, MmcRecordStatus,
            MmcReservedCommand, MmcResolvedPlayMode, MmcResponseReassembler, MmcSegment,
            MmcSegmentBytes, MmcSegmentPlace, MmcSegments, MmcSegmentsRefused, MmcSelection,
            MmcSequence, MmcShift, MmcShortTimeCode, MmcSign, MmcSignature, MmcSlot, MmcSpeed,
            MmcStep, MmcStepCount, MmcStopMode, MmcString, MmcSubframes, MmcSupportBitmap,
            MmcSystemMaster, MmcTimeCode, MmcTimeCodeName, MmcTimeCodeSource, MmcTimeLabel,
            MmcTimeTail, MmcTrack, MmcTrackBitmap, MmcUpdate, MmcUserBitFlags, MmcUserBits,
            MotionControlState, MotionControlTally, MotionProcess, MtcAction, MtcFlags,
            MtcFullMessage, MtcSetUp, MtcTally, MtcTimeCode, NotMmcAudioTrack, NotMmcMantissa,
            NotMmcPosition, NotMmcShift, NotMmcSlot, NotMmcStepCount, NotMmcSubframes,
            NotQuarterFramePiece, QuarterFrame, QuarterFrameCycle, QuarterFramePiece, Recipient,
            RunReference, UNIVERSAL_MAX_PAYLOAD, Universal, UniversalPayload, UniversalRead,
            UniversalReader, VitcInsert,
        };
    }

    /// The MIDI Tuning Standard (M2-101's Universal tuning messages): a key table,
    /// a key change or an octave offset, and the frequency each carries.
    pub mod tuning {
        pub use tutti_midi_protocol::{
            ChannelMask, InvalidKeyChanges, InvalidKeyTable, KeyChange, KeyChanges, KeyTable,
            MAX_KEY_CHANGES, NotFrequencyData, OctaveOffsets, Timing, TuningFrequency,
            TuningMessage, TuningName,
        };
    }

    /// The typed data of the MIDI-CI Profiles: the Profile definitions an app
    /// reads from a peer's Profile Details reply and the controllers a Profile
    /// enables. `SevenBitData::as_channels` reads a Number of MIDI Channels reply.
    pub mod profile {
        pub use tutti_midi_ci::{
            ArticulationDetails, ArticulationDetailsError, ArticulationFeatures, ArticulationLevel,
            BitmapPosition, CcFunction, CcPart, CcReset, CcValue, CustomSounds, DefaultCcLevel,
            Drawbar, DrawbarSetting, DrumControl, DrumFeatures, DrumInstrument, DrumNoteMapLevel,
            DrumSounds, Gm2ChannelCount, Gm2FunctionBlock, Gm2Role, Gm2SingleChannel,
            MutuallyExclusiveSet, NotABitmapPosition, NotADrawbarSetting, NotAGm2ChannelCount,
            NotAMutuallyExclusiveSet, NotVariationCount, OrganFeatures, OrganLevel, OrganOption,
            OrganValue, ProfileDetails, RotaryControl, RotarySpeaker, RotaryValue, Sound, SoundSet,
            SubclassCounts, SuggestedCc, SwitchMeaning, TwoState, VariationCount, VibratoChorus,
        };
    }

    /// MIDI-CI Property Exchange (M2-103 and its resource specifications): a
    /// peer's resources, read, written and subscribed to through the session.
    /// Without `midi-hardware` it holds the `MediaType` a `PeerState` carries, the
    /// `ResourceStore` an app declares and fills with its Resources and the types its
    /// signatures name; the calls, transactions, events and responder types need
    /// `midi-hardware`.
    pub mod property {
        pub use tutti_midi_ci::MediaType;
        #[cfg(feature = "midi-hardware")]
        pub use tutti_midi_ci::mcoded7::Mcoded7Error;
        #[cfg(feature = "midi-hardware")]
        pub use tutti_midi_ci::{
            AckStatus, ActionError, BodyLimit, BufferLimit, CallError, CallId, ChunkNo,
            NotABodyLimit, NotABufferLimit, NotAChunkNo, NotARequestId, NotASimultaneousRequests,
            NotAStreamLimit, NotATimeoutWait, PaginationFault, PartialError, PartialUpdate,
            PartialValue, PeAnswer, PeBodyError, PeCacheTime, PeCapabilities,
            PeCapabilitiesFailure, PeChunkError, PeEndedBy, PeError, PeExtra, PeExtraError,
            PeFlowControl, PeHeaderError, PeHeaderTooLong, PeMessage, PeOutcome, PePage,
            PeReassemblyError, PeReply, PeRequestId, PeResponse, PeSignal, PeStatus, PeStatusClass,
            PeTerminator, PeTransaction, PeUnreadable, PeVersion, RefusedAt, ResourceEvent,
            ResourceFailure, ResourceGet, ResourceSet, ResponderEvent, SetBody,
            SimultaneousRequests, StateStamp, StreamLimit, SubscribeId, TimeoutWait, UpdateKind,
        };
        pub use tutti_midi_ci::{
            CanSet, CcIndex, ClusterKind, ColumnSource, ConfirmIcon, ConfirmType, Confirmation,
            ControllerIndexError, CtrlControl, CtrlKind, CtrlRange, CtrlValueKind, CustomResource,
            EntryError, EntryList, ExtensionError, InvalidValue, JsonPointer, LinkRole,
            ListedTwice, ModeId, NotAPeChannel, NotAPeMidiMode, NotAPriority, NotAStateSize,
            NotAStepCount, NotSignificantBits, NotUnixSeconds, OpaqueBody, ParamPath,
            ParamPathError, PeAllCtrlEntry, PeBankProgram, PeBasicChannelRx, PeBasicChannelTx,
            PeBinary, PeChCtrlEntry, PeChannel, PeChannelEntry, PeChannelMode, PeCluster, PeColumn,
            PeController, PeCtrl, PeCtrlMapEntry, PeCurrentMode, PeData, PeDataError, PeDataFault,
            PeDecimal, PeDeviceInfo, PeEncoding, PeExtensions, PeExternalSync, PeJson, PeJsonError,
            PeJsonSchema, PeLink, PeLocalOn, PeMidiMode, PeModeEntry, PeObject, PeOpaque,
            PeProgramEntry, PeResource, PeResourceList, PeSetScope, PeState, PeStateEntry, PeText,
            PeTextError, Place, Priority, PropertyName, PropertyNameError, RequestRefused,
            ResIdUse, ResourceDefaults, ResourceEntry, ResourceEntryBuilder, ResourceId,
            ResourceName, ResourceStore, ResourceTarget, RoleName, SelectorAction, SignificantBits,
            SimpleAction, StandardResource, StateId, StateRev, StateSize, StepCount, StoreError,
            TypeHint, UnixSeconds, UnlistedText, UnmodelledResource, UntypedResource,
        };
        #[cfg(feature = "midi-hardware")]
        pub use tutti_midi_hardware::{PropertyAsk, PropertyCall, PropertyChange, PropertyPeer};
        #[cfg(all(feature = "session", feature = "midi-hardware"))]
        pub use tutti_session::{
            ListedResource, PeFailure, ResourcePeer, Subscription, SubscriptionCause,
        };
    }
}
