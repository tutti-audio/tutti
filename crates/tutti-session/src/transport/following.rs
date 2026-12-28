//! The device that the transport follows.

use std::collections::BTreeSet;
use std::mem;
use std::sync::Arc;

use tutti_audio_device::OutputClock;
use tutti_audio_device::web_time::Instant;
use tutti_graph::RenderMode;
use tutti_midi_connection::InputEvent;
use tutti_sync_midi::tutti_sync::{AppTransport, Intent, Status};
use tutti_timeline::tutti_tempo::TempoMap;
use tutti_timeline::tutti_units::Frame;
use tutti_timeline::{At, Command, CommandError, CommandId, LoopRegion, Machine};

use super::{SessionTransport, TransportControls, TransportState};
use crate::applied::{ChangeResult, PendingChange};
use crate::midi_follow::DeviceFollower;

/// What a follower is told of a command of the app.
pub(super) type FollowerIntent = Intent;

/// What the transport follows, if anything.
pub(super) struct DeviceFollowing {
    /// The device, with the number of its `follow`.
    follower: Option<(u64, DeviceFollower)>,
    /// How many times a device was followed.
    follow_count: u64,
    /// An offline session has no sound card, and follows no device.
    is_offline: bool,
    /// The commands that may still wait and that the session queued for a follower, or to give
    /// back what a follower took.
    follower_commands: BTreeSet<CommandId>,
    /// The newest tempo map and the newest loop of the app that were queued, whether it gave them
    /// or they were given back to it.
    app_tempo: Option<CommandId>,
    app_loop: Option<CommandId>,
    restore: Restore,
}

/// What a follower took from the app and has not been given back yet.
#[derive(Default)]
struct Restore {
    /// A tempo map that is not queued, as the queue had no room.
    tempo: Option<TempoMap>,
    /// A loop that is not queued, as the queue had no room for it, or the loop is too short at
    /// the tempo of the device.
    loop_region: Option<Option<LoopRegion>>,
    /// The queued tempo map that has not taken effect.
    waiting_tempo: Option<CommandId>,
}

impl DeviceFollowing {
    pub(super) fn new(mode: RenderMode) -> Self {
        Self {
            follower: None,
            follow_count: 0,
            is_offline: mode == RenderMode::Offline,
            follower_commands: BTreeSet::new(),
            app_tempo: None,
            app_loop: None,
            restore: Restore::default(),
        }
    }

    /// Follows nothing any more, because nothing is rendered that could follow.
    pub(super) fn close(&mut self) {
        self.follower = None;
        self.restore = Restore::default();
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
        let (app_transport, left) = state.take_app_transport();
        state.following.follow_count += 1;
        let id = state.following.follow_count;
        state.following.follower = Some((id, follower.with_app(app_transport)));
        drop(state);
        // A change that ends can run code of the app, which may call the session.
        for change in left {
            change.finish(Ok(ChangeResult::LeftToDevice));
        }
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
    }

    /// Sets what tells the app of what happens to the device that is followed.
    pub(crate) fn set_followed_notifier(
        &self,
        notify: impl Fn(InputEvent) + Send + Sync + 'static,
    ) {
        // It is set once, as the session is made.
        let _ = self.followed_notifier.set(Box::new(notify));
    }

    /// Takes what happened on the port of the following with the number `id`, and steps at once,
    /// so that a start is not late.
    ///
    /// The port's function calls it, under the lock of the connections. So no connection may be
    /// made, asked or dropped under the lock of the transport.
    pub(crate) fn follow_input(&self, id: u64, event: InputEvent) {
        // What the device sends is for the follower alone.
        let is_told = !matches!(
            event,
            InputEvent::Received { .. } | InputEvent::PacketsLost { .. }
        );
        let told = is_told.then(|| event.clone());
        if self.receive_followed(id, event)
            && let (Some(event), Some(notify)) = (told, self.followed_notifier.get())
        {
            notify(event);
        }
    }

    /// Returns whether that follower is still the one that follows.
    fn receive_followed(&self, id: u64, event: InputEvent) -> bool {
        let mut state = self.state.lock();
        let Some(follower) = state.follower_with(id) else {
            return false;
        };
        if follower.receive(event) {
            state.update_from_clock();
            state.step_follower();
        }
        true
    }

