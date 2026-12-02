//! The host's controller map: the one place a MIDI message becomes a
//! parameter change.
//!
//! A plugin node turns each mapped Control Change, channel pressure or pitch
//! bend of its event input into a [`Normalized`] point on the parameter the
//! map names, at the message's frame, in the delivery that carries the node's
//! other parameter writes; the message is taken out of the MIDI the plugin
//! reads, so a plugin never applies a mapped controller twice. An unmapped
//! message passes through unchanged. VST3's host is required to do this
//! (`IMidiMapping`); CLAP and VST2 declare no table and map only what the app
//! entered.
//!
//! # What is translated
//!
//! The wiring says who applies the plugin's declared table
//! ([`PluginWiring::assignments_applied`]): the host for VST3 (and for the formats
//! that declare none), the unit for an AU, so the node translates it from its
//! first block with no call to the plugin. The app's entries are the host's to
//! translate for every format ([`MidiTranslation::write_app`]), and one table is
//! compiled over the declared entries and the app's, the app's replacing a
//! declared entry for the same channel and message. Where the winner of a
//! channel and message is a declared entry the unit applies (an AU's), the table
//! leaves it out: the message passes through to the unit and is applied once.
//!
//! The table holds Control Changes 0 to 127, channel pressure and pitch bend,
//! the controllers VST3 can drive a parameter with. A program change or polyphonic
//! pressure has no such slot (VST3 defines those two numbers for its legacy
//! output event only, and a polyphonic pressure names a key as well): an entry
//! naming one is not translatable, is left out of the table, and is counted by
//! [`MidiTranslation::untranslatable`]; the message itself reaches the plugin as
//! MIDI. Only UMP Group 0 maps, as the declared table is the plugin's answer
//! for its first event bus.
//!
//! # Values
//!
//! A message is read at MIDI 2.0 width (`tutti_midi_protocol::channel_voice`):
//! a MIDI 1.0 value is widened by the centre-preserving scaling of M2-115, so
//! 0 is 0.0, 64 is the centre and 127 is 1.0. A 32-bit control value is its
//! word over `0xFFFF_FFFF`; a pitch bend maps `-1..=1` onto `0..=1`, the
//! centre at 0.5.
//!
//! # Threads
//!
//! The control side compiles the map into a [`MidiTable`] and publishes it
//! through a [`Publisher`], on the thread that wrote the app's entries or read
//! the declared table; the node's [`MidiTranslator`] holds the one
//! [`Reader`], lent once per block (once per piece of a chunked block) and
//! never kept across blocks, so a block sees a write at once, with no tick. The
//! instance's collector adopts the cell and frees the retired tables on its
//! control tick. The audio side never allocates, locks or logs: a point that
//! does not fit is counted by the node's [`ParamDelivery`].

use std::sync::Arc;

use tutti_midi_protocol::channel_voice;
use tutti_plugin_types::{
    MidiAssignment, MidiMapApplied, MidiSource, PluginWiring, unshadowed_declared,
};
use tutti_rt::{Loan, Mutex, Publisher, Reader};
use tutti_ump::{Address, MidiChannel, MidiGroup, U7, Ump, Voice2};
use tutti_units::{Bipolar, Normalized, ParamId};

use crate::param_delivery::{ParamDelivery, chunk_offset};

/// The controllers a channel's row holds: Control Changes 0 to 127, channel
/// pressure and pitch bend.
const SOURCES: usize = 130;

/// The row of channel pressure.
const PRESSURE: usize = 128;

/// The row of pitch bend.
const PITCH_BEND: usize = 129;

/// Where `(channel, source)` is in a table, or `None` for a message the table
/// has no row for (a program change, polyphonic pressure). The one place the
/// table's layout is known.
fn index(channel: MidiChannel, source: MidiSource) -> Option<usize> {
    let row = match source {
        MidiSource::ControlChange(controller) => usize::from(controller.get()),
        MidiSource::ChannelPressure => PRESSURE,
        MidiSource::PitchBend => PITCH_BEND,
        _ => return None,
    };
    Some(channel.index() * SOURCES + row)
}

/// The compiled map: the parameter each channel and controller drives.
pub(crate) struct MidiTable {
    /// `index(channel, source)` to the parameter it drives.
    slots: Box<[Option<ParamId>]>,
    /// Whether no slot is mapped: the audio side skips decoding then.
    empty: bool,
}

