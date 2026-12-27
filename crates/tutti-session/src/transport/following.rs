//! The device that the transport follows.

use std::sync::Arc;

use tutti_audio_device::OutputClock;
use tutti_audio_device::web_time::Instant;
use tutti_graph::RenderMode;
use tutti_midi_connection::InputEvent;
use tutti_sync_midi::tutti_sync::{Intent, Status};
use tutti_timeline::{At, Command, CommandError, Machine};

use super::{SessionTransport, TransportControls, TransportState};
use crate::midi_follow::DeviceFollower;

/// What the transport follows, if anything.
pub(super) struct DeviceFollowing {
    /// The device, with the number of its `follow`.
    follower: Option<(u64, DeviceFollower)>,
    /// How many times a device was followed.
    count: u64,
    /// An offline session has no sound card, and follows no device.
    is_offline: bool,
}

impl DeviceFollowing {
    pub(super) fn new(mode: RenderMode) -> Self {
        Self {
            follower: None,
            count: 0,
            is_offline: mode == RenderMode::Offline,
        }
    }

    /// Follows nothing any more, because nothing is rendered that could follow.
    pub(super) fn close(&mut self) {
        self.follower = None;
    }
}

impl TransportControls {
    pub(crate) fn session_transport(&self) -> &Arc<SessionTransport> {
        &self.0
    }
}

impl SessionTransport {
    /// Follows a device with `follower` in place of any earlier one, and returns its number.
    /// Returns `None` if the session follows nothing.
    pub(crate) fn start_following(&self, follower: DeviceFollower) -> Option<u64> {
        let mut state = self.state.lock();
        if state.is_closed || state.following.is_offline {
            return None;
        }
        state.update_from_clock();
        state.unfollow();
        state.following.count += 1;
        let id = state.following.count;
        state.following.follower = Some((id, follower));
        drop(state);
        self.stream_queue.wake();
        Some(id)
    }

    /// Ends the following with the number `id`, unless a newer one has taken its place.
    pub(crate) fn stop_following(&self, id: u64) {
        let mut state = self.state.lock();
        if state.follower_with(id).is_none() {
            return;
        }
        state.update_from_clock();
        state.unfollow();
        drop(state);
        self.stream_queue.wake();
    }

    /// Takes what happened on the port of the following with the number `id`, and steps at once,
    /// so that a start is not late.
    ///
    /// The port's function calls it, under the lock of the connections. So no connection may be
    /// made, asked or dropped under the lock of the transport.
    pub(crate) fn follow_input(&self, id: u64, event: InputEvent) {
        let mut state = self.state.lock();
        let Some(follower) = state.follower_with(id) else {
            return;
        };
        if !follower.receive(event) {
            return;
        }
        state.update_from_clock();
        let has_commands = state.step_follower();
        drop(state);
        if has_commands {
            self.stream_queue.wake();
        }
    }

    /// Brings the transport to the device that it follows, if any. Returns whether it follows one.
    pub(crate) fn poll_follower(&self) -> bool {
        let mut state = self.state.lock();
        let Some((_, follower)) = &mut state.following.follower else {
            return false;
        };
        follower.check_silence(Instant::now());
        state.update_from_clock();
        let has_commands = state.step_follower();
        drop(state);
        if has_commands {
            self.stream_queue.wake();
        }
        true
    }

    pub(crate) fn follower_status(&self, id: u64) -> Option<Status> {
        let mut state = self.state.lock();
        state.follower_with(id).map(|follower| follower.status())
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().is_closed
    }
}

impl TransportState {
    /// Returns what of `command` is for the transport, or `None` if the device decides it.
    pub(super) fn leave_to_device(
        &mut self,
        command: Command,
    ) -> Result<Option<Command>, CommandError> {
        let Some((_, follower)) = &mut self.following.follower else {
            return Ok(Some(command));
        };
        if matches!(command, Command::Meter { .. }) {
            return Ok(Some(command));
        }
        // A wrong command is refused all the same.
        let transport = self.transport.transport();
        Machine::new(transport.clone()).command(command.clone(), self.rendered)?;
        let (intent, command) = match command {
            Command::Play { .. } => (Intent::Play, None),
            // A stop always works, and does not wait for a time that the device may never reach.
            Command::Stop { mode, .. } => (
                Intent::Stop,
                Some(Command::Stop {
                    at: At::NextBlock,
                    mode,
                }),
            ),
            Command::Seek { to, .. } => (Intent::Seek(to), None),
            Command::Loop { region, .. } => (Intent::Loop(region), None),
            // With time code the map says which beat a time is, so the transport takes it now.
            // With a clock the device sets the tempo, and the map is only kept.
            Command::Tempo { map, .. } => {
                let now = follower.has_time_code().then(|| Command::Tempo {
                    map: map.clone(),
                    at: At::NextBlock,
                });
                (Intent::Tempo(map), now)
            }
            other => return Ok(Some(other)),
        };
        follower.intent(intent, transport, self.earliest_frame);
        Ok(command)
    }

    fn follower_with(&mut self, id: u64) -> Option<&mut DeviceFollower> {
        let follower = self
            .following
            .follower
            .as_mut()
            .filter(|(current, _)| *current == id);
        follower.map(|(_, follower)| follower)
    }

    /// Gives the transport what the follower asks for. Returns whether there was anything.
    ///
    /// There is nothing to do while no sound card says what is heard.
    fn step_follower(&mut self) -> bool {
        let Some((_, follower)) = &mut self.following.follower else {
            return false;
        };
        let status = self.output_clock.as_ref().and_then(OutputClock::status);
        let now = Instant::now();
        let Some(frame) = status.and_then(|status| status.frame_at(now)) else {
            return false;
        };
        // The follower adds the latency to the first frame that can be reached, as the publisher
        // does to a command.
        let latency = self.transport.latency();
        let commands = follower.step(
            self.transport.transport(),
            frame,
            now,
            self.earliest_frame,
            latency,
        );
        self.give_commands(commands)
    }

    /// Gives the app its tempo and loop back, and follows nothing any more.
    fn unfollow(&mut self) {
        if let Some((_, follower)) = self.following.follower.take() {
            self.give_commands(follower.unfollow());
        }
    }

    /// Queues the commands of the follower, which nothing waits for.
    fn give_commands(&mut self, commands: impl IntoIterator<Item = Command>) -> bool {
        let mut has_commands = false;
        for command in commands {
            has_commands = true;
            // The follower looks at the transport again at the next step, and corrects what a
            // full queue left out.
            let _ = self.transport.command(command, self.earliest_frame);
        }
        has_commands
    }
}
