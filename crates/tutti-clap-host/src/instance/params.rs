//! Parameter-query and parameter-update methods for [`ClapLoaded`].
//!
//! Values here are **plain**, in each parameter's own declared range — CLAP has
//! no normalized parameter interface. Denormalization against the range table
//! happens on the `process` path, not here.

use super::ClapLoaded;
use super::table::ParamTable;
use crate::events::ParamBounds;
use crate::events::{ClapEvent, FlushEvents, OutputEventList, OutputRooms};
use crate::types::ParameterChanges;
use tutti_plugin_types::{Drained, EditDrain, EditSink, ParamEdit, ParamIds, edit_lane};
use tutti_units::{Losses, ParamId};

/// The events other than parameter values one `params.flush` may output.
const FLUSH_EVENT_CAPACITY: usize = 256;

/// How many of the plugin's own parameter changes (its output events) the lane
/// to the Controller holds between two drains: a preset that touches every
/// parameter in one burst. A gesture's ends have a reserve beside it.
const REPORT_CAPACITY: usize = 2048;

/// The parameter ids `params` declares: what the report lane and an
/// activation's slots are both built over.
pub(super) fn declared_ids(params: &ParamTable) -> ParamIds {
    ParamIds::new(params.ranges().ranges.iter().map(|b| b.id))
}

/// The instance's one lane of the plugin's own parameter edits, from load to
/// drop: what the plugin's output events (a block's, or a `params.flush`'s)
/// become on their way to
/// [`take_reported_edits`](tutti_plugin_types::EditPasses::take_reported_edits).
///
/// The drain is always here. The sink is here except while an activation holds
/// it (`None`): the Processor sends a block's output through it, and
/// [`flush_params`](ClapLoaded::flush_params) sends a flush's whenever it is
/// here. The lane's ids change only while the sink is here, so a rescan during
/// an activation takes effect at the rejoin.
pub(crate) struct ReportLane {
    ids: ParamIds,
    sink: Option<EditSink>,
    drain: EditDrain,
    /// The unread edits a [`rebuild`](Self::rebuild) kept from the lane it
    /// replaced: those of the ids still declared, handed out before the new
    /// lane's. A `Replayed` one is counted nowhere when it is dropped: a change
    /// the old ring refused and counted already, or an `End` an earlier rebuild
    /// owed, which the rebuild that drops it owes again. Control side.
    staged: Vec<Drained>,
    /// The parameters whose gesture [`take`](Self::take) has handed out the
    /// `Begin` of and no `End`: what the app holds open, the app's view of the
    /// gestures. The ring's own record of them is the carrier's; a rebuild seeds
    /// the new ring's from this one. Control side.
    open: Vec<ParamId>,
    /// The `End`s the last rebuild owes for the open gestures of the ids it
    /// removed, handed out after `staged`. A later rebuild stages them ahead of
    /// the edits of its own lane, so an `End` stays older than what follows it.
    closing: Vec<ParamId>,
    /// What the lane did not deliver and no drain counts: the edits of a
    /// parameter a rebuild removed, the edits of an undeclared id a send here
    /// or a returning Processor's sink refused, and the refusals of the lanes
    /// a rebuild replaced.
    lost: Losses,
}

impl ReportLane {
    pub(super) fn new(ids: ParamIds) -> Self {
        let (sink, drain) = edit_lane(&ids, REPORT_CAPACITY, []);
        Self {
            ids,
            sink: Some(sink),
            drain,
            staged: Vec::new(),
            open: Vec::new(),
            closing: Vec::new(),
            lost: Losses::NONE,
        }
    }

    /// The sink, for an activation over `ids` to move into its Processor: the
    /// lane is [rebuilt](Self::rebuild) over `ids` first, so the lane and the
    /// activation's slots agree.
    ///
    /// # Panics
    ///
    /// If an activation already holds it.
    pub(super) fn lend(&mut self, ids: ParamIds) -> EditSink {
        self.rebuild(ids);
        self.sink
            .take()
            .expect("a plugin that is not active holds its report sink")
    }

