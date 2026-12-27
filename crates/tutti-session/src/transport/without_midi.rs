//! What stands for MIDI devices in a build that has none, so that the transport is written once.

use std::mem::Discriminant;

use tutti_graph::RenderMode;
use tutti_timeline::{Command, CommandError, CommandId};

use super::{SessionTransport, TransportState};

/// No device is followed.
pub(super) struct DeviceFollowing;

impl DeviceFollowing {
    pub(super) fn new(_: RenderMode) -> Self {
        Self
    }

    pub(super) fn close(&mut self) {}
}

/// No node sends to a MIDI device.
#[derive(Default)]
pub(super) struct MidiOutputs(());

impl MidiOutputs {
    pub(super) fn release_all(&self) {}

    pub(super) fn retry_releases(&self) {}

    pub(super) fn close(&self) {}
}

impl SessionTransport {
    pub(crate) fn poll_follower(&self) -> bool {
        false
    }
}

impl TransportState {
    pub(super) fn retry_restore(&mut self) {}

    pub(super) fn app_decided(&mut self, _: Discriminant<Command>) {}

    pub(super) fn forget_command(&mut self, _: CommandId) {}

    /// All of `command` is for the transport.
    pub(super) fn leave_to_device(
        &mut self,
        command: Command,
    ) -> Result<Option<Command>, CommandError> {
        Ok(Some(command))
    }
}
