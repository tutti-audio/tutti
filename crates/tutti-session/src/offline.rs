use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use tutti_graph::{ChannelMap, Frame, Planes, Renderer, Samples};

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::{NodeFailure, SessionState};

/// How long an offline render does the work of the nodes before a block, at most, so that a work
/// that is always due cannot stop it.
const MAX_NODE_WORK_TIME: Duration = Duration::from_secs(1);

/// The sound of a session that plays on no device, from
/// [`SessionBuilder::offline`](crate::SessionBuilder::offline).
///
/// When it is dropped, the session is closed. `F` is the type of the session's samples.
///
/// A render on another thread waits while a [`patch`](crate::Session::patch) builds its graph.
pub struct Offline<Id, F: SessionSample = f32> {
    // Before `session_state`, which holds the graph: the graph waits for its threads when it is dropped,
    // and they end when the renderer is gone.
    pub(crate) renderer: Renderer<F>,
    pub(crate) session_state: Arc<SessionState<Id, F>>,
    /// The channels of what it renders.
    pub(crate) speakers: ChannelMap,
}

impl<Id: NodeId, F: SessionSample> Offline<Id, F> {
    pub(crate) fn new(
        renderer: Renderer<F>,
        session_state: Arc<SessionState<Id, F>>,
        speakers: ChannelMap,
    ) -> Self {
        Self {
            renderer,
            session_state,
            speakers,
        }
    }

    /// Renders the next `frames` frames, and gives them to `output` in blocks, in order.
    ///
    /// A patch made before the call is heard from the first frame. Only where it removes a node
    /// that has to say goodbye, such as a plugin with notes that still sound, one block of the old
    /// sound comes first. If that is the last block of the call, it delays the next patch by a
    /// block.
    ///
    /// Before each block, it reads what [streamed](crate::Session::stream) clips need for it. If a
    /// file cannot be read, the clip is silent from there on, and
    /// [`Event::NodeFailed`](crate::Event::NodeFailed) says so.
    ///
    /// # Examples
    ///
    /// The loudest value of a second of a tone:
    ///
    /// ```
    /// use tutti_session::tutti_graph::Samples;
    /// use tutti_session::{Key, Session, Speakers, node, wire};
    /// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    /// # use tutti_units::{Amplitude, Hz};
    /// # const TONE: Key<OscillatorControls> = Key::new(1);
    /// # let tone = || node(TONE, OscillatorWave::Sine, |wave| {
    /// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
    /// # });
    ///
    /// let (session, mut offline) = Session::builder().offline()?;
    /// session.patch((tone(), wire(TONE, Speakers)))?;
    ///
    /// let mut peak = 0.0_f32;
    /// offline.render(Samples::new(48_000), |block| {
    ///     // Plane 0 is the left channel.
    ///     peak = block.plane(0).iter().fold(peak, |peak, value| peak.max(value.abs()));
    /// });
    /// assert!((peak - 0.1).abs() < 0.001);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn render(&mut self, frames: Samples, mut output: impl FnMut(Planes<'_, F>)) {
        let max_block = self.renderer.config().max_block().samples();
        let mut frames_left = frames;
        while !frames_left.is_zero() {
            let block_length = frames_left.min(max_block);
            self.start_block(block_length);
            self.renderer
                .render(block_length, |_, _, planes| output(planes));
            frames_left = frames_left.saturating_sub(block_length);
        }
        self.finish_blocks();
    }

    /// Prepares the session for the next block of `length` frames, and returns them.
    /// Returns them, and the first failure of a node's work since the last block.
    pub(crate) fn start_block(
        &mut self,
        length: Samples,
    ) -> (Range<Frame>, Option<NodeFailure<Id>>) {
        let frame = Frame::new(self.renderer.frames_rendered());
        let frames = frame..frame + length;
        self.session_state
            .complete_rendered(frames.start, frames.end);
        let (_, failure) = self.session_state.serve_node_work(MAX_NODE_WORK_TIME);
        (frames, failure)
    }

    /// Returns the first failure that the work after the last block gave.
    pub(crate) fn finish_blocks(&mut self) -> Option<NodeFailure<Id>> {
        let frame = Frame::new(self.renderer.frames_rendered());
        self.session_state.complete_rendered(frame, frame);
        self.session_state.free_unused();
        // Where there are no threads, sounds are loaded here.
        self.session_state.worker.poll();
        // What the nodes reported in the last block, which only this thread takes, and the graph
        // may be dropped next.
        self.session_state.serve_node_work(MAX_NODE_WORK_TIME).1
    }
}

impl<Id, F: SessionSample> Drop for Offline<Id, F> {
    fn drop(&mut self) {
        self.session_state.close();
    }
}

impl<Id, F: SessionSample> fmt::Debug for Offline<Id, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offline")
            .field("speakers", &self.speakers)
            .field("frames_rendered", &self.renderer.frames_rendered())
            .finish_non_exhaustive()
    }
}
