//! The device edge's conversion, run through the driver's own render functions:
//! every device format is the rule in `Sample`.

use tutti_graph::{Editor, OutputPort, PortSource, testing::WireDeclared};

use super::*;
use std::sync::Arc;
use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_engine::{AudioCallbackState, Engine, MAX_FRAMES};
use tutti_graph_node::{NodeKey, Prepare};
use tutti_nodes::testing::Const;
use tutti_timeline::Transport;
use tutti_units::Samples;

/// A block over a graph holding `level` on both channels of a stereo device.
fn block(level: f32) -> OutputBlock<f32> {
    let rate = SampleRate::SR_48K;
    let transport = Transport::new(rate);
    let (mut ed, exec) = Editor::new(Prepare::new(rate, MaxBlock::of(Samples::new(512))));
    ed.insert(NodeKey(1), "dc", Const::mono(level));
    ed.wire_declared_outputs(vec![PortSource::Node(OutputPort::new(NodeKey(1), 0)); 2])
        .unwrap();
    ed.commit().expect("commits");
    let engine = Engine::new(&transport, &mut ed, exec).expect("within the limits");
    Box::leak(Box::new(ed));
    OutputBlock::new(
        Arc::new(AudioCallbackState::new(engine)),
        ChannelLayout::STEREO,
    )
}

fn rendered<S: Sample>(level: f32) -> [S; 8] {
    let mut out = [S::SILENCE; 8];
    native(&mut block(level), &mut out, None);
    out
}

/// **An offset-binary device is mid-scale silence, and `Sample`'s rule above
/// and below it.** `u16`: 0.0 is 32768, 0.5 is `32768 + 2^14`, -1.0 is 0 and
/// +1.0 holds at `u16::MAX`; `u8` and `u32` likewise.
#[test]
fn an_offset_binary_device_is_mid_scale_silence_and_the_sample_rule_around_it() {
    assert!(rendered::<u16>(0.0).iter().all(|&s| s == 32768));
    assert!(rendered::<u16>(0.5).iter().all(|&s| s == 49152));
    assert!(rendered::<u16>(-1.0).iter().all(|&s| s == 0));
    assert!(rendered::<u16>(1.0).iter().all(|&s| s == u16::MAX));
    assert!(rendered::<u8>(0.0).iter().all(|&s| s == 128));
    assert!(rendered::<u8>(0.5).iter().all(|&s| s == 128 + (1 << 6)));
    assert!(rendered::<u32>(0.0).iter().all(|&s| s == 1 << 31));
    assert!(
        rendered::<u32>(0.5)
            .iter()
            .all(|&s| s == (1 << 31) + (1 << 30))
    );
}

/// A callback at the ceiling writes the rule's figures and allocates nothing.
#[test]
fn a_device_callback_is_allocation_free_and_carries_the_signal() {
    let mut b = block(0.5);
    let mut out = vec![0u16; MAX_FRAMES * 2];
    native(&mut b, &mut out, None);
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..8 {
            native(&mut b, &mut out, None);
        }
    });
    assert!(out.iter().all(|&s| s == 49152));
    assert_eq!(rendered::<i16>(0.5), [1 << 14; 8]);
}

/// A device format reports its own type as the spec's, and a 64-bit integer
/// type is refused.
#[test]
fn a_device_format_reports_its_own_spec_type() {
    use cpal::SampleFormat as C;
    for (device, spec) in [
        (C::I8, SampleFormat::I8),
        (C::U8, SampleFormat::U8),
        (C::I16, SampleFormat::I16),
        (C::U16, SampleFormat::U16),
        (C::I32, SampleFormat::I32),
        (C::U32, SampleFormat::U32),
        (C::F32, SampleFormat::F32),
        (C::F64, SampleFormat::F64),
    ] {
        let format = DeviceFormat::try_from(device).unwrap();
        assert_eq!(format.spec(), spec, "{device:?}");
    }
    assert!(matches!(
        DeviceFormat::try_from(C::I64),
        Err(DeviceError::InvalidConfig(_))
    ));
}
