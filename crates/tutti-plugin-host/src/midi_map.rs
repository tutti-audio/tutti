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
//! naming one is not translatable and is left out of the table; each such message
//! on a channel an entry names is counted
//! ([`MidiTranslation::untranslatable`]) when the node walks it in a block its
//! plugin ran (a block with no Processor loses the message, which the block
//! losses count), and the message itself reaches the plugin as MIDI. Only UMP
//! Group 0 maps, as the declared table is the plugin's answer for its first event
//! bus.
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
//!
//! # Applied
//!
//! A write is a [`Generation`] ([`MidiTranslation::write_app`]) and the table
//! compiled for it carries it. The node publishes the generation of the table it
//! lent after its walk of a block that a processor took
//! ([`MidiTranslator::publish`]), so
//! [`applied`](MidiTranslation::applied) answers what the node has taken: the
//! write's table was read by a block, not that the plugin was called with its
//! points (a chunked processor ships a piece's points when its chunk completes).
//! A block with no processor loses its points and leaves the write unapplied. A
//! node built over the translation has a watch of its own, which reads 0 until
//! its first block; the translation follows it from
//! [`install`](MidiTranslation::install), the node's entering service, so a
//! node that is built and dropped changes no reading. The control side keeps the entries of each write the watch
//! has not passed; while no block runs they grow with the writes.

use std::sync::Arc;
use tutti_derive::OpaqueDebug;

use tutti_midi_protocol::channel_voice;
use tutti_plugin_types::{
    MidiAssignment, MidiMapApplied, MidiSource, PluginWiring, unshadowed_declared,
};
use tutti_rt::{
    Generation, GenerationPublisher, GenerationWatch, Loan, Mutex, Publisher, Reader, Tally,
    TallyWriter, generation_watch, tally,
};
use tutti_ump::{Address, MidiChannel, MidiGroup, U7, Ump, Voice2};
use tutti_units::{Bipolar, Messages, Normalized, ParamId, Samples};

use crate::param_delivery::ParamDelivery;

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
    /// Per channel, whether an entry the host applies names a program change.
    program_change: [bool; CHANNELS],
    /// Per channel, whether an entry the host applies names polyphonic pressure.
    poly_pressure: [bool; CHANNELS],
    /// Whether nothing is mapped or counted: the audio side skips decoding then.
    empty: bool,
    /// The write this table was compiled for.
    generation: Generation,
}

/// The channels of a table.
const CHANNELS: usize = MidiChannel::COUNT as usize;

/// What a message is to a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// Mapped: a point is written and the message is left out of the plugin's MIDI.
    Mapped,
    /// A program change or polyphonic pressure an entry names, which the host
    /// cannot translate: the message reaches the plugin.
    Untranslatable,
    /// Not mapped: the message reaches the plugin.
    Unmapped,
}

impl MidiTable {
    /// A table that maps nothing. Allocates: control side.
    fn empty(generation: Generation) -> Self {
        Self {
            slots: vec![None; CHANNELS * SOURCES].into(),
            program_change: [false; CHANNELS],
            poly_pressure: [false; CHANNELS],
            empty: true,
            generation,
        }
    }

    /// The write this table was compiled for.
    pub(crate) fn generation(&self) -> Generation {
        self.generation
    }

