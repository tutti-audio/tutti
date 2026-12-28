//! The device that the transport follows. The rules of following are those of
//! [`DeviceFollower`]: what is here gives it the transport and the time, and sends what it asks of
//! the device.

use std::mem;
use std::sync::{Arc, OnceLock};

use tutti_audio_device::OutputClock;
use tutti_graph::RenderMode;
use tutti_midi_connection::tutti_midi_os::tutti_midi_time::Clock;
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{InputEvent, OutputConnection};
use tutti_sync_midi::tutti_sync::{AppTransport, Following, Heard, Status};
use tutti_sync_midi::{
    CommandRoute, DeviceFollower, FollowConfig, FollowerLosses, Outgoing, RenderPosition,
};
use tutti_timeline::{Command, CommandError, CommandId, Machine, WaitingCommand};

use super::{SessionTransport, TransportControls, TransportState};
use crate::applied::{ChangeResult, PendingChange};
use crate::midi_connection::clone_unless_data;

/// What the transport follows, if anything.
pub(super) struct DeviceFollowing {
    /// The one follower of the session: that of the newest `follow`, which goes on after its
    /// handle is dropped until it has given the app's tempo and loop back.
    follower: Option<DeviceFollower>,
    /// How many times a device was followed. It is the number of the newest `follow`.
    follow_count: u64,
    /// An offline session has no sound card, and follows no device.
    is_offline: bool,
    /// The time of the messages and of the follower.
    clock: Clock,
    /// Where commands to the device go, for as long as there is something to send.
    control: Option<Arc<OutputConnection>>,
    /// The losses of the newest `follow`, which its handle shares.
    losses: Arc<LossesOfFollow>,
    /// What could not be given back to the app, until the driver tells it.
    refused: Vec<CommandError>,
}

/// Which of the follower's losses are those of one `follow`. It counts over all of them.
#[derive(Default)]
pub(crate) struct LossesOfFollow {
    /// The follower's losses when this `follow` began.
    before: OnceLock<FollowerLosses>,
    /// Those of this `follow`, once another has taken its place or the follower is gone.
    last: OnceLock<FollowerLosses>,
}

impl LossesOfFollow {
    fn since_start(&self, mut losses: FollowerLosses) -> FollowerLosses {
        let before = self.before.get().copied().unwrap_or_default();
        losses.commands = losses.commands.saturating_sub(before.commands);
        losses.messages = losses.messages.saturating_sub(before.messages);
        losses
    }
}

/// What the driver is to do after a look at the follower.
#[derive(Default)]
pub(crate) struct FollowerPoll {
    /// When to look again at the latest, while a device is followed.
    pub(crate) next: Option<Instant>,
    /// What could not be given back to the app.
    pub(crate) refused: Vec<CommandError>,
}

impl DeviceFollowing {
    pub(super) fn new(mode: RenderMode) -> Self {
        Self {
            follower: None,
            follow_count: 0,
            is_offline: mode == RenderMode::Offline,
            clock: Clock::new(),
            control: None,
            losses: Arc::default(),
            refused: Vec::new(),
        }
    }

    /// Follows nothing any more, because nothing is rendered that could follow. Returns the
    /// output to the device, which is to be dropped without the transport's lock.
    #[must_use]
    pub(super) fn close(&mut self) -> Option<Arc<OutputConnection>> {
        self.remove()
    }

    fn remove(&mut self) -> Option<Arc<OutputConnection>> {
        if let Some(follower) = self.follower.take() {
            let last = self.losses.since_start(follower.losses());
            let _ = self.losses.last.set(last);
        }
        self.control.take()
    }
}

impl TransportControls {
    pub(crate) fn session_transport(&self) -> &Arc<SessionTransport> {
        &self.0
    }
}

impl SessionTransport {
    /// Returns whether a `follow` can follow anything: not in an offline or closed session.
    pub(crate) fn can_follow(&self) -> bool {
        let state = self.state.lock();
        !state.is_closed && !state.following.is_offline
    }

    /// Follows a device as `config` says in place of any earlier one, sending to it on `control`,
    /// and returns the number of this `follow`. Returns `None` if the session follows nothing.
    pub(crate) fn start_following(
        &self,
        config: FollowConfig,
        control: Option<Arc<OutputConnection>>,
        losses: Arc<LossesOfFollow>,
    ) -> Option<u64> {
        let mut state = self.state.lock();
        if state.is_closed || state.following.is_offline {
            drop(state);
            drop(control);
            return None;
        }
        state.update_from_clock();
        let taken = state.take_over(config, &losses);
        let old_control = mem::replace(&mut state.following.control, control);
        state.following.follow_count += 1;
        let id = state.following.follow_count;
        let left = state.leave(taken);
        drop(state);
        drop(old_control);
        // A change that ends can run code of the app, which may call the session.
        for change in left {
            change.finish(Ok(ChangeResult::LeftToDevice));
        }
        self.wake_driver();
        Some(id)
    }

