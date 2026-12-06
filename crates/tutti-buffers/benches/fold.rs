//! The capture read: select 2 of 8 channels of an interleaved `i16` block into
//! `f32`, 8192 frames. One group folds straight from the device format; the
//! other converts the whole block first and then folds.
//!
//! ```text
//! cargo bench -p tutti-buffers --bench fold
//! ```

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use tutti_buffers::{ChannelLayout, Fold, Interleaved, InterleavedMut, Sample, convert};

/// Frames in one run: a long device block.
const FRAMES: usize = 8192;
/// The device's width.
const INPUTS: u16 = 8;

fn fold(c: &mut Criterion) {
    let device = ChannelLayout::from(INPUTS);
    let select = Fold::<f32>::select(device, &[2, 3]).unwrap();
    let src: Vec<i16> = (0..FRAMES * usize::from(INPUTS))
        .map(|i| i16::from_f64((i as f64 * 0.013).sin()))
        .collect();
    let mut dst = vec![0.0f32; FRAMES * 2];
    let mut whole = vec![0.0f32; src.len()];
    let mut group = c.benchmark_group("fold_select_2_of_8");
    group.throughput(Throughput::Elements(src.len() as u64));
    group.bench_function("direct", |b| {
        b.iter(|| {
            let src = Interleaved::new(black_box(&src), device).unwrap();
            let dst = InterleavedMut::new(&mut dst, ChannelLayout::STEREO).unwrap();
            select.fold(src, dst).unwrap();
        });
    });
    group.bench_function("convert_then_fold", |b| {
        b.iter(|| {
            let src = Interleaved::new(black_box(&src), device).unwrap();
            convert(src, InterleavedMut::new(&mut whole, device).unwrap()).unwrap();
            let src = Interleaved::new(&whole, device).unwrap();
            let dst = InterleavedMut::new(&mut dst, ChannelLayout::STEREO).unwrap();
            select.fold(src, dst).unwrap();
        });
    });
    group.finish();
}

criterion_group!(benches, fold);
criterion_main!(benches);
