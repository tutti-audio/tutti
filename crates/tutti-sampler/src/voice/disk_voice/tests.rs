use super::*;
use crate::VoiceWindow;
use crate::streamer::{RegionBuffer, StreamId};
use crate::testing::MockTransport;
use std::path::PathBuf;
use tutti_buffers::MaxBlock;
use tutti_buffers::Planes;
use tutti_fixtures::render_blocks;
use tutti_graph::RenderMode;
use tutti_graph::contract::{self, Direct};
use tutti_units::{Beat, BeatDuration, Bpm, Samples};

/// The rate the tests' blocks run at.
const SR: f64 = 44_100.0;

/// A voice placed at beat 0 over `samples` (at straight positions `0..`) and
/// a transport rolling from beat 0, which `play` moves after each block: at
/// 44.1 kHz and 120 bpm the voice reads one file frame per output frame.
fn rolling_voice(samples: &[(f32, f32)]) -> (DiskVoice<f32>, Arc<MockTransport>) {
    let voice = make_clip_reader(samples, Beat::new(0.0), None);
    (
        voice,
        MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0)),
    )
}

/// `n` frames of `voice` as one block, then the transport moved past them.
fn run_block(voice: &mut DiskVoice<f32>, t: &MockTransport, n: usize) -> Vec<Vec<f32>> {
    render_blocks(voice, n, n, |n| {
        let env = t.env(n, SampleRate::of(SR));
        t.advance(n as i64, SampleRate::of(SR));
        env
    })
}

/// One block of `n` frames of `voice` under `t`, at `rate`, as its render
/// mode renders it (an offline fork outside `RtScope`).
fn under(voice: &mut DiskVoice<f32>, t: &MockTransport, rate: f64, n: usize) -> Vec<Vec<f32>> {
    let mode = match &voice.reader {
        Reader::File(offline) => offline.render_mode.unwrap_or(RenderMode::Realtime),
        Reader::Ring { .. } | Reader::Template(_) => RenderMode::Realtime,
    };
    let prepare =
        Prepare::new(SampleRate::of(rate), MaxBlock::of(Samples::new(n))).with_render_mode(mode);
    contract::drive_input_in(
        voice,
        &prepare,
        &t.env(n, prepare.sample_rate()),
        Planes::default(),
        &[],
        &[],
    )
    .audio
}

/// Tests still author stereo pairs for readability; flatten them at the one
/// boundary rather than rewriting every fixture. The frames land at
/// straight positions `0..`.
fn make_reader_with_samples(samples: &[(f32, f32)]) -> (SharedReader<f32>, tutti_rt::PosReader) {
    make_reader_at(samples, 0)
}

/// [`make_reader_with_samples`], the frames landing at straight positions
/// `start..` (where a placed voice reads them).
fn make_reader_at(samples: &[(f32, f32)], start: u64) -> (SharedReader<f32>, tutti_rt::PosReader) {
    let (mut writer, reader, pos) =
        RegionBuffer::with_capacity(StreamId::of(1), PathBuf::new(), samples.len() + 64, 2u16);
    writer.reset(start);
    writer.set_play(start);
    let flat: Vec<f32> = samples.iter().flat_map(|&(l, r)| [l, r]).collect();
    writer.push_interleaved(&flat).expect("the ring\'s width");
    (reader, pos)
}

/// A voice over the test ring `ring` (read through `pos`) at the ring's own
/// width, with no stream origin.
pub(crate) fn voice_over(
    ring: SharedReader<f32>,
    pos: tutti_rt::PosReader,
    state: Arc<Cells>,
    config: DiskVoiceConfig,
) -> DiskVoice<f32> {
    let width = crate::voice_width(ring.channels()).expect("a test ring's width is a voice's");
    let place = Place::for_channels(ring.channel_set(), width)
        .expect("a test ring is placeable at its own width");
    let control = ring.control_reader();
    DiskVoice::new(
        ring,
        RingReader::new(pos, control),
        width,
        place,
        state,
        config,
        None,
    )
}

/// A streamed pool row over `voice`, at unity gain and `stretch`: its stream is a
/// handle no streamer serves, which holds the stream's loop and direction cells.
pub(crate) fn streamed_row(
    voice: DiskVoice<f32>,
    stretch: tutti_units::StretchFactor,
) -> crate::Row<f32> {
    let (tx, _streamer) = std::sync::mpsc::sync_channel(8);
    let stream =
        crate::StreamHandle::detached(StreamId::of(1), crate::streamer::StreamerPort::new(tx));
    crate::Row::from(
        crate::VoiceNodeConfig::streaming(
            voice,
            stream,
            Amplitude::UNITY,
            stretch,
            tutti_units::Cents::new(0.0),
        )
        .expect("a stereo-or-narrower voice at unity gain"),
    )
}

/// A pool of `width` outputs over one streamed row at key 0: its voice
/// arrives at the first block.
pub(crate) fn pool_of(row: crate::Row<f32>, width: usize) -> crate::VoicePool<f32> {
    let config = crate::VoicePoolConfig::<f32>::new(
        ChannelLayout::try_from(width).expect("a test width is small"),
    )
    .expect("a sampler width")
    .row(crate::SlotId(0), row)
    .expect("one row in a free key");
    crate::VoicePool::from(config)
}

/// At unity rate a placed voice reads one file frame per output
/// frame, exactly: output frame `i` is the ring's frame `i`, and after 8
/// blocks of 64 it stands on frame 511.
///
/// A reader that popped four frames of interpolation head-room per block
/// and dropped them would run 68/64 fast: every streamed file a
/// quarter-tone sharp with its level and waveform intact. Reading by
/// position has no fetch step to get wrong, but the step is still the one
/// quantity that decides pitch, so it stays pinned.
#[test]
fn process_reads_one_file_frame_per_output_frame_at_unity_rate() {
    const BLOCK: usize = 64;
    const BLOCKS: usize = 8;
    let samples: Vec<(f32, f32)> = (0..2048)
        .map(|i| (i as f32 * 0.001, i as f32 * 0.001))
        .collect();
    let (mut voice, t) = rolling_voice(&samples);

    for block in 0..BLOCKS {
        let out = run_block(&mut voice, &t, BLOCK);
        for (i, &got) in out[0].iter().enumerate() {
            let frame = block * BLOCK + i;
            assert_eq!(got, samples[frame].0, "output frame {frame}");
        }
    }
    assert_eq!(
        voice.live().read_to(),
        SamplePosition::new((BLOCK * BLOCKS - 1) as f64)
    );
}

// --- DiskVoice: placement gate ---

/// A voice at 44.1 kHz over a ring holding `samples` from straight
/// position 0.
fn make_clip_reader(
    samples: &[(f32, f32)],
    start_beat: Beat,
    duration: Option<BeatDuration>,
) -> DiskVoice<f32> {
    make_clip_reader_at(samples, 0, start_beat, duration)
}

/// [`make_clip_reader`] over a ring holding `samples` from `at` on.
fn make_clip_reader_at(
    samples: &[(f32, f32)],
    at: u64,
    start_beat: Beat,
    duration: Option<BeatDuration>,
) -> DiskVoice<f32> {
    let state = Arc::new(Cells::new());
    let (ring, pos) = make_reader_at(samples, at);
    voice_over(
        ring,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow {
                start: start_beat,
                duration,
            },
            file_sample_rate: SampleRate::SR_44K1,
        },
    )
}

/// A disk voice sizes its block positions from `Prepare::max_block`,
/// and a re-prepare resizes them (512, then 1024, then 64); a voice
/// never prepared (one that only plays in a pool) carries none, and
/// neither does a clone.
#[test]
fn a_disk_voice_sizes_its_positions_from_max_block() {
    let mut voice = make_clip_reader(&[(0.0, 0.0); 8], Beat::new(0.0), None);
    assert_eq!(voice.positions.len(), 0);
    for max in [512usize, 1024, 64] {
        voice.prepare(&Prepare::new(
            SampleRate::of(SR),
            MaxBlock::of(Samples::new(max)),
        ));
        assert_eq!(voice.positions.len(), max, "at {max}");
    }
    assert_eq!(voice.clone().positions.len(), 0);
}