impl MidiTable {
    /// A table that maps nothing. Allocates: control side.
    fn empty() -> Self {
        Self {
            slots: vec![None; MidiChannel::COUNT as usize * SOURCES].into(),
            empty: true,
        }
    }

    /// The one table of the declared entries and the app's, and how many of the
    /// entries the host applies have no row in it
    /// ([`MidiTranslation::untranslatable`]).
    ///
    /// **Precedence** is `tutti_plugin_types::effective_midi_map`'s: an app entry
    /// replaces a declared one for the same channel and message. **Channel
    /// precedence**: an entry naming a channel wins on that channel over an
    /// any-channel entry for the same message, so the any-channel entries are
    /// written first and the named ones over them; among entries of one kind the
    /// later one wins. A row won by a declared entry the unit applies
    /// (`declared_applied` is [`Plugin`](MidiMapApplied::Plugin)) is cleared once
    /// the winners are known, and those entries are not counted. Allocates:
    /// control side.
    fn effective(
        declared: &[MidiAssignment],
        declared_applied: MidiMapApplied,
        app: &[MidiAssignment],
    ) -> (Self, usize) {
        let by_unit = declared_applied == MidiMapApplied::Plugin;
        let mut table = Self::empty();
        let mut unit_rows = vec![false; table.slots.len()];
        let mut untranslatable = 0;
        for any_channel in [true, false] {
            let entries = unshadowed_declared(declared, app)
                .map(|entry| (entry, by_unit))
                .chain(app.iter().map(|entry| (*entry, false)))
                .filter(|(entry, _)| entry.channel.is_none() == any_channel);
            for (entry, unit_applies) in entries {
                let mut translatable = false;
                for channel in MidiChannel::all() {
                    if entry.channel.is_some_and(|only| only != channel) {
                        continue;
                    }
                    if let Some(i) = index(channel, entry.source) {
                        table.slots[i] = Some(entry.param);
                        unit_rows[i] = unit_applies;
                        translatable = true;
                    }
                }
                untranslatable += usize::from(!translatable && !unit_applies);
            }
        }
        for (slot, unit_row) in table.slots.iter_mut().zip(unit_rows) {
            if unit_row {
                *slot = None;
            }
        }
        table.empty = table.slots.iter().all(Option::is_none);
        (table, untranslatable)
    }

    /// The parameter `source` on `channel` drives.
    fn lookup(&self, channel: MidiChannel, source: MidiSource) -> Option<ParamId> {
        self.slots[index(channel, source)?]
    }

    /// Takes `ump` into `params` when the map names its controller: a point at
    /// chunk frame `frame`, and `true` for the caller to leave the message out of
    /// the plugin's MIDI. A message nothing maps changes nothing and gives `false`.
    /// Allocation-free.
    pub(crate) fn take(&self, params: &mut ParamDelivery, frame: usize, ump: Ump) -> bool {
        if self.empty {
            return false;
        }
        let Some((Address { group, channel }, voice)) = channel_voice(ump) else {
            return false;
        };
        if group != MidiGroup::FIRST {
            return false;
        }
        let (source, value) = match voice {
            Voice2::ControlChange { controller, value } => (
                MidiSource::ControlChange(U7::masked(controller.get())),
                value.normalized(),
            ),
            Voice2::ChannelPressure(pressure) => {
                (MidiSource::ChannelPressure, pressure.normalized())
            }
            Voice2::PitchBend(bend) => (MidiSource::PitchBend, bend_as_unit(bend.bipolar())),
            _ => return false,
        };
        let Some(param) = self.lookup(channel, source) else {
            return false;
        };
        // A parameter the plugin does not list refuses the point, counted by
        // the delivery; the message was mapped all the same.
        params.point(param, chunk_offset(frame), value.get());
        true
    }
}

/// A bend on the parameter's `0..=1` scale: the bottom of the bend is 0, the
/// centre 0.5 and the top 1.
fn bend_as_unit(bend: Bipolar) -> Normalized {
    Normalized::clamped((bend.get() + 1.0) / 2.0)
}

