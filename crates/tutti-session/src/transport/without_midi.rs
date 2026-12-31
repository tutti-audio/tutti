//! What stands for MIDI devices in a build that has none, so that the transport is written once.

use std::sync::Arc;
use std::thread::Thread;

use tutti_audio_device::web_time::Instant;
use tutti_graph::RenderMode;
use tutti_timeline::{Command, CommandError, CommandId};

use super::{SessionTransport, TransportState};
use crate::events::{Event, EventSender};

/// No device is followed.
pub(super) struct DeviceFollowing;

impl DeviceFollowing {
    pub(super) fn new(_: RenderMode) -> Self {
        Self
    }

    pub(super) fn close(&mut self) {}
}

/// There is nothing to poll.
#[derive(Default)]
pub(crate) struct FollowerPoll {
    pub(crate) next: Option<Instant>,
}

/// There are no MIDI devices.
#[derive(Default)]
pub(super) struct SessionMidi {
    pub(super) outputs: MidiOutputs,
}

/// No node sends to a MIDI device.
#[derive(Default)]
pub(super) struct MidiOutputs(());

impl MidiOutputs {
    pub(super) fn close_all(&self) {}

    pub(super) fn release_all(&self) {}

    pub(super) fn finish_retired(&self, _: bool) -> bool {
        false
    }
}

impl SessionTransport {
    pub(crate) fn set_event_sender<Id>(&self, _: &Arc<EventSender<Event<Id>>>) {}

    pub(crate) fn set_driver_thread(&self, _: Thread) {}

    pub(super) fn wake_driver(&self) {}

    pub(crate) fn poll_follower(&self, _: Instant) -> FollowerPoll {
        FollowerPoll::default()
    }
}

impl TransportState {
    pub(super) fn has_outgoing(&self) -> bool {
        false
    }

    /// All of `command` is for the transport.
    pub(super) fn queue(&mut self, command: Command) -> Result<Option<CommandId>, CommandError> {
        let earliest_frame = self.clock.next();
        self.transport.command(command, earliest_frame).map(Some)
    }
}
