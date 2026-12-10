use super::*;
use crate::IntDepth;
use crate::IntPcm;
use crate::{DiskTarget, EncodeError, EncoderOptions, Format, Pcm, Spec};
use hound::SampleFormat;
use std::path::Path;
use tutti_buffers::ChannelSet;
use tutti_buffers::ChannelTopology;
use tutti_buffers::FloatWidth;
use tutti_buffers::{Interleaved, Sink};
use tutti_units::{SampleRate, Samples};

/// One write of `samples`, viewed at the sink's own width.
fn write_samples(sink: &mut EncoderSink, samples: &[f32]) -> std::result::Result<(), SinkFailed> {
    let frames = Interleaved::new(samples, sink.layout()).unwrap();
    sink.write(frames)
}

/// An in-place sink of `spec`, replacing what is at `path`, the way the recorder's callers
/// build one.
fn sink_of(
    spec: &Spec,
    path: impl AsRef<Path>,
    limit: Option<Samples>,
) -> std::io::Result<EncoderSink> {
    let options = EncoderOptions::new(spec);
    let options = match limit {
        Some(frames) => options.limit_frames(frames),
        None => options,
    };
    Ok(EncoderSink::new(
        options
            .file(DiskTarget::from(path.as_ref()).in_place())
            .create()?,
    ))
}

/// A WAV sink at `rate` and `channels` wide.
fn wav(
    path: impl AsRef<Path>,
    rate: f64,
    channels: impl Into<ChannelLayout>,
    pcm: Pcm,
) -> std::io::Result<EncoderSink> {
    wav_limited(path, rate, channels, pcm, None)
}

/// As [`wav`], holding at most `limit` frames.
fn wav_limited(
    path: impl AsRef<Path>,
    rate: f64,
    channels: impl Into<ChannelLayout>,
    pcm: Pcm,
    limit: Option<Samples>,
) -> std::io::Result<EncoderSink> {
    sink_of(
        &Spec::of_channels(
            Format::Wav(pcm),
            ChannelSet::default_for(channels.into()),
            SampleRate::of(rate),
        ),
        path,
        limit,
    )
}

/// A WAV sink for the channels `topology` names, so the header's speaker mask
/// is that of `topology`.
fn wav_with_topology(
    path: impl AsRef<Path>,
    rate: f64,
    topology: ChannelTopology,
    pcm: Pcm,
) -> std::io::Result<EncoderSink> {
    sink_of(
        &Spec::new(Format::Wav(pcm), topology, SampleRate::of(rate)),
        path,
        None,
    )
}

/// The first failure of a sink's `finalize`, as the error the write hit.
fn first_failure(closed: Result<(), Kept>) -> EncodeError {
    match closed.expect_err("the failure must be reported") {
        Kept::Unfinished { source, .. } => source,
        other => panic!("not an unfinished file: {other}"),
    }
}

/// The sink writes INCREMENTALLY: feeding frames across many `write` calls
/// and finalizing must yield a valid WAV whose frame count is the sum of
/// every block — the sink never has to see the whole recording at once.
#[test]
fn wav_out_writes_incrementally_and_finalizes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.wav");

    let mut sink =
        wav(&path, 48_000.0, 2u16, Pcm::Float(FloatWidth::F32)).expect("sink should open");

    // Flat interleaved stereo: 256 frames, 512 samples.
    let block: Vec<f32> = (0..256)
        .flat_map(|i| [i as f32 / 256.0, -(i as f32) / 256.0])
        .collect();
    let blocks = 5;
    for _ in 0..blocks {
        write_samples(&mut sink, &block).unwrap();
    }
    sink.finalize()
        .expect("finalize should back-patch the header");

    let reader = hound::WavReader::open(&path).expect("finalized WAV should be readable");
    let spec = reader.spec();
    assert_eq!(spec.channels, 2);
    assert_eq!(spec.sample_rate, 48_000);
    assert_eq!(reader.len() as usize, block.len() * blocks);
}

/// A 6-channel sink must write SIX samples per frame, matching the header it
/// declared. If the header takes the layout width while `write` emits two,
/// a reader interleave-misaligns and the channels rotate by `2 mod 6` every
/// frame.
#[test]
fn six_channel_sink_writes_six_samples_per_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("six_channel.wav");

    let mut sink =
        wav(&path, 48_000.0, 6u16, Pcm::Float(FloatWidth::F32)).expect("create 6ch sink");
    assert_eq!(sink.layout(), ChannelLayout::from(6u16));

    let frames: Vec<f32> = (0..128)
        .flat_map(|i| (0..6).map(move |c| (i * 6 + c) as f32 * 0.001))
        .collect();
    write_samples(&mut sink, &frames).unwrap();
    sink.finalize().expect("finalize");

    let reader = hound::WavReader::open(&path).expect("reopen");
    assert_eq!(reader.spec().channels, 6, "header must declare 6 channels");
    assert_eq!(
        reader.len() as usize,
        128 * 6,
        "128 frames of 6 channels must write 768 samples, not 256"
    );
}