/// What the control side keeps of the map.
struct State {
    /// The plugin's declared table.
    declared: Vec<MidiAssignment>,
    /// Who applies `declared` ([`PluginWiring::assignments_applied`]).
    declared_applied: MidiMapApplied,
    /// The app's entries, as last written: the compiler's input beside
    /// `declared`, which the table is recompiled over when the plugin re-declares
    /// its own. The session's slot is the wanted record.
    app: Vec<MidiAssignment>,
    /// Entries of the translated tables the table has no row for.
    untranslatable: usize,
}

struct Shared {
    state: Mutex<State>,
    cell: Publisher<MidiTable>,
}

/// The control side of a plugin node's controller map: what the plugin
/// declares and what the app entered, compiled into one table and published to
/// the node's translator. Cheap to clone; every clone is the same map.
#[derive(Clone)]
pub struct MidiTranslation {
    shared: Arc<Shared>,
}

impl tutti_rt::Adopt for MidiTranslation {
    /// Adopts the table's cell, which every clone shares: the instance does,
    /// where it builds the translation, and its control tick frees the tables the
    /// node no longer reads. A translation nothing adopts has no reader, so a
    /// publish frees the table it retires on the publishing thread.
    fn adopt(&self, collector: &mut tutti_rt::Collector) {
        self.shared.cell.adopt(collector);
    }
}

impl std::fmt::Debug for MidiTranslation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiTranslation").finish_non_exhaustive()
    }
}

impl MidiTranslation {
    /// A translation over the table `wiring` declares, translated from the first
    /// block when the host applies it, with no app entries. Allocates.
    #[must_use]
    pub fn new(wiring: &PluginWiring) -> Self {
        let mut state = State {
            declared: wiring.assignments.clone(),
            declared_applied: wiring.assignments_applied,
            app: Vec::new(),
            untranslatable: 0,
        };
        let (table, untranslatable) = Self::compile(&state);
        state.untranslatable = untranslatable;
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                cell: Publisher::new(table),
            }),
        }
    }

    /// The node's end: the one reader of the published table. Control side,
    /// where the node is built.
    pub(crate) fn translator(&self) -> MidiTranslator {
        MidiTranslator {
            reader: self.shared.cell.reader(),
        }
    }

    /// Takes the plugin's re-read declared table and who applies it, and
    /// publishes. Control side.
    pub(crate) fn declare(&self, wiring: &PluginWiring) {
        let mut state = self.shared.state.lock();
        state.declared = wiring.assignments.clone();
        state.declared_applied = wiring.assignments_applied;
        self.publish(&mut state);
    }

    /// Takes the app's entries, replacing the last set, and publishes the table
    /// the host applies: the node translates them from its next block, with no
    /// tick between. Compiles and publishes on the calling thread, which any
    /// control thread may be.
    pub fn write_app(&self, app: &[MidiAssignment]) {
        let mut state = self.shared.state.lock();
        state.app = app.to_vec();
        self.publish(&mut state);
    }

    /// The app's entries, as last written: what a fork of the node replays.
    #[must_use]
    pub fn app(&self) -> Vec<MidiAssignment> {
        self.shared.state.lock().app.clone()
    }

    /// Entries of the declared table and the app's that no controller of the
    /// table carries (a program change, polyphonic pressure): not translated,
    /// the message reaches the plugin as MIDI. A declared entry the unit applies
    /// is not counted. Zero while the map is empty.
    #[must_use]
    pub fn untranslatable(&self) -> usize {
        self.shared.state.lock().untranslatable
    }

    fn compile(state: &State) -> (MidiTable, usize) {
        MidiTable::effective(&state.declared, state.declared_applied, &state.app)
    }

    fn publish(&self, state: &mut State) {
        let (table, untranslatable) = Self::compile(state);
        state.untranslatable = untranslatable;
        self.shared.cell.publish(table);
    }
}

/// The audio side of the map, held by the node: the reader of the published
/// table.
pub(crate) struct MidiTranslator {
    reader: Reader<MidiTable>,
}

impl MidiTranslator {
    /// The table as published now, for one block or one piece of it. Drop the
    /// loan before the call returns.
    pub(crate) fn lend(&mut self) -> Loan<'_, MidiTable> {
        self.reader.lend()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeliveryCounters;
    use tutti_plugin_types::fake::at_frame;
    use tutti_ump::{BendValue, CCNumber, ControlValue, U14};

    fn assign(channel: Option<u8>, source: MidiSource, param: u32) -> MidiAssignment {
        MidiAssignment {
            channel: channel.map(MidiChannel::of),
            source,
            param: ParamId::new(param),
        }
    }