/// A 48 kHz file in a 44.1 kHz session must read where the clock puts
/// the playhead in the *file's* frames — `src_ratio` applied exactly once.
///
/// `file_sample_rate` is the file's rate (`ports.rs` hands over the one
/// the streamer recorded), so the gate already measures in file frames;
/// composing the conversion into the gate as well applied it twice. Every
/// other streaming fixture hardcodes 44100 against a default `src_ratio` of
/// 1.0 — the one value that makes a double-multiply invisible. Observed
/// where the reader says it plays (`Ring::play`, what the streamer fills).
#[test]
fn placement_gate_applies_src_ratio_exactly_once() {
    let samples: Vec<_> = (1..64).map(|i| (i as f32, i as f32)).collect();
    let transport = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));

    let (ring, pos) = make_reader_with_samples(&samples);
    let state = Arc::new(Cells::new());
    let src = 48_000.0 / 44_100.0;
    state.set_src_ratio(tutti_units::SrcRatio::new(src));

    let mut reader = voice_over(
        Arc::clone(&ring),
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow {
                start: Beat::new(0.0),
                duration: None,
            },
            // The file's rate, as `ports.rs` hands it over: session × src.
            file_sample_rate: SampleRate::of(44_100.0 * src),
        },
    );

    // Two seconds in at 120 BPM = beat 4.0.
    transport.set_beat(Beat::new(4.0));
    reader.set_render(SampleRate::SR_44K1, RenderMode::Realtime);
    under(&mut reader, &transport, SR, 1);
    let offset = ring.play() as f64;

    // 2 s of a 48 kHz file is 96000 file samples — src_ratio applied once.
    let expected = 2.0 * 48_000.0;
    assert!(
        (offset - expected).abs() < 1.0,
        "expected ~{expected} file samples, got {offset} \
         (a double-applied src_ratio gives ~{})",
        expected * src
    );
}

/// A varispeed change moves where the voice reads, without any beat
/// discontinuity.
///
/// A cursor watching beats is blind to it: at beat 20 of a 120 BPM
/// timeline, 1.0x -> 2.0x relocates the file position by 441 000 frames
/// while the transport reports the same beat, at the same tempo, still
/// rolling. The next block reads where the gate puts the playhead at the
/// new speed and tells the streamer so (`Ring::play`), which fills there.
#[test]
fn a_varispeed_change_moves_the_read_without_any_beat_discontinuity() {
    let samples: Vec<_> = (1..4096)
        .map(|i| (i as f32 * 0.001, i as f32 * 0.001))
        .collect();
    let transport = MockTransport::rolling(Beat::new(20.0), Bpm::of(120.0));
    let mut reader = make_clip_reader(&samples, Beat::new(0.0), None);
    let ring = Arc::clone(reader.live().ring());

    under(&mut reader, &transport, SR, 1);
    let before = ring.play();
    assert_eq!(before, 441_000, "10 s of a 44.1 kHz file");

    let beat_before = transport.beat();
    reader.set_speed(PlaybackRate::of(2.0));
    under(&mut reader, &transport, SR, 1);
    assert_eq!(
        transport.beat(),
        beat_before,
        "the playhead must not have moved; otherwise this proves nothing"
    );
    assert_eq!(ring.play(), 882_000, "at 2x beat 20 is 20 s in");
    // One frame on: two file frames on.
    transport.advance(1, SampleRate::of(SR));
    under(&mut reader, &transport, SR, 1);
    assert_eq!(ring.play(), 882_002, "a frame later, two file frames on");
}

/// A fork past its window closes its file, and one inside it holds it
/// open: a render of many voices keeps a file open per voice sounding.
#[test]
fn a_fork_closes_its_file_once_past_its_window() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("ramp.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).expect("writes");
    for i in 0..60_000 {
        w.write_sample(i as f32 * 1e-5).expect("writes");
        w.write_sample(i as f32 * 1e-5).expect("writes");
    }
    w.finalize().expect("writes");
    let mut streamer =
        crate::DiskStreamer::manual(SampleRate::SR_48K, Default::default()).expect("builds");
    let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
    let (_stream, reader) =
        crate::testing::wait_for_open(&mut streamer, opening).expect("the file opens");
    // Beats [0, 1): 24 000 frames at 120 BPM.
    let voice = crate::DiskVoice::from_reader(
        reader,
        VoiceWindow::span(Beat::new(0.0), BeatDuration::new(1.0)),
    );

    let render = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
    let mut copy = voice.fork_copy();
    copy.set_render(SampleRate::SR_48K, RenderMode::Offline);
    let is_open = |copy: &DiskVoice<f32>| {
        let Reader::File(offline) = &copy.reader else {
            return false;
        };
        offline.read.as_ref().is_some_and(OfflineRead::is_open)
    };
    let mut played = 0;
    while played < 30_000 {
        under(&mut copy, &render, 48_000.0, 64);
        played += 64;
        render.advance(64, SampleRate::SR_48K);
        if played == 1_024 {
            assert!(is_open(&copy), "the file is open while the clip plays");
        }
    }
    assert!(!is_open(&copy), "the file is still open past the window");
}

/// A fork prepared for a realtime render renders silence and latches a fault
/// without allocating, rather than block the audio thread on its file read; prepared offline, the
/// same fork plays the file.
#[test]
fn a_fork_prepared_realtime_latches_instead_of_reading_its_file() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("ramp.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).expect("writes");
    for i in 0..20_000 {
        w.write_sample((i + 1) as f32 * 1e-5).expect("writes");
        w.write_sample((i + 1) as f32 * 1e-5).expect("writes");
    }
    w.finalize().expect("writes");
    let mut streamer =
        crate::DiskStreamer::manual(SampleRate::SR_48K, Default::default()).expect("builds");
    let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
    let (_stream, reader) =
        crate::testing::wait_for_open(&mut streamer, opening).expect("the file opens");
    let voice = crate::DiskVoice::from_reader(reader, VoiceWindow::from(Beat::new(0.0)));
    let clock = MockTransport::rolling(Beat::new(0.25), Bpm::of(120.0));

    let mut offline = voice.fork_copy();
    offline.set_render(SampleRate::SR_48K, RenderMode::Offline);
    assert!(
        under(&mut offline, &clock, 48_000.0, 64)[0]
            .iter()
            .all(|&s| s != 0.0)
    );
    assert!(offline.fault().expect("a fork").fault().is_none());

    // Prepared realtime by `Direct`: the audio thread finds the fault, so it
    // is latched without allocating.
    let mut realtime = Direct::new(voice.fork_copy(), SampleRate::SR_48K, 64);
    let health = realtime.node.fault().expect("a fork");
    assert!(health.fault().is_none());
    realtime.block_in(&clock.env(64, SampleRate::SR_48K));
    assert!(
        realtime
            .outputs_mut()
            .iter()
            .all(|c| c.iter().all(|&s| s == 0.0))
    );
    assert!(health.fault().is_some());
}

/// A stopped clock silences a fork mid-clip, in a 64-frame block and
/// in one-frame ones: the clock stops where it stands (its beat does not
/// move), and the read must not run on as if it still rolled. The
/// placement is the memory tier's too (`memory_source`'s
/// `a_stopped_clock_silences_a_placed_read`).
#[test]
fn a_stopped_clock_silences_a_fork() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("ramp.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).expect("writes");
    for i in 0..20_000 {
        w.write_sample((i + 1) as f32 * 1e-5).expect("writes");
        w.write_sample((i + 1) as f32 * 1e-5).expect("writes");
    }
    w.finalize().expect("writes");
    let mut streamer =
        crate::DiskStreamer::manual(SampleRate::SR_48K, Default::default()).expect("builds");
    let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
    let (_stream, reader) =
        crate::testing::wait_for_open(&mut streamer, opening).expect("the file opens");
    let voice = crate::DiskVoice::from_reader(reader, VoiceWindow::from(Beat::new(0.0)));

    for single in [false, true] {
        let mut copy = voice.fork_copy();
        copy.set_render(SampleRate::SR_48K, RenderMode::Offline);
        let clock = MockTransport::rolling(Beat::new(0.25), Bpm::of(120.0));
        let blk = |copy: &mut DiskVoice<f32>| -> Vec<f32> {
            if single {
                (0..64)
                    .map(|_| under(copy, &clock, 48_000.0, 1)[0][0])
                    .collect()
            } else {
                under(copy, &clock, 48_000.0, 64).swap_remove(0)
            }
        };
        assert!(
            blk(&mut copy).iter().all(|&s| s != 0.0),
            "single frames {single}: rolling, the clip plays"
        );
        clock.set_rolling(false);
        assert!(
            blk(&mut copy).iter().all(|&s| s == 0.0),
            "single frames {single}: stopped, the fork plays on"
        );
    }
}