/// A failed write is reported from `finalize`, not swallowed, with its cause.
///
/// This is what the `first_error` field exists for: `Sink::write`
/// returns only a marker, so a fault's detail has nowhere else to surface, and
/// a short file with an `Ok` finalize reads as a complete take.
///
/// The fault is the kernel's own: `/dev/full` refuses every write with
/// `ENOSPC`, which is what a full disk does. The take is large enough to push
/// the buffer through to it, so the failure lands on a write rather than on
/// the final flush.
#[cfg(target_os = "linux")]
mod full_device {
    use super::*;

    #[test]
    fn a_failed_write_surfaces_from_finalize() {
        let mut sink = wav("/dev/full", 48_000.0, 2u16, Pcm::Float(FloatWidth::F32))
            .expect("/dev/full opens for writing");

        // 64 KiB of samples: well past the 8 KiB buffer.
        assert_eq!(
            write_samples(&mut sink, &vec![0.5; 16 * 1024]),
            Err(SinkFailed),
            "the full device must have refused a write"
        );

        let err = first_failure(sink.finalize());
        assert!(
            matches!(&err, EncodeError::Io(e) if e.kind() == std::io::ErrorKind::StorageFull),
            "the cause rides out as the OS gave it, not flattened: {err}"
        );
    }
}

/// After a failure the sink stops writing and the bytes that did land stay
/// readable — both halves of what `finalize`'s error path promises.
///
/// The failure is the frame limit, lowered to two frames: the same latch a full
/// disk sets.
#[test]
fn a_failed_sink_stops_writing_and_leaves_a_readable_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.wav");
    let mut sink = wav_limited(
        &path,
        48_000.0,
        2u16,
        Pcm::Int(IntPcm::new(IntDepth::Int16).no_dither()),
        Some(Samples::new(2)),
    )
    .expect("create");

    write_samples(&mut sink, &[0.001, -0.001, 0.001, -0.001]).unwrap();
    // The third frame is past the limit, so this fails.
    assert_eq!(
        write_samples(&mut sink, &[0.5, -0.5]),
        Err(SinkFailed),
        "the third frame must have failed"
    );

    // Everything after the failure is ignored rather than retried.
    assert_eq!(
        write_samples(&mut sink, &[0.001, -0.001, 0.001, -0.001, 0.001, -0.001]),
        Err(SinkFailed)
    );

    assert_eq!(
        sink.frames(),
        Samples::new(2),
        "the frames counted are the frames in the file"
    );
    let err = first_failure(sink.finalize());
    assert!(
        matches!(err, EncodeError::WavTooLarge { limit_frames: 2 }),
        "carrying the typed error, got: {err}"
    );

    // The prefix survived: finalize still back-patched the header, so the
    // frames written before the fault are recoverable rather than lost.
    let reader = hound::WavReader::open(&path).expect("a partially-written take must still open");
    assert_eq!(
        reader.len(),
        4,
        "exactly the two good frames (2 samples each), and nothing written after the failure"
    );
}

/// 16-bit capture round-trips through a real file, so the header and the
/// data have to agree.
#[test]
fn sixteen_bit_capture_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("i16.wav");

    let mut sink = wav(
        &path,
        44_100.0,
        2u16,
        Pcm::Int(IntPcm::new(IntDepth::Int16).no_dither()),
    )
    .expect("sink should open");
    write_samples(&mut sink, &[1.0, -1.0, 0.0, 0.0]).unwrap();
    sink.finalize().expect("finalize");

    let mut reader = hound::WavReader::open(&path).expect("readable");
    assert_eq!(reader.spec().bits_per_sample, 16);
    assert_eq!(reader.spec().sample_format, SampleFormat::Int);

    let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
    // `Sample`'s rule: +1.0 clips to MAX, -1.0 is MIN exactly.
    assert_eq!(samples, vec![32767, -32768, 0, 0]);
}

