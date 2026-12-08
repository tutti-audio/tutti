//! The transport a hosted plugin is handed each block: a pure function of the
//! block's [`Env`](tutti_graph_node::Env) and the project meter.
//!
//! The plugin node does not poll a shared timeline. The executor hands it the
//! block's [`Env`](tutti_graph_node::Env), whose
//! transport is the engine's own playhead at the block's first frame, with
//! every start, stop, seek, tempo or loop edit inside the block in
//! [`Env::changes`](tutti_graph_node::Env::changes). [`Snapshot::at`] reads it at a frame with
//! [`Cx::transport_at`]: the transport the node's **input** was rendered at,
//! its compiled arrival latency earlier, reaching before the block through
//! the executor's transport history. Behind a latent path the plugin is told
//! the playhead of the audio it is processing, not of the graph's own frame,
//! so a tempo-synced effect stays on the beat the audio is on. The walk is
//! the host's own clock, through loop wraps and changes, so what the plugin
//! is told is what the engine played — live, and offline, where the forked
//! node's `Env` is the render's.
//!
//! The mapping onto the plugin ABIs' snapshot is [`transport_info`]; every
//! hosted plugin is told its transport by this one path.
//!
//! Two clocks ride beside the transport, each the node's own: the
//! free-running sample counter ([`SteadyTime`]) and the host's monotonic
//! clock ([`HostClock`], read once per block; none for an offline render).
//! Project time is no clock of the node's: it is the lent tempo map's
//! seconds at the beat the plugin is told, so it is exact through tempo
//! steps and ramps, seeks, loop wraps and stops.

use tutti_graph_node::{Cx, Offset};
use tutti_music::LoopRange;
use tutti_music::{Meter, MeterMap};
use tutti_tempo::TempoView;
use tutti_units::{Beat, BeatDuration, Bpm, SampleRate, Seconds};

use std::sync::Arc;

use tutti_plugin_types::{HostGates, LoopRegion, TransportInfo};
use tutti_rt::Loan;
use tutti_timeline::TimeSignatureSlotReader;

/// The transport facts a plugin snapshot is made of, at one frame.
///
/// Engine types throughout, the same units [`TransportInfo`] carries:
/// [`transport_info`] only adds the meter's signature and bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Snapshot {
    pub(crate) playing: bool,
    pub(crate) recording: bool,
    pub(crate) armed: bool,
    pub(crate) tempo: Bpm,
    /// How the tempo moves across the chunk this snapshot opens, in BPM per
    /// sample ([`slope`]): `0.0` until a map says
    /// otherwise. A raw `f64`: no unit covers a tempo's slope.
    pub(crate) tempo_inc: f64,
    /// The playhead, in quarter notes.
    pub(crate) beat: Beat,
    /// The loop region, when looping.
    pub(crate) looping: Option<LoopRange>,
    /// The loop's bounds in seconds from song start, read from the tempo map
    /// ([`settle`](Snapshot::settle)); `None` until a map has been read or
    /// when not looping.
    pub(crate) loop_seconds: Option<(tutti_units::Seconds, tutti_units::Seconds)>,
    /// The free-running sample counter: frames rendered, not musical time, so
    /// it keeps counting while the transport is stopped and never jumps on a
    /// seek or a wrap. An `i64` because that is what every ABI carries.
    pub(crate) continuous: i64,
    /// The host's monotonic clock at the frame, in nanoseconds
    /// ([`HostClock`]); `None` for an offline render.
    pub(crate) system_time_ns: Option<i64>,
    /// Project time at the frame: the project's tempo map's seconds at
    /// [`beat`](Self::beat), or the beat at the transport's tempo where the
    /// project lends no map; `None` when the result is not finite.
    pub(crate) project_seconds: Option<Seconds>,
    pub(crate) sample_rate: SampleRate,
}

/// The host's monotonic clock, as the plugin ABIs carry it (VST3
/// `systemTime`, VST2 `nanoSeconds`): the OS's monotonic clock in
/// nanoseconds, the clock a plugin compares these fields against.
///
/// Which OS clock it reads is [`tutti_platform::monotonic_ns`]'s.
///
/// The OS's epoch, not one of the host's, so plugins in every process (the
/// host's and each plugin server's) read one timebase without being handed
/// an origin. A node reads it once per block ([`now_ns`](Self::now_ns)) and
/// places each chunk on it by its frame ([`at`](Self::at)), so the time a
/// plugin is told and the frames it is handed advance together.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HostClock;

impl HostClock {
    /// The OS monotonic clock now, in nanoseconds. Audio-thread safe: a
    /// clock read with no lock, no allocation and no syscall beyond the
    /// vDSO's or QPC's. 2^63 ns is 292 years of uptime, so the saturation
    /// is unreachable.
    pub(crate) fn now_ns(self) -> i64 {
        tutti_platform::monotonic_ns()
    }

    /// The clock `frames` past a reading of `block_ns`, at `rate`: where a
    /// chunk starting that far into the block sits on it.
    pub(crate) fn at(block_ns: i64, frames: usize, rate: SampleRate) -> i64 {
        let ns = (frames as f64 * 1e9 / rate.get()).round() as i64;
        block_ns.saturating_add(ns)
    }
}

/// The free-running sample counter a node hands its plugin: frames it has
/// rendered, whatever the transport did.
///
/// Its own count, not [`Env::frame`](tutti_graph_node::Env::frame): the executor's frame is the graph's
/// clock, which a re-prepare (a sample-rate change) starts over, and the plugin
/// ABIs' steady time (VST2 `samplePos`'s continuous twin, VST3
/// `continousTimeSamples`) must never jump. A node keeps one and advances it by
/// every block it renders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SteadyTime(u64);