    /// Takes the sink back from a Processor that ended, over the ids the table
    /// declares now: a rescan during the activation changed the table and not
    /// the lane. The undeclared ids the Processor's sink refused and no block
    /// reported are counted here.
    pub(super) fn restore(&mut self, mut sink: EditSink, ids: ParamIds) {
        self.lost += Losses::refused(sink.take_undeclared() as u64);
        self.sink = Some(sink);
        self.rebuild(ids);
    }

    /// Sends `edit` when the sink is here. A refusal is counted by the lane: a
    /// full carrier by its drain, an undeclared id here.
    fn send(&mut self, edit: ParamEdit) {
        if let Some(sink) = &mut self.sink
            && sink.send(edit).is_err()
        {
            self.lost += Losses::refused(sink.take_undeclared() as u64);
        }
    }

    /// Makes the lane declare `ids`. Nothing changes while an activation holds
    /// the sink, or when the lane declares them already.
    ///
    /// The unread edits of the old lane are read out first: an edit of a
    /// parameter still declared is staged for the next [`take`](Self::take),
    /// and an edit of one `ids` no longer holds is dropped and counted, as are
    /// the old lane's refusals. A removed parameter whose gesture the app holds
    /// open gets one `End` after the staged edits, so the app's open gestures
    /// agree with the plugin's. The staged edits are bounded by one lane's room:
    /// past it the oldest superseded changes go, then the oldest whole gestures, counted.
    /// The new lane starts with the gestures the app holds open after the staged
    /// edits, so a refused `End` of one is still delivered.
    pub(super) fn rebuild(&mut self, ids: ParamIds) {
        if self.sink.is_none() || self.ids == ids {
            return;
        }
        let declared = |id: &ParamId| ids.position(*id).is_some();
        let (mut staged, mut removed): (Vec<_>, Vec<_>) = std::mem::take(&mut self.staged)
            .into_iter()
            .partition(|drained| declared(&drained.edit().id()));
        staged.extend(
            self.closing
                .drain(..)
                .map(|id| Drained::Replayed(ParamEdit::End(id))),
        );
        let mut unread = Vec::new();
        self.drain.drain(|drained| unread.push(drained));
        let (kept, gone): (Vec<_>, Vec<_>) = unread
            .into_iter()
            .partition(|drained| declared(&drained.edit().id()));
        staged.extend(kept);
        removed.extend(gone);
        // A refused change that was removed is counted by its old lane.
        let removed = removed
            .iter()
            .filter(|drained| matches!(drained, Drained::Queued(_)))
            .count();
        self.lost += self.drain.lost() + Losses::lost(removed as u64);
        self.staged = staged;
        self.bound_staged(&ids);
        let mut open = self.open.clone();
        for drained in &self.staged {
            track_open(&mut open, &drained.edit());
        }
        let (open, closing): (Vec<_>, Vec<_>) = open.into_iter().partition(declared);
        self.closing = closing;
        let (sink, drain) = edit_lane(&ids, REPORT_CAPACITY, open);
        self.ids = ids;
        self.sink = Some(sink);
        self.drain = drain;
    }

    /// Keeps at most one lane's room of staged edits, never splitting a
    /// gesture: drops the oldest superseded changes first (a change a later
    /// staged change of the same parameter replaces, so each parameter's latest
    /// value stays), then the oldest `Begin` with its `End` whole, counting
    /// each that no lane counted.
    fn bound_staged(&mut self, ids: &ParamIds) {
        let room = REPORT_CAPACITY + 2 * ids.len();
        let mut excess = self.staged.len().saturating_sub(room);
        let mut dropped = 0;
        let mut seen = vec![false; ids.len()];
        let mut superseded: Vec<bool> = self
            .staged
            .iter()
            .rev()
            .map(|drained| match drained.edit() {
                ParamEdit::Change { id, .. } => ids
                    .position(id)
                    .is_some_and(|at| std::mem::replace(&mut seen[at], true)),
                _ => false,
            })
            .collect();
        superseded.reverse();
        let mut superseded = superseded.into_iter();
        self.staged.retain(|drained| {
            let drop = superseded.next() == Some(true) && excess > 0;
            if drop {
                excess -= 1;
                dropped += u64::from(matches!(drained, Drained::Queued(_)));
            }
            !drop
        });
        while self.staged.len() > room {
            let Some((begin, end)) = self.oldest_gesture() else {
                break;
            };
            self.staged.remove(end);
            self.staged.remove(begin);
            dropped += 2;
        }
        self.lost += Losses::lost(dropped);
    }