    /// Ends the following with the number `id`, unless a newer one has taken its place.
    pub(crate) fn stop_following(&self, id: u64) {
        let mut state = self.state.lock();
        if state.following.follow_count != id {
            return;
        }
        state.update_from_clock();
        state.with_follower(|follower, machine, position| follower.end(machine, position));
        drop(state);
        self.wake_driver();
    }

    /// Takes what happened on the port of the following with the number `id`, and steps at once,
    /// so that a start is not late. What is then to be sent to the device, the driver sends.
    ///
    /// The port's function calls it, under the lock of the connections. So no connection may be
    /// made, asked or dropped under the lock of the transport.
    pub(crate) fn follow_input(&self, id: u64, event: InputEvent) {
        let told = clone_unless_data(&event);
        let has_outgoing = {
            let mut state = self.state.lock();
            let following = &mut state.following;
            if following.follow_count != id {
                return;
            }
            let Some(follower) = &mut following.follower else {
                return;
            };
            let clock = following.clock;
            let is_news = match event {
                InputEvent::Received { packet, at, .. } => {
                    follower.receive(packet, clock.to_instant(at))
                }
                InputEvent::Closed { .. } => follower.port_closed(clock.now()),
                _ => false,
            };
            if is_news {
                state.update_from_clock();
                state.step_follower();
            }
            state.has_outgoing()
        };
        if has_outgoing {
            self.wake_driver();
        }
        if let (Some(event), Some(notify)) = (told, self.midi.followed_notifier.get()) {
            notify(event);
        }
    }

    /// Brings the transport to the device that it follows, if any, and sends the device what the
    /// follower asks of it. Only the driver calls it, so there is one sender.
    pub(crate) fn poll_follower(&self, now: Instant) -> FollowerPoll {
        let mut state = self.state.lock();
        if state.following.follower.is_some() {
            state.update_from_clock();
            state.step_follower();
        }
        // No connection is used under the lock.
        while let Some((outgoing, control)) = state.next_outgoing() {
            drop(state);
            let is_sent = control.send_at(Instant::now(), &outgoing.packets).is_ok();
            drop(control);
            state = self.state.lock();
            // A port that refuses it is tried again at the next look.
            match &mut state.following.follower {
                Some(follower) if is_sent => follower.mark_sent(&outgoing),
                _ => break,
            }
        }
        let following = &mut state.following;
        let is_finished = following.follower.as_ref().is_some_and(|f| f.is_finished());
        let finished_control = is_finished.then(|| following.remove()).flatten();
        let clock = following.clock;
        let ump_now = clock.to_instant(now);
        let deadline = following
            .follower
            .as_ref()
            .and_then(|f| f.deadline(ump_now));
        let poll = FollowerPoll {
            next: deadline.map(|deadline| now + deadline.saturating_duration_since(ump_now)),
            refused: mem::take(&mut following.refused),
        };
        drop(state);
        drop(finished_control);
        poll
    }

    /// Returns where the following with the number `id` is, unless it is not the newest.
    pub(crate) fn follower_status(&self, id: u64) -> Option<Status> {
        let state = self.state.lock();
        state.follower_with(id).map(DeviceFollower::status)
    }

    /// Returns the app's tempo map and loop as the following with the number `id` keeps them.
    pub(crate) fn follower_app_transport(&self, id: u64) -> Option<AppTransport> {
        let state = self.state.lock();
        let follower = state.follower_with(id)?;
        Some(follower.app_transport().clone())
    }

    /// Returns the follower's losses of the following with the number `id`.
    pub(crate) fn follower_losses(&self, id: u64, losses: &LossesOfFollow) -> FollowerLosses {
        let state = self.state.lock();
        let live = state.follower_with(id).map(DeviceFollower::losses);
        let now = live.map(|live| losses.since_start(live));
        now.or_else(|| losses.last.get().copied())
            .unwrap_or_default()
    }
}

impl TransportState {
    fn follower_with(&self, id: u64) -> Option<&DeviceFollower> {
        let following = &self.following;
        following
            .follower
            .as_ref()
            .filter(|_| following.follow_count == id)
    }