    /// The one table of the declared entries and the app's, for the write
    /// `generation`. An entry the host applies that names a program change or
    /// polyphonic pressure has no row: the table records its channels, so a
    /// message of that kind is counted ([`Taken::Untranslatable`]).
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
        generation: Generation,
    ) -> Self {
        let by_unit = declared_applied == MidiMapApplied::Plugin;
        let mut table = Self::empty(generation);
        let mut unit_rows = vec![false; table.slots.len()];
        for any_channel in [true, false] {
            let entries = unshadowed_declared(declared, app)
                .map(|entry| (entry, by_unit))
                .chain(app.iter().map(|entry| (*entry, false)))
                .filter(|(entry, _)| entry.channel.is_none() == any_channel);
            for (entry, unit_applies) in entries {
                for channel in MidiChannel::all() {
                    if entry.channel.is_some_and(|only| only != channel) {
                        continue;
                    }
                    if let Some(i) = index(channel, entry.source) {
                        table.slots[i] = Some(entry.param);
                        unit_rows[i] = unit_applies;
                    } else {
                        match entry.source {
                            MidiSource::ProgramChange => {
                                table.program_change[channel.index()] = !unit_applies;
                            }
                            MidiSource::PolyPressure => {
                                table.poly_pressure[channel.index()] = !unit_applies;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        for (slot, unit_row) in table.slots.iter_mut().zip(unit_rows) {
            if unit_row {
                *slot = None;
            }
        }
        table.empty = table.slots.iter().all(Option::is_none)
            && !table.program_change.contains(&true)
            && !table.poly_pressure.contains(&true);
        table
    }

    /// The parameter `source` on `channel` drives.
    fn lookup(&self, channel: MidiChannel, source: MidiSource) -> Option<ParamId> {
        self.slots[index(channel, source)?]
    }

    /// Takes `ump` into `params` when the map names its controller: a point at
    /// chunk frame `frame` of a chunk of `chunk` frames (a frame outside it is
    /// skipped and counted by the delivery), answered [`Mapped`](Taken::Mapped) for the caller to
    /// leave the message out of the plugin's MIDI. A message nothing maps changes
    /// nothing and is [`Unmapped`](Taken::Unmapped), or
    /// [`Untranslatable`](Taken::Untranslatable) when an entry names its kind on
    /// its channel. Allocation-free.
    pub(crate) fn take(
        &self,
        params: &mut ParamDelivery,
        frame: usize,
        chunk: Samples,
        ump: Ump,
    ) -> Taken {
        if self.empty {
            return Taken::Unmapped;
        }
        let Some((Address { group, channel }, voice)) = channel_voice(ump) else {
            return Taken::Unmapped;
        };
        if group != MidiGroup::FIRST {
            return Taken::Unmapped;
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
            Voice2::ProgramChange { .. } if self.program_change[channel.index()] => {
                return Taken::Untranslatable;
            }
            Voice2::PolyPressure { .. } if self.poly_pressure[channel.index()] => {
                return Taken::Untranslatable;
            }
            _ => return Taken::Unmapped,
        };
        let Some(param) = self.lookup(channel, source) else {
            return Taken::Unmapped;
        };
        // A parameter the plugin does not list refuses the point, counted by
        // the delivery; the message was mapped all the same.
        if let Some(at) = params.chunk_offset(frame, chunk) {
            params.point(param, at, value.get());
        }
        Taken::Mapped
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
    /// The generation of the last write of `app`.
    generation: Generation,
    /// The entries of the writes before the last, newest last, from the newest
    /// one `watch` has reached: what the node has taken while a later write is
    /// not yet. It grows with each write until a block of an installed node
    /// runs and `watch` reaches one.
    earlier: Vec<(Generation, Vec<MidiAssignment>)>,
    /// What the node being served has published.
    watch: GenerationWatch,
    /// The watch of the node built last, which `watch` becomes at
    /// [`MidiTranslation::install`].
    built: Option<GenerationWatch>,
}

struct Shared {
    state: Mutex<State>,
    cell: Publisher<MidiTable>,
    /// The messages the host could not translate, across the nodes built over
    /// the translation.
    untranslatable: Tally<Messages>,
}

/// The control side of a plugin node's controller map: what the plugin
/// declares and what the app entered, compiled into one table and published to
/// the node's translator. Cheap to clone; every clone is the same map.
#[derive(Clone, OpaqueDebug)]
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

impl MidiTranslation {
    /// A translation over the table `wiring` declares, translated from the first
    /// block when the host applies it, with no app entries. Allocates.
    #[must_use]
    pub fn new(wiring: &PluginWiring) -> Self {
        let (_, watch) = generation_watch();
        let state = State {
            declared: wiring.assignments.clone(),
            declared_applied: wiring.assignments_applied,
            app: Vec::new(),
            generation: Generation::new(0),
            earlier: Vec::new(),
            watch,
            built: None,
        };
        let table = Self::compile(&state);
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                cell: Publisher::new(table),
                untranslatable: tally(),
            }),
        }
    }

    /// The node's end: the one reader of the published table, the publisher of
    /// what it has taken and a writer of the untranslatable count. Its watch
    /// waits for [`install`](Self::install): the node before it keeps the
    /// reading until then. Control side, where the node is built.
    pub(crate) fn translator(&self) -> MidiTranslator {
        let (applied, watch) = generation_watch();
        self.shared.state.lock().built = Some(watch);
        MidiTranslator {
            reader: self.shared.cell.reader(),
            applied,
            untranslatable: self.shared.untranslatable.writer(),
        }
    }

    /// Makes [`applied`](Self::applied) follow the node built last, which has
    /// published nothing yet: every write reads pending until its first block.
    /// Call it where that node replaces the one before it (the node a host puts
    /// in service, a successor once its swap is committed), never for a node
    /// that is built and dropped. Does nothing when no node was built since
    /// the last call. Control side.
    pub fn install(&self) {
        let mut state = self.shared.state.lock();
        if let Some(watch) = state.built.take() {
            state.watch = watch;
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
    /// control thread may be. The [`Generation`] is the write's:
    /// [`applied`](Self::applied) reaches it once a block took the table.
    pub fn write_app(&self, app: &[MidiAssignment]) -> Generation {
        let mut state = self.shared.state.lock();
        let reached = state.watch.get();
        let before = (
            state.generation,
            std::mem::replace(&mut state.app, app.to_vec()),
        );
        state.earlier.push(before);
        if let Some(at) = state
            .earlier
            .iter()
            .rposition(|(written, _)| reached.has_reached(*written))
        {
            state.earlier.drain(..at);
        }
        state.generation = Generation::new(state.generation.get().wrapping_add(1));
        self.publish(&mut state);
        state.generation
    }

    /// The last write the node being served has taken, and the app's entries as
    /// of it: the entries of the newest write that generation has reached, none
    /// before the node's first block. A write is applied once the generation
    /// [has reached](Generation::has_reached) its own. Applied means the table
    /// was read by a block a processor took, not that the plugin was called with
    /// its points.
    #[must_use]
    pub fn applied(&self) -> (Generation, Vec<MidiAssignment>) {
        let state = self.shared.state.lock();
        let reached = state.watch.get();
        let entries = if reached.has_reached(state.generation) {
            state.app.clone()
        } else {
            state
                .earlier
                .iter()
                .rfind(|(written, _)| reached.has_reached(*written))
                .map(|(_, entries)| entries.clone())
                .unwrap_or_default()
        };
        (reached, entries)
    }

    /// The messages the map names that the host cannot translate (a program
    /// change or polyphonic pressure on a channel an entry the host applies
    /// names it for), counted once per message, across the nodes built over the
    /// translation, when the node walks it in a block its plugin ran. The
    /// message reaches the plugin as MIDI.
    #[must_use]
    pub fn untranslatable(&self) -> Messages {
        self.shared.untranslatable.get()
    }

    /// The app's entries, as last written: what a fork of the node replays.
    #[must_use]
    pub fn app(&self) -> Vec<MidiAssignment> {
        self.shared.state.lock().app.clone()
    }

    fn compile(state: &State) -> MidiTable {
        MidiTable::effective(
            &state.declared,
            state.declared_applied,
            &state.app,
            state.generation,
        )
    }

    fn publish(&self, state: &mut State) {
        self.shared.cell.publish(Self::compile(state));
    }
}

/// The audio side of the map, held by the node: the reader of the published
/// table, the publisher of the write it has taken and the writer of the
/// untranslatable count.
pub(crate) struct MidiTranslator {
    reader: Reader<MidiTable>,
    applied: GenerationPublisher,
    untranslatable: TallyWriter<Messages>,
}

impl MidiTranslator {
    /// The table as published now, for one block or one piece of it. Drop the
    /// lent table before the call returns.
    pub(crate) fn lend(&mut self) -> Lent<'_> {
        Lent {
            table: self.reader.lend(),
            untranslatable: Messages::ZERO,
        }
    }

    /// Tells the control side the node has taken the table of write `generation`.
    /// Call after the walk of a block a processor took. Wait-free.
    pub(crate) fn publish(&mut self, generation: Generation) {
        self.applied.publish(generation);
    }

    /// Counts the messages of a walk the plugin ran its block over. Wait-free.
    pub(crate) fn count(&self, untranslatable: Messages) {
        self.untranslatable.add(untranslatable);
    }
}

/// The table lent for a walk, tallying the messages it cannot translate.
pub(crate) struct Lent<'a> {
    table: Loan<'a, MidiTable>,
    untranslatable: Messages,
}

/// What a walk found: the write of the table it lent, and the messages that table
/// cannot translate. The node reports both once the plugin has run the block.
#[derive(Clone, Copy)]
pub(crate) struct Walked {
    pub(crate) generation: Generation,
    pub(crate) untranslatable: Messages,
}

impl Lent<'_> {
    /// [`MidiTable::take`], tallying an untranslatable message for
    /// [`finish`](Self::finish): `true` when the message is mapped and left out of
    /// the plugin's MIDI. Allocation-free.
    pub(crate) fn take(
        &mut self,
        params: &mut ParamDelivery,
        frame: usize,
        chunk: Samples,
        ump: Ump,
    ) -> bool {
        match self.table.take(params, frame, chunk, ump) {
            Taken::Mapped => true,
            Taken::Untranslatable => {
                self.untranslatable += Messages::new(1);
                false
            }
            Taken::Unmapped => false,
        }
    }

    /// Ends the walk, releasing the table: what it found.
    pub(crate) fn finish(self) -> Walked {
        Walked {
            generation: self.table.generation(),
            untranslatable: self.untranslatable,
        }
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
        MidiTable::effective(declared, applied, app, Generation::new(0))
    }

    fn table(declared: &[MidiAssignment], app: &[MidiAssignment]) -> MidiTable {
        MidiTable::effective(declared, MidiMapApplied::Host, app, Generation::new(0))
    }

    /// The chunk length the tests' delivery is prepared for.
    const CHUNK: Samples = Samples::new(256);

    /// A delivery with parameters 1 and 2, closed, and its counters.
    fn delivery() -> (ParamDelivery, Arc<DeliveryCounters>) {
        let counters = Arc::new(DeliveryCounters::default());
        let mut d =
            ParamDelivery::closed([ParamId::new(1), ParamId::new(2)], Arc::clone(&counters));
        d.prepare(CHUNK.get());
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

    /// Whether `t` maps `ump`, as the node leaves it out of the plugin's MIDI.
    fn mapped(t: &MidiTable, d: &mut ParamDelivery, frame: usize, ump: Ump) -> bool {
        t.take(d, frame, CHUNK, ump) == Taken::Mapped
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

    /// **A program change or polyphonic pressure the app names is counted once per
    /// message, and passes through**: a program change on a channel an entry names
    /// it for, polyphonic pressure likewise, and a table of only such an entry is
    /// not empty. A mapped controller, an unmapped message, another channel and
    /// another group count nothing.
    ///
    /// Spec: tutti.midimap.translate#3
    #[test]
    fn a_program_change_or_poly_pressure_the_app_names_is_counted_per_message() {
        let t = table(
            &[],
            &[
                assign(None, MidiSource::ProgramChange, 1),
                assign(Some(2), MidiSource::PolyPressure, 1),
                assign(Some(2), cc(7), 2),
            ],
        );
        let (mut d, _) = delivery();
        let program =
            |channel| tutti_fixtures::midi::program_change(MidiChannel::of(channel), 5, None);
        let poly = |channel| tutti_fixtures::midi::poly_pressure(MidiChannel::of(channel), 60, 1);
        assert_eq!(t.take(&mut d, 0, CHUNK, program(9)), Taken::Untranslatable);
        assert_eq!(t.take(&mut d, 0, CHUNK, poly(2)), Taken::Untranslatable);
        assert_eq!(t.take(&mut d, 0, CHUNK, poly(3)), Taken::Unmapped);
        let cc7 = tutti_fixtures::midi::cc(MidiChannel::of(2), CCNumber::of(7), 7);
        assert_eq!(t.take(&mut d, 0, CHUNK, cc7), Taken::Mapped);
        let other_group = tutti_fixtures::midi::program_change(
            Address {
                group: MidiGroup::of(1),
                channel: MidiChannel::of(9),
            },
            5,
            None,
        );
        assert_eq!(t.take(&mut d, 0, CHUNK, other_group), Taken::Unmapped);

        let only = table(&[], &[assign(None, MidiSource::ProgramChange, 1)]);
        assert_eq!(
            only.take(&mut d, 0, CHUNK, program(0)),
            Taken::Untranslatable
        );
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
            assert!(mapped(&t, &mut d, 17, ump));
            let got = points(&d, 1);
            assert_eq!(got.len(), 1, "{value}: {got:?}");
            assert_eq!(got[0].0, at_frame(17).get());
            assert!((got[0].1 - expected).abs() < 1e-12, "{value}: {got:?}");
        }
    }

    /// **A mapped controller on a frame outside the chunk is no point**: the
    /// chunk's last frame keeps its own offset, the frame after it is skipped and
    /// counted once, and the message is mapped all the same.
    #[test]
    fn a_mapped_controller_outside_the_chunk_is_skipped_and_counted_once() {
        let t = table(&[assign(Some(0), cc(74), 1)], &[]);
        let (mut d, _) = delivery();
        let ump = ump_cc(0, CCNumber::BRIGHTNESS, 0x8000_0000);
        let last = CHUNK.get() - 1;
        assert!(mapped(&t, &mut d, last, ump));
        assert_eq!(points(&d, 1).len(), 1);
        assert_eq!(points(&d, 1)[0].0, last as u32);
        assert_eq!(d.losses().outside_chunk.get(), 0);
        assert!(mapped(&t, &mut d, CHUNK.get(), ump));
        assert_eq!(
            points(&d, 1).len(),
            1,
            "the frame past the chunk sends none"
        );
        assert_eq!(d.losses().outside_chunk.get(), 1);
    }

    /// **A MIDI 2.0 controller keeps its 32-bit word**: a word one step above the
    /// centre is told apart from the centre.
    #[test]
    fn a_midi2_controller_keeps_its_full_width() {
        let t = table(&[assign(Some(0), cc(74), 1)], &[]);
        let word = 0x8000_0001_u32;
        let (mut d, _) = delivery();
        assert!(mapped(&t, &mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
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
        assert!(mapped(&t, &mut d, 3, full));
        assert_eq!(points(&d, 1), [(at_frame(3).get(), 1.0)]);
        let centre = tutti_fixtures::midi::pitch_bend(
            MidiChannel::of(4),
            BendValue::from(U14::of(8192)).get(),
        );
        assert!(mapped(&t, &mut d, 4, centre));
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
        assert!(!mapped(&t, &mut d, 0, note));
        assert!(!mapped(&t, &mut d, 0, ump_cc(0, CCNumber::MOD_WHEEL, word)));
        assert!(!mapped(
            &t,
            &mut d,
            0,
            ump_cc(1, CCNumber::BRIGHTNESS, word)
        ));
        assert!(d.chunk().queues.is_empty(), "no point was written");
    }

    /// **A mapped parameter the plugin does not list is counted, and the
    /// message is still taken.**
    #[test]
    fn a_point_the_delivery_refuses_is_counted() {
        let t = table(&[assign(Some(0), cc(74), 99)], &[]);
        let (mut d, counters) = delivery();
        let word = ControlValue::from(U7::of(100)).get();
        assert!(mapped(&t, &mut d, 0, ump_cc(0, CCNumber::BRIGHTNESS, word)));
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
            translator.lend().table.lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(1)),
            "the declared table from the first block"
        );
        translation.write_app(&[assign(Some(0), cc(74), 2)]);
        assert_eq!(
            translator.lend().table.lookup(MidiChannel::of(0), cc(74)),
            Some(ParamId::new(2)),
            "the next lend sees the write, with no tick"
        );
        assert_eq!(translation.app(), [assign(Some(0), cc(74), 2)]);
        translation.write_app(&[]);
        assert_eq!(
            translator.lend().table.lookup(MidiChannel::of(0), cc(74)),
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
        assert!(!mapped(
            &by_unit,
            &mut d,
            0,
            ump_cc(0, CCNumber::BRIGHTNESS, word)
        ));
        assert!(d.chunk().queues.is_empty(), "the unit gets the message");
        assert!(mapped(
            &by_unit,
            &mut d,
            0,
            ump_cc(1, CCNumber::BRIGHTNESS, word)
        ));
        assert_eq!(points(&d, 2).len(), 1);
        assert!(points(&d, 1).is_empty());

        let by_host = table_applied(&declared, MidiMapApplied::Host, &app);
        let (mut d, _) = delivery();
        assert!(mapped(
            &by_host,
            &mut d,
            0,
            ump_cc(0, CCNumber::BRIGHTNESS, word)
        ));
        assert_eq!(points(&d, 1).len(), 1);
    }

    /// **A declared program change the unit applies counts nothing; the same
    /// entry from the app counts a message.**
    ///
    /// Spec: tutti.midimap.translate#3
    #[test]
    fn a_declared_program_change_the_unit_applies_is_not_counted() {
        let entry = [assign(None, MidiSource::ProgramChange, 1)];
        let program = tutti_fixtures::midi::program_change(MidiChannel::of(0), 5, None);
        let (mut d, _) = delivery();
        let by_unit = table_applied(&entry, MidiMapApplied::Plugin, &[]);
        assert_eq!(by_unit.take(&mut d, 0, CHUNK, program), Taken::Unmapped);
        let by_host = table_applied(&entry, MidiMapApplied::Host, &[]);
        assert_eq!(
            by_host.take(&mut d, 0, CHUNK, program),
            Taken::Untranslatable
        );
        let by_app = table_applied(&[], MidiMapApplied::Plugin, &entry);
        assert_eq!(
            by_app.take(&mut d, 0, CHUNK, program),
            Taken::Untranslatable
        );
        let on_two = [assign(Some(2), MidiSource::ProgramChange, 1)];
        let on_any = [assign(None, MidiSource::ProgramChange, 2)];
        let both = table_applied(&on_two, MidiMapApplied::Plugin, &on_any);
        let two = tutti_fixtures::midi::program_change(MidiChannel::of(2), 5, None);
        assert_eq!(
            both.take(&mut d, 0, CHUNK, two),
            Taken::Unmapped,
            "the unit's channel entry wins"
        );
        assert_eq!(both.take(&mut d, 0, CHUNK, program), Taken::Untranslatable);
    }

    /// **A write is applied once the node's published generation reaches it, and
    /// reads the entries of the last write the node took until then**: a second
    /// write before a block supersedes the first, a declared re-read keeps the
    /// mark, and a node built later reads 0 until its first block.
    ///
    /// Spec: tutti.midimap.set#4
    #[test]
    fn a_write_is_applied_once_the_node_publishes_its_generation() {
        let translation = MidiTranslation::new(&PluginWiring::default());
        let mut translator = translation.translator();
        translation.install();
        let (reached, entries) = translation.applied();
        assert!(reached.has_reached(Generation::new(0)) && entries.is_empty());

        let first = [assign(Some(0), cc(1), 1)];
        let second = [assign(Some(0), cc(2), 2)];
        let one = translation.write_app(&first);
        assert!(!translation.applied().0.has_reached(one), "no block ran");
        let two = translation.write_app(&second);
        assert!(translation.applied().1.is_empty());

        let written = translator.lend().finish().generation;
        assert_eq!(written, two, "a block reads the newest table");
        translator.publish(written);
        let (reached, entries) = translation.applied();
        assert!(reached.has_reached(one) && reached.has_reached(two));
        assert_eq!(entries, second, "the first write was superseded");

        translation.declare(&PluginWiring::default());
        let (reached, entries) = translation.applied();
        assert!(
            reached.has_reached(two),
            "a declared re-read keeps the mark"
        );
        assert_eq!(entries, second);

        let three = translation.write_app(&first);
        assert!(!translation.applied().0.has_reached(three));
        assert_eq!(
            translation.applied().1,
            second,
            "the node still has the old table"
        );

        // A successor that is built and dropped changes no reading.
        drop(translation.translator());
        let walked = translator.lend().finish();
        translator.publish(walked.generation);
        let (reached, entries) = translation.applied();
        assert!(
            reached.has_reached(three),
            "the node in service still reads"
        );
        assert_eq!(entries, first, "and names the map it applies");

        // A successor that is installed starts pending until its first block.
        let four = translation.write_app(&second);
        let mut successor = translation.translator();
        assert!(
            !translation.applied().0.has_reached(four),
            "the node in service has not taken the write"
        );
        let walked = translator.lend().finish();
        translator.publish(walked.generation);
        assert!(
            translation.applied().0.has_reached(four),
            "built, not yet installed"
        );
        assert_eq!(translation.applied().1, second);
        translation.install();
        let (reached, entries) = translation.applied();
        assert!(!reached.has_reached(four), "pending until its first block");
        assert!(entries.is_empty());
        let walked = successor.lend().finish();
        successor.publish(walked.generation);
        assert_eq!(translation.applied().1, second);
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
        assert_eq!(lent.table.lookup(MidiChannel::of(0), cc(74)), None);
        assert_eq!(
            lent.table.lookup(MidiChannel::of(2), cc(1)),
            Some(ParamId::new(2))
        );
    }
}