/// A clone never holds the live reader (the reader is the live voice's
/// alone). Here the live voice claims a block and a clone of it renders:
/// the ranges the live block claimed must still stand, and the clone
/// renders nothing into them.
#[test]
fn a_clone_holds_no_live_reader() {
    let (mut writer, ring, pos) =
        RegionBuffer::with_capacity(StreamId::of(1), PathBuf::new(), 4_096, 2u16);
    writer
        .push_interleaved(&[0.5; 2 * 1_000])
        .expect("the ring\'s width");
    let state = Arc::new(Cells::new());
    let mut live = voice_over(
        ring,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
    );
    let t = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
    run_block(&mut live, &t, 64);
    let claimed = writer.in_flight_end();
    assert!(claimed > 0, "the live block claimed nothing");
    let mut clone = live.clone();
    let out = run_block(&mut clone, &t, 64);
    assert!(
        out.iter().flatten().all(|&s| s == 0.0),
        "a clone renders silence"
    );
    assert_eq!(
        writer.in_flight_end(),
        claimed,
        "a clone spoke for the live reader"
    );
    assert!(
        clone.fork_copy().fault().is_some(),
        "a clone of a live voice forks to a file read"
    );
    assert!(
        clone.clone().fork_copy().fault().is_some(),
        "a clone of a clone forks to a file read"
    );
}

/// A fork of a disk voice never touches the live stream: rendered
/// inside its window on the render's transport, it tells the live streamer
/// no position (so the live window stays where the live voice reads), and
/// its controls are its own. What it plays instead is
/// `tests/offline/offline_disk_voice.rs`'s. The node's fork source forks it for an
/// offline render and refuses a live one, which would read the file
/// on the audio thread.
#[test]
fn a_fork_never_touches_the_live_stream() {
    let samples: Vec<_> = (1..4096).map(|i| (i as f32, i as f32)).collect();
    let live = make_clip_reader(&samples, Beat::new(0.0), None);
    let ring = Arc::clone(live.live().ring());
    let (play_before, window_before) = (ring.play(), ring.window());

    let render = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    let mut copy = live.fork_copy();
    for _ in 0..16 {
        under(&mut copy, &render, SR, 64);
        render.advance(64, SampleRate::of(SR));
    }
    copy.set_gain(Amplitude::new(0.25))
        .expect("a finite gain and a nonempty width");

    assert_eq!(ring.play(), play_before, "a copy moved the live read");
    assert_eq!(ring.window(), window_before, "a copy touched the live ring");
    assert_eq!(
        live.gain(),
        Amplitude::new(1.0),
        "a copy moved the live gain"
    );

    let source = DiskVoiceFork(live.clone());
    assert!(source.fork(RenderMode::Offline).is_ok());
    let refused = source
        .fork(RenderMode::Realtime)
        .expect_err("a realtime fork is refused");
    assert!(refused.downcast_ref::<RealtimeDiskFork>().is_some());
}

#[test]
fn clip_reader_silent_outside_window_audible_inside() {
    // Voice window: beats [4, 8). Non-zero ramp in the ring where beat 5
    // reads (half a second in: 22 050 frames).
    let samples: Vec<_> = (1..64).map(|i| (i as f32, i as f32)).collect();
    let transport = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
    let mut reader = make_clip_reader_at(
        &samples,
        22_046,
        Beat::new(4.0),
        Some(BeatDuration::new(4.0)),
    );

    // Before the window (beat 0): silence, ring untouched.
    let out = under(&mut reader, &transport, SR, 8);
    assert!(
        out.iter().flatten().all(|&s| s == 0.0),
        "before window → silence"
    );

    // Inside the window (beat 5): reads the ring, produces audio.
    transport.set_beat(Beat::new(5.0));
    let out = under(&mut reader, &transport, SR, 8);
    assert!(
        out.iter().flatten().any(|&s| s != 0.0),
        "inside window → audible"
    );

    // Past the window (beat 9): silent again.
    transport.set_beat(Beat::new(9.0));
    let out = under(&mut reader, &transport, SR, 1);
    assert_eq!([out[0][0], out[1][0]], [0.0, 0.0], "after window → silence");
}

/// A NaN or infinite gain is silence on a disk voice, in a window it plays
/// (a placed read, inside and outside it): never NaN.
#[test]
fn a_non_finite_gain_is_silence_on_a_disk_voice() {
    let samples: Vec<_> = (1..64).map(|i| (i as f32, i as f32)).collect();
    for gain in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let transport = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
        let mut reader = make_clip_reader_at(
            &samples,
            22_046,
            Beat::new(4.0),
            Some(BeatDuration::new(4.0)),
        );
        // The checked setter refuses these; the render's own guard is what
        // answers one that is stored anyway.
        reader.store_gain(Amplitude::new(gain));
        for beat in [0.0, 5.0, 9.0] {
            transport.set_beat(Beat::new(beat));
            let out = under(&mut reader, &transport, SR, 8);
            assert!(
                out.iter().flatten().all(|&s| s == 0.0),
                "placed, beat {beat}, gain {gain}"
            );
        }
    }
}

#[test]
fn clip_reader_stopped_transport_is_silent() {
    let samples: Vec<_> = (1..32).map(|i| (i as f32, i as f32)).collect();
    let transport = MockTransport::stopped(Beat::new(5.0), Bpm::of(120.0)); // inside window but stopped
    let mut reader = make_clip_reader(&samples, Beat::new(4.0), Some(BeatDuration::new(4.0)));

    let out = under(&mut reader, &transport, SR, 1);
    assert_eq!(
        [out[0][0], out[1][0]],
        [0.0, 0.0],
        "stopped transport → silence"
    );
}

// --- DiskVoice: RT no-alloc (steady-state process inside window) ---
//
// The integration-test gate `tests/rt_no_alloc.rs` cannot reach the
// crate-private ring / `Cells` needed to build a streaming reader, so the streaming-variant no-alloc guard lives here, in-crate, with
// a module-local `RtAllocCheck`. The disabler only aborts inside an
// `assert_no_alloc` region; every other unit test allocates normally.

#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

/// A clip reader inside its window, driven by hand (`Direct`) at 48 kHz
/// in `frames`-frame blocks, warmed up: the enter-window edge settled and
/// the interpolation history primed.
fn warm_clip_reader(transport: &MockTransport, frames: usize) -> Direct<DiskVoice<f32>> {
    let samples: Vec<_> = (1..2048)
        .map(|i| (i as f32 * 0.001, i as f32 * 0.001))
        .collect();
    let reader = make_clip_reader_at(
        &samples,
        22_046,
        Beat::new(4.0),
        Some(BeatDuration::new(4.0)),
    );
    let mut direct = Direct::new(reader, SampleRate::SR_48K, frames);
    for _ in 0..16 {
        direct.block_in(&transport.env(frames, SampleRate::SR_48K));
    }
    direct
}

#[test]
fn clip_reader_process_steady_state_is_allocation_free() {
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0)); // inside window
    let mut direct = warm_clip_reader(&transport, 64);
    for _ in 0..256 {
        direct.block_in(&transport.env(64, SampleRate::SR_48K));
    }
}

/// The jump edge (the playhead jumping within the voice window: the reader
/// copies the old continuation into its scratch and starts a crossfade)
/// must be allocation-free. This exercises it *inside* the guarded block
/// by moving the transport beat each iteration, so a regression that
/// allocates on the jump path is caught.
#[test]
fn clip_reader_jump_edge_is_allocation_free() {
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0)); // inside [4, 8)
    let mut direct = warm_clip_reader(&transport, 64);
    for i in 0..256 {
        // Jump the playhead back and forth inside the window so the
        // reader keeps taking a scratch copy and starting a fade.
        let beat = if i % 2 == 0 { 5.0 } else { 6.5 };
        transport.set_beat(Beat::new(beat));
        direct.block_in(&transport.env(64, SampleRate::SR_48K));
    }
}

/// The underrun path: the playhead alternates between the ring's frames and
/// a place inside the window the ring does not hold, so the read underruns
/// (the old side runs out over `DECLICK` and the voice goes silent) and the
/// ring comes back (the recovery fade-in), every few blocks, with the jump
/// fades between.
#[test]
fn clip_reader_underrun_and_recovery_are_allocation_free() {
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0)); // in the ring
    let mut direct = warm_clip_reader(&transport, 64);
    for i in 0..256 {
        // Beat 7.0 is inside the window [4, 8) and past the ring's end.
        let beat = if (i / 7) % 2 == 0 { 5.0 } else { 7.0 };
        transport.set_beat(Beat::new(beat));
        direct.block_in(&transport.env(64, SampleRate::SR_48K));
    }
    assert!(
        direct.node.shared_state.take_underruns() > 0,
        "the ring was starved: the run reached the underrun path"
    );
}