/// `Int24` — the default depth, and so the one a caller gets by writing
/// `Pcm::default()` — round-trips through a real file.
#[test]
fn twenty_four_bit_capture_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("i24.wav");

    let mut sink = wav(
        &path,
        48_000.0,
        2u16,
        Pcm::Int(IntPcm::new(IntDepth::Int24).no_dither()),
    )
    .expect("sink should open");
    write_samples(&mut sink, &[1.0, -1.0, 0.0, 0.0]).unwrap();
    sink.finalize().expect("finalize");

    let mut reader = hound::WavReader::open(&path).expect("readable");
    assert_eq!(reader.spec().bits_per_sample, 24);
    assert_eq!(reader.spec().sample_format, SampleFormat::Int);

    let samples: Vec<i32> = reader.samples::<i32>().map(|s| s.unwrap()).collect();
    // `Sample`'s rule: +1.0 clips to MAX, -1.0 is MIN exactly.
    assert_eq!(samples, vec![8_388_607, -8_388_608, 0, 0]);
}

/// The speaker mask of a multichannel file is the one for tutti's order, not
/// `hound`'s lowest-N-bits, and the rest of the header is untouched.
///
/// Read back from the bytes at offset 40, the `dwChannelMask` of the
/// `WAVE_FORMAT_EXTENSIBLE` header. Manual check (not run here): `ffprobe`
/// names the 4-channel file `quad`, the 6-channel one `5.1(side)`, and the
/// 8-channel one `8 channels` (unassigned).
#[test]
fn a_multichannel_file_declares_the_mask_of_tutti_s_channel_order() {
    let dir = tempfile::tempdir().unwrap();
    for (channels, depth, mask) in [
        (4u16, Pcm::Float(FloatWidth::F32), 0x33u32),
        (6, Pcm::Float(FloatWidth::F32), 0x60F),
        (6, Pcm::Int(IntPcm::new(IntDepth::Int24).no_dither()), 0x60F),
        (8, Pcm::Float(FloatWidth::F32), 0),
        (3, Pcm::Int(IntPcm::new(IntDepth::Int16).no_dither()), 0),
        // Extensible because of the depth; hound would write 0x1.
        (1, Pcm::Int(IntPcm::new(IntDepth::Int24).no_dither()), 0x4),
        (2, Pcm::Float(FloatWidth::F32), 0x3),
    ] {
        let path = dir
            .path()
            .join(format!("mask_{channels}_{}.wav", depth.bits()));
        let mut sink = wav(&path, 48_000.0, channels, depth).unwrap();
        write_samples(&mut sink, &vec![0.25; 5 * channels as usize]).unwrap();
        sink.finalize().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[20..22], &0xFFFEu16.to_le_bytes(), "extensible");
        assert_eq!(
            u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
            mask,
            "{channels} channels at {depth:?}"
        );
        // The patch left the file readable and whole.
        let reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.len() as usize, 5 * channels as usize);
    }
}

/// Quad is declared only by a caller that says it is quad: the same four
/// channels with `tutti_buffers::Bed::Quad.topology()` carry `0x33`. (A topology of
/// another width than the file cannot be asked for: the constructor takes the
/// width from the topology.)
#[test]
fn a_declared_quad_topology_sets_the_quad_mask() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quad.wav");
    let mut sink = wav_with_topology(
        &path,
        48_000.0,
        tutti_buffers::Bed::Quad.topology(),
        Pcm::Float(FloatWidth::F32),
    )
    .unwrap();
    assert_eq!(sink.layout(), ChannelLayout::from(4u16));
    write_samples(&mut sink, &[0.25; 5 * 4]).unwrap();
    sink.finalize().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 0x33);
}

/// A header with no mask (stereo, 16 bit) is the plain `PCMWAVEFORMAT` one.
#[test]
fn a_plain_header_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.wav");
    let mut sink = wav(
        &path,
        44_100.0,
        2u16,
        Pcm::Int(IntPcm::new(IntDepth::Int16).no_dither()),
    )
    .unwrap();
    write_samples(&mut sink, &[0.5, -0.5, 0.25, -0.25]).unwrap();
    sink.finalize().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[20..22], &1u16.to_le_bytes());
    assert_eq!(hound::WavReader::open(&path).unwrap().len(), 4);
}