    fn cc(n: u8) -> MidiSource {
        MidiSource::ControlChange(U7::of(n))
    }

    fn table_applied(
        declared: &[MidiAssignment],
        applied: MidiMapApplied,
        app: &[MidiAssignment],
    ) -> MidiTable {
        MidiTable::effective(declared, applied, app).0
    }

    fn table(declared: &[MidiAssignment], app: &[MidiAssignment]) -> MidiTable {
        MidiTable::effective(declared, MidiMapApplied::Host, app).0
    }

    /// A delivery with parameters 1 and 2, closed, and its counters.
    fn delivery() -> (ParamDelivery, Arc<DeliveryCounters>) {
        let counters = Arc::new(DeliveryCounters::default());
        let mut d =
            ParamDelivery::closed([ParamId::new(1), ParamId::new(2)], Arc::clone(&counters));
        d.prepare(256);
        d.begin();
        (d, counters)
    }

    /// The `(offset, value)` points of parameter `id` in the chunk.
    fn points(d: &ParamDelivery, id: u32) -> Vec<(u32, f64)> {
        d.chunk()
            .queues
            .iter()
            .filter(|q| q.param_id == ParamId::new(id))
            .flat_map(|q| q.points.iter())
            .map(|p| (p.sample_offset.get(), p.value.get()))
            .collect()
    }

    fn ump_cc(channel: u8, controller: CCNumber, word: u32) -> Ump {
        tutti_fixtures::midi::cc(MidiChannel::of(channel), controller, word)
    }

    /// **The table's rows are channel by controller**: each of the 16 channels,
    /// the 128 Control Changes, pressure and bend has its own row, in range, and a
    /// program change or polyphonic pressure has none.
    #[test]
    fn index_gives_each_channel_and_controller_its_own_row() {
        let mut seen = std::collections::BTreeSet::new();
        for channel in MidiChannel::all() {
            let sources = (0..=127)
                .map(cc)
                .chain([MidiSource::ChannelPressure, MidiSource::PitchBend]);
            for source in sources {
                let i = index(channel, source).expect("a row");
                assert!(i < MidiChannel::COUNT as usize * SOURCES);
                assert!(seen.insert(i), "{channel:?} {source:?} shares a row");
            }
        }
        assert_eq!(seen.len(), 16 * 130);
        assert_eq!(index(MidiChannel::FIRST, MidiSource::ProgramChange), None);
        assert_eq!(index(MidiChannel::FIRST, MidiSource::PolyPressure), None);
    }

