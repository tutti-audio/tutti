//! What stands for MIDI devices in a build that has none, so that the transport is written once.

use std::convert::Infallible;
use std::sync::Arc;

use tutti_graph::RenderMode;
use tutti_timeline::{Command, CommandError, CommandId};

use super::{SessionTransport, TransportState};
use crate::events::{Event, EventSender};

/// There is no follower to tell anything.
pub(super) type FollowerIntent = Infallible;

/// No device is followed.
pub(super) struct DeviceFollowing;

impl DeviceFollowing {
    pub(super) fn new(_: RenderMode) -> Self {
        Self
    }

    pub(super) fn close(&mut self) {}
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
    pub(super) fn release_all(&self) {}
}

impl SessionTransport {
    pub(crate) fn set_event_sender<Id>(&self, _: &Arc<EventSender<Event<Id>>>) {}

    pub(crate) fn poll_follower(&self) -> bool {
        false
    }
}

impl TransportState {
    pub(super) fn retry_restore(&mut self) -> bool {
        false
    }

    pub(super) fn app_queued(&mut self, _: CommandId, _: &Command) {}

    pub(super) fn take_back_moves(&mut self, _: &Command) {}

    pub(super) fn forget_command(&mut self, _: CommandId) {}

    /// All of `command` is for the transport.
    pub(super) fn leave_to_device(
        &mut self,
        command: Command,
    ) -> Result<Option<(Command, Option<FollowerIntent>)>, CommandError> {
        Ok(Some((command, None)))
    }

    pub(super) fn give_follower_intent(&mut self, _: Option<FollowerIntent>) {}
}
