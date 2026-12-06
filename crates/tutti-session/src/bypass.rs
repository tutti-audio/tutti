//! A hosted plugin's own bypass is the node's mode: what the session writes, how
//! it finds the plugin in the other state, and how often it writes again.

use tutti_graph::NodeMode;
use tutti_plugin_host::{PluginHandle, PluginParamValues};
use tutti_plugin_types::{BypassWrite, OwnBypass, bypass_value, is_bypassed};

/// What the node's mode asks of the plugin's own bypass: a bypassed node
/// bypasses the plugin, any other mode lets it process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Processing,
    Bypassed,
}

impl Setting {
    fn of(mode: NodeMode) -> Self {
        if mode == NodeMode::Bypassed {
            Self::Bypassed
        } else {
            Self::Processing
        }
    }

    fn is_bypassed(self) -> bool {
        self == Self::Bypassed
    }
}

/// How the last write went, which decides whether the next tick writes again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// The last write reached the plugin, or none was made.
    Open,
    /// The last write did not reach the plugin: it is written again, backing off.
    Lost,
    /// The plugin refused to be written to `setting`: nothing is written until
    /// the node asks for another.
    Refused { setting: Setting },
}

/// One hosted plugin's reconciliation of its own bypass, on the control thread.
///
/// A write is [`Sent`](BypassWrite::Sent), [`Lost`](BypassWrite::Lost) or
/// [`Refused`](BypassWrite::Refused).
/// A `Sent` write is not applied until the plugin is read in the node's mode.
/// Each [`reconcile`](Self::reconcile) compares the plugin with the mode, with
/// no round trip. It writes the mode again where they differ, or where the last
/// write never reached the plugin. Retries wait 1, 2, 4 ... 32 ticks.
///
/// A difference is one episode, counted once until the plugin is back in the
/// mode.
///
/// A refused write is not retried: the refusal holds for the mode it was made
/// for. A refusal counts an episode only when the plugin's bypass, read back,
/// differs from the mode or cannot be read. Lifting the refusal closes the
/// episode: a new mode, [`assert_mode`](Self::assert_mode), or a reload (which
/// makes a new `BypassSync`). A later refusal then counts again, one episode per
/// refused mode. A plugin still in another mode than the node's reopens an
/// episode at the next comparison: the same tick when `reconcile` lifts the
/// refusal, the next tick when `assert_mode` does.
#[derive(Debug)]
pub(crate) struct BypassSync {
    /// Episodes: a bypass found other than the mode after a write.
    unapplied: u64,
    /// Whether an episode is open.
    episode: bool,
    /// How the last write went.
    standing: Standing,
    /// Ticks to skip before the next comparison or retry.
    wait: u32,
    /// The wait after the next retry.
    backoff: u32,
}

impl Default for BypassSync {
    fn default() -> Self {
        Self {
            unapplied: 0,
            episode: false,
            standing: Standing::Open,
            wait: 0,
            backoff: 1,
        }
    }
}

impl BypassSync {
    /// The episodes counted over the plugin's life: a write that was lost, or
    /// refused while the plugin held another mode, or a bypass the plugin's
    /// editor, a restored state or its automation moved since. A refusal counts
    /// once per refused mode, however many ticks follow it. A report that
    /// arrives late can open an episode that the next tick closes.
    pub(crate) fn unapplied(&self) -> u64 {
        self.unapplied
    }

    /// Writes the mode now: it changed or a plugin entered the node. The wait
    /// and the backoff start over, so a change of mode is never held back, and a
    /// write that is lost is tried again on the next tick. A refusal is lifted.
    pub(crate) fn assert_mode(
        &mut self,
        handle: &PluginHandle,
        mirror: &PluginParamValues,
        mode: NodeMode,
    ) {
        self.backoff = 1;
        self.wait = 0;
        self.lift_refusal();
        self.send(handle, mirror, Setting::of(mode));
    }