    /// The positions of the oldest staged `Begin` and the first `End` of its
    /// parameter after it, when no other `Begin` of it comes between.
    fn oldest_gesture(&self) -> Option<(usize, usize)> {
        self.staged.iter().enumerate().find_map(|(begin, drained)| {
            let ParamEdit::Begin(id) = drained.edit() else {
                return None;
            };
            let end = self.staged[begin + 1..]
                .iter()
                .map(|later| later.edit())
                .position(|later| later == ParamEdit::End(id) || later == ParamEdit::Begin(id))?;
            (self.staged[begin + 1 + end].edit() == ParamEdit::End(id))
                .then_some((begin, begin + 1 + end))
        })
    }

    /// Appends the edits not yet taken to `out`, oldest first.
    pub(super) fn take(&mut self, out: &mut Vec<ParamEdit>) {
        let from = out.len();
        out.extend(self.staged.drain(..).map(Drained::edit));
        out.extend(self.closing.drain(..).map(ParamEdit::End));
        self.drain.drain(|drained| out.push(drained.edit()));
        for edit in &out[from..] {
            track_open(&mut self.open, edit);
        }
    }

    /// The edits the lane did not deliver, cumulative.
    pub(super) fn dropped(&self) -> u64 {
        (self.lost + self.drain.lost()).dropped()
    }
}

/// Follows `open`, the parameters whose gesture is open, across `edit`.
fn track_open(open: &mut Vec<ParamId>, edit: &ParamEdit) {
    match *edit {
        ParamEdit::Begin(id) if !open.contains(&id) => open.push(id),
        ParamEdit::End(id) => open.retain(|held| *held != id),
        ParamEdit::Begin(_) | ParamEdit::Change { .. } => {}
    }
}

/// What one `params.flush` output, and what it could not hold.
#[derive(Debug, Default)]
pub struct Flushed {
    events: Vec<ClapEvent>,
    lost: u64,
}

impl Flushed {
    /// The events the plugin output, in the order it pushed them.
    #[must_use]
    pub fn events(&self) -> &[ClapEvent] {
        &self.events
    }

    /// The events, owned.
    #[must_use]
    pub fn into_events(self) -> Vec<ClapEvent> {
        self.events
    }

    /// Events the plugin output that [`events`](Self::events) does not hold,
    /// for want of room in the flush: refused, or a parameter value past the
    /// room that a later one replaced or that no list carries. Zero while the
    /// plugin stays within the room.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.lost
    }
}
use crate::types::{ClapParamFlags, ClapParamInfo};
use crate::types::{Color, ParamAutomationState};
use tutti_plugin_types::MainThreadMarker;

fn color_to_clap(color: Color) -> clap_sys::color::clap_color {
    clap_sys::color::clap_color {
        alpha: color.alpha,
        red: color.red,
        green: color.green,
        blue: color.blue,
    }
}

impl ClapLoaded {
    /// Number of parameters the plugin exposes. Returns 0 if the plugin
    /// does not implement `CLAP_EXT_PARAMS`.
    pub fn parameter_count(&self, main: MainThreadMarker) -> usize {
        self.plugin.param_count(main) as usize
    }

    /// Current value of a parameter in its own declared range, or `None` if the
    /// plugin does not support the extension or rejects the ID. The normalized
    /// reading is [`Control::parameter`](tutti_plugin_types::Control::parameter).
    pub fn plain_value(&self, main: MainThreadMarker, id: u32) -> Option<f64> {
        self.plugin.param_value(main, id)
    }

    /// The declared `[min, max]` for one parameter, or `None` if the plugin
    /// does not declare it.
    ///
    /// `None` means "no range to convert against", which the caller must treat
    /// as pass-through rather than substituting bounds. Inventing a `0..=1`
    /// default here would silently rescale a parameter the plugin never
    /// described.
    pub fn parameter_range(&self, _main: MainThreadMarker, id: ParamId) -> Option<(f64, f64)> {
        let bounds = self.params.bounds(id)?;
        Some((bounds.min, bounds.max))
    }

