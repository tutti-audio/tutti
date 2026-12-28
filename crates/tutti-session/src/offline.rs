use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use tutti_graph::{ChannelMap, Frame, Planes, Renderer, Samples};
use tutti_nodes_clip::tutti_graph_node::WorkError;

use crate::key::NodeId;
use crate::session::{SessionState, drop_error};

/// How long an offline render does the work of the nodes before a block, at most, so that a work
/// that is always due cannot stop it.
const MAX_NODE_WORK_TIME: Duration = Duration::from_secs(1);

/// The sound of a session that plays on no device, from
/// [`SessionBuilder::offline`](crate::SessionBuilder::offline).
///
/// When it is dropped, the session is closed.
pub struct Offline<Id> {
    // Before `session_state`, which holds the graph: the graph waits for its threads when it is dropped,
    // and they end when the renderer is gone.
    pub(crate) renderer: Renderer<f32>,
    /// The failure of each clip that the app has been told of. Offline, a clip reads for itself,
    /// and its graph hears nothing of one.
    failed_clips: BTreeMap<Id, WorkError>,
    pub(crate) session_state: Arc<SessionState<Id>>,
    /// The channels of what it renders.
    pub(crate) speakers: ChannelMap,
}

impl<Id: NodeId> Offline<Id> {
    pub(crate) fn new(
        renderer: Renderer<f32>,
        session_state: Arc<SessionState<Id>>,
        speakers: ChannelMap,
    ) -> Self {
        Self {
            renderer,
            failed_clips: BTreeMap::new(),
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
    /// [`Event::ClipFailed`](crate::Event::ClipFailed) says so.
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
    pub fn render(&mut self, frames: Samples, mut output: impl FnMut(Planes<'_, f32>)) {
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
    pub(crate) fn start_block(&mut self, length: Samples) -> Range<Frame> {
        let frame = Frame::new(self.renderer.frames_rendered());
        let frames = frame..frame + length;
        self.session_state
            .complete_rendered(frames.start, frames.end);
        self.session_state.send_change();
        self.report_failed_clips();
        self.session_state.serve_node_work(MAX_NODE_WORK_TIME);
        frames
    }

    pub(crate) fn finish_blocks(&mut self) {
        let frame = Frame::new(self.renderer.frames_rendered());
        self.session_state.complete_rendered(frame, frame);
        self.session_state.free_unused();
        // Where there are no threads, sounds are loaded here.
        self.session_state.worker.poll();
        self.report_failed_clips();
    }

    /// Tells the app of each clip that has failed since the last time.
    fn report_failed_clips(&mut self) {
        for (id, clip) in self.session_state.clips() {
            let Some(error) = clip.fault() else {
                if let Some(failed) = self.failed_clips.remove(&id) {
                    drop_error(failed);
                }
                continue;
            };
            let told = self.failed_clips.get(&id);
            if told.is_some_and(|told| ptr::addr_eq(told.get_ref(), error.get_ref())) {
                drop_error(error);
                continue;
            }
            let previous = self.failed_clips.insert(id.clone(), error.clone());
            if let Some(previous) = previous {
                drop_error(previous);
            }
            self.session_state.send_clip_failed(id, error);
        }
    }
}

impl<Id> Drop for Offline<Id> {
    fn drop(&mut self) {
        self.session_state.close();
    }
}

impl<Id> fmt::Debug for Offline<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offline")
            .field("speakers", &self.speakers)
            .field("frames_rendered", &self.renderer.frames_rendered())
            .finish_non_exhaustive()
    }
}
