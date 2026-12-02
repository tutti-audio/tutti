# Extension `tutti.ext.vst3.units`

Status: draft. Short name: `ext-vst3-units`. Format: VST3 (`IUnitInfo`, `IUnitHandler`,
`IUnitHandler2`, `IProgramListData`, `IUnitData`; ivstunits.h). The unit tree is a tree of
parameter groups (`params.model#4`) and a program list is a preset list (`state.presets#1`);
both are placed. This extension carries what no other format has: the selected unit, the
relation of a bus and a MIDI channel to a unit, and the data of one program or one unit.
AU and VST2 have programs but no units; CLAP has no unit (`state` §6, `params` §8). Promoted
if a second format has multitimbral parts.

## 1. Model

```wit
// on a VST3 instance whose controller answers IUnitInfo:
//   vst3-units: func() -> result<units, absent>
resource units {
  selected: func() -> group-id;                       // reading
  select: func(unit: group-id);                       // a level, wanted and applied
  unit-of: func(direction: direction, bus: u32, channel: option<midi-channel>)
             -> option<group-id>;                     // `direction` of `ports.model#1`
  program-data: func(list: u32, program: u32) -> future<result<list<u8>, ask-error>>;
  set-program-data: func(list: u32, program: u32, data: list<u8>) -> future<result<_, ask-error>>;
  unit-data: func(unit: group-id) -> future<result<list<u8>, ask-error>>;
  set-unit-data: func(unit: group-id, data: list<u8>) -> future<result<_, ask-error>>;
}
```

1. The facet is offered when the controller answers `IUnitInfo` (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-units.model#1`
2. The root unit is unit 0 and is the component itself; each unit references at most one
   program list, and that reference never changes; a unit using a list has one program of it
   selected. (ivstunits.h) `ext-vst3-units.model#2`
3. `selected` is a reading with two writers: the plugin, when its editor selects a module
   (`notifyUnitSelection`, a level, latest wins), and the app through `select`, a level
   with wanted and applied; applied after `selectUnit` returns on `main`. A plugin that
   answers `kResultFalse` declines: `fund.level-declined`. (ivstunits.h) `ext-vst3-units.model#3`
4. `unit-of` answers from the host's record, read at load and again after the plugin raises
   `notifyUnitByBusChange`: the unit that relates unambiguously to a bus, and for an event
   bus to a MIDI channel, or none. It is mainly to learn which unit a MIDI input channel
   plays. (ivstunits.h) `ext-vst3-units.model#4`
5. A program's data and a unit's data are the plugin's bytes, opaque to the host
   (`fund.state#1`); each is asked or given through an answer filled later. A list or unit
   that does not support data (`programDataSupported`, `unitDataSupported`) answers
   *declined*. (ivstunits.h) `ext-vst3-units.model#5`

## 2. Operations and notices

```
tags: [app -> host, main]          // every operation (header: initialised or connected)
      [plugin -> host, main]       // notifyUnitSelection, notifyProgramListChange,
                                   //   notifyUnitByBusChange
```
1. `select`, `program-data` and the others are made on `main` and are answers or levels as
   stated; none waits (`fund.wait#1`). `ext-vst3-units.op#1`
2. A destination for a preset data stream: `setUnitProgramData(id, index, stream)` addresses
   a program of a list where the component has program list data, and a unit, with an index
   below 0, where it has unit data; `set-program-data` and `set-unit-data` are the two
   forms. (ivstunits.h) `ext-vst3-units.op#2`
3. `notifyUnitSelection(unit)` sets the record and raises `ext-vst3-units.selected`,
   coalesced to the latest. `ext-vst3-units.op#3`
4. `notifyProgramListChange(list, index)` says the plugin changed a program list (a rename,
   a load, pitch names): the host invalidates what it listed of the one program of that list at the
   index, or of every program of that list when the index is -1 (`kAllProgramInvalid`), and raises
   `ext-vst3-units.program-list-changed`. This is the fact of `state` §6, row "plugin
   changed preset"; the neutral notice replaces this one when `state` places the row.
   (ivstunits.h) `ext-vst3-units.op#4`
5. `notifyUnitByBusChange()` makes the host read `unit-of` again and raise
   `ext-vst3-units.bus-map-changed`, coalesced. (ivstunits.h) `ext-vst3-units.op#5`
6. A call that arrives off `main` is kept, since it only records (`fund.context#9`), and is
   counted in `fund.off-context-calls`. The notices are carried as `fund.notice#3` says:
   levels coalesce, the rest are bounded and what overflows is counted in
   `fund.notices-dropped`. `ext-vst3-units.op#6`

## 3. Format obligations

1. After a bus-to-unit change the host asks `getUnitByBus` again. (ivstunits.h)
   `ext-vst3-units.vst3#1`
2. A change of a program list's names or pitch names is told by the plugin to the host with
   `notifyProgramListChange`. (ivstunits.h) `ext-vst3-units.vst3#2`

*Ambiguous or silent.*
1. The result of `getUnitByBus` when the relation is ambiguous: the header gives no result
   code for it. `kResultFalse` is taken as none. (practice, not in the header)
   `ext-vst3-units.amb#1`
2. Whether the unit selected by the plugin is told back to the plugin (`selectUnit`): the
   host does not echo the plugin's own selection. (practice, not in the header)
   `ext-vst3-units.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the data crosses as answers, the notices as
   readings. `ext-vst3-units.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-units.notice#1` | `ext-vst3-units.selected` | the plugin selected a unit (`op#3`); carries it | coalesced level |
| `ext-vst3-units.notice#2` | `ext-vst3-units.program-list-changed` | the plugin changed a program list (`op#4`); carries the list and the index or all | ordered |
| `ext-vst3-units.notice#3` | `ext-vst3-units.bus-map-changed` | the plugin changed the bus-unit relation (`op#5`) | coalesced level |

This extension has no counter of its own.

## 6. Differences from the code today

- Wired to the format host's queue only: `IUnitHandler` and `IUnitHandler2` are implemented
  on the component handler, each call queued as a `UnitEvent` with the plugin's edits and
  progress (capacity 512, the newest dropped and counted). Nothing above the format host
  reads one: every reader of the queue (`take_reported_edits`, the editor's drain, the
  server's `discard_notifications`) drops unit news after popping it, so no notice reaches
  the app.
- Bound, unused: `selected_unit`, `select_unit`, `unit_by_bus` are in the format crate and
  the format host (`select_unit` and `unit_by_bus` on `Vst3Loaded`).
- Absent: `IProgramListData`, `IUnitData` and `setUnitProgramData`.