    /// The declared bounds and steppedness for one parameter: what a
    /// normalized value is denormalized against. [`None`] as for
    /// [`parameter_range`](Self::parameter_range).
    pub(crate) fn parameter_bounds(&self, id: ParamId) -> Option<ParamBounds> {
        self.params.bounds(id)
    }

    /// Every parameter projected onto the shared, format-agnostic
    /// [`ParameterInfo`](tutti_plugin_types::ParameterInfo) — the value that
    /// crosses the crate boundary. CLAP has no unit string, so `unit` is empty;
    /// `step_count` comes from the `STEPPED` flag plus the declared span, since
    /// CLAP reports steppedness as a flag and the count only via `min`/`max`.
    /// Read from the table the plugin's rescans refresh.
    pub fn parameter_list(
        &self,
        _main: MainThreadMarker,
    ) -> Vec<tutti_plugin_types::ParameterInfo> {
        self.params.listed().to_vec()
    }

    /// Format a parameter `value` to its human-readable display string via the
    /// plugin's `clap_plugin_params.value_to_text`. Returns `None` if the
    /// plugin does not implement params / value_to_text or declines the id.
    ///
    /// `value` is **plain**, in the parameter's declared range — CLAP has no
    /// normalization concept. `Control::parameter_text` denormalizes against
    /// [`parameter_range`](Self::parameter_range) before calling this, the same
    /// conversion its `set_parameter` applies.
    pub fn value_to_text(
        &self,
        main: MainThreadMarker,
        param_id: u32,
        value: f64,
    ) -> Option<String> {
        self.plugin.param_value_to_text(main, param_id, value)
    }

    /// Parses a display `text` back to a parameter value via the plugin's
    /// `clap_plugin_params.text_to_value`. Returns `None` if the plugin does
    /// not implement params / text_to_value, the string has an interior NUL,
    /// or the plugin cannot parse it.
    ///
    /// The answer is **plain**, in the parameter's declared range — see
    /// [`value_to_text`](Self::value_to_text). `Control` re-normalizes it.
    pub fn text_to_value(&self, main: MainThreadMarker, param_id: u32, text: &str) -> Option<f64> {
        self.plugin.param_text_to_value(main, param_id, text)
    }

    /// Whether the parameter with `param_id` carries the
    /// `CLAP_PARAM_REQUIRES_PROCESS` flag: while the plugin is **active**, its
    /// changes must be delivered through `process()`, in event order, and not
    /// through an out-of-band `flush`. `false` if the id is unknown or the
    /// plugin has no params.
    ///
    /// Answered from the same table as `parameter_list`, so the two cannot
    /// drift about which parameters exist.
    pub fn param_requires_process(&self, _main: MainThreadMarker, param_id: ParamId) -> bool {
        self.params.requires_process(param_id)
    }