    /// **The app's entry replaces the declared one for the same channel and
    /// message and leaves the others**: an app entry for any channel covers all
    /// 16, a declared entry for another message stays.
    #[test]
    fn an_app_entry_wins_over_a_declared_one_and_a_named_channel_over_any() {
        let declared = [
            assign(Some(0), cc(74), 1),
            assign(Some(3), cc(74), 1),
            assign(Some(0), cc(1), 1),
        ];
        let app = [assign(Some(3), cc(74), 2)];
        let t = table(&declared, &app);
        assert_eq!(t.lookup(MidiChannel::of(0), cc(74)), Some(ParamId::new(1)));
        assert_eq!(t.lookup(MidiChannel::of(3), cc(74)), Some(ParamId::new(2)));
        assert_eq!(t.lookup(MidiChannel::of(0), cc(1)), Some(ParamId::new(1)));
        assert_eq!(t.lookup(MidiChannel::of(1), cc(74)), None);

        // An any-channel app entry covers the channels no entry names; a declared
        // entry naming a channel wins there (channel precedence).
        let omni = table(&declared, &[assign(None, cc(74), 2)]);
        assert_eq!(
            omni.lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(1))
        );
        assert_eq!(
            omni.lookup(MidiChannel::of(3), cc(74)),
            Some(ParamId::new(1))
        );
        assert_eq!(
            omni.lookup(MidiChannel::of(5), cc(74)),
            Some(ParamId::new(2))
        );
        assert_eq!(
            omni.lookup(MidiChannel::of(0), cc(1)),
            Some(ParamId::new(1))
        );
    }

    /// **A program change or polyphonic pressure entry is not translatable**:
    /// counted, absent from the table, and its message passes through.
    #[test]
    fn a_program_change_or_poly_pressure_entry_is_counted_and_not_mapped() {
        let entries = [
            assign(None, MidiSource::ProgramChange, 1),
            assign(Some(2), MidiSource::PolyPressure, 1),
            assign(Some(2), cc(7), 2),
        ];
        let (t, untranslatable) = MidiTable::effective(&entries, MidiMapApplied::Host, &[]);
        assert_eq!(untranslatable, 2);
        assert_eq!(t.lookup(MidiChannel::of(2), cc(7)), Some(ParamId::new(2)));
        let (mut d, _) = delivery();
        let program = tutti_fixtures::midi::program_change(MidiChannel::of(2), 5, None);
        assert!(!t.take(&mut d, 0, program));
    }

    /// **A MIDI 1.0 controller reads on the MIDI 2.0 scale of M2-115**: 0 is 0,
    /// full scale is 1.0 and 64 is the centre word over the full word, at the
    /// message's frame.
    #[test]
    fn a_midi1_controller_is_a_point_on_the_widened_scale_at_its_frame() {
        let t = table(&[assign(Some(0), cc(74), 1)], &[]);
        for (value, expected) in [
            (0, 0.0),
            (127, 1.0),
            (64, f64::from(0x8000_0000_u32) / f64::from(u32::MAX)),
        ] {
            let (mut d, _) = delivery();
            let ump = tutti_fixtures::midi::m1_cc(
                MidiChannel::of(0),
                CCNumber::BRIGHTNESS,
                U7::of(value),
            );
            assert!(t.take(&mut d, 17, ump));
            let got = points(&d, 1);
            assert_eq!(got.len(), 1, "{value}: {got:?}");
            assert_eq!(got[0].0, at_frame(17).get());
            assert!((got[0].1 - expected).abs() < 1e-12, "{value}: {got:?}");
        }
    }

    /// **A MIDI 2.0 controller keeps its 32-bit word**: a word one step above the
    /// centre is told apart from the centre.
    #[test]
    fn a_midi2_controller_keeps_its_full_width() {
        let t = table(&[assign(Some(0), cc(74), 1)], &[]);
        let word = 0x8000_0001_u32;
        let (mut d, _) = delivery();
        assert!(t.take(&mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
        let got = points(&d, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, f64::from(word) / f64::from(u32::MAX));
        assert!(got[0].1 > f64::from(0x8000_0000_u32) / f64::from(u32::MAX));
    }

    /// **Channel pressure and pitch bend map too, the bend's centre at 0.5.**
    #[test]
    fn channel_pressure_and_pitch_bend_are_points_with_the_bend_centred_on_half() {
        let t = table(
            &[
                assign(Some(0), MidiSource::ChannelPressure, 1),
                assign(Some(4), MidiSource::PitchBend, 2),
            ],
            &[],
        );
        let (mut d, _) = delivery();
        let full = tutti_fixtures::midi::channel_pressure(
            MidiChannel::of(0),
            ControlValue::from(U7::of(127)).get(),
        );
        assert!(t.take(&mut d, 3, full));
        assert_eq!(points(&d, 1), [(at_frame(3).get(), 1.0)]);
        let centre = tutti_fixtures::midi::pitch_bend(
            MidiChannel::of(4),
            BendValue::from(U14::of(8192)).get(),
        );
        assert!(t.take(&mut d, 4, centre));
        let bend = points(&d, 2);
        assert_eq!(bend.len(), 1);
        assert!((bend[0].1 - 0.5).abs() < 1e-3, "{bend:?}");
    }

    /// **An unmapped message changes nothing and is left to the plugin**: a note,
    /// a controller no entry names, a mapped controller on another channel, and a
    /// mapped controller in another group.
    #[test]
    fn an_unmapped_message_passes_through_and_writes_no_point() {
        let t = table(&[assign(Some(0), cc(74), 1)], &[]);
        let (mut d, _) = delivery();
        let word = ControlValue::from(U7::of(100)).get();
        let note = tutti_fixtures::midi::note_on(MidiChannel::of(0), 60, 100);
        assert!(!t.take(&mut d, 0, note));
        assert!(!t.take(&mut d, 0, ump_cc(0, CCNumber::MOD_WHEEL, word)));
        assert!(!t.take(&mut d, 0, ump_cc(1, CCNumber::BRIGHTNESS, word)));
        assert!(d.chunk().queues.is_empty(), "no point was written");
    }

    /// **A mapped parameter the plugin does not list is counted, and the
    /// message is still taken.**
    #[test]
    fn a_point_the_delivery_refuses_is_counted() {
        let t = table(&[assign(Some(0), cc(74), 99)], &[]);
        let (mut d, counters) = delivery();
        let word = ControlValue::from(U7::of(100)).get();
        assert!(t.take(&mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
        assert_eq!(counters.snapshot().points_dropped, 1);
    }

    /// **The translation publishes what the host applies**: the declared table
    /// from the first block, the app's entries over it from the write on, and the
    /// declared table again once the app's are emptied.
    #[test]
    fn the_translation_publishes_the_declared_table_and_the_apps_over_it() {
        let wiring = PluginWiring {
            assignments: vec![assign(Some(0), cc(74), 1)],
            assignments_applied: MidiMapApplied::Host,
            ..PluginWiring::default()
        };
        let translation = MidiTranslation::new(&wiring);
        let mut translator = translation.translator();
        assert_eq!(
            translator.lend().lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(1)),
            "the declared table from the first block"
        );
        translation.write_app(&[assign(Some(0), cc(74), 2)]);
        assert_eq!(
            translator.lend().lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(2)),
            "the next lend sees the write, with no tick"
        );
        assert_eq!(translation.app(), [assign(Some(0), cc(74), 2)]);
        translation.write_app(&[]);
        assert_eq!(
            translator.lend().lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(1))
        );
    }

    /// **tutti.midimap.model#3: one table, the unit's declared winner left to the
    /// unit.** Declared (channel 0, CC74) to p1, applied by the plugin, and the
    /// app's (any channel, CC74) to p2: on channel 0 the host takes nothing and
    /// the message reaches the unit, on channel 1 the host drives p2; with the
    /// declared table host-applied, channel 0 drives p1.
    ///
    /// Spec: tutti.midimap.model#3
    #[test]
    fn a_declared_winner_the_unit_applies_is_left_to_the_unit() {
        let declared = [assign(Some(0), cc(74), 1)];
        let app = [assign(None, cc(74), 2)];
        let by_unit = table_applied(&declared, MidiMapApplied::Plugin, &app);
        let (mut d, _) = delivery();
        let word = ControlValue::from(U7::of(100)).get();
        assert!(!by_unit.take(&mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
        assert!(d.chunk().queues.is_empty(), "the unit gets the message");
        assert!(by_unit.take(&mut d, 0, ump_cc(1, CCNumber::BRIGHTNESS, word)));
        assert_eq!(points(&d, 2).len(), 1);
        assert!(points(&d, 1).is_empty());

        let by_host = table_applied(&declared, MidiMapApplied::Host, &app);
        let (mut d, _) = delivery();
        assert!(by_host.take(&mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
        assert_eq!(points(&d, 1).len(), 1);
    }

    /// **A declared entry the unit applies is not counted untranslatable; an app
    /// entry is counted by its own translatability.**
    #[test]
    fn untranslatable_leaves_out_the_declared_entries_the_unit_applies() {
        let declared = [assign(None, MidiSource::ProgramChange, 1)];
        let app = [assign(None, MidiSource::PolyPressure, 2)];
        let (_, by_unit) = MidiTable::effective(&declared, MidiMapApplied::Plugin, &app);
        assert_eq!(by_unit, 1, "the app's entry only");
        let (_, by_host) = MidiTable::effective(&declared, MidiMapApplied::Host, &app);
        assert_eq!(by_host, 2);
    }

    /// **A re-declared table replaces the declared one and keeps the app's.**
    #[test]
    fn a_redeclared_table_keeps_the_apps_entries() {
        let wiring = |applied, param| PluginWiring {
            assignments: vec![assign(Some(0), cc(74), param)],
            assignments_applied: applied,
            ..PluginWiring::default()
        };
        let translation = MidiTranslation::new(&wiring(MidiMapApplied::Host, 1));
        translation.write_app(&[assign(Some(2), cc(1), 2)]);
        let mut translator = translation.translator();
        translation.declare(&wiring(MidiMapApplied::Plugin, 1));
        let lent = translator.lend();
        assert_eq!(lent.lookup(MidiChannel::of(0), cc(74)), None);
        assert_eq!(
            lent.lookup(MidiChannel::of(2), cc(1)),
            Some(ParamId::new(2))
        );
    }
}