/// One-frame blocks, the shortest a node is handed: the per-block work
/// (the clock's runs, the ring's claim) allocates nothing either, with the
/// transport moving a frame a block (so the reader keeps its continuation:
/// a transport left standing would re-anchor, and so jump, on every block).
/// 100,000 frames from beat 5 cross the window's end at beat 8 (72,000
/// frames at 120 BPM) and the ring's end (the ring holds 2,047 frames), so
/// the run reaches the steady read, the underrun and the silence past the
/// window.
#[test]
fn clip_reader_single_frame_steady_state_is_allocation_free() {
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0));
    let mut direct = warm_clip_reader(&transport, 1);
    for _ in 0..256 {
        direct.block_in(&transport.env(1, SampleRate::SR_48K));
        transport.advance(1, SampleRate::SR_48K);
    }
    for _ in 0..100_000 {
        direct.block_in(&transport.env(1, SampleRate::SR_48K));
        transport.advance(1, SampleRate::SR_48K);
    }
}

/// One-frame blocks on a standing transport: the playhead is the same frame
/// every block, so every block is a jump (the continuation copied into the
/// scratch, a crossfade started), and the jump's per-block work allocates
/// nothing at the shortest block either. A jump renders its continuation
/// ([`OLD_FRAMES`] frames), so a few thousand blocks are enough.
#[test]
fn clip_reader_single_frame_jump_every_block_is_allocation_free() {
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0));
    let mut direct = warm_clip_reader(&transport, 1);
    for _ in 0..256 {
        direct.block_in(&transport.env(1, SampleRate::SR_48K));
    }
}

/// A disk voice re-prepared at a 512-frame `max_block` renders ragged
/// blocks up to it without allocating: prepared at 64 first, then at
/// 512 (its positions resized on the control thread), then driven in
/// blocks of 1 to 512 frames — the longest in one piece through its own
/// positions — on a transport that moves and winds back inside the
/// window (a jump, and its crossfade, every few hundred blocks).
#[test]
fn clip_reader_ragged_blocks_at_max_block_512_are_allocation_free() {
    const RAGGED: [usize; 10] = [1, 37, 100, 511, 512, 64, 200, 129, 3, 65];
    let transport = MockTransport::rolling(Beat::new(5.0), Bpm::of(120.0));
    let samples: Vec<_> = (1..2048)
        .map(|i| (i as f32 * 0.001, i as f32 * 0.001))
        .collect();
    let reader = make_clip_reader_at(
        &samples,
        22_046,
        Beat::new(4.0),
        Some(BeatDuration::new(4.0)),
    );
    let reader = tutti_graph::contract::prepared(reader, SampleRate::SR_48K, 64);
    let mut direct = Direct::new(reader, SampleRate::SR_48K, 512);
    let step = |i: usize, direct: &mut Direct<DiskVoice<f32>>| {
        let len = RAGGED[i % RAGGED.len()];
        direct.block_in(&transport.env(len, SampleRate::SR_48K));
        transport.advance(len as i64, SampleRate::SR_48K);
        if transport.beat() >= Beat::new(7.5) {
            transport.seek(Beat::new(5.0));
        }
    };
    for i in 0..32 {
        step(i, &mut direct);
    }
    for i in 0..2_000 {
        step(i, &mut direct);
    }
}

/// Frame `k`, channel `c` of the [`wide_clip`] rings: distinct per channel
/// and per frame, and exact in `f32`.
fn wide_value(k: u64, c: usize) -> f32 {
    (c + 1) as f32 + k as f32 / 1024.0
}

/// A voice placed at beat 0 over a `width`-channel ring holding frames
/// `22_000..24_000` ([`wide_value`]), at 44.1 kHz on both sides: at beat 1
/// (120 BPM) it reads whole frames `22_050 + i`, where the cubic at
/// `t` = 0 returns the frame itself.
fn wide_clip(width: usize) -> DiskVoice<f32> {
    wide_clip_at(width, 22_000)
}

/// [`wide_clip`] over frames `at..at + 2_000`.
fn wide_clip_at(width: usize, at: u64) -> DiskVoice<f32> {
    let (mut writer, reader, pos) = RegionBuffer::with_capacity(
        StreamId::of(1),
        PathBuf::new(),
        4096,
        ChannelLayout::try_from(width).expect("a test width is small"),
    );
    writer.reset(at);
    writer.set_play(at);
    let flat: Vec<f32> = (at..at + 2_000)
        .flat_map(|k| (0..width).map(move |c| wide_value(k, c)))
        .collect();
    writer.push_interleaved(&flat).expect("the ring\'s width");
    let state = Arc::new(Cells::new());
    voice_over(
        reader,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
    )
}

/// What lane `c` of the caller holds at straight position `k` from a
/// `width`-channel ring: the frame path's `put` zips the reader's frame
/// (the ring's width) with the lanes, and a lane past the reader is
/// silent (`render_lanes` clears it).
fn wide_expected(width: usize, k: u64, c: usize) -> f32 {
    if c < width { wide_value(k, c) } else { 0.0 }
}

/// A steady block read writes the caller's lanes as the frame path's
/// `put` does, for a reader wider than the caller (stereo into mono, 6
/// channels into stereo), as wide, narrower, and mono: each lane is the
/// reader's channel and a lane past the reader is silent. Every run is
/// read along time (`steady_lanes`), and after the first block the read
/// allocates nothing.
#[test]
fn a_steady_lane_read_writes_the_callers_lanes_as_put_does() {
    const BLOCK: usize = 64;
    for (width, n) in [
        (2usize, 1usize),
        (6, 2),
        (2, 2),
        (6, 6),
        (2, 6),
        (1, 2),
        (1, 1),
    ] {
        let mut voice = wide_clip(width);
        let mut scratch = crate::lanes::BlockScratch::new(BLOCK, n);
        let mut clock = crate::voice::clock::Clock::new();
        let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
        let mut block = |voice: &mut DiskVoice<f32>| {
            let env = t.env(BLOCK, SampleRate::of(SR));
            let clock = clock.observe(&env);
            let crate::lanes::BlockScratch {
                out,
                positions,
                gather,
                ..
            } = &mut scratch;
            voice.render_lanes(&clock, 0..BLOCK, out, n, positions, gather);
            t.advance(BLOCK as i64, SampleRate::of(SR));
        };
        block(&mut voice);
        assert_no_alloc::assert_no_alloc(|| {
            for _ in 1..8 {
                block(&mut voice);
            }
        });
        assert_eq!(voice.live().steady_runs(), 8, "{width} into {n}");
        // The last block: straight positions 22 050 + 7 × 64 + i.
        let first = 22_050 + 7 * BLOCK as u64;
        for c in 0..n {
            for (i, &got) in scratch.out.lanes()[c][..BLOCK].iter().enumerate() {
                let want = wide_expected(width, first + i as u64, c);
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "{width} into {n}: lane {c}, frame {i}"
                );
            }
        }
    }
}

/// A block read at a rate that takes several runs a block (`steady_lanes`
/// splits where the taps' span passes its scratch) reproduces a linear
/// ramp: the cubic is exact on a line, so each frame is the ramp at the
/// playback position, 1.5 file frames a frame from file frame 33 075.
#[test]
fn a_steady_lane_read_at_one_and_a_half_reproduces_a_ramp_across_runs() {
    const BLOCK: usize = 64;
    let mut voice = wide_clip_at(2, 33_000);
    voice.set_speed(PlaybackRate::of(1.5));
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, 2);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    for b in 0..8 {
        let env = t.env(BLOCK, SampleRate::of(SR));
        let clock = clock.observe(&env);
        let crate::lanes::BlockScratch {
            out,
            positions,
            gather,
            ..
        } = &mut scratch;
        voice.render_lanes(&clock, 0..BLOCK, out, 2, positions, gather);
        t.advance(BLOCK as i64, SampleRate::of(SR));
        if b == 0 {
            continue;
        }
        for c in 0..2 {
            for (i, &got) in scratch.out.lanes()[c][..BLOCK].iter().enumerate() {
                let pos = 33_075.0 + 1.5 * (b * BLOCK + i) as f64;
                let want = (c + 1) as f64 + pos / 1024.0;
                assert!(
                    (f64::from(got) - want).abs() < 1e-4,
                    "block {b}, lane {c}, frame {i}: {got} for {want}"
                );
            }
        }
    }
    assert_eq!(voice.live().steady_runs(), 8, "every block is steady");
}