/// The write that would pass the frame limit stops the sink; `finalize`
/// reports a typed [`EncodeError::WavTooLarge`] and the file holds exactly the
/// frames under the limit, with correct header sizes and mask. Later writes
/// are ignored.
///
/// The limit is lowered through `limit_frames`; the real one is
/// pinned in `tutti-codec`.
#[test]
fn the_frame_limit_stops_at_a_whole_frame_and_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("limit.wav");
    let mut sink = wav_limited(
        &path,
        48_000.0,
        6u16,
        Pcm::Int(IntPcm::new(IntDepth::Int24).no_dither()),
        Some(Samples::new(3)),
    )
    .unwrap();
    // Eight frames, in two writes, the limit falling in the first.
    let block: Vec<f32> = (0..5 * 6).map(|i| i as f32 * 0.001).collect();
    assert_eq!(write_samples(&mut sink, &block), Err(SinkFailed));
    assert_eq!(write_samples(&mut sink, &block[..3 * 6]), Err(SinkFailed));

    let limit = first_failure(sink.finalize());
    assert!(matches!(
        limit,
        EncodeError::WavTooLarge { limit_frames: 3 }
    ));

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[64..68].try_into().unwrap()),
        3 * 6 * 3,
        "data chunk holds three whole frames"
    );
    assert_eq!(bytes.len(), 68 + 3 * 6 * 3);
    assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 0x60F);
    let mut reader = hound::WavReader::open(&path).unwrap();
    assert_eq!(reader.len(), 18);
    let first: i32 = reader.samples::<i32>().next().unwrap().unwrap();
    assert_eq!(first, 0, "the prefix is the start of the take");
}

/// A take that ends exactly at the limit is not an error.
#[test]
fn a_take_that_ends_at_the_limit_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exact.wav");
    let mut sink = wav_limited(
        &path,
        48_000.0,
        2u16,
        Pcm::Float(FloatWidth::F32),
        Some(Samples::new(4)),
    )
    .unwrap();
    write_samples(&mut sink, &[0.1; 8]).unwrap();
    sink.finalize().expect("exactly the limit is fine");
    assert_eq!(hound::WavReader::open(&path).unwrap().len(), 8);
}

/// A view of another width than the file's fails the sink instead of rotating
/// the file's channels, and the failure is reported from `finalize`.
#[test]
fn a_view_of_another_width_fails_the_sink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("whole.wav");
    let mut sink = wav(&path, 48_000.0, 2u16, Pcm::Float(FloatWidth::F32)).unwrap();
    write_samples(&mut sink, &[0.1, -0.1]).unwrap();
    // Three mono frames into a stereo file.
    let mono = Interleaved::new(&[0.1, 0.2, 0.3], ChannelLayout::MONO).unwrap();
    assert_eq!(sink.write(mono), Err(SinkFailed));
    assert_eq!(
        write_samples(&mut sink, &[0.1, -0.1]),
        Err(SinkFailed),
        "the sink stays failed"
    );
    let err = first_failure(sink.finalize());
    assert!(
        matches!(err, EncodeError::BlockWidth { expected, got }
            if expected == ChannelLayout::STEREO && got == ChannelLayout::MONO),
        "{err}"
    );
}

/// The sink is generic over the format: a FLAC take round-trips through the
/// codec's own decoder, at the rate and width it declared, within the 16-bit
/// quantization.
#[cfg(all(feature = "encode-flac", feature = "decode-flac"))]
#[test]
fn a_flac_take_round_trips_through_the_decoder() {
    use crate::{FlacLevel, IntDepth, read_wave};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("take.flac");
    let spec = Spec::of_channels(
        Format::Flac {
            pcm: IntPcm::new(IntDepth::Int16).no_dither(),
            level: FlacLevel::Standard,
        },
        ChannelSet::default_for(ChannelLayout::STEREO),
        SampleRate::SR_44K1,
    );
    let frames = 2_000;
    let signal: Vec<f32> = (0..frames)
        .flat_map(|i| {
            let x = i as f32 / frames as f32;
            [x - 0.5, 0.5 - x / 2.0]
        })
        .collect();

    let mut sink = sink_of(&spec, &path, None).unwrap();
    // In blocks of 300 frames, the last one short: the sink is incremental.
    for block in signal.chunks(300 * 2) {
        write_samples(&mut sink, block).unwrap();
    }
    sink.finalize().unwrap();

    let wave = read_wave::<f32>(&path).expect("the codec's own decoder reads the take");
    assert_eq!(wave.channels(), 2);
    assert_eq!(wave.sample_rate(), SampleRate::SR_44K1);
    assert_eq!(wave.len().get(), frames);
    for i in 0..frames {
        for c in 0..2 {
            let want = signal[i * 2 + c];
            assert!(
                (wave.at(c, i) - want).abs() < 2.0 / 32_768.0,
                "frame {i} channel {c}: {} against {want}",
                wave.at(c, i)
            );
        }
    }
}