impl SteadyTime {
    /// Count `frames` more rendered frames.
    pub(crate) fn advance(&mut self, frames: usize) {
        self.0 = self.0.saturating_add(frames as u64);
    }

    /// The counter `at` frames past this one, as the ABIs carry it: an
    /// `i64`. 2^63 frames is three million years at 96 kHz, so the saturation
    /// is unreachable.
    pub(crate) fn at(self, at: usize) -> i64 {
        i64::try_from(self.0.saturating_add(at as u64)).unwrap_or(i64::MAX)
    }
}

/// How the tempo moves over a stretch of `frames` frames that starts at
/// `beat`, in BPM per sample (CLAP's `tempo_inc`: "tempo increment for each
/// sample and until the next time info event"), for a plugin told the stretch
/// by one transport event (a stretch runs to the next event or the chunk's end).
///
/// The map's slope, held inside the segment the stretch starts in
/// ([`TempoView::tempo_slope`]): exact for a
/// [`RampTime`](tutti_tempo::Transition::RampTime) ramp, whose tempo is linear in
/// time, and a step inside the stretch adds no jump to it (a step is an event
/// of its own). `0.0` when the transport is stopped, when the stretch reaches
/// the loop's end (its last frame's beat is past `loop_end`: the beat jumps
/// back there, so no slope describes the stretch), or when a figure is not
/// usable.
pub(crate) fn slope(
    view: &mut TempoView<'_>,
    beat: Beat,
    playing: bool,
    loop_end: Option<Beat>,
    frames: usize,
) -> f64 {
    let rate = view.rate().get();
    if !playing || frames == 0 || !beat.get().is_finite() {
        return 0.0;
    }
    let t0 = view.seconds_at(beat).get();
    if let Some(end) = loop_end {
        let last = tutti_units::Seconds::new(t0 + (frames - 1) as f64 / rate);
        if view.beat_at_seconds(last).get() > end.get() {
            return 0.0;
        }
    }
    let t1 = tutti_units::Seconds::new(t0 + frames as f64 / rate);
    // `.get()`: the slope is a raw `f64` BPM per sample, for the C ABI.
    view.tempo_slope(tutti_units::Seconds::new(t0), t1) / rate
}

impl Snapshot {
    /// Replaces the transport's chord tempo with the project's tempo map's at
    /// the snapshot's beat (which already accounts for latency, loops and
    /// seeks), and clears the slope (`slope` sets it once a stretch's length
    /// is known). Returns the beat the tempo was read at: the snapshot's, or
    /// the beat of a map point it sits within a frame's tolerance before (an
    /// engine's beat on a point's frame can fall an ulp short of the point's
    /// own, which would read the tempo before the point).
    ///
    /// - **`tempo`** is the map's instantaneous tempo there: a step's own
    ///   tempo (not a chord across it), a ramp's curve at that beat.
    ///
    /// A beat that is not finite keeps the transport's tempo.
    pub(crate) fn settle(&mut self, view: &mut TempoView<'_>) -> Beat {
        self.tempo_inc = 0.0;
        self.loop_seconds = self
            .looping
            .map(|l| (view.seconds_at(l.start()), view.seconds_at(l.end())));
        let mut beat = self.beat;
        if !beat.get().is_finite() {
            return beat;
        }
        let map = view.map();
        let start = beat;
        while let Some(point) = map.point_after(beat) {
            if view.frames_between(start, point) > 0 {
                break;
            }
            beat = point;
        }
        self.tempo = view.tempo_at(beat);
        beat
    }

    /// The transport the node's input at frame `offset` was rendered at
    /// ([`Cx::transport_at`]: the node's arrival latency earlier, through
    /// changes, loop wraps and earlier blocks), with `continuous` as the
    /// free-running counter ([`SteadyTime`]) and `block_ns` the `HostClock`
    /// read at the block's first frame (`None` offline). Project time is the
    /// lent tempo map's seconds at the transport's beat (`Cx::project`), the
    /// beat at the block's tempo where none is lent.
    pub(crate) fn at(cx: &Cx<'_>, offset: Offset, continuous: i64, block_ns: Option<i64>) -> Self {
        let t = cx.transport_at(offset);
        let project_seconds = Some(match cx.project.tempo {
            Some(map) => map.seconds_at(t.beat()),
            None => BeatDuration::new(t.beat().get()).to_seconds(t.tempo),
        })
        .filter(|seconds| seconds.get().is_finite());
        Self {
            playing: t.playing,
            recording: t.recording(),
            armed: t.armed(),
            tempo: t.tempo,
            tempo_inc: 0.0,
            beat: t.beat(),
            looping: t.looping,
            loop_seconds: None,
            continuous,
            system_time_ns: block_ns
                .map(|ns| HostClock::at(ns, offset.index(), cx.env.sample_rate)),
            project_seconds,
            sample_rate: cx.env.sample_rate,
        }
    }
}

