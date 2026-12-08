//! A main output crossfade on the parallel executor renders the one-participant executor's
//! samples bit for bit: the old main output's channels are outputs of the plan like
//! the main output's own, claimed and written by the same tasks.

use tutti_graph::{
    Edge, EdgeId, Editor, Fade, InputPort, OutputPort, Pool, PortSource, WorkerPool,
    testing::WireDeclared,
};

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tutti_buffers::InterleavedMut;
use tutti_buffers::{ChannelLayout, ChannelSet, MaxBlock};
use tutti_engine::Engine;
use tutti_graph_node::{ForkByClone, Helpers, NodeKey, Prepare};
use tutti_timeline::Transport;
use tutti_units::{Hz, SampleRate, Samples, Seconds};

/// A pool that counts the jobs it runs, so a test knows blocks spread.
struct Counting(WorkerPool, Arc<AtomicUsize>);

impl Helpers for Counting {
    fn participants(&self) -> usize {
        self.0.participants()
    }
    fn try_run(&self, wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        let ran = self.0.try_run(wake, job);
        if ran {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        ran
    }
}

impl Pool for Counting {
    fn run(&self, wake: usize, job: &(dyn Fn(usize) + Sync)) {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.run(wake, job);
    }
    fn waits(&self) -> tutti_rt::BlockWaits {
        self.0.waits()
    }
}

/// Six sines, each through its own gain (keys 11 to 16), the main output's two
/// channels taking `pair`.
fn wire(ed: &mut Editor, pair: [u64; 2]) {
    ed.wire_declared_outputs(
        pair.map(|k| PortSource::Node(OutputPort::new(NodeKey(k), 0)))
            .to_vec(),
    )
    .unwrap();
}

/// 64-frame stereo blocks of a graph whose main output moves from channels (11, 12)
/// to (15, 16) after two blocks, with the crossfade over the declick length
/// (four blocks), on a pool of four if `pooled`. Returns the samples and how
/// many jobs the pool ran.
fn render(pooled: bool) -> (Vec<f32>, usize) {
    let rate = SampleRate::SR_48K;
    let (mut ed, mut exec) = Editor::new(Prepare::new(rate, MaxBlock::of(Samples::new(64))));
    let jobs = Arc::new(AtomicUsize::new(0));
    if pooled {
        let pool = WorkerPool::builder()
            .num_threads(4)
            .build()
            .expect("a worker pool");
        exec.set_pool(Some(Arc::new(Counting(pool, Arc::clone(&jobs)))));
    }
    for k in 0..6u64 {
        ed.insert(
            NodeKey(k + 1),
            "sine",
            ForkByClone(support::Sine::new(Hz::new(220.0 * (k + 1) as f64))),
        );
        ed.insert(
            NodeKey(k + 11),
            "gain",
            ForkByClone(support::Gain(0.1 * (k + 1) as f32)),
        );
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(NodeKey(k + 11), 0),
            Edge::Direct(PortSource::Node(OutputPort::new(NodeKey(k + 1), 0))),
        ))
        .unwrap();
    }
    wire(&mut ed, [11, 12]);
    ed.commit().expect("commits");
    let engine = Engine::new(&Transport::new(rate), &mut ed, exec).expect("within limits");
    ed.set_main_output_fade(Some(Fade::seconds(Seconds::new(0.005), rate)));
    let control = engine.output_control();
    let mut heard = Vec::new();
    let mut block = vec![0.0f32; 64 * 2];
    for n in 0..9 {
        if n == 2 {
            let id = ed.spec().main_output_id.next();
            let stereo = ChannelSet::default_for(ChannelLayout::STEREO);
            control
                .publish_main_output(id, stereo, ChannelLayout::STEREO)
                .expect("places");
            ed.declare_main_output(stereo, id).unwrap();
            wire(&mut ed, [15, 16]);
            ed.commit().expect("commits");
            assert!(
                ed.base().is_some_and(|p| p.main_output_bank().is_some()),
                "the plan carries the old main output's channels"
            );
        }
        engine.process(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        ed.collect();
        heard.extend_from_slice(&block);
    }
    (heard, jobs.load(Ordering::Relaxed))
}

/// The main output crossfade's samples are the one-participant render's, bit for bit, and
/// the blocks did spread over the pool.
#[test]
fn a_main_output_crossfade_is_bit_identical_on_the_parallel_executor() {
    let (serial, _) = render(false);
    let (parallel, jobs) = render(true);
    assert!(jobs > 0, "the pool ran jobs: the plan spread");
    assert!(
        serial.iter().any(|&x| x != 0.0),
        "the graph rendered something"
    );
    assert_eq!(
        serial.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
        parallel.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
    );
}
