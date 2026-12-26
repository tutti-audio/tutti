use std::fmt;
use std::sync::Arc;

use tutti_graph::{Frame, Planes, Renderer, Samples};

use crate::session::Shared;

/// The sound of a session that plays on no device, from
/// [`SessionBuilder::offline`](crate::SessionBuilder::offline).
///
/// When it is dropped, the session is closed.
pub struct Offline<Id> {
    // Before `shared`, which holds the graph: the graph waits for its threads when it is dropped,
    // and they end when the renderer is gone.
    renderer: Renderer<f32>,
    shared: Arc<Shared<Id>>,
}

impl<Id> Offline<Id> {
    pub(crate) const fn new(renderer: Renderer<f32>, shared: Arc<Shared<Id>>) -> Self {
        Self { renderer, shared }
    }

    /// Renders the next `frames` frames, and gives them to `output` in blocks, in order.
    ///
    /// A patch made before the call is heard from the first frame. Only where it removes a node
    /// that has to say goodbye, such as a plugin with notes that still sound, one block of the old
    /// sound comes first. If that is the last block of the call, it delays the next patch by a
    /// block.
    pub fn render(&mut self, frames: Samples, mut output: impl FnMut(Planes<'_, f32>)) {
        let largest = self.renderer.config().max_block().samples().get();
        let mut left = frames.get();
        while left > 0 {
            let block = left.min(largest);
            let frame = Frame::new(self.renderer.frames_rendered());
            self.shared
                .complete_rendered(frame, frame + Samples::new(block));
            self.shared.send_change();
            self.renderer
                .render(Samples::new(block), |_, _, planes| output(planes));
            left -= block;
        }
        let frame = Frame::new(self.renderer.frames_rendered());
        self.shared.complete_rendered(frame, frame);
        self.shared.free_unused();
    }
}

impl<Id> Drop for Offline<Id> {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl<Id> fmt::Debug for Offline<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offline")
            .field("frames_rendered", &self.renderer.frames_rendered())
            .finish_non_exhaustive()
    }
}
