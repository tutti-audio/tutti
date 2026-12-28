//! The device that the transport follows. The rules of following are those of
//! [`DeviceFollower`]: what is here gives it the transport and the time, and sends what it asks of
//! the device.

use std::collections::VecDeque;
use std::mem;
use std::sync::Arc;

use tutti_audio_device::OutputClock;
use tutti_graph::RenderMode;
use tutti_midi_connection::tutti_midi_os::tutti_midi_time::Clock;
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{InputEvent, OutputConnection};
use tutti_sync_midi::tutti_sync::{AppTransport, Following, Heard, Status};
use tutti_sync_midi::{
    CommandRoute, DeviceFollower, FollowConfig, FollowerLosses, Outgoing, RenderPosition,
};
use tutti_timeline::tutti_units::Losses;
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
    /// Whether the newest `follow` has ended, so that nothing more becomes due.
    has_ended: bool,
    /// What was due to a device when its `follow` ended or another took over, each with the output
    /// that it was asked on. It goes first, and is tried once.
    handed_over: VecDeque<(Outgoing, Arc<OutputConnection>)>,
    /// The losses that `follower` does not count: those of followers that are gone, and the
    /// handed-over messages that a port refused.
    other_losses: FollowerLosses,
    /// What could not be given back to the app, until the driver tells it.
    refused: Vec<CommandError>,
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
            has_ended: false,
            handed_over: VecDeque::new(),
            other_losses: FollowerLosses::default(),
            refused: Vec::new(),
        }
    }

    /// Follows nothing any more, because nothing is rendered that could follow. Returns the
    /// outputs to devices, which are to be dropped without the transport's lock.
    #[must_use]
    pub(super) fn close(&mut self) -> impl Sized + use<> {
        (self.remove(), mem::take(&mut self.handed_over))
    }

    fn remove(&mut self) -> Option<Arc<OutputConnection>> {
        self.other_losses = self.total_losses();
        self.follower = None;
        self.control.take()
    }

    /// Returns what was lost by all `follow`s of the session.
    fn total_losses(&self) -> FollowerLosses {
        let mut total = self.other_losses;
        if let Some(follower) = &self.follower {
            let losses = follower.losses();
            total.commands += losses.commands;
            total.messages += losses.messages;
        }
        total
    }
}

/// What `start_following` returns of a `follow`.
pub(crate) struct Started {
    /// Its number.
    pub(crate) id: u64,
    /// What the session had lost by then.
    pub(crate) losses_before: FollowerLosses,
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

    /// Follows a device as `config` says in place of any earlier one, sending to it on `control`.
    /// Returns `None` if the session follows nothing.
    pub(crate) fn start_following(
        &self,
        config: FollowConfig,
        control: Option<Arc<OutputConnection>>,
    ) -> Option<Started> {
        let mut state = self.state.lock();
        if state.is_closed || state.following.is_offline {
            drop(state);
            drop(control);
            return None;
        }
        state.update_from_clock();
        let taken = state.take_over(config);
        let old_control = mem::replace(&mut state.following.control, control);
        state.following.has_ended = false;
        state.following.follow_count += 1;
        let started = Started {
            id: state.following.follow_count,
            losses_before: state.following.total_losses(),
        };
        let left = state.take_waiting_changes(taken);
        drop(state);
        drop(old_control);
        // A change that ends can run code of the app, which may call the session.
        for change in left {
            change.finish(Ok(ChangeResult::LeftToDevice));
        }
        self.wake_driver();
        Some(started)
    }

    /// Ends the following with the number `id`, unless a newer one has taken its place.
    pub(crate) fn stop_following(&self, id: u64) {
        let mut state = self.state.lock();
        if state.following.follow_count != id {
            return;
        }
        state.update_from_clock();
        state.with_follower(Instant::now(), |follower, machine, position| {
            follower.end(machine, position);
        });
        let following = &mut state.following;
        following.has_ended = true;
        // A device must not start long after the app has let it go.
        if let Some(mut follower) = following.follower.take() {
            following.hand_over(&mut follower);
            following.follower = Some(follower);
        }
        drop(state);
        self.wake_driver();
    }