/// [`wide_clip`] over a ring that states `topology` (its width is the
/// topology's), so the voice places the ring's channels by it.
fn placed_clip(topology: tutti_buffers::ChannelTopology) -> DiskVoice<f32> {
    const AT: u64 = 22_000;
    let width = usize::from(topology.width().count());
    // The frame the ring is placed into: the file's own width, or the 7.1's
    // eight where the file is wider (a fold).
    let frame = ChannelLayout::from(topology.width().count().min(8));
    let (mut writer, reader, pos) = RegionBuffer::for_file(
        StreamId::of(1),
        PathBuf::new(),
        4096,
        tutti_buffers::ChannelSet::from(topology),
        None,
        Samples::new(0),
        // Fed by hand below: the file is an empty wave of the ring's width.
        crate::streamer::Source::Whole(Arc::new(tutti_buffers::Wave::new(
            width,
            SampleRate::SR_48K,
        ))),
    );
    writer.reset(AT);
    writer.set_play(AT);
    let flat: Vec<f32> = (AT..AT + 2_000)
        .flat_map(|k| (0..width).map(move |c| wide_value(k, c)))
        .collect();
    writer.push_interleaved(&flat).expect("the ring\'s width");
    let state = Arc::new(Cells::new());
    let place = Place::for_channels(reader.channel_set(), frame).expect("a test ring places");
    let control = reader.control_reader();
    DiskVoice::new(
        reader,
        RingReader::new(pos, control),
        frame,
        place,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
        None,
    )
}

/// A 7.1 file in WAV order: the rears before the sides.
fn wav_seven_one() -> tutti_buffers::ChannelTopology {
    use tutti_buffers::Speaker::*;
    tutti_buffers::ChannelTopology::new([
        FrontLeft,
        FrontRight,
        FrontCenter,
        LowFrequency,
        BackLeft,
        BackRight,
        SideLeft,
        SideRight,
    ])
    .unwrap()
}

/// A 10-channel file with no mask, as the decoder names it: WAVE's first
/// ten speakers.
fn named_ten() -> tutti_buffers::ChannelTopology {
    use tutti_buffers::Speaker::*;
    tutti_buffers::ChannelTopology::new([
        FrontLeft,
        FrontRight,
        FrontCenter,
        LowFrequency,
        BackLeft,
        BackRight,
        FrontLeftOfCenter,
        FrontRightOfCenter,
        BackCenter,
        SideLeft,
    ])
    .unwrap()
}

/// The eight channels a placed 10-channel file ([`named_ten`]) plays in the
/// engine's 7.1 order (FL FR FC LFE SL SR BL BR), from file channel values
/// `v`, by `Fold`'s documented rules and not by `Place`: a speaker the
/// destination has goes straight across; the left and right of centre fold
/// into the centre at -3 dB; the back centre into both backs at -3 dB; the
/// right side has no source, so it is silent.
fn ten_into_seven_one(v: impl Fn(usize) -> f32) -> [f32; 8] {
    let m = <f32 as tutti_buffers::Float>::MINUS_3_DB;
    [
        v(0),
        v(1),
        v(2) + m * v(6) + m * v(7),
        v(3),
        v(9),
        0.0,
        v(4) + m * v(8),
        v(5) + m * v(8),
    ]
}

/// Render 8 blocks of `voice` (n lanes) through `render_lanes` as the pool
/// does, the last 7 under `assert_no_alloc`; the last block's lanes and the
/// number of steady (read along time) runs.
fn render_lanes_blocks(voice: &mut DiskVoice<f32>, n: usize) -> (Vec<Vec<f32>>, usize) {
    const BLOCK: usize = 64;
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, n);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    let mut block = |voice: &mut DiskVoice<f32>| {
        let env = t.env(BLOCK, SampleRate::of(SR));
        let clock = clock.observe(&env);
        let crate::lanes::BlockScratch {
            out,
            positions,
            gather,
            ..
        } = &mut scratch;
        voice.render_lanes(&clock, 0..BLOCK, out, n, positions, gather);
        t.advance(BLOCK as i64, SampleRate::of(SR));
    };
    block(voice);
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 1..8 {
            block(voice);
        }
    });
    let lanes = scratch.out.lanes()[..n]
        .iter()
        .map(|l| l[..BLOCK].to_vec())
        .collect();
    (lanes, voice.live().steady_runs())
}

/// A placed ring is read through its placement in a block read by lanes (the
/// pool's), not along time: a WAV-order 7.1 comes out in the engine's order and
/// a 10-channel file folded into 8, with no allocation, and neither run is
/// steady (`steady_lanes` reads whole channels, which only a ring read as it
/// stands may be).
#[test]
fn a_placed_ring_is_read_through_its_placement_by_lanes() {
    const BLOCK: usize = 64;
    // The last block: straight positions 22 050 + 7 x 64 + i.
    let first = 22_050 + 7 * BLOCK as u64;

    let mut voice = placed_clip(wav_seven_one());
    let (lanes, steady) = render_lanes_blocks(&mut voice, 8);
    assert_eq!(steady, 0, "a permuted ring was read along time");
    // Engine channel -> file channel: FL FR FC LFE SL SR BL BR.
    for (lane, file) in lanes.iter().zip([0usize, 1, 2, 3, 6, 7, 4, 5]) {
        for (i, &got) in lane.iter().enumerate() {
            let want = wide_value(first + i as u64, file);
            assert_eq!(got.to_bits(), want.to_bits(), "7.1: file channel {file}");
        }
    }

    let mut voice = placed_clip(named_ten());
    let (lanes, steady) = render_lanes_blocks(&mut voice, 8);
    assert_eq!(steady, 0, "a folded ring was read along time");
    for i in 0..BLOCK {
        let want = ten_into_seven_one(|c| wide_value(first + i as u64, c));
        for (c, lane) in lanes.iter().enumerate() {
            assert!(
                (lane[i] - want[c]).abs() < 1e-4,
                "10 into 8: lane {c}, frame {i}: {} against {}",
                lane[i],
                want[c]
            );
        }
    }
}

/// A jump inside a placed ring (the old continuation read from the ring, and a
/// crossfade started) allocates nothing, for a permuted and a folded ring.
#[test]
fn a_placed_ring_jump_edge_is_allocation_free() {
    for topology in [wav_seven_one(), named_ten()] {
        let transport = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
        let mut direct = Direct::new(placed_clip(topology), SampleRate::of(SR), 64);
        for _ in 0..16 {
            direct.block_in(&transport.env(64, SampleRate::of(SR)));
        }
        for i in 0..256 {
            // Within the 2 000 frames the ring holds from 22 000.
            let beat = if i % 2 == 0 { 1.0 } else { 1.04 };
            transport.set_beat(Beat::new(beat));
            direct.block_in(&transport.env(64, SampleRate::of(SR)));
        }
    }
}

/// A stretching disk voice allocates nothing when it seats: its vocoder is fed
/// through `DiskFeed` (the reader's flush at a seat, `read_at` over positions of its
/// own, `idle` where nothing sounds), at a seat, a seek inside the ring, a stop (idle)
/// and a start, all inside the guard.
#[test]
fn a_stretching_disk_voice_is_allocation_free_through_its_seats() {
    use tutti_units::StretchFactor;
    const BLOCK: usize = 64;
    let pool = pool_of(streamed_row(wide_clip(2), StretchFactor::new(1.5)), 2);
    let pool = tutti_graph::contract::prepared(pool, SampleRate::of(SR), BLOCK);
    let mut direct = Direct::new(pool, SampleRate::of(SR), BLOCK);
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    for _ in 0..8 {
        direct.block_in(&t.env(BLOCK, SampleRate::of(SR)));
        t.advance(BLOCK as i64, SampleRate::of(SR));
    }
    for i in 0..400 {
        match i {
            // A seek back into the ring: a seat.
            100 => t.seek(Beat::new(1.0)),
            // Stopped: nothing sounds, the reader idles.
            200 => t.set_rolling(false),
            // Rolling again: a seat.
            230 => t.set_rolling(true),
            _ => {}
        }
        direct.block_in(&t.env(BLOCK, SampleRate::of(SR)));
        t.advance(BLOCK as i64, SampleRate::of(SR));
    }
}