    /// Delivers parameter changes outside of `process()` via
    /// `clap_plugin_params.flush()`, returning the events the plugin produced in
    /// response.
    ///
    /// Returns no events if the plugin does not implement params or lacks a
    /// flush function. Events the plugin output past the flush's room are not
    /// returned and are counted in [`Flushed::lost`] and in
    /// [`dropped_reported_edits`](tutti_plugin_types::EditPasses::dropped_reported_edits).
    ///
    /// # Reports
    ///
    /// While the instance holds its report sink (always, until an activation
    /// takes it), each output event the plugin made of a parameter goes into the
    /// instance's edit lane, in order, gesture ends included, and the next
    /// [`take_reported_edits`](tutti_plugin_types::EditPasses::take_reported_edits)
    /// returns it (`params.edit#6`). It is sent whole: a CLAP plugin's output
    /// events are its own, so none is filtered as an echo of a host write. The
    /// events are returned too.
    ///
    /// While an activation holds the sink it is in the Processor, which reports
    /// a block's output and a Processor flush's. A flush called here on an
    /// active instance consumes the plugin's output queue, so those events are
    /// returned to the caller and reported by no one.
    ///
    /// # Threading
    /// CLAP declares `params.flush` as `[active ? audio-thread : main-thread]`
    /// and states it "must not be called concurrently to
    /// `clap_plugin->process()`". This gates by state, and on the active path
    /// enforces that with real mutual exclusion, not an assertion:
    ///
    /// - **Inactive** (`!flags.active`) — `activate()` has not run, so a
    ///   main-thread flush is what the spec asks for. This is the GUI-only /
    ///   setup path.
    /// - **Active** (`flags.active`) — the flush runs under an
    ///   audio claim, so the calling
    ///   thread *becomes* the audio thread for the duration (which the spec
    ///   explicitly permits for any OS thread) and **blocks** until any
    ///   in-flight `process` on the real audio thread has returned.
    ///
    /// The condition is `active`, **not** `processing`. Those differ for the
    /// whole window between `activate()` and the first `process()` — which is
    /// exactly when a host sets up initial parameter values, and when a plugin
    /// that considers itself active expects the audio-thread role.
    ///
    /// Callers driving an active instance should prefer routing param changes
    /// through the next `process` block (a controller's `set_parameter`, or
    /// `ClapProcessContext::params`) — that is in-order delivery rather than an
    /// out-of-band poke — but doing it here is safe.
    ///
    /// An inactive instance is a main-thread call, which `_main` proves; an
    /// active plugin takes the `[audio-thread]` claim inside the FFI call
    /// (`flush` is an audio-thread entry then).
    pub fn flush_params(
        &mut self,
        main: MainThreadMarker,
        input_events: Vec<ClapEvent>,
    ) -> Flushed {
        let mut input_list = FlushEvents::new(input_events);
        input_list.sort_by_time();
        // One parameter value's worth of points per parameter, as the output
        // of a block is budgeted at least; a flush has no block to size by.
        let ranges = &self.params.ranges().ranges;
        let ids: Vec<ParamId> = ranges.iter().map(|b| b.id).collect();
        let points = ParameterChanges::point_budget(ranges.len(), 1);
        let mut output_list =
            OutputEventList::new(OutputRooms::new(FLUSH_EVENT_CAPACITY).params(points, &ids));

        if !self
            .plugin
            .params_flush(main, &input_list, &mut output_list)
        {
            return Flushed::default();
        }

        let lost = output_list.lost();
        self.flush_lost += lost;
        let events = output_list.take_events();
        let bounds = &self.params.ranges().ranges;
        for heard in events.iter().filter_map(|event| event.heard(bounds)) {
            self.lane.send(heard);
        }
        Flushed { events, lost }
    }

    /// Sets one parameter by flushing a single `PARAM_VALUE` event.
    ///
    /// `value` is plain, in the parameter's declared range. On an active plugin
    /// the flush runs under the `[audio-thread]` claim (see
    /// [`flush_params`](Self::flush_params)); a [`ClapController`](crate::ClapController)
    /// routes its normalized writes through the Processor instead, which delivers
    /// them in order with the block.
    ///
    /// The events the plugin outputs in response are reported as
    /// [`flush_params`](Self::flush_params) reports them: through the lane while
    /// the instance is inactive, and discarded on an active instance.
    ///
    /// # Panics
    ///
    /// As for [`flush_params`](Self::flush_params).
    pub fn set_plain_value(&mut self, main: MainThreadMarker, id: u32, value: f64) {
        self.flush_params(main, vec![ClapEvent::param_value(0, id, value)]);
    }

    /// Informs the plugin of a parameter's automation state so it can update
    /// UI feedback (e.g. knob rings). No-op if the plugin does not implement
    /// `CLAP_EXT_PARAM_INDICATION`.
    pub fn set_param_automation(
        &self,
        main: MainThreadMarker,
        param_id: u32,
        state: ParamAutomationState,
        color: Option<Color>,
    ) {
        self.plugin
            .set_param_automation(main, param_id, state, color.map(color_to_clap));
    }
}