    /// Takes what happened on the port of the following with the number `id`, and steps at once,
    /// so that a start is not late. What is then to be sent to the device, the driver sends.
    ///
    /// The port's function calls it, under the lock of the connections. So no connection may be
    /// made, asked or dropped under the lock of the transport.
    pub(crate) fn follow_input(&self, id: u64, event: InputEvent) {
        let app_event = clone_unless_data(&event);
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
            // A packet says when it came, and the follower steps at that time.
            let step_at = match event {
                InputEvent::Received { packet, at, .. } => {
                    follower.receive(packet, clock.to_instant(at)).then_some(at)
                }
                InputEvent::Closed { .. } => {
                    let now = Instant::now();
                    follower.port_closed(clock.to_instant(now)).then_some(now)
                }
                _ => None,
            };
            if let Some(at) = step_at {
                state.update_from_clock();
                state.step_follower(at);
            }
            state.has_outgoing()
        };
        if has_outgoing {
            self.wake_driver();
        }
        if let (Some(event), Some(notify)) = (app_event, self.midi.followed_notifier.get()) {
            notify(event);
        }
    }

    /// Brings the transport to the device that it follows, if any, and sends the device what the
    /// follower asks of it. Only the driver calls it, so there is one sender.
    pub(crate) fn poll_follower(&self, now: Instant) -> FollowerPoll {
        let mut state = self.state.lock();
        if state.following.follower.is_some() {
            state.update_from_clock();
            state.step_follower(now);
        }
        // No connection is used or dropped under the lock.
        let mut used_up = Vec::new();
        while let Some((outgoing, control)) = state.next_outgoing() {
            drop(state);
            let is_sent = control.send_at(Instant::now(), &outgoing.packets).is_ok();
            state = self.state.lock();
            let goes_on = state.following.tried(&outgoing, is_sent, &mut used_up);
            used_up.push(control);
            if !goes_on {
                break;
            }
        }
        let following = &mut state.following;
        let follower = following.follower.as_ref();
        if follower.is_some_and(DeviceFollower::is_finished) {
            used_up.extend(following.remove());
        } else if following.has_ended && follower.is_some_and(|f| f.outgoing().is_none()) {
            // What is left of the following waits for something to be rendered, and sends
            // nothing.
            used_up.extend(following.control.take());
        }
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
        drop(used_up);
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

    /// Returns what the session lost after it had lost `before`.
    pub(crate) fn follower_losses_since(&self, before: FollowerLosses) -> FollowerLosses {
        let mut losses = self.state.lock().following.total_losses();
        losses.commands = losses.commands.saturating_sub(before.commands);
        losses.messages = losses.messages.saturating_sub(before.messages);
        losses
    }
}

impl DeviceFollowing {
    /// Takes what is due out of `follower`, to be tried once on the output that it was asked on.
    fn hand_over(&mut self, follower: &mut DeviceFollower) {
        let Some(control) = &self.control else {
            return;
        };
        while let Some(outgoing) = follower.outgoing() {
            follower.mark_sent(&outgoing);
            self.handed_over.push_back((outgoing, Arc::clone(control)));
        }
    }