/// Map `s` onto the snapshot the plugin ABIs read, with `meter`'s signature
/// and bar at the playhead.
pub(crate) fn transport_info(s: &Snapshot, meter: &MeterMap) -> TransportInfo {
    // A beat that is not finite has no bar: it is told at the origin's.
    let position = meter.bar_at(if s.beat.get().is_finite() {
        s.beat
    } else {
        Beat::new(0.0)
    });

    // CLAP's seconds position is project time, or zero without one. The beat
    // is already quarter notes, which is exactly what VST2's `ppqPos` and
    // VST3's `projectTimeMusic` want. `continuous` is the free-running
    // counter.
    let seconds = s.project_seconds.unwrap_or(Seconds::ZERO);
    let mut info = TransportInfo::new(s.sample_rate)
        .tempo(s.tempo)
        .tempo_inc(s.tempo_inc)
        .playing(s.playing)
        .recording(s.recording)
        .armed(s.armed)
        .time_signature(position.signature)
        .bar(position.bar_start, position.bar)
        .beat(s.beat)
        .seconds(seconds)
        .continuous_samples(s.continuous);
    if let Some(range) = s.looping {
        info = info.loop_region(LoopRegion {
            range,
            seconds: s.loop_seconds,
        });
    }
    if let Some(seconds) = s.project_seconds {
        // The one rounding: the ABIs carry project time as an `i64` of frames
        // (an `as` cast saturates, and an `i64` of frames is three million
        // years).
        info = info.position_samples((seconds.get() * s.sample_rate.get()).round() as i64);
    }
    if let Some(ns) = s.system_time_ns {
        info = info.system_time_ns(ns);
    }
    info
}

/// A node's own transport state, the same for both hostings: the project
/// meter's cell it reads and the two clocks that ride beside the transport
/// ([`SteadyTime`], `HostClock`). The tempo map is not
/// here: a node lends it and keeps its cursor beside this (each hosting reads
/// the map its own way).
///
/// [`block`](Self::block) lends what one block reads; [`advance`](Self::advance)
/// counts the block's frames after it, whatever the plugin was told.
#[derive(Clone)]
pub(crate) struct TransportSource {
    /// A reader of the node's meter cell, registered when the source was
    /// built: installing or clearing a meter publishes into it.
    meter: TimeSignatureSlotReader,
    /// The meter read when none is installed (4/4 from bar 0), built once on
    /// the control side because building a `MeterMap` allocates.
    default_meter: MeterMap,
    steady: SteadyTime,
    /// `None` for an offline render: no clock relates to its speed.
    host_clock: Option<HostClock>,
}

impl std::fmt::Debug for TransportSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportSource")
            .field("steady", &self.steady)
            .field("offline", &self.host_clock.is_none())
            .finish_non_exhaustive()
    }
}

impl TransportSource {
    /// A source reading `meter`, nothing rendered, on the host clock.
    pub(crate) fn new(meter: TimeSignatureSlotReader) -> Self {
        Self {
            meter,
            default_meter: MeterMap::default(),
            steady: SteadyTime::default(),
            host_clock: Some(HostClock),
        }
    }

    /// Makes this an offline render's source: no host clock.
    pub(crate) fn go_offline(&mut self) {
        self.host_clock = None;
    }

    /// What one block reads: the meter (one wait-free lend of the node's
    /// cell), the steady counter at the block's first frame, and
    /// the host clock read once, `None` offline or for a plugin told no
    /// transport. Audio thread: no allocation, no free.
    pub(crate) fn block(&mut self, gates: HostGates) -> BlockTransport<'_> {
        let block_ns = self
            .host_clock
            .filter(|_| gates.transport)
            .map(HostClock::now_ns);
        BlockTransport {
            meter: self.meter.lend(),
            default_meter: &self.default_meter,
            steady: self.steady,
            block_ns,
        }
    }

    /// Count `frames` rendered. Never reset, not even by `prepare`: see
    /// [`SteadyTime`].
    pub(crate) fn advance(&mut self, frames: usize) {
        self.steady.advance(frames);
    }
}

/// One block's lend of a `TransportSource`. Dropped before the block ends:
/// it holds the meter's loan.
#[derive(Debug)]
pub(crate) struct BlockTransport<'a> {
    meter: Loan<'a, Option<Arc<MeterMap>>>,
    default_meter: &'a MeterMap,
    steady: SteadyTime,
    block_ns: Option<i64>,
}