/// Project CLAP's native [`ClapParamInfo`] onto the shared, format-agnostic
/// [`ParameterInfo`](tutti_plugin_types::ParameterInfo). Maps the CLAP flag
/// subset the shared vocabulary models (automatable / read-only / periodic→wrap
/// / bypass / hidden), derives `step_count` from the `STEPPED` bit and the
/// declared span, and leaves `unit` empty (CLAP carries no unit string). CLAP
/// parameter values are in the plugin's native plain range, so
/// `min_value`/`max_value` pass through verbatim.
pub(super) fn project_param_info(info: ClapParamInfo) -> tutti_plugin_types::ParameterInfo {
    use tutti_plugin_types::{ParamFlags, ParamSteps, PluginParamRange};

    // CLAP is the one hosted format that reports every capability we model,
    // including the per-voice modulation bits no other format has.
    const KNOWN: ParamFlags = ParamFlags::all();

    let pairs = [
        (ClapParamFlags::AUTOMATABLE, ParamFlags::AUTOMATABLE),
        (ClapParamFlags::READONLY, ParamFlags::READ_ONLY),
        (ClapParamFlags::PERIODIC, ParamFlags::WRAP),
        (ClapParamFlags::BYPASS, ParamFlags::BYPASS),
        (ClapParamFlags::HIDDEN, ParamFlags::HIDDEN),
        (ClapParamFlags::MODULATABLE, ParamFlags::MODULATABLE),
        (
            ClapParamFlags::AUTOMATABLE_PER_NOTE_ID,
            ParamFlags::PER_NOTE_ID,
        ),
        (ClapParamFlags::AUTOMATABLE_PER_KEY, ParamFlags::PER_KEY),
        (
            ClapParamFlags::AUTOMATABLE_PER_CHANNEL,
            ParamFlags::PER_CHANNEL,
        ),
        (ClapParamFlags::AUTOMATABLE_PER_PORT, ParamFlags::PER_PORT),
    ];
    // CLAP splits per-voice targeting across automation and modulation; either
    // one means the host may address that scope.
    let modulation_pairs = [
        (
            ClapParamFlags::MODULATABLE_PER_NOTE_ID,
            ParamFlags::PER_NOTE_ID,
        ),
        (ClapParamFlags::MODULATABLE_PER_KEY, ParamFlags::PER_KEY),
        (
            ClapParamFlags::MODULATABLE_PER_CHANNEL,
            ParamFlags::PER_CHANNEL,
        ),
        (ClapParamFlags::MODULATABLE_PER_PORT, ParamFlags::PER_PORT),
    ];

    let mut flags = ParamFlags::empty();
    for (clap, ours) in pairs.into_iter().chain(modulation_pairs) {
        if info.flags.contains(clap) {
            flags |= ours;
        }
    }

    // CLAP's STEPPED says every value in `[min, max]` is an integer, so the
    // position count comes from the span — not 1. Reporting 1 made an 8-way
    // choice list indistinguishable from a two-state toggle.
    let steps = if info.flags.contains(ClapParamFlags::STEPPED) {
        ParamSteps::from_span(info.max_value - info.min_value)
    } else {
        ParamSteps::Continuous
    };

    // `clap_param_info.id` is a `clap_id`, an opaque plugin-chosen handle, the
    // same concept VST3 spells `ParamID` and AU spells `AudioUnitParameterID`.
    // CLAP carries no unit string, so no unit is typed from one, and it declares
    // no role. Its values are in the plugin's native plain range.
    //
    // `clap_param_info.module` is a `/`-separated path ("Osc 1/Filter"), and
    // CLAP documents it as a display hint rather than an addressing scheme. It
    // is the parameter's group verbatim; `module_groups` reads the tree out of
    // the paths.
    let plain_map = crate::ParamBounds::declared(&info).plain_map();
    tutti_plugin_types::ParameterInfo::new(tutti_units::ParamId::new(info.id), info.name)
        .with_range(PluginParamRange::Plain {
            min: info.min_value,
            max: info.max_value,
            default: info.default_value,
        })
        .with_steps(steps)
        .with_plain_map(plain_map)
        .with_flags(KNOWN, flags)
        .with_group(info.module)
}

/// The groups the parameters' `module` paths declare: each path and every
/// prefix of it, once, a parent before its children, in the order first met.
pub(crate) fn module_groups(
    params: &[tutti_plugin_types::ParameterInfo],
) -> Vec<tutti_plugin_types::ParamGroup> {
    let mut groups: Vec<tutti_plugin_types::ParamGroup> = Vec::new();
    for path in params.iter().map(|p| p.group()).filter(|g| !g.is_empty()) {
        let mut parent: Option<&str> = None;
        for (end, _) in path.match_indices('/').chain([(path.len(), "")]) {
            let name = &path[..end];
            if !groups.iter().any(|g| g.path == name) {
                groups.push(tutti_plugin_types::ParamGroup {
                    path: name.to_string(),
                    label: name.rsplit('/').next().unwrap_or(name).to_string(),
                    parent: parent.map(str::to_string),
                });
            }
            parent = Some(name);
        }
    }
    groups
}