    /// Returns where the next block is, how far the graph is ahead of it, and what is heard.
    ///
    /// Nothing is heard while no sound card says so, and the follower then takes no step.
    fn heard(&self) -> Option<Heard> {
        let now = Instant::now();
        let status = self.output_clock.as_ref().and_then(OutputClock::status);
        let frame = status.and_then(|status| status.frame_at(now))?;
        let at = self.following.clock.to_instant(now);
        Some(Heard { frame, at })
    }

    /// Gives `change` the machine that the follower works on, and publishes what it changed.
    fn with_machine<R>(&mut self, change: impl FnOnce(&mut Machine, &RenderPosition) -> R) -> R {
        let heard = self.heard();
        let next_block = self.earliest_frame;
        self.transport.update(next_block, |machine, from| {
            let latency = from.saturating_samples_since(next_block);
            let position = RenderPosition::new(next_block, latency).with_heard(heard);
            change(machine, &position)
        })
    }

    /// Calls `change` with the follower, if there is one.
    fn with_follower<R>(
        &mut self,
        change: impl FnOnce(&mut DeviceFollower, &mut Machine, &RenderPosition) -> R,
    ) -> Option<R> {
        let mut follower = self.following.follower.take()?;
        let result =
            self.with_machine(|machine, position| change(&mut follower, machine, position));
        self.following.follower = Some(follower);
        Some(result)
    }

    /// Makes the follower of the newest `follow`. Returns the changes of the app that the device
    /// decides from now on, which the follower has cancelled.
    fn take_over(
        &mut self,
        config: FollowConfig,
        losses: &Arc<LossesOfFollow>,
    ) -> Vec<WaitingCommand> {
        let previous = mem::replace(&mut self.following.losses, Arc::clone(losses));
        let Some(mut follower) = self.following.follower.take() else {
            let (follower, taken) = self
                .with_machine(|machine, position| DeviceFollower::new(config, machine, position));
            self.following.follower = Some(follower);
            return taken;
        };
        // What it could not give back is forgotten by what takes its place.
        // With nothing heard, so that it takes no step.
        let now = self.following.clock.now();
        let polled = self.with_machine(|machine, position| {
            follower.poll(machine, &position.with_heard(None), now)
        });
        self.following.refused.extend(polled.refused);
        let taken =
            self.with_machine(|machine, position| follower.set_config(config, machine, position));
        let total = follower.losses();
        let _ = previous.last.set(previous.since_start(total));
        let _ = losses.before.set(total);
        self.following.follower = Some(follower);
        taken
    }

    /// Takes the changes that wait for `taken` out, to be ended as left to the device.
    fn leave(&mut self, taken: Vec<WaitingCommand>) -> Vec<PendingChange> {
        let waiting = &mut self.waiting_commands;
        taken
            .into_iter()
            .filter_map(|command| waiting.remove(&command.id))
            .collect()
    }

    fn step_follower(&mut self) {
        let now = self.following.clock.now();
        let polled =
            self.with_follower(|follower, machine, position| follower.poll(machine, position, now));
        self.following
            .refused
            .extend(polled.and_then(|polled| polled.refused));
    }

    fn next_outgoing(&self) -> Option<(Outgoing, Arc<OutputConnection>)> {
        let following = &self.following;
        let outgoing = following.follower.as_ref()?.outgoing()?;
        Some((outgoing, Arc::clone(following.control.as_ref()?)))
    }

    pub(super) fn has_outgoing(&self) -> bool {
        self.next_outgoing().is_some()
    }

    /// Queues a command of the app, or gives it to the follower, which says what of it is for the
    /// transport. Returns `None` if the device decides it.
    pub(super) fn queue(&mut self, command: Command) -> Result<Option<CommandId>, CommandError> {
        if self.following.follower.is_none() {
            let earliest_frame = self.earliest_frame;
            return self.transport.command(command, earliest_frame).map(Some);
        }
        let route = self.with_follower(|follower, machine, position| {
            follower.command(machine, position, command)
        });
        match route.transpose()? {
            Some(CommandRoute::Queued(id)) => Ok(Some(id)),
            _ => Ok(None),
        }
    }
}

/// Returns the status of a `follow` that follows nothing.
pub(crate) fn disarmed() -> Status {
    Status {
        following: Following::Disarmed,
        error: None,
        tempo: None,
        speed: None,
        slips: 0,
    }
}