impl BlockTransport<'_> {
    /// The block's pieces, borrowed apart: the meter at the playhead's
    /// signature (the installed one, or 4/4), the steady counter at the
    /// block's first frame, and the host clock there.
    pub(crate) fn parts(&mut self) -> (&MeterMap, SteadyTime, Option<i64>) {
        let meter = self.meter.as_deref().unwrap_or(self.default_meter);
        (meter, self.steady, self.block_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_graph_node::{
        Env, ProjectValues, TransportChanges, TransportHistory, TransportPosition,
    };
    use tutti_music::SegmentOrigin;
    use tutti_music::{BeatsPerBar, MeterChange, NoteValue, TimeSignature};
    use tutti_platform::Instant;
    use tutti_tempo::TempoMap;
    use tutti_units::BarNumber;
    use tutti_units::Latency;
    use tutti_units::{Frame, Samples};

    const SR: SampleRate = SampleRate::SR_48K;

    fn env(frame: u64, len: usize, transport: TransportPosition, changes: TransportChanges) -> Env {
        Env {
            frame: Frame::new(frame),
            sample_rate: SR,
            block_len: Samples::new(len),
            transport,
            changes,
            play: tutti_graph_node::PlayClock::ZERO,
        }
    }

    /// The node's own transport path over a project: what a plugin is told
    /// for a chunk, through [`TransportWalk::piece`] over a [`TransportSource`]
    /// whose steady counter persists between reads.
    struct Chunks {
        source: TransportSource,
        map: TempoMap,
        /// Frames the source has counted.
        rendered: u64,
        _signature: crate::PluginTimeSignature,
    }

    impl Chunks {
        /// A project of `map`, with `meter` as its meter (4/4 when `None`).
        fn new(map: TempoMap, meter: Option<MeterMap>) -> Self {
            let signature = crate::PluginTimeSignature::default();
            if let Some(meter) = meter {
                signature.set_meter(tutti_timeline::ProjectMeter::new(meter));
            }
            let mut source = TransportSource::new(signature.reader());
            source.go_offline();
            Self {
                source,
                map,
                rendered: 0,
                _signature: signature,
            }
        }

        /// A constant 120 BPM project, the tempo these tests' transports carry,
        /// so what the plugin is told is the transport's own.
        fn at_120() -> Self {
            Self::new(constant(120.0), None)
        }

        /// The node has rendered `frames` frames of its own, whatever `Env`'s
        /// frame says.
        fn render_to(&mut self, frames: u64) {
            self.source
                .advance(usize::try_from(frames - self.rendered).expect("frames go on"));
            self.rendered = frames;
        }

        /// What the plugin is told for a chunk of `n` frames from frame `from`
        /// of `cx`'s block.
        fn told(&mut self, cx: &Cx<'_>, from: usize, n: usize) -> TransportInfo {
            let mut block = self.source.block(crate::walk_tests::transport_gates());
            let mut info = TransportInfo::new(cx.env.sample_rate);
            let mut changes = tutti_plugin_types::TransportChanges::default();
            crate::TransportWalk::default().piece(
                cx,
                &mut block,
                &mut self.map.view(cx.env.sample_rate),
                &mut info,
                &mut changes,
                cx.env.block_len.get(),
                from,
                n,
                0,
                n,
            );
            info
        }
    }

    /// A constant tempo map.
    fn constant(bpm: f64) -> TempoMap {
        TempoMap::constant(Bpm::of(bpm)).expect("a tempo")
    }

    fn at(i: usize, len: usize) -> Offset {
        Offset::of(Samples::new(i), Samples::new(len))
    }

    /// A node's context in `e` over `project`, with no arrival latency.
    fn cx<'a>(e: &'a Env, project: ProjectValues<'a>) -> Cx<'a> {
        Cx {
            env: e,
            arrival: Latency::ZERO,
            history: TransportHistory::none(),
            project,
        }
    }

    /// Every transport field the snapshot carries is `Env`'s, at the frame
    /// asked for: the block's own transport at its first frame, the beat
    /// advanced to a later frame at the tempo. The continuous counter is the
    /// node's own [`SteadyTime`], not `Env`'s frame (which a re-prepare starts
    /// over).
    #[test]
    fn the_snapshot_is_env_at_the_frame() {
        let t = TransportPosition::new(true, Bpm::of(120.0), Beat::new(2.0), None)
            .with_recording(true)
            .with_armed(true);
        let e = env(1_000, 64, t, TransportChanges::NONE);

        let mut chunks = Chunks::at_120();
        let first = chunks.told(&cx(&e, ProjectValues::NONE), 0, 1);
        assert!(first.state.playing);
        assert!(first.state.recording);
        assert!(first.state.armed);
        assert_eq!(first.timing.tempo.get(), 120.0);
        assert_eq!(first.position.beat.get(), 2.0);
        assert_eq!(first.sample_rate.get(), 48_000.0);

        // 24 frames at 120 BPM / 48 kHz: 24 / 24 000 of a beat.
        // The node has rendered 7 000 frames of its own, whatever `Env`'s
        // frame says (1 000 here: as after a re-prepare restarted the graph).
        chunks.render_to(7_000);
        let later = chunks.told(&cx(&e, ProjectValues::NONE), 24, 1);
        assert_eq!(
            later.position.beat.get(),
            e.transport_at(at(24, 64)).beat().get()
        );
        assert!((later.position.beat.get() - (2.0 + 24.0 / 24_000.0)).abs() < 1e-12);
        assert_eq!(later.position.continuous_samples, 7_024);
    }

    /// A seek and a tempo change inside the block, and a loop wrap: the
    /// snapshot follows each at its frame, exactly as `Env::transport_at`
    /// reports it.
    #[test]
    fn a_seek_a_tempo_change_and_a_loop_wrap_inside_the_block_are_followed() {
        let looping =
            Some(LoopRange::new(Beat::new(4.0), Beat::new(4.0 + 32.0 / 24_000.0)).expect("a loop"));
        let t = TransportPosition::counted(
            true,
            Bpm::of(120.0),
            SegmentOrigin {
                beat: Beat::new(4.0),
                frame: Frame::new(0),
                sample_rate: SR,
            },
            looping,
        );
        let mut changes = TransportChanges::NONE;
        changes
            .push(
                at(40, 64),
                TransportPosition::new(true, Bpm::of(90.0), Beat::new(16.0), None),
            )
            .expect("a change inside the block");
        let e = env(0, 64, t, changes);
        // The project's map is 120 BPM until beat 16, then 90: what the
        // transport's own tempo change (the seek lands on beat 16) agrees with.
        let map = TempoMap::new([
            tutti_tempo::TempoPoint {
                beat: Beat::new(0.0),
                tempo: Bpm::of(120.0),
                transition: tutti_tempo::Transition::Step,
            },
            tutti_tempo::TempoPoint {
                beat: Beat::new(16.0),
                tempo: Bpm::of(90.0),
                transition: tutti_tempo::Transition::Step,
            },
        ])
        .expect("a map");

        let mut chunks = Chunks::new(map, None);
        for i in 0..64 {
            let got = chunks.told(&cx(&e, ProjectValues::NONE), i, 1);
            let want = e.transport_at(at(i, 64));
            assert_eq!(got.position.beat.get(), want.beat().get(), "frame {i}");
            assert_eq!(got.timing.tempo.get(), want.tempo.get(), "frame {i}");
            assert_eq!(
                got.loop_region.is_some(),
                want.looping.is_some(),
                "frame {i}"
            );
        }
        // The wrap: 32 frames into a 32-frame loop is back at its start.
        assert_eq!(
            chunks
                .told(&cx(&e, ProjectValues::NONE), 32, 1)
                .position
                .beat
                .get(),
            4.0
        );
        // The seek, and its tempo.
        let seeked = chunks.told(&cx(&e, ProjectValues::NONE), 40, 1);
        assert_eq!(seeked.position.beat.get(), 16.0);
        assert_eq!(seeked.timing.tempo.get(), 90.0);
        assert!(seeked.loop_region.is_none());
    }

    /// Behind a latent path the snapshot is the transport the node's input
    /// was rendered at: `arrival` frames earlier, in an earlier block, before
    /// the seek this block starts with — not the block's own playhead.
    #[test]
    fn behind_a_latent_path_the_snapshot_is_the_inputs_transport() {
        let mut history = TransportHistory::new();
        let first = env(
            0,
            64,
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(2.0), None),
            TransportChanges::NONE,
        );
        history.observe(&first);
        // A seek at the next block's start.
        let second = env(
            64,
            64,
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(32.0), None),
            TransportChanges::NONE,
        );
        history.observe(&second);
        let cx = Cx {
            env: &second,
            arrival: Latency::new(Samples::new(100)),
            history: &history,
            project: ProjectValues::NONE,
        };
        // Offset 50 of the second block hears frame 14 of the first.
        let got = Chunks::at_120().told(&cx, 50, 1);
        assert_eq!(
            got.position.beat.get(),
            first.transport_at(at(14, 64)).beat().get()
        );
        assert!((got.position.beat.get() - (2.0 + 14.0 / 24_000.0)).abs() < 1e-12);
    }

    /// The signature and bar fields come from the meter map. Left at their
    /// defaults, every hosted plugin is told the song is 4/4 at bar 0.
    #[test]
    fn the_snapshot_carries_the_meter_and_bar() {
        let seven_eight = TimeSignature::new(BeatsPerBar::of(7), NoteValue::EIGHTH);
        let meter = MeterMap::new([MeterChange::new(Beat::new(0.0), seven_eight)]);
        // Bar 2 of 7/8 starts at 3.5 quarter notes, not 7.
        let e = env(
            0,
            64,
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(3.5), None),
            TransportChanges::NONE,
        );
        let out =
            Chunks::new(constant(120.0), Some(meter)).told(&cx(&e, ProjectValues::NONE), 0, 1);

        assert_eq!(out.timing.signature, seven_eight);
        assert_eq!(out.bar.number, BarNumber::new(2));
        // VST2's `bar_start_pos` / VST3's `barPositionMusic` / CLAP's `bar_start`.
        assert!((out.bar.start.get() - 3.5).abs() < 1e-9);
        // And the playhead.
        assert!((out.position.beat.get() - 3.5).abs() < 1e-9);
    }

    fn point(beat: f64, bpm: f64, transition: tutti_tempo::Transition) -> tutti_tempo::TempoPoint {
        tutti_tempo::TempoPoint {
            beat: Beat::new(beat),
            tempo: Bpm::of(bpm),
            transition,
        }
    }

    /// What a plugin is told for a chunk of `chunk` frames starting at `t`'s
    /// beat, over `map`: the transport's own tempo is 120 in every test
    /// below, so any other figure came from the map.
    fn told(map: &TempoMap, t: TransportPosition, chunk: usize) -> TransportInfo {
        let e = env(0, chunk, t, TransportChanges::NONE);
        Chunks::new(map.clone(), None).told(&cx(&e, ProjectValues::NONE), 0, chunk)
    }

    fn rolling(beat: f64) -> TransportPosition {
        TransportPosition::new(true, Bpm::of(120.0), Beat::new(beat), None)
    }

    /// 120 BPM, then 90 from beat 4 (a step: the new tempo from the point's
    /// own beat, no chord across it).
    fn step_map() -> TempoMap {
        TempoMap::new([
            point(0.0, 120.0, tutti_tempo::Transition::Step),
            point(4.0, 90.0, tutti_tempo::Transition::Step),
        ])
        .expect("a map")
    }

    /// 120 to 180 BPM over four beats, tempo linear in time (`RampTime`): it
    /// lasts 1.6 s (mean 150 BPM), 76 800 frames at 48 kHz, so the tempo
    /// climbs 60 / 76 800 BPM per frame, and is 150 at 0.8 s, beat 1.8
    /// ((120 t + 18.75 t^2) / 60 at t = 0.8).
    fn ramp_map() -> TempoMap {
        TempoMap::new([
            point(0.0, 120.0, tutti_tempo::Transition::RampTime { end: None }),
            point(4.0, 180.0, tutti_tempo::Transition::Step),
        ])
        .expect("a map")
    }

    const RAMP_SLOPE: f64 = 60.0 / 76_800.0;

    /// A chunk that starts on a step reports the step's own tempo: the map's
    /// instantaneous tempo at the chunk's beat, not the transport's (the
    /// engine's chord, 120 here), and no slope across a step.
    #[test]
    fn a_chunk_on_a_step_is_told_the_steps_own_tempo() {
        let map = step_map();
        let on = told(&map, rolling(4.0), 64);
        assert_eq!(on.timing.tempo.get(), 90.0);
        assert_eq!(on.timing.tempo_inc, 0.0);
        let before = told(&map, rolling(3.5), 64);
        assert_eq!(before.timing.tempo.get(), 120.0);
        assert_eq!(before.timing.tempo_inc, 0.0);
    }

    /// Inside a `RampTime` ramp the chunk is told the curve's instantaneous
    /// tempo at its start beat and the analytic slope, whatever the chunk's
    /// length (tempo is linear in time).
    #[test]
    fn a_chunk_in_a_ramp_is_told_the_curve_and_its_slope() {
        let map = ramp_map();
        for chunk in [64, 1_000] {
            let got = told(&map, rolling(1.8), chunk);
            assert!(
                (got.timing.tempo.get() - 150.0).abs() < 1e-6,
                "tempo {}",
                got.timing.tempo.get()
            );
            assert!(
                (got.timing.tempo_inc - RAMP_SLOPE).abs() < 1e-9,
                "slope {} for {chunk} frames",
                got.timing.tempo_inc
            );
        }
    }

    /// A stretch is told the slope of the segment it starts in, and a map
    /// point inside it does not zero it (`transport_walk` splits the chunk at
    /// the point, so the stretch before it has a slope that is right). The slope is held to the segment's end: it is
    /// not the change of tempo from the stretch's start to the tempo one
    /// stretch later, which past a point reads the next segment. A chunk that
    /// *starts* on a point has the point's segment's slope.
    #[test]
    fn a_stretch_with_a_point_inside_is_told_its_segments_slope() {
        let map = TempoMap::new([
            point(0.0, 120.0, tutti_tempo::Transition::RampTime { end: None }),
            point(4.0, 180.0, tutti_tempo::Transition::RampTime { end: None }),
            point(8.0, 60.0, tutti_tempo::Transition::Step),
        ])
        .expect("a map");
        // 1000 frames at 180 BPM is 0.0625 beat: past beat 4 from 3.99. The
        // first segment is the 120 -> 180 ramp (RAMP_SLOPE a frame), held to
        // its end at beat 4; the chunk's tempo is that ramp's, just under 180.
        let across = told(&map, rolling(3.99), 1_000);
        assert!((across.timing.tempo.get() - 180.0).abs() < 0.5);
        assert!(
            (across.timing.tempo_inc - RAMP_SLOPE).abs() < 1e-9,
            "slope {}",
            across.timing.tempo_inc
        );
        // On the point: 180 to 60 over four beats, 2 s (mean 120 BPM), so
        // -120 BPM over 96 000 frames.
        let on = told(&map, rolling(4.0), 64);
        assert!((on.timing.tempo.get() - 180.0).abs() < 1e-9);
        assert!(
            (on.timing.tempo_inc - (-120.0 / 96_000.0)).abs() < 1e-9,
            "slope {}",
            on.timing.tempo_inc
        );
    }

    /// A stopped transport has no slope, though the map has one at its
    /// playhead; the tempo is still the map's.
    #[test]
    fn a_stopped_transport_is_told_no_slope() {
        let stopped = TransportPosition::new(false, Bpm::of(120.0), Beat::new(1.8), None);
        let got = told(&ramp_map(), stopped, 64);
        assert!((got.timing.tempo.get() - 150.0).abs() < 1e-6);
        assert_eq!(got.timing.tempo_inc, 0.0);
    }

    /// A chunk that crosses the loop's end is told no slope: the beat jumps
    /// back, so the ramp ahead is not what the plugin plays. One that stays
    /// inside the loop keeps it.
    #[test]
    fn a_chunk_crossing_the_loop_end_is_told_no_slope() {
        let looped = |end: f64| {
            TransportPosition::new(
                true,
                Bpm::of(120.0),
                Beat::new(1.8),
                Some(LoopRange::new(Beat::new(1.0), Beat::new(end)).expect("a loop")),
            )
        };
        // 64 frames at 150 BPM is 0.0033 beat.
        let crossing = told(&ramp_map(), looped(1.801), 64);
        assert_eq!(crossing.timing.tempo_inc, 0.0);
        let inside = told(&ramp_map(), looped(3.0), 64);
        assert!((inside.timing.tempo_inc - RAMP_SLOPE).abs() < 1e-9);
    }

    /// The loop's bounds reach the plugin in seconds, read from the tempo map
    /// (CLAP's `loop_start_seconds`, `loop_end_seconds`). Over `step_map`
    /// (120 BPM, 90 from beat 4) a loop over beats 2..8 starts at 2 beats of
    /// 0.5 s, 1 s, and ends after the 2 s of beats 0..4 and 4 beats of
    /// 2/3 s, 2 + 8/3 s; a transport that is not looping carries none.
    #[test]
    fn a_loop_is_told_its_bounds_in_seconds_from_the_tempo_map() {
        let looped = TransportPosition::new(
            true,
            Bpm::of(120.0),
            Beat::new(3.0),
            Some(LoopRange::new(Beat::new(2.0), Beat::new(8.0)).expect("a loop")),
        );
        let got = told(&step_map(), looped, 64);
        let (start, end) = got
            .loop_region
            .and_then(|l| l.seconds)
            .expect("a looping transport");
        assert!((start.get() - 1.0).abs() < 1e-9, "start {}", start.get());
        assert!(
            (end.get() - (2.0 + 8.0 / 3.0)).abs() < 1e-9,
            "end {}",
            end.get()
        );
        assert_eq!(told(&step_map(), rolling(3.0), 64).loop_region, None);
    }

    /// A constant map is its tempo and no slope.
    #[test]
    fn a_constant_map_is_its_tempo_and_no_slope() {
        let got = told(&constant(97.0), rolling(2.0), 64);
        assert_eq!(got.timing.tempo.get(), 97.0);
        assert_eq!(got.timing.tempo_inc, 0.0);
    }

    /// The project values over `map`: what the engine lends a block.
    fn lent(map: &TempoMap) -> ProjectValues<'_> {
        ProjectValues {
            tempo: Some(map),
            ..ProjectValues::NONE
        }
    }

    /// What the plugin is told at frame `i` of `e`, over `map` lent as the
    /// block's own, and the project time in frames its snapshot carries.
    fn told_at(map: &TempoMap, e: &Env, i: usize) -> (TransportInfo, i64) {
        let info = Chunks::new(map.clone(), None).told(&cx(e, lent(map)), i, 1);
        let samples = info.position.samples.expect("a finite beat is told a time");
        (info, samples)
    }

    /// 120 BPM on beats `[0, 4)`, then 60.
    fn two_steps() -> TempoMap {
        TempoMap::new([
            point(0.0, 120.0, tutti_tempo::Transition::Step),
            point(4.0, 60.0, tutti_tempo::Transition::Step),
        ])
        .expect("a map")
    }

    /// **A seek over a stepped map is told the map's seconds at the beat**:
    /// beats 0 to 4 at 120 BPM take 2 s and beats 4 to 6 at 60 BPM take 2 s,
    /// so beat 6 is 4 s (192 000 frames at 48 kHz) and beat 2 is 1 s.
    #[test]
    fn a_seek_over_a_stepped_map_is_told_the_maps_seconds_at_the_beat() {
        let map = two_steps();
        let (far, far_samples) =
            told_at(&map, &env(0, 64, rolling(6.0), TransportChanges::NONE), 0);
        assert_eq!(far_samples, 192_000);
        assert_eq!(far.position.seconds.get(), 4.0);
        let (_, near) = told_at(&map, &env(0, 64, rolling(2.0), TransportChanges::NONE), 0);
        assert_eq!(near, 48_000);
    }

    /// **A loop wrap is told the map's seconds at the beat it wraps to**,
    /// not the time played since the seek: 120 BPM on `[0, 2)`, 60 on
    /// `[2, 4)`, 120 from 4, a loop over `[1, 5)` and a block that begins at
    /// beat 4.5. Beat 5 is 12 000 frames in; the first frame at beat 1 is
    /// 0.5 s, and 24 frames on (0.0005 beat at 120 BPM) is 0.5005 s.
    #[test]
    fn a_loop_wrap_is_told_the_maps_seconds_at_the_beat_it_wraps_to() {
        let map = TempoMap::new([
            point(0.0, 120.0, tutti_tempo::Transition::Step),
            point(2.0, 60.0, tutti_tempo::Transition::Step),
            point(4.0, 120.0, tutti_tempo::Transition::Step),
        ])
        .expect("a map");
        let looping = LoopRange::new(Beat::new(1.0), Beat::new(5.0)).expect("a loop");
        let t = TransportPosition::new(true, Bpm::of(120.0), Beat::new(4.5), Some(looping));
        let e = env(0, 16_384, t, TransportChanges::NONE);

        let (before, _) = told_at(&map, &e, 11_999);
        assert!(before.position.beat.get() > 4.99, "still before the wrap");
        let (on, on_samples) = told_at(&map, &e, 12_000);
        assert!(
            (on.position.beat.get() - 1.0).abs() < 1e-9,
            "the wrap's beat"
        );
        assert!((on_samples - 24_000).abs() <= 1, "0.5 s, got {on_samples}");
        let (_, later) = told_at(&map, &e, 12_024);
        assert!((later - 24_024).abs() <= 1, "0.5005 s, got {later}");
    }

    /// **A constant map is told the beat's time at its tempo**:
    /// `beat * 60 / 93` seconds.
    #[test]
    fn a_constant_map_is_told_the_beats_time_at_its_tempo() {
        let map = constant(93.0);
        for beat in [0.0, 1.0, 5.0, 123.25] {
            let (info, samples) =
                told_at(&map, &env(0, 64, rolling(beat), TransportChanges::NONE), 0);
            let seconds = beat * 60.0 / 93.0;
            assert!(
                (info.position.seconds.get() - seconds).abs() < 1e-9,
                "beat {beat}"
            );
            assert_eq!(samples, (seconds * 48_000.0).round() as i64, "beat {beat}");
        }
    }

    /// **A tempo edit with no seek moves the told time**: the playhead stays
    /// on beat 4 and the map changes from 120 to 60 BPM, so its time goes
    /// from 2 s to 4 s.
    #[test]
    fn a_tempo_edit_with_no_seek_moves_the_told_time() {
        let e = env(0, 64, rolling(4.0), TransportChanges::NONE);
        assert_eq!(told_at(&constant(120.0), &e, 0).1, 96_000);
        assert_eq!(told_at(&constant(60.0), &e, 0).1, 192_000);
    }

    /// **A stopped transport holds its time** (conformance
    /// `tutti.transport.vst2#3`: `samplePos` is filled and holds while
    /// stopped): the same beat is told the same frames at every read, 1.5 s
    /// for beat 3 at 120 BPM.
    #[test]
    fn a_stopped_transport_holds_its_told_time() {
        let stopped = TransportPosition::new(false, Bpm::of(120.0), Beat::new(3.0), None);
        let e = env(0, 64, stopped, TransportChanges::NONE);
        let map = constant(120.0);
        for i in [0, 17, 63] {
            assert_eq!(told_at(&map, &e, i).1, 72_000, "frame {i}");
        }
    }

    /// **A tempo-change block is told the new segment's seconds at the
    /// change's frame**: beat `4 - 32/24000` at 120 BPM reaches beat 4, where
    /// the map steps to 60 BPM, at frame 32; that is 2 s (96 000 frames), and
    /// 8 frames on is 8 more (a frame is 1/48000 of a beat at 60 BPM).
    #[test]
    fn a_tempo_change_block_is_told_the_new_segments_seconds_at_the_changes_frame() {
        let start =
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(4.0 - 32.0 / 24_000.0), None);
        let mut changes = TransportChanges::NONE;
        changes
            .push(
                at(32, 64),
                TransportPosition::new(true, Bpm::of(60.0), Beat::new(4.0), None),
            )
            .expect("a change inside the block");
        let e = env(0, 64, start, changes);
        let map = two_steps();
        let at_change = told_at(&map, &e, 32).1;
        assert!((at_change - 96_000).abs() <= 1, "got {at_change}");
        let later = told_at(&map, &e, 40).1;
        assert!((later - 96_008).abs() <= 1, "got {later}");
    }

    /// **A ramp is told the curve's seconds**: 120 to 180 BPM over four
    /// beats, tempo linear in time, lasts 1.6 s, and is at beat 1.8 at 0.8 s.
    #[test]
    fn a_ramp_is_told_the_curves_seconds() {
        let map = ramp_map();
        let (mid, mid_samples) =
            told_at(&map, &env(0, 64, rolling(1.8), TransportChanges::NONE), 0);
        assert!((mid.position.seconds.get() - 0.8).abs() < 1e-9);
        assert_eq!(mid_samples, 38_400);
        let (end, end_samples) =
            told_at(&map, &env(0, 64, rolling(4.0), TransportChanges::NONE), 0);
        assert!((end.position.seconds.get() - 1.6).abs() < 1e-9);
        assert_eq!(end_samples, 76_800);
    }

    /// **A `Cx` with no lent map is told the beat's time at the block's
    /// tempo**: beat 5 at 90 BPM is 10/3 s.
    #[test]
    fn a_cx_with_no_map_is_told_the_beats_time_at_the_blocks_tempo() {
        let t = TransportPosition::new(true, Bpm::of(90.0), Beat::new(5.0), None);
        let e = env(0, 64, t, TransportChanges::NONE);
        let info = Chunks::at_120().told(&cx(&e, ProjectValues::NONE), 0, 1);
        assert!((info.position.seconds.get() - 5.0 * 60.0 / 90.0).abs() < 1e-9);
        assert_eq!(info.position.samples, Some(160_000));
    }

    /// **A beat that is not finite is told no samples and zero seconds**,
    /// whether the time comes from the lent map or from the block's tempo.
    #[test]
    fn a_non_finite_beat_is_told_no_samples_and_zero_seconds() {
        let map = constant(120.0);
        for beat in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let t = TransportPosition::new(true, Bpm::of(120.0), Beat::new(beat), None);
            let e = env(0, 64, t, TransportChanges::NONE);
            for project in [ProjectValues::NONE, lent(&map)] {
                let info = Chunks::at_120().told(&cx(&e, project), 0, 1);
                assert_eq!(info.position.samples, None, "beat {beat}");
                assert_eq!(info.position.seconds.get(), 0.0, "beat {beat}");
            }
        }
    }

    /// **A latent read is told the lent map's seconds at the earlier block's
    /// beat**: the input at offset 50 of the second block is frame 14 of the
    /// first, beat `2 + 14/24000` at 120 BPM, and the lent map is 60 BPM, so
    /// that beat is told at 60 BPM, not the transport's 120.
    #[test]
    fn a_latent_read_is_told_the_lent_maps_seconds_at_the_earlier_blocks_beat() {
        let mut history = TransportHistory::new();
        let first = env(
            0,
            64,
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(2.0), None),
            TransportChanges::NONE,
        );
        history.observe(&first);
        let second = env(64, 64, rolling(32.0), TransportChanges::NONE);
        history.observe(&second);
        let map = constant(60.0);
        let cx = Cx {
            env: &second,
            arrival: Latency::new(Samples::new(100)),
            history: &history,
            project: lent(&map),
        };
        let info = Chunks::at_120().told(&cx, 50, 1);
        // At 60 BPM a beat is a second: 48 000 frames.
        let want: f64 = (2.0 + 14.0 / 24_000.0) * 48_000.0;
        assert_eq!(info.position.samples, Some(want.round() as i64));
    }

    /// **The host clock is the block's reading advanced by the chunk's
    /// frames**, and an offline render (no reading) reports none. 48 frames at
    /// 48 kHz are 1 ms.
    #[test]
    fn the_host_clock_is_the_blocks_reading_at_the_chunks_frame() {
        let e = env(
            0,
            64,
            TransportPosition::new(true, Bpm::of(120.0), Beat::new(0.0), None),
            TransportChanges::NONE,
        );
        let block_ns = Some(5_000_000_000);
        let ns_at = |i: usize, block_ns: Option<i64>| {
            Snapshot::at(&cx(&e, ProjectValues::NONE), at(i, 64), 0, block_ns).system_time_ns
        };
        assert_eq!(ns_at(0, block_ns), Some(5_000_000_000));
        assert_eq!(ns_at(48, block_ns), Some(5_001_000_000));
        assert_eq!(ns_at(48, None), None);

        // The OS's monotonic clock: `Instant` reads the same clock on
        // every platform (`CLOCK_MONOTONIC`, `CLOCK_UPTIME_RAW`, QPC), so
        // a reading sits between two of its own, with a millisecond of
        // slack for the conversions. The second reading is taken once the
        // clock has moved 20 ms; a clock that never moves trips the guard.
        let before = Instant::now();
        let deadline = before + std::time::Duration::from_secs(60);
        let x = HostClock.now_ns();
        let mut y = HostClock.now_ns();
        while y < x + 20_000_000 {
            assert!(Instant::now() < deadline, "the clock did not advance");
            y = HostClock.now_ns();
        }
        let elapsed = i64::try_from(before.elapsed().as_nanos()).expect("fits");
        assert!(
            y - x <= elapsed + 1_000_000,
            "a reading is no further on than Instant says"
        );
    }
}