    /// Compares the plugin's bypass with the mode and writes it again where they
    /// differ. An in-process plugin is read (without waiting for its instance);
    /// an out-of-process one's value is its mirrored parameter, where the session records
    /// what it wrote only once the write was delivered, so a plugin's own refusal
    /// is not seen there and a change it reports (its editor, its automation) is.
    /// A plugin that refused the mode is left alone.
    pub(crate) fn reconcile(
        &mut self,
        handle: &PluginHandle,
        mirror: &PluginParamValues,
        mode: NodeMode,
    ) {
        let Some(_) = handle.loaded().own_bypass else {
            return;
        };
        let want = Setting::of(mode);
        if self.standing == (Standing::Refused { setting: want }) {
            return;
        }
        self.lift_refusal();
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        if self.standing != Standing::Lost {
            match held(handle, mirror) {
                None => return,
                Some(held) if held == want.is_bypassed() => {
                    self.episode = false;
                    self.backoff = 1;
                    return;
                }
                Some(_) => {}
            }
        }
        if !self.episode {
            self.episode = true;
            self.unapplied += 1;
            self.backoff = 1;
        }
        self.send(handle, mirror, want);
        self.wait = self.backoff;
        self.backoff = (self.backoff * 2).min(32);
    }

    fn lift_refusal(&mut self) {
        if matches!(self.standing, Standing::Refused { .. }) {
            self.standing = Standing::Open;
            self.episode = false;
            self.wait = 0;
            self.backoff = 1;
        }
    }

    fn send(&mut self, handle: &PluginHandle, mirror: &PluginParamValues, want: Setting) {
        match handle.set_bypassed(want.is_bypassed()) {
            BypassWrite::Sent => {
                self.standing = Standing::Open;
                // An active plugin applies a write at its next block, so the
                // comparison one tick on is not yet an answer.
                self.wait = 1;
                // A served plugin is compared with its mirror, which learns what
                // was delivered as it learns what the plugin reports.
                if let (Some(OwnBypass::Parameter(id)), Some(_)) =
                    (handle.loaded().own_bypass, handle.server_pid())
                {
                    mirror.report(id, bypass_value(want.is_bypassed()));
                }
            }
            BypassWrite::Lost => self.standing = Standing::Lost,
            // Writing again changes nothing, so no write follows until the node
            // asks for another mode. The plugin refusing the mode it already
            // holds is no divergence.
            BypassWrite::Refused => {
                self.standing = Standing::Refused { setting: want };
                if !self.episode && held(handle, mirror) != Some(want.is_bypassed()) {
                    self.episode = true;
                    self.unapplied += 1;
                }
            }
            BypassWrite::NoOwnBypass => {}
        }
    }
}

/// Whether the plugin's own bypass is on now: an in-process plugin is read, a
/// out-of-process one's value is its mirrored parameter. `None` while it cannot be read.
fn held(handle: &PluginHandle, mirror: &PluginParamValues) -> Option<bool> {
    let site = handle.loaded().own_bypass?;
    if handle.server_pid().is_some() {
        mirrored(site, mirror)
    } else {
        handle.bypassed()
    }
}

/// The bypass parameter's value in the mirror, `None` while it is not read yet
/// or the bypass is not a parameter.
fn mirrored(site: OwnBypass, mirror: &PluginParamValues) -> Option<bool> {
    let OwnBypass::Parameter(id) = site else {
        return None;
    };
    if !mirror.is_ready() {
        return None;
    }
    let at = mirror.position(id)?;
    Some(is_bypassed(mirror.value_at(at)))
}

#[cfg(test)]
pub(crate) mod tests {
    use tutti_graph::NodeMode;
    use tutti_node_contract::Direct;
    use tutti_plugin::testing::{Knobs, Rig, Threads, fork_node, rig as mock_rig, writes_received};
    use tutti_plugin_host::{PluginHandle, PluginNode, PluginParamValues};
    use tutti_plugin_ipc::Ipc;
    use tutti_plugin_types::{OwnBypass, ParamFlags, ParamWriteError, ParameterInfo, bypass_value};
    use tutti_units::{Normalized, ParamId};

    use super::{BypassSync, Setting, Standing};

    pub(crate) const ID: ParamId = ParamId::new(5);
    /// A parameter of the plugin that is not its bypass: what a test writes to
    /// find out whether the host's table of the plugin's parameters is there.
    const PROBE: ParamId = ParamId::new(9);

    /// A plugin served by the mock `plugin-server` that lists a bypass
    /// parameter, with the knobs of its server and the node that renders the
    /// blocks which carry the host's writes to it. The server's threads live as
    /// long as this does.
    pub(crate) struct Plug {
        pub(crate) knobs: Knobs,
        seen: tutti_plugin::testing::Record,
        unit: tutti_rt::Mutex<Direct<PluginNode<Ipc>>>,
        record: tutti_plugin::testing::Record,
        _threads: Threads,
    }