/// A streamed clip wider than its pool renders through the pool, the
/// pool's channels taking the clip's first ones: a stereo clip in a mono
/// pool, a 6-channel clip in a stereo pool, over 8 rolling blocks.
#[test]
fn a_streamed_clip_wider_than_its_pool_mixes_its_first_channels() {
    const BLOCK: usize = 64;
    for (width, pool_width) in [(2usize, 1usize), (6, 2)] {
        let pool = pool_of(
            streamed_row(wide_clip(width), tutti_units::StretchFactor::UNITY),
            pool_width,
        );
        let pool = tutti_graph::contract::prepared(pool, SampleRate::of(SR), BLOCK);
        let mut direct = Direct::new(pool, SampleRate::of(SR), BLOCK);
        let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
        for b in 0..8u64 {
            direct.block_in(&t.env(BLOCK, SampleRate::of(SR)));
            t.advance(BLOCK as i64, SampleRate::of(SR));
            for c in 0..pool_width {
                for (i, &got) in direct.output().plane(c).iter().enumerate() {
                    let k = 22_050 + b * BLOCK as u64 + i as u64;
                    assert_eq!(
                        got.to_bits(),
                        wide_value(k, c).to_bits(),
                        "{width} into {pool_width}: block {b}, channel {c}, frame {i}"
                    );
                }
            }
        }
    }
}

// --- One-frame and block reads of a placed ring ---

#[test]
fn single_frames_read_from_ring_buffer_and_interpolate() {
    // Feed a ramp 0,1,2,...,19 into the ring buffer. After enough
    // frames to prime the 4-sample history, output should be
    // non-zero and monotonically increasing (speed=1, src_ratio=1).
    let samples: Vec<_> = (0..20).map(|i| (i as f32, i as f32)).collect();
    let (mut voice, t) = rolling_voice(&samples);

    let mut prev = f32::NEG_INFINITY;
    for i in 0..16 {
        let out = run_block(&mut voice, &t, 1)[0][0];
        if i >= 4 {
            assert!(
                out >= prev,
                "ramp should be monotonic at frame {i}: prev={prev}, got={out}"
            );
        }
        prev = out;
    }
    assert!(prev > 0.0, "should have produced non-zero audio");
}

#[test]
fn process_block_produces_output() {
    let samples: Vec<_> = (0..256)
        .map(|i| (i as f32 * 0.01, -(i as f32) * 0.01))
        .collect();
    let (mut voice, t) = rolling_voice(&samples);

    let output = run_block(&mut voice, &t, 64);

    // After 64 frames at speed=1, output should contain interpolated
    // samples from the ramp. Check last few are non-zero.
    let last = output[0][63];
    assert!(last > 0.0, "process() should produce audio, got {last}");
}

// --- New: gain application ---

#[test]
fn gain_scales_the_output() {
    let samples: Vec<_> = (0..20).map(|_| (1.0f32, -1.0f32)).collect();
    let (mut full, _) = rolling_voice(&samples);
    let (mut half, _) = rolling_voice(&samples);
    half.set_gain(Amplitude::new(0.5))
        .expect("a finite gain and a nonempty width");
    let (t_full, t_half) = (
        MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0)),
        MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0)),
    );

    // Prime history then compare
    let out_full = run_block(&mut full, &t_full, 6)[0][5];
    let out_half = run_block(&mut half, &t_half, 6)[0][5];

    assert!(out_full.abs() > 1e-6, "the full-gain source sounds");
    let ratio = out_half / out_full;
    assert!(
        (ratio - 0.5).abs() < 0.05,
        "gain=0.5 should halve output: full={out_full}, half={out_half}, ratio={ratio}"
    );
}

// --- New: reset clears interpolation state ---

#[test]
fn reset_clears_state() {
    let samples: Vec<_> = (0..100).map(|i| (i as f32, 0.0)).collect();
    let (mut voice, t) = rolling_voice(&samples);

    run_block(&mut voice, &t, 10);
    assert!(!voice.live().forgot(), "the reader holds its last position");

    voice.reset();
    assert!(
        voice.live().forgot(),
        "the reader still holds its last position"
    );
}

/// Build a `channels`-wide ring pre-filled with `frames` interleaved frames.
fn make_wide_reader(frames: &[f32], channels: usize) -> (SharedReader<f32>, tutti_rt::PosReader) {
    let (mut writer, reader, pos) = RegionBuffer::with_capacity(
        StreamId::of(1),
        PathBuf::new(),
        frames.len() / channels + 64,
        ChannelLayout::try_from(channels).expect("a test width is small"),
    );
    writer.push_interleaved(frames).expect("the ring\'s width");
    (reader, pos)
}

/// Outside its transport window a voice must silence EVERY channel.
///
/// An `if output.len() >= 2 { .. }` guard silences nothing at all at width
/// 1, so a mono streaming voice outside its window leaks whatever the
/// caller's buffer already held; at width 6 the same site writes only
/// channels 0 and 1, leaving 2..6 holding the previous block. Both are
/// invisible at width 2, which is what every other streaming fixture uses.
#[test]
fn outside_the_window_silences_every_channel() {
    for width in [1usize, 6] {
        let frames: Vec<f32> = (0..64 * width).map(|i| (i + 1) as f32).collect();
        let (ring, pos) = make_wide_reader(&frames, width);
        let state = Arc::new(Cells::new());

        // Transport parked BEFORE the voice's start beat, so the placement
        // gate reports "outside".
        let transport = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
        let voice = voice_over(
            ring,
            pos,
            state,
            DiskVoiceConfig {
                window: VoiceWindow {
                    start: Beat::new(64.0),
                    duration: None,
                },
                file_sample_rate: SampleRate::SR_44K1,
            },
        );
        assert_eq!(
            voice.channels,
            ChannelLayout::try_from(width).expect("a test width is small"),
            "ring width must reach the unit"
        );

        // Pre-dirty the node's outputs so a missing write shows, in a
        // one-frame block and an eight-frame one.
        let mut direct = Direct::new(voice, SampleRate::of(SR), 8);
        for frames in [1usize, 8] {
            for ch in direct.outputs_mut().iter_mut() {
                let ch = ch.into_samples_mut();
                ch.fill(9.0);
            }
            let mut env = transport.env(8, SampleRate::of(SR));
            env.block_len = Samples::new(frames);
            if frames == 8 {
                direct.block_in(&env);
            } else {
                // `Direct` runs its own block length; a one-frame block
                // is a node of its own.
                let mut one = Direct::new((*direct.node).clone(), SampleRate::of(SR), 1);
                for ch in one.outputs_mut().iter_mut() {
                    let ch = ch.into_samples_mut();
                    ch.fill(9.0);
                }
                one.block_in(&env);
                for c in 0..width {
                    assert_eq!(
                        one.output().plane(c).samples()[0],
                        0.0,
                        "width {width}, one frame: channel {c} not silenced"
                    );
                }
                continue;
            }
            for c in 0..width {
                for i in 0..frames {
                    assert_eq!(
                        direct.output().plane(c).samples()[i],
                        0.0,
                        "width {width}: channel {c} sample {i} not silenced"
                    );
                }
            }
        }
    }
}

/// The ring's stride must index its slots exactly as `channels.count()`
/// would — at a width where getting it wrong is audible.
///
/// Width 6 and a constant-per-channel ring make a stride error *visible*:
/// the slots are frame-major, so a wrong stride reads tap `t` of channel
/// `c` from a different channel's slot and every output carries a
/// neighbour's value. At width 2 a stride bug and a correct stride coincide
/// for several access patterns, which is exactly why this is not a stereo
/// test.
#[test]
fn cached_stride_reads_every_channel_at_width_six() {
    let width = 6usize;
    // Every frame is [1, 2, 3, 4, 5, 6]: constant per channel, distinct
    // across channels. Constant in time so cubic interpolation over any four
    // taps of one channel returns that channel's own value exactly — the
    // output then names which channel each slot was read from.
    let frames: Vec<f32> = (0..128)
        .flat_map(|_| (1..=width).map(|c| c as f32))
        .collect();
    let (ring, pos) = make_wide_reader(&frames, width);
    let state = Arc::new(Cells::new());
    let mut voice = voice_over(
        ring,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
    );
    let t = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));

    assert_eq!(
        voice.channels,
        ChannelLayout::from(6u16),
        "the ring's declared width must reach the unit as a layout"
    );
    assert_eq!(
        voice.shape().audio_out().count() as usize,
        width,
        "the cached stride must agree with the declared layout"
    );

    // The block reads frames 0..64, the ring's own.
    let buf = run_block(&mut voice, &t, 64);
    // The last quarter of the block is well past priming.
    for i in 48..64 {
        for (c, ch) in buf.iter().enumerate().take(width) {
            let got = ch[i];
            let want = (c + 1) as f32;
            assert!(
                (got - want).abs() < 1e-4,
                "sample {i} channel {c}: read {got}, want {want} — \
                 a wrong stride reads a neighbouring channel's tap"
            );
        }
    }

    // One-frame blocks read through the same path, so they must land on
    // the same frame.
    let mut frame = run_block(&mut voice, &t, 1);
    for _ in 0..7 {
        frame = run_block(&mut voice, &t, 1);
    }
    for (c, ch) in frame.iter().enumerate() {
        let want = (c + 1) as f32;
        assert!(
            (ch[0] - want).abs() < 1e-4,
            "one-frame block, channel {c}: read {}, want {want}",
            ch[0]
        );
    }
}

