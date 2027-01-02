//! What an export does for the plugins of the song.

use std::task::Poll;

use tutti_nodes_clip::tutti_graph_node::WorkError;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::{NodeFailure, SessionState};

impl<Id: NodeId, F: SessionSample> SessionState<Id, F> {
    /// Has the next poll start once more the restart that is kept or asked for, of each patched
    /// plugin.
    pub(crate) fn restart_plugins_for_export_again(&self) {
        for (_, record) in self.start_export() {
            record.state.lock().has_restarted_for_export = false;
        }
    }

    /// Returns whether the patched plugins are as they are going to be, and has their nodes made
    /// for them: an export renders nothing until then. From the first call on, the plugins'
    /// threads leave the nodes alone, so that none changes within a block of the export.
    ///
    /// The caller has nothing locked.
    pub(crate) fn poll_plugins_for_export(&self) -> Poll<Result<(), NodeFailure<Id>>> {
        for (id, record) in self.start_export() {
            match record.poll_for_export() {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => {
                    return Poll::Ready(Err((Some(id), WorkError::new(error))));
                }
                Poll::Ready(Ok(())) => {}
            }
            if let Err(error) = self.remake_plugin_node(&record, true) {
                return Poll::Ready(Err((Some(id), WorkError::new(error))));
            }
        }
        Poll::Ready(Ok(()))
    }
}