    fn bypass_info() -> ParameterInfo {
        ParameterInfo::new(ID, "bypass").with_flags(ParamFlags::BYPASS, ParamFlags::BYPASS)
    }

    fn probe_info() -> ParameterInfo {
        ParameterInfo::new(PROBE, "probe")
    }

    impl Plug {
        /// The plugin's own bypass moved behind the host's back: what a read of
        /// it answers from now on.
        pub(crate) fn hold(&self, bypassed: bool) {
            let mut held = self.knobs.held.lock();
            held.retain(|(id, _)| *id != ID);
            held.push((ID, bypass_value(bypassed).get()));
        }

        /// The link stops delivering: the server says its parameters changed and
        /// does not answer for the list, so a write is unanswered until it does.
        pub(crate) fn drop_link(&self, handle: &PluginHandle) {
            self.knobs
                .answering_list
                .store(false, std::sync::atomic::Ordering::SeqCst);
            self.knobs.announce_titles();
            tutti_fixtures::wait_until(
                "the host's table of the parameters is read again",
                tutti_fixtures::HANG_GUARD,
                || {
                    matches!(
                        handle.send_parameter(PROBE, Normalized::of(0.5)),
                        Err(ParamWriteError::Unanswered(_))
                    )
                },
            );
        }

        /// The link delivers again: the server answers for the list.
        pub(crate) fn restore_link(&self, handle: &PluginHandle) {
            self.knobs
                .answering_list
                .store(true, std::sync::atomic::Ordering::SeqCst);
            tutti_fixtures::wait_until(
                "the host has its table of the parameters again",
                tutti_fixtures::HANG_GUARD,
                || handle.send_parameter(PROBE, Normalized::of(0.5)).is_ok(),
            );
        }

        /// The writes of the bypass the plugin was sent, once a block has carried
        /// the host's writes to it: a write the host refused by name at the call
        /// never reaches it.
        pub(crate) fn received(&self) -> usize {
            self.unit.lock().block();
            writes_received(&[&self.record, &self.seen], ID)
        }

        /// The plugin stops listing its bypass: the write of it is refused by
        /// name from now on.
        pub(crate) fn refuse(&self, handle: &PluginHandle) {
            *self.knobs.listed.lock() = vec![probe_info()];
            self.knobs.announce_titles();
            tutti_fixtures::wait_until(
                "the host's table no longer holds the bypass",
                tutti_fixtures::HANG_GUARD,
                || {
                    matches!(
                        handle.send_parameter(ID, Normalized::of(0.5)),
                        Err(ParamWriteError::Undeclared(_))
                    )
                },
            );
        }

        /// The plugin lists its bypass again: a write of it is taken.
        pub(crate) fn accept(&self, handle: &PluginHandle) {
            *self.knobs.listed.lock() = vec![bypass_info(), probe_info()];
            self.knobs.announce_titles();
            tutti_fixtures::wait_until(
                "the host's table holds the bypass again",
                tutti_fixtures::HANG_GUARD,
                || handle.send_parameter(ID, Normalized::of(0.5)).is_ok(),
            );
        }
    }

    /// A handle over a served plugin that holds a bypass parameter and takes a
    /// write of it, with the mirror of its parameters read.
    pub(crate) fn rig() -> (PluginHandle, Plug, PluginParamValues) {
        build(false)
    }

    /// [`rig`] whose plugin then stops listing its bypass, so the write of it is
    /// refused by name, with the mirror read before it did.
    pub(crate) fn refusing_rig() -> (PluginHandle, Plug, PluginParamValues) {
        build(true)
    }

    fn build(refusing: bool) -> (PluginHandle, Plug, PluginParamValues) {
        let mut mock = mock_rig();
        mock.loaded.own_bypass = Some(OwnBypass::Parameter(ID));
        *mock.knobs.listed.lock() = vec![bypass_info(), probe_info()];
        let (handle, plug, mirror) = serve(mock);
        plug.hold(false);
        if refusing {
            plug.refuse(&handle);
        }
        (handle, plug, mirror)
    }