#[cfg(test)]
mod grouping_tests {
    use super::*;

    /// A path declares its prefixes as the ancestors, once each, a parent first.
    #[test]
    fn a_module_path_declares_its_prefixes_as_the_ancestors() {
        let params: Vec<_> = ["Osc/Filter", "", "Osc", "Fx"]
            .into_iter()
            .map(|module| {
                let mut info = ClapParamInfo::new(1, "p");
                info.module = module.to_string();
                project_param_info(info)
            })
            .collect();
        let groups: Vec<_> = module_groups(&params)
            .into_iter()
            .map(|g| (g.path, g.parent))
            .collect();
        assert_eq!(
            groups,
            [
                ("Osc".to_string(), None),
                ("Osc/Filter".to_string(), Some("Osc".to_string())),
                ("Fx".to_string(), None),
            ]
        );
    }

    /// CLAP's `module` reaches the shared type as the group, unchanged.
    ///
    /// Kept verbatim rather than split on `/`: CLAP documents the path as a
    /// display hint, and the tree is [`module_groups`]'s.
    #[test]
    fn a_clap_module_becomes_the_group_verbatim() {
        let mut info = ClapParamInfo::new(1, "Cutoff");
        info.module = "Osc 1/Filter".to_string();

        let projected = project_param_info(info);
        assert_eq!(projected.group(), "Osc 1/Filter");
        assert_eq!(projected.qualified_name(), "Osc 1/Filter / Cutoff");
    }

    /// A parameter that declares no module has no group.
    ///
    /// The common case — CLAP leaves `module` empty unless the plugin fills it
    /// — so this is what most parameters must produce.
    #[test]
    fn a_clap_parameter_without_a_module_has_no_group() {
        let projected = project_param_info(ClapParamInfo::new(1, "Cutoff"));
        assert!(projected.group().is_empty());
        assert_eq!(projected.qualified_name(), "Cutoff");
    }
}

#[cfg(test)]
mod measures_tests {
    use super::*;

    fn projected(flags: ClapParamFlags) -> tutti_plugin_types::ParameterInfo {
        let mut info = ClapParamInfo::new(1, "p");
        info.min_value = 0.0;
        info.max_value = 3.0;
        info.flags = flags;
        project_param_info(info)
    }

    /// `clap.params` declares no unit, so no flag gives a parameter one.
    #[test]
    fn no_flag_gives_a_unit() {
        for flags in [
            ClapParamFlags::IS_ENUM | ClapParamFlags::STEPPED,
            ClapParamFlags::STEPPED,
            ClapParamFlags::empty(),
        ] {
            assert_eq!(projected(flags).measures(), None, "{flags:?}");
        }
    }

    /// CLAP declares no role: not even the bypass flag gives one, which is the
    /// `BYPASS` capability bit instead.
    #[test]
    fn no_flag_gives_a_role() {
        for flags in [
            ClapParamFlags::BYPASS,
            ClapParamFlags::AUTOMATABLE,
            ClapParamFlags::IS_ENUM,
        ] {
            assert_eq!(projected(flags).role(), None, "{flags:?}");
        }
        assert_eq!(
            projected(ClapParamFlags::BYPASS).flag(tutti_plugin_types::ParamFlags::BYPASS),
            Some(true)
        );
    }

    /// `IS_ENUM` is the spec's bit 16 (`CLAP_PARAM_IS_ENUM`, clap/ext/params.h),
    /// read from the plugin's raw flag word rather than truncated away.
    #[test]
    fn the_raw_enum_bit_is_read() {
        assert_eq!(ClapParamFlags::IS_ENUM.bits(), 1 << 16);
        assert_eq!(
            ClapParamFlags::from_bits_truncate(1 << 16),
            ClapParamFlags::IS_ENUM
        );
    }
}