/// A gain change must reach a voice that is already rendering, written
/// through a clone of it — and the clone renders nothing.
///
/// The clone half of the live-value rule, at the disk tier: a gain stored
/// by value in `DiskVoice` would be written on one copy and never
/// reach the one that renders. The gain lives in the stream's control
/// cell (`Cells`), which every clone shares (a fork detaches it,
/// `fork_copy`).
///
/// The graph renders the node it was given, and the only copy it takes
/// (a fork, `fork_copy`) never renders the live stream, so the reader is
/// the original's alone. What the graph does, and this pins: the original renders at the
/// gain a copy wrote (a copy holding the cell is how a host's handle,
/// `DiskVoiceControls`, reaches it), and a clone, holding no reader,
/// renders silence — it cannot claim the live ring.
#[test]
fn a_gain_change_reaches_a_cloned_voice() {
    let (mut unit, _) = rolling_voice(&[(1.0, 1.0); 256]);
    unit.prepare(&Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(64)),
    ));
    let (t_unit, t_copy) = (
        MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0)),
        MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0)),
    );

    // The clone stands in for a copy the host writes through; the
    // original is what the graph renders.
    let mut copy = unit.clone();
    copy.set_gain(Amplitude::new(0.25))
        .expect("a finite gain and a nonempty width");

    let peak = |u: &mut DiskVoice<f32>, t: &MockTransport| {
        let mut peak = 0.0f32;
        for _ in 0..4 {
            for s in &run_block(u, t, 8)[0] {
                peak = peak.max(s.abs());
            }
        }
        peak
    };
    let rendered = peak(&mut unit, &t_unit);
    assert!(
        (rendered - 0.25).abs() < 1e-4,
        "a gain written on one copy of the voice must be seen by the copy \
         that renders; expected ~0.25, got {rendered}. A value near 1.0 \
         means `gain` is stored by value and the write went nowhere."
    );
    let cloned = peak(&mut copy, &t_copy);
    assert_eq!(
        cloned, 0.0,
        "a clone must hold no reader of the live ring, so it renders \
         silence; it rendered {cloned}"
    );
}

// --- The silent-block skip ---

/// Switches the skip off for the life of the guard, on this thread.
struct NoSkip;

impl NoSkip {
    fn on(off: bool) -> Self {
        NO_SKIP.with(|c| c.set(off));
        Self
    }
}

impl Drop for NoSkip {
    fn drop(&mut self) {
        NO_SKIP.with(|c| c.set(false));
    }
}

/// Transport script for the skip tests: `(rolling, blocks)` runs, with
/// an optional seek (beat) taken before the run.
type Script = [(bool, usize, Option<f64>)];

/// Render `script` through a one-voice pool over `wide_clip(2)`, a block
/// of 64 at a time, returning each block's output bits (both channels).
/// The playhead moves only while rolling.
fn scripted_pool(script: &Script, no_skip: bool) -> Vec<[Vec<u32>; 2]> {
    const BLOCK: usize = 64;
    let _guard = NoSkip::on(no_skip);
    let pool = pool_of(
        streamed_row(wide_clip(2), tutti_units::StretchFactor::UNITY),
        2,
    );
    let pool = tutti_graph::contract::prepared(pool, SampleRate::of(SR), BLOCK);
    let mut direct = Direct::new(pool, SampleRate::of(SR), BLOCK);
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    let mut blocks = Vec::new();
    for &(rolling, count, seek) in script {
        if let Some(beat) = seek {
            t.seek(Beat::new(beat));
        }
        t.set_rolling(rolling);
        for _ in 0..count {
            direct.block_in(&t.env(BLOCK, SampleRate::of(SR)));
            if rolling {
                t.advance(BLOCK as i64, SampleRate::of(SR));
            }
            blocks.push([0, 1].map(|c| {
                direct
                    .output()
                    .plane(c)
                    .samples()
                    .iter()
                    .map(|s| s.to_bits())
                    .collect()
            }));
        }
    }
    blocks
}

/// A streamed voice that is silent, then audible, then silent, then
/// audible renders the same bits with the skip as without it, and
/// what it plays is the frame the clock names: a stopped transport holds
/// the playhead, so the voice resumes at the frame it stopped on, and a
/// seek lands on its own frame. Silent blocks are exactly +0.0.
#[test]
fn a_silent_streamed_voice_resumes_at_the_right_frame_and_matches_the_unskipped_render() {
    const BLOCK: usize = 64;
    let script: &Script = &[
        (false, 3, None),
        (true, 4, None),
        (false, 3, None),
        (true, 4, None),
        (false, 2, None),
        // Back to the clip's first audible beat.
        (true, 4, Some(1.0)),
    ];
    let skipped = scripted_pool(script, false);
    let unskipped = scripted_pool(script, true);
    assert_eq!(skipped, unskipped, "the skip changed the render");

    // Straight position of the first frame of each block, `None` while
    // stopped.
    let mut want: Vec<Option<u64>> = Vec::new();
    let mut pos = 22_050u64;
    for &(rolling, count, seek) in script {
        if seek.is_some() {
            pos = 22_050;
        }
        for _ in 0..count {
            want.push(rolling.then_some(pos));
            if rolling {
                pos += BLOCK as u64;
            }
        }
    }
    for (b, (block, first)) in skipped.iter().zip(&want).enumerate() {
        for (c, lane) in block.iter().enumerate() {
            for (i, &bits) in lane.iter().enumerate() {
                let got = f32::from_bits(bits);
                match first {
                    None => assert_eq!(bits, 0, "block {b} is stopped, frame {i}"),
                    Some(first) => {
                        let w = wide_value(first + i as u64, c);
                        assert!(
                            (got - w).abs() < 1e-4,
                            "block {b}, channel {c}, frame {i}: {got} for {w}"
                        );
                    }
                }
            }
        }
    }
}

/// A block with no frame to play skips the lanes and the ring, and
/// one with a frame does not: `render_lanes` answers `false` and leaves
/// the caller's lanes as they were while the transport stands, and
/// `true` (every lane written) once it rolls.
#[test]
fn a_block_with_no_position_leaves_the_lanes_alone() {
    const BLOCK: usize = 64;
    let mut voice = wide_clip(2);
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, 2);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::stopped(Beat::new(1.0), Bpm::of(120.0));
    // The block's environment is built outside the no-allocation region: the
    // mock transport's first lock allocates its mutex on some platforms.
    let mut run = |voice: &mut DiskVoice<f32>,
                   scratch: &mut crate::lanes::BlockScratch<f32>,
                   env: &tutti_graph::Env| {
        for lane in scratch.out.lanes_mut() {
            lane.fill(7.0);
        }
        let clock = clock.observe(env);
        let crate::lanes::BlockScratch {
            out,
            positions,
            gather,
            ..
        } = scratch;
        voice.render_lanes(&clock, 0..BLOCK, out, 2, positions, gather)
    };
    // The skip allocates nothing.
    let env = t.env(BLOCK, SampleRate::of(SR));
    assert_no_alloc::assert_no_alloc(|| {
        assert!(
            !run(&mut voice, &mut scratch, &env),
            "a stopped transport sounds nothing"
        );
    });
    for lane in &scratch.out.lanes()[..2] {
        assert!(lane[..BLOCK].iter().all(|&s| s == 7.0), "lanes written");
    }
    t.set_rolling(true);
    let env = t.env(BLOCK, SampleRate::of(SR));
    assert!(
        run(&mut voice, &mut scratch, &env),
        "a rolling transport sounds"
    );
    assert!(scratch.out.lanes()[0][..BLOCK].iter().all(|&s| s != 7.0));
    assert!(voice.live().read_to() > SamplePosition::new(22_000.0));
}