    /// `mock` served, its node ready to render, and the mirror of its
    /// parameters read.
    fn serve(mock: Rig) -> (PluginHandle, Plug, PluginParamValues) {
        let knobs = mock.knobs.clone();
        let seen = mock.seen.clone();
        let fork = fork_node(
            mock,
            tutti_fixtures::tempo(),
            tutti_graph_node::RenderMode::Offline,
        );
        let handle = fork.handle.clone();
        let (mut mirror, read) = PluginParamValues::start(&handle);
        mirror.land(
            futures_lite::future::block_on(std::future::IntoFuture::into_future(read))
                .expect("the mock answers"),
        );
        let plug = Plug {
            knobs,
            seen,
            unit: tutti_rt::Mutex::new(Direct::with_prepare(fork.node, &fork.prepare)),
            record: fork.record,
            _threads: fork.threads,
        };
        (handle, plug, mirror)
    }

    /// **A served plugin's bypass is read from its mirrored parameter**: a plugin
    /// holding bypass reads `Some(true)`, one processing `Some(false)`, with no
    /// read of the plugin.
    #[test]
    fn a_served_plugins_bypass_is_read_from_its_mirror() {
        let (handle, plug, _) = rig();
        for bypassed in [true, false] {
            plug.hold(bypassed);
            // A mirror started after the plugin changed reads its value.
            let (mut mirror, read) = PluginParamValues::start(&handle);
            mirror.land(
                futures_lite::future::block_on(std::future::IntoFuture::into_future(read))
                    .expect("the mock answers"),
            );
            assert_eq!(super::held(&handle, &mirror), Some(bypassed));
        }
    }

    /// **A write the link drops is written again, backing off, and counted
    /// once; the count stays one after the write gets through.** The link
    /// delivers nothing: the retries back off and one episode counts for all
    /// of them. Once it delivers, the write goes through and the mirror holds the
    /// node's mode.
    #[test]
    fn a_dropped_served_write_is_retried_and_counted_once() {
        let (handle, plug, mirror) = rig();
        plug.drop_link(&handle);
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        assert_eq!(sync.standing, Standing::Lost, "the write was dropped");
        assert_eq!(sync.unapplied(), 0, "nothing is counted before a tick");
        for _ in 0..12 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(sync.unapplied(), 1, "one episode for all the retries");
        assert_eq!(sync.standing, Standing::Lost, "still nothing arrived");

        plug.restore_link(&handle);
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(sync.standing, Standing::Open, "the retry arrived");
        assert_eq!(super::held(&handle, &mirror), Some(true));
        assert_eq!(sync.unapplied(), 1);
    }

    /// **A write the plugin ignores is retried with a growing wait and counted
    /// once; the count starts again after it takes.** The served plugin takes
    /// no write and reports its bypass unchanged after each tick: ticks 0, 2 and
    /// 5 write (1, 2, then 4 ticks of wait), the count stays 1; then the plugin
    /// takes the write, which confirms, and a bypass it reports moved off
    /// afterwards is a second episode.
    ///
    /// An in-process plugin cannot show the schedule from a unit test: its
    /// bypass is read only on the process's main thread, which a test thread is
    /// not, so the read answers nothing and `reconcile` returns before it
    /// writes.
    #[test]
    fn an_ignored_write_is_retried_with_backoff_and_counted_once() {
        let (handle, plug, mirror) = rig();
        let mut sync = BypassSync::default();
        let mut written_at = Vec::new();
        for tick in 0..8 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
            // A write that was sent leaves the node's mode in the mirror.
            if super::held(&handle, &mirror) == Some(true) {
                written_at.push(tick);
            }
            // A block carries the write to the plugin, which takes none and
            // reports its bypass off.
            plug.received();
            mirror.report(ID, bypass_value(false));
        }
        assert_eq!(written_at, [0, 2, 5]);
        tutti_fixtures::wait_until(
            "the plugin is sent each of the three writes",
            tutti_fixtures::HANG_GUARD,
            || plug.received() == 3,
        );
        assert_eq!(sync.unapplied(), 1, "one episode");

        plug.hold(true);
        mirror.report(ID, bypass_value(true));
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(
            super::held(&handle, &mirror),
            Some(true),
            "the plugin took the write"
        );
        assert_eq!(sync.unapplied(), 1, "still the one episode");