    /// Brings the transport to the device that it follows, if any. Returns whether it follows one.
    pub(crate) fn poll_follower(&self) -> bool {
        let mut state = self.state.lock();
        let Some((_, follower)) = &mut state.following.follower else {
            return false;
        };
        follower.check_silence(Instant::now());
        state.update_from_clock();
        state.step_follower();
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
    ///
    /// With a command comes what [`give_follower_intent`](Self::give_follower_intent) is to be
    /// given once it is queued: a command that the queue refuses changes nothing.
    pub(super) fn leave_to_device(
        &mut self,
        command: Command,
    ) -> Result<Option<(Command, Option<FollowerIntent>)>, CommandError> {
        let Some((_, follower)) = &self.following.follower else {
            return Ok(Some((command, None)));
        };
        if matches!(command, Command::Meter { .. }) {
            return Ok(Some((command, None)));
        }
        // A wrong command is refused all the same.
        self.transport.check(&command)?;
        let has_time_code = follower.has_time_code();
        let intent = match &command {
            Command::Play { .. } => Intent::Play,
            // A stop always works, and does not wait for a time that the device may never reach.
            &Command::Stop { mode, .. } => {
                let at = At::NextBlock;
                return Ok(Some((Command::Stop { at, mode }, Some(Intent::Stop))));
            }
            &Command::Seek { to, .. } => Intent::Seek(to),
            &Command::Loop { region, .. } => Intent::Loop(region),
            // With time code the map says which beat a time is, so the transport takes it now.
            // With a clock the device sets the tempo, and the map is only kept.
            Command::Tempo { map, .. } if has_time_code => {
                let at = At::NextBlock;
                let now = Command::Tempo {
                    map: map.clone(),
                    at,
                };
                return Ok(Some((now, Some(Intent::Tempo(map.clone())))));
            }
            Command::Tempo { map, .. } => Intent::Tempo(map.clone()),
            _ => return Ok(Some((command, None))),
        };
        self.give_follower_intent(Some(intent));
        Ok(None)
    }

    /// Gives the follower, if there is one, what the app wants.
    pub(super) fn give_follower_intent(&mut self, intent: Option<FollowerIntent>) {
        if let Some((_, follower)) = &mut self.following.follower
            && let Some(intent) = intent
        {
            follower.intent(intent, self.transport.transport(), self.earliest_frame);
        }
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

    /// Makes way for a new follower.
    ///
    /// Returns the app's tempo map and loop, for the follower, and the changes of the app that the
    /// device decides now, which were still waiting.
    fn take_app_transport(&mut self) -> (AppTransport, Vec<PendingChange>) {
        let reachable = self.earliest_frame;
        let following = &mut self.following;
        // What the app last had: a follower's record of it, or else the transport, with what is
        // queued for the next block, such as a tempo map and loop that are being given back.
        let app = following.follower.as_ref().and_then(|(_, f)| f.app());
        let mut app = app.cloned().unwrap_or_else(|| {
            let now = self
                .transport
                .transport()
                .at(reachable + self.transport.latency());
            AppTransport {
                tempo_map: now.tempo_map().clone(),
                loop_region: now.loop_region(),
            }
        });
        following.follower = None;
        let restore = mem::take(&mut following.restore);
        if let Some(map) = restore.tempo {
            app.tempo_map = map;
        }
        if let Some(region) = restore.loop_region {
            app.loop_region = region;
        }
        let follower_commands = &following.follower_commands;
        let waiting = &mut self.waiting_commands;
        let cancelled = self
            .transport
            .cancel_if(reachable, |id, command| match command {
                Command::Tempo { .. } | Command::Loop { .. } => {
                    follower_commands.contains(&id) || waiting.contains_key(&id)
                }
                Command::Play { .. } | Command::Seek { .. } => waiting.contains_key(&id),
                _ => false,
            });
        let mut left = Vec::new();
        for cancelled in cancelled {
            let id = cancelled.id;
            following.follower_commands.remove(&id);
            let change = waiting.remove(&id);
            // Only the newest of its kind counts: an older one that waited for a later beat does
            // not undo what the app gave since.
            let is_newest = |newest| newest == Some(id);
            match cancelled.command {
                Command::Tempo { map, .. } if is_newest(following.app_tempo) => app.tempo_map = map,
                Command::Loop { region, .. } if is_newest(following.app_loop) => {
                    app.loop_region = region;
                }
                _ => {}
            }
            left.extend(change);
        }
        // The follower has them now, with what the app gives from here on. A restore that is too
        // near to be cancelled is not the newest any more.
        following.app_tempo = None;
        following.app_loop = None;
        (app, left)
    }

    /// Follows nothing any more, and gives the app its tempo map and loop back.
    ///
    /// What the follower has waiting to move the song stays: the app may drop the handle as soon
    /// as it sees the device stop, and must get the stop.
    fn unfollow(&mut self) {
        let Some((_, follower)) = self.following.follower.take() else {
            return;
        };
        // Its tempo and loop would come after what is given back.
        self.cancel_follower_commands(|command| {
            matches!(command, Command::Tempo { .. } | Command::Loop { .. })
        });
        if let Some(app) = follower.app() {
            self.following.restore = Restore {
                tempo: Some(app.tempo_map.clone()),
                loop_region: Some(app.loop_region),
                ..Restore::default()
            };
        }
        self.retry_restore();
    }

    /// Takes back what the follower has waiting that would undo `command` of the app, which is
    /// about to be queued.
    ///
    /// Only a command for the next block does so, or for a frame that is no later. The app chose
    /// the moment of any other.
    pub(super) fn take_back_moves(&mut self, command: &Command) {
        // The app chose the moment of a tempo map, a loop or a meter.
        if !matches!(
            command,
            Command::Play { .. } | Command::Stop { .. } | Command::Seek { .. }
        ) {
            return;
        }
        let follower_commands = &mut self.following.follower_commands;
        self.transport.update(self.earliest_frame, |machine, from| {
            let cancelled =
                machine.cancel_undoing_if(command, from, |id, _| follower_commands.contains(&id));
            for cancelled in cancelled.commands {
                follower_commands.remove(&cancelled.id);
            }
        });
    }

    fn cancel_follower_commands(&mut self, is_cancelled: impl FnMut(&Command) -> bool) {
        let follower_commands = &mut self.following.follower_commands;
        self.transport.update(self.earliest_frame, |machine, from| {
            cancel_follower_commands(machine, follower_commands, from, is_cancelled);
        });
    }

    /// Queues what is still to be given back to the app, as far as that can be done. Returns
    /// whether anything was queued.
    ///
    /// It is tried again whenever a command has ended, which is when room appears.
    pub(super) fn retry_restore(&mut self) -> bool {
        let following = &mut self.following;
        self.transport.update(self.earliest_frame, |machine, from| {
            retry_restore(following, machine, from)
        })
    }

    /// Records a tempo map or a loop of the app that was queued.
    pub(super) fn app_queued(&mut self, id: CommandId, command: &Command) {
        let following = &mut self.following;
        match command {
            Command::Tempo { .. } => {
                following.app_tempo = Some(id);
                // What the app gives now is not to be undone by what it had before.
                following.restore.tempo = None;
            }
            Command::Loop { .. } => {
                following.app_loop = Some(id);
                following.restore.loop_region = None;
            }
            _ => {}
        }
    }

    /// Forgets a command that does not wait any more.
    pub(super) fn forget_command(&mut self, id: CommandId) {
        self.following.follower_commands.remove(&id);
        let restore = &mut self.following.restore;
        if restore.waiting_tempo == Some(id) {
            restore.waiting_tempo = None;
        }
    }

    /// Queues the commands of the follower, which nothing waits for.
    fn give_commands(&mut self, commands: impl IntoIterator<Item = Command>) -> bool {
        let mut has_commands = false;
        for command in commands {
            has_commands = true;
            // The follower looks at the transport again at the next step, and corrects what a
            // full queue left out.
            if let Ok(id) = self.transport.command(command, self.earliest_frame) {
                self.following.follower_commands.insert(id);
            }
        }
        has_commands
    }
}

fn cancel_follower_commands(
    machine: &mut Machine,
    follower_commands: &mut BTreeSet<CommandId>,
    from: Frame,
    mut is_cancelled: impl FnMut(&Command) -> bool,
) {
    let cancelled = machine.cancel_if(from, |id, command| {
        follower_commands.contains(&id) && is_cancelled(command)
    });
    for cancelled in cancelled.commands {
        follower_commands.remove(&cancelled.id);
    }
}

fn retry_restore(following: &mut DeviceFollowing, machine: &mut Machine, from: Frame) -> bool {
    let restore = &mut following.restore;
    let at = At::NextBlock;
    let mut has_queued = false;
    if let Some(map) = restore.tempo.take() {
        let command = Command::Tempo {
            map: map.clone(),
            at,
        };
        match machine.command(command, from).map(|queued| queued.id) {
            Ok(id) => {
                following.follower_commands.insert(id);
                following.app_tempo = Some(id);
                restore.waiting_tempo = Some(id);
                has_queued = true;
            }
            // The loop waits too.
            Err(CommandError::Full(_)) => {
                restore.tempo = Some(map);
                return false;
            }
            Err(_) => {}
        }
    }
    if let Some(region) = restore.loop_region.take() {
        let command = Command::Loop { region, at };
        match machine.command(command, from).map(|queued| queued.id) {
            Ok(id) => {
                following.follower_commands.insert(id);
                following.app_loop = Some(id);
                has_queued = true;
            }
            // It can be too short at the tempo of the device, which is in force until the
            // restored one is. After that a refusal is final.
            Err(CommandError::Full(_)) => restore.loop_region = Some(region),
            Err(_) if restore.waiting_tempo.is_some() => restore.loop_region = Some(region),
            Err(_) => {}
        }
    }
    has_queued
}