    /// Takes note that `outgoing` was given to its port, which took it if `is_sent`. Returns
    /// whether to go on with what comes next.
    fn tried(
        &mut self,
        outgoing: &Outgoing,
        is_sent: bool,
        used_up: &mut Vec<Arc<OutputConnection>>,
    ) -> bool {
        // Also one that another `follow` handed over while it was being sent.
        let is_handed_over = self
            .handed_over
            .front()
            .is_some_and(|(first, _)| first == outgoing);
        if is_handed_over {
            used_up.extend(self.handed_over.pop_front().map(|(_, control)| control));
            if !is_sent {
                self.other_losses.messages += Losses::refused(1);
            }
            return true;
        }
        // A port that refuses it is tried again at the next look.
        match &mut self.follower {
            Some(follower) if is_sent => follower.mark_sent(outgoing),
            _ => return false,
        }
        true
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
    fn heard(&self, at: Instant) -> Option<Heard> {
        let status = self.output_clock.as_ref().and_then(OutputClock::status);
        let frame = status.and_then(|status| status.frame_at(at))?;
        let at = self.following.clock.to_instant(at);
        Some(Heard { frame, at })
    }

    /// Gives `change` the machine that the follower works on, and publishes what it changed.
    /// `at` is the time at which to say what is heard: the present, or when a packet came.
    fn with_machine<R>(
        &mut self,
        at: Instant,
        change: impl FnOnce(&mut Machine, &RenderPosition) -> R,
    ) -> R {
        let heard = self.heard(at);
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
        at: Instant,
        change: impl FnOnce(&mut DeviceFollower, &mut Machine, &RenderPosition) -> R,
    ) -> Option<R> {
        let mut follower = self.following.follower.take()?;
        let result = self.with_machine(at, |machine, position| {
            change(&mut follower, machine, position)
        });
        self.following.follower = Some(follower);
        Some(result)
    }

    /// Makes the follower of the newest `follow`. Returns the changes of the app that the device
    /// decides from now on, which the follower has cancelled.
    fn take_over(&mut self, config: FollowConfig) -> Vec<WaitingCommand> {
        let Some(mut follower) = self.following.follower.take() else {
            let (follower, taken) = self.with_machine(Instant::now(), |machine, position| {
                DeviceFollower::new(config, machine, position)
            });
            self.following.follower = Some(follower);
            return taken;
        };
        // What it could not give back is forgotten by what takes its place.
        // With nothing heard, so that it takes no step.
        let now = Instant::now();
        let ump_now = self.following.clock.to_instant(now);
        let polled = self.with_machine(now, |machine, position| {
            follower.poll(machine, &position.with_heard(None), ump_now)
        });
        self.following.refused.extend(polled.refused);
        // `set_config` drops what is due, which the app may have asked for just now.
        self.following.hand_over(&mut follower);
        let taken = self.with_machine(now, |machine, position| {
            follower.set_config(config, machine, position)
        });
        self.following.follower = Some(follower);
        taken
    }

    /// Takes the app's changes that wait for the commands `taken` out, to be ended as left to the
    /// device.
    fn take_waiting_changes(&mut self, taken: Vec<WaitingCommand>) -> Vec<PendingChange> {
        let waiting = &mut self.waiting_commands;
        taken
            .into_iter()
            .filter_map(|command| waiting.remove(&command.id))
            .collect()
    }

    fn step_follower(&mut self, at: Instant) {
        let ump_at = self.following.clock.to_instant(at);
        let polled = self.with_follower(at, |follower, machine, position| {
            follower.poll(machine, position, ump_at)
        });
        self.following
            .refused
            .extend(polled.and_then(|polled| polled.refused));
    }

    fn next_outgoing(&self) -> Option<(Outgoing, Arc<OutputConnection>)> {
        let following = &self.following;
        if let Some((outgoing, control)) = following.handed_over.front() {
            return Some((outgoing.clone(), Arc::clone(control)));
        }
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
        let route = self.with_follower(Instant::now(), |follower, machine, position| {
            follower.command(machine, position, command)
        });
        match route.transpose()? {
            Some(CommandRoute::Queued(id)) => Ok(Some(id)),
            _ => Ok(None),
        }
    }
}

/// Returns the status of a `follow` that follows nothing: a newer one has its place, or the
/// session follows no device.
pub(crate) fn status_of_no_follow() -> Status {
    Status {
        following: Following::Disarmed,
        error: None,
        tempo: None,
        speed: None,
        slips: 0,
    }
}