        plug.hold(false);
        mirror.report(ID, bypass_value(false));
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(
            super::held(&handle, &mirror),
            Some(true),
            "moved off, written again"
        );
        assert_eq!(sync.unapplied(), 2, "a second episode");
    }

    /// **A write the plugin refuses by name is not retried, however many ticks
    /// follow, and is attempted again only when the mode changes.** The plugin
    /// holds processing and lists no bypass: after 80 ticks the refusal still
    /// stands for the mode it was made for, with one episode; the mode it already
    /// holds needs no write; and once the plugin takes the write, the next mode
    /// is attempted at once.
    #[test]
    fn a_refused_write_is_not_retried_until_the_mode_changes() {
        let (handle, plug, mirror) = refusing_rig();
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        let refused = Standing::Refused {
            setting: Setting::Bypassed,
        };
        assert_eq!(sync.standing, refused);
        for _ in 0..80 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(sync.standing, refused, "no retry");
        assert_eq!(sync.unapplied(), 1, "one episode");
        assert_eq!(plug.received(), 0, "the plugin was sent nothing");

        sync.reconcile(&handle, &mirror, NodeMode::Active);
        assert_eq!(
            sync.standing,
            Standing::Open,
            "the plugin holds processing: the new mode needs no write"
        );
        plug.accept(&handle);
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        assert_eq!(
            sync.standing,
            Standing::Open,
            "a mode asked for again, and taken"
        );
        tutti_fixtures::wait_until(
            "the plugin is sent the write it takes",
            tutti_fixtures::HANG_GUARD,
            || plug.received() == 1,
        );
        assert_eq!(super::held(&handle, &mirror), Some(true));
    }

    /// **A refusal counts when the plugin's bypass cannot be read.** The
    /// plugin lists no bypass parameter, so its bypass reads nothing and the
    /// refusal is not known to be harmless.
    #[test]
    fn a_refusal_of_an_unreadable_bypass_counts_one_episode() {
        let mut mock = mock_rig();
        mock.loaded.own_bypass = Some(OwnBypass::Parameter(ID));
        *mock.knobs.listed.lock() = vec![probe_info()];
        let (handle, plug, mirror) = serve(mock);
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Active);
        for _ in 0..10 {
            sync.reconcile(&handle, &mirror, NodeMode::Active);
        }
        assert_eq!(sync.unapplied(), 1, "it cannot be read, so it is counted");
        assert_eq!(plug.received(), 0, "the plugin was sent nothing");
    }

    /// **Lifting a refusal that `reconcile` itself met compares on that tick.**
    /// The link's drops back the retries off; the refusal then arrives from
    /// `reconcile`'s own send and leaves a long wait, and the node's next mode
    /// is attempted on the same tick instead of after it.
    #[test]
    fn a_lifted_refusal_from_reconcile_is_compared_on_the_same_tick() {
        let (handle, plug, mirror) = rig();
        plug.drop_link(&handle);
        let mut sync = BypassSync::default();
        for _ in 0..12 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(sync.standing, Standing::Lost);
        let sent = plug.received();
        // The plugin stops listing its bypass while the link is down, and the
        // link returns: the next send is refused by name.
        *plug.knobs.listed.lock() = vec![probe_info()];
        plug.restore_link(&handle);
        let refused = Standing::Refused {
            setting: Setting::Bypassed,
        };
        for _ in 0..40 {
            if sync.standing == refused {
                break;
            }
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(
            sync.standing, refused,
            "the refusal came from reconcile's send"
        );
        // The plugin's bypass is moved on behind the host's back: processing
        // now differs from what it holds.
        mirror.report(ID, bypass_value(true));
        sync.reconcile(&handle, &mirror, NodeMode::Active);
        assert_eq!(
            sync.standing,
            Standing::Refused {
                setting: Setting::Processing
            },
            "attempted on the tick that lifted the refusal"
        );
        assert_eq!(plug.received(), sent, "no refused write reached the plugin");
    }

    /// **Muted lets the plugin process: after Bypassed, it writes processing.**
    #[test]
    fn muted_writes_the_plugin_processing() {
        let (handle, _plug, mirror) = rig();
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        assert_eq!(super::held(&handle, &mirror), Some(true));
        sync.assert_mode(&handle, &mirror, NodeMode::Muted);
        assert_eq!(
            super::held(&handle, &mirror),
            Some(false),
            "a muted node's plugin runs"
        );
    }

    /// **Only a bypassed node bypasses its plugin.**
    #[test]
    fn only_bypassed_maps_to_the_bypassed_setting() {
        assert_eq!(Setting::of(NodeMode::Active), Setting::Processing);
        assert_eq!(Setting::of(NodeMode::Muted), Setting::Processing);
        assert_eq!(Setting::of(NodeMode::Bypassed), Setting::Bypassed);
    }

    /// **A plugin that refuses the mode it already holds is not counted.** It
    /// enters holding processing and refuses to be written processing.
    #[test]
    fn a_refusal_at_the_held_value_counts_no_episode() {
        let (handle, plug, mirror) = refusing_rig();
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Active);
        for _ in 0..10 {
            sync.reconcile(&handle, &mirror, NodeMode::Active);
        }
        assert_eq!(sync.unapplied(), 0, "it holds what the node wants");
        assert_eq!(plug.received(), 0, "the plugin was sent nothing");
    }

    /// **A refusal counts once per refused mode.** Bypassed is refused; the
    /// plugin's bypass is then reported moved to on, so Active is refused while
    /// it holds the other value and counts again; reported off again, Bypassed is
    /// refused and counts a third time.
    #[test]
    fn a_refusal_of_a_later_mode_counts_again() {
        let (handle, plug, mirror) = refusing_rig();
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        assert_eq!(sync.unapplied(), 1);
        // The plugin reports its bypass on; Active is now refused while it
        // holds the other value.
        mirror.report(ID, bypass_value(true));
        sync.assert_mode(&handle, &mirror, NodeMode::Active);
        assert_eq!(sync.unapplied(), 2, "the second refused mode");
        mirror.report(ID, bypass_value(false));
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        assert_eq!(sync.unapplied(), 3, "and the third");
        assert_eq!(plug.received(), 0, "each was refused before the plugin");
    }

    /// **A bypass the plugin reports moved is written back, from the mirror.** A
    /// out-of-process plugin is never read: the mirror holds the plugin's own report, and
    /// differs from the node's mode.
    #[test]
    fn a_served_plugins_own_report_that_differs_is_written_back() {
        let (handle, plug, mirror) = rig();
        plug.hold(true);
        let mut sync = BypassSync::default();
        sync.reconcile(&handle, &mirror, NodeMode::Active);
        assert_eq!(
            super::held(&handle, &mirror),
            Some(false),
            "the mirror holds the mode and a read would have said otherwise"
        );
        assert_eq!(sync.unapplied(), 0);
        mirror.report(ID, bypass_value(true));
        sync.reconcile(&handle, &mirror, NodeMode::Active);
        assert_eq!(
            super::held(&handle, &mirror),
            Some(false),
            "the report differs: written"
        );
        assert_eq!(sync.unapplied(), 1);
    }

    /// **A change of mode is written at once, whatever the wait, and again on
    /// the next tick when that write is lost too.** The first half shows the
    /// write goes out at once after the retries backed off; the second, which
    /// fails without the wait being cleared, shows a lost one is tried again on
    /// the next tick.
    #[test]
    fn a_change_of_mode_is_never_held_back() {
        let (handle, plug, mirror) = rig();
        plug.drop_link(&handle);
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        // The backoff is at its longest now. The mode changes, and the link is
        // back: the write goes at once.
        plug.restore_link(&handle);
        sync.assert_mode(&handle, &mirror, NodeMode::Active);
        assert_eq!(sync.standing, Standing::Open, "written at once");

        // The same change lost: the retry is on the next tick, not 32 ticks on.
        let (handle, plug, mirror) = rig();
        plug.drop_link(&handle);
        let mut sync = BypassSync::default();
        sync.assert_mode(&handle, &mirror, NodeMode::Bypassed);
        for _ in 0..40 {
            sync.reconcile(&handle, &mirror, NodeMode::Bypassed);
        }
        sync.assert_mode(&handle, &mirror, NodeMode::Active);
        assert_eq!(sync.standing, Standing::Lost);
        plug.restore_link(&handle);
        sync.reconcile(&handle, &mirror, NodeMode::Active);
        assert_eq!(sync.standing, Standing::Open, "retried on the next tick");
    }

    /// A plugin that holds the mode is left alone.
    #[test]
    fn a_plugin_in_the_nodes_mode_is_not_written() {
        let (handle, _plug, mirror) = rig();
        let mut sync = BypassSync::default();
        for _ in 0..4 {
            sync.reconcile(&handle, &mirror, NodeMode::Active);
        }
        assert_eq!(sync.standing, Standing::Open);
        assert_eq!(sync.unapplied(), 0);
    }
}