/// A skipped block forgets a crossfade in progress, as the rendered
/// zeros do: a jump starts a fade, a silent block ends it and the
/// position it continued.
#[test]
fn a_skipped_block_forgets_the_fade_and_the_last_position() {
    const BLOCK: usize = 64;
    const AT: u64 = 22_000;
    let (mut writer, reader, pos) = RegionBuffer::with_fade(
        StreamId::of(1),
        PathBuf::new(),
        4096,
        1u16,
        Samples::new(256),
    );
    RegionBuffer::place(&mut writer, AT);
    let from = writer.window().0;
    let flat: Vec<f32> = (from..from + 2_000).map(|k| k as f32).collect();
    writer.push_interleaved(&flat).expect("the ring\'s width");
    let state = Arc::new(Cells::new());
    let mut voice = voice_over(
        reader,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
    );
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, 1);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    let mut run = |voice: &mut DiskVoice<f32>| {
        let env = t.env(BLOCK, SampleRate::of(SR));
        let clock = clock.observe(&env);
        let crate::lanes::BlockScratch {
            out,
            positions,
            gather,
            ..
        } = &mut scratch;
        voice.render_lanes(&clock, 0..BLOCK, out, 1, positions, gather)
    };
    assert!(run(&mut voice));
    assert!(!voice.live().forgot(), "a position is held");
    t.advance(BLOCK as i64, SampleRate::of(SR));
    t.set_beat(Beat::new(1.03));
    assert!(run(&mut voice));
    assert!(voice.live().fading(), "a jump fades");
    t.set_rolling(false);
    assert!(!run(&mut voice), "a stopped block is skipped");
    assert!(voice.live().forgot(), "a silent block forgets");
}

/// A skipped block lets go of the ring, as a rendered silent block
/// does: the reader's last claim is cleared and every shrink so far
/// acknowledged, so a streamer that moved the window while the voice was
/// silent is not held off by the stale claim. The ring is 4 096 frames
/// wide; the streamer restarts it where it aliases the slots the last
/// block read, and its write is refused until the reader has
/// acknowledged.
#[test]
fn a_skipped_block_releases_the_ring_to_the_writer() {
    const BLOCK: usize = 64;
    const AT: u64 = 22_000;
    let (mut writer, reader, pos) =
        RegionBuffer::with_capacity(StreamId::of(1), PathBuf::new(), 4096, 1u16);
    writer.reset(AT);
    writer.set_play(AT);
    let flat: Vec<f32> = (AT..AT + 2_000).map(|k| k as f32).collect();
    writer.push_interleaved(&flat).expect("the ring\'s width");
    let state = Arc::new(Cells::new());
    let mut voice = voice_over(
        reader,
        pos,
        state,
        DiskVoiceConfig {
            window: VoiceWindow::default(),
            file_sample_rate: SampleRate::of(SR),
        },
    );
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, 1);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::rolling(Beat::new(1.0), Bpm::of(120.0));
    let mut run = |voice: &mut DiskVoice<f32>| {
        let env = t.env(BLOCK, SampleRate::of(SR));
        let clock = clock.observe(&env);
        let crate::lanes::BlockScratch {
            out,
            positions,
            gather,
            ..
        } = &mut scratch;
        voice.render_lanes(&clock, 0..BLOCK, out, 1, positions, gather)
    };
    assert!(run(&mut voice), "the voice reads the ring");
    // The streamer restarts the window on slots the last block read
    // (22 050 and 26 146 share one).
    const AGAIN: u64 = 26_000;
    writer.reset(AGAIN);
    writer.set_play(AGAIN);
    let more: Vec<f32> = (AGAIN..AGAIN + 200).map(|k| k as f32).collect();
    let first = writer.push_interleaved(&more).expect("the ring\'s width");
    // Held at the first slot the last block read: 26 143 = 22 047 + 4 096.
    assert_eq!(first.get(), 143, "the unacknowledged claim holds the write");
    t.set_rolling(false);
    assert!(!run(&mut voice), "a stopped block is skipped");
    let rest = writer
        .push_interleaved(&more[first.get()..])
        .expect("the ring\'s width");
    assert_eq!(rest.get(), 200 - 143, "the skipped block released the ring");
}

/// Render `script` over a 40-second mono stream the streamer refills (it
/// is stepped by hand once per block, so nothing is timing-dependent),
/// returning every block's bits and the underruns counted. A skipped
/// block is rendered as the zeros it stands for.
fn streamer_fed(script: &Script, no_skip: bool) -> (Vec<Vec<u32>>, u64, usize) {
    use crate::{DiskStreamer, DiskStreamerConfig, StepOutcome};
    const BLOCK: usize = 64;
    let _guard = NoSkip::on(no_skip);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tone.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SR as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).expect("create wav");
    for i in 0..(SR as usize * 40) {
        let t = i as f32 / SR as f32;
        // Distinct at every frame: a drifting read is heard.
        w.write_sample((std::f32::consts::TAU * (200.0 + 10.0 * t) * t).sin() * 0.5)
            .expect("write wav");
    }
    w.finalize().expect("finalize wav");
    let mut streamer =
        DiskStreamer::<_, f32>::manual(SampleRate::of(SR), DiskStreamerConfig::default())
            .expect("streamer builds");
    let opening = streamer.open_stream(&path, crate::StreamStart::HEAD);
    let (_stream, reader) =
        crate::testing::wait_for_open(&mut streamer, opening).expect("the file opens");
    for _ in 0..4096 {
        if streamer.step() != StepOutcome::Busy {
            break;
        }
    }
    let mut voice = crate::DiskVoice::from_reader(reader, VoiceWindow::from(Beat::new(0.0)));
    voice.set_render(SampleRate::of(SR), RenderMode::Realtime);
    let mut scratch = crate::lanes::BlockScratch::new(BLOCK, 1);
    let mut clock = crate::voice::clock::Clock::new();
    let t = MockTransport::rolling(Beat::new(0.0), Bpm::of(120.0));
    let (mut blocks, mut skipped) = (Vec::new(), 0);
    for &(rolling, count, seek) in script {
        if let Some(beat) = seek {
            t.seek(Beat::new(beat));
        }
        t.set_rolling(rolling);
        for _ in 0..count {
            let env = t.env(BLOCK, SampleRate::of(SR));
            let clock = clock.observe(&env);
            let crate::lanes::BlockScratch {
                out,
                positions,
                gather,
                ..
            } = &mut scratch;
            let sounded = voice.render_lanes(&clock, 0..BLOCK, out, 1, positions, gather);
            skipped += usize::from(!sounded);
            blocks.push(if sounded {
                scratch.out.lanes()[0][..BLOCK]
                    .iter()
                    .map(|s| s.to_bits())
                    .collect()
            } else {
                vec![0; BLOCK]
            });
            if rolling {
                t.advance(BLOCK as i64, SampleRate::of(SR));
            }
            streamer.step();
        }
    }
    let underruns = voice.shared_state.take_underruns();
    (blocks, underruns, skipped)
}

/// The streamer's ring stays consistent across skipped blocks: a
/// stream played, held silent for 300 blocks (the streamer stepping all
/// the while), then resumed where it stopped and after a seek 20 s on,
/// renders the same bits and counts the same underruns with the skip as
/// without it. The skip tells the ring the reader holds nothing, as the
/// silent frames did, so the streamer neither starves nor is held back.
/// Also pins that the skip is taken (300 + 50 blocks) and not taken with
/// it off.
///
/// The `reader.idle()` release is pinned by
/// `a_skipped_block_releases_the_ring_to_the_writer`, not here: this
/// script's streamer is never held off by a stale claim.
#[test]
fn the_streamers_ring_is_consistent_across_skipped_blocks() {
    let script: &Script = &[
        (true, 40, None),
        (false, 300, None),
        (true, 150, None),
        (false, 50, None),
        // 20 s at 120 BPM is beat 40.
        (true, 200, Some(40.0)),
    ];
    let (on, on_underruns, on_skipped) = streamer_fed(script, false);
    let (off, off_underruns, off_skipped) = streamer_fed(script, true);
    assert_eq!(on_skipped, 350, "the stopped blocks are skipped");
    assert_eq!(off_skipped, 0, "the switch turns the skip off");
    assert_eq!(on_underruns, off_underruns, "the ring's underruns differ");
    assert_eq!(on, off, "the skip changed the render");
    let heard = |from: usize, to: usize| {
        on[from..to]
            .iter()
            .flatten()
            .any(|&b| f32::from_bits(b).abs() > 0.05)
    };
    assert!(heard(0, 40), "the stream plays");
    assert!(heard(340, 490), "the stream resumes");
    assert!(heard(540, 740), "the stream plays after the seek");
}
