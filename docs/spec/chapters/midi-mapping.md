# MIDI mapping and learn

Status: draft. Chapter short name: `midimap`.
Plugin-side learn is in the extensions `tutti.ext.vst3.midi-learn` and
`tutti.ext.au.hot-map`; handing entries to a unit's own table is
`tutti.ext.au.parameter-midi-mapping`. Extensions named: those three.

## 1. Model

```wit
variant midi-source { control-change(u7), channel-pressure, pitch-bend, program-change, poly-pressure }
record midi-assignment { channel: option<midi-channel>, source: midi-source, param: param-id }
```

1. A **declared table** is the plugin's own list of assignments. VST3 and AU declare one;
   CLAP and VST2 cannot (`not-expressible`). `midimap.model#1`
2. The **app's map** is the app's list of assignments for one instance. It is a level the
   app owns: wanted on the host's side, saved with the session, replayed after a reload.
   `midimap.model#2`
3. For one (channel, source), an app assignment wins over a declared one; an assignment
   naming a channel wins over an any-channel one on that channel. `midimap.model#3`
4. The app's map names only parameters the instance declares and holds at most one
   assignment per (channel, source); anything else is refused at the write, by name.
   `midimap.model#4`

## 2. Operations

### midimap.declared — read the plugin's declared table   [draft]

```
tags:        [app -> host, control]
signature:   declared(plugin: borrow<plugin>) -> result<midi-table, absent>
capability:  midi-table (instance; learned at load; changes: notice midimap.changed)
```
1. Answers the table the host last read from the plugin; never asks the plugin.
   `midimap.declared#1`

### midimap.set — write the app's map   [draft]

```
tags:        [app -> host, control]
signature:   set(plugin: borrow<plugin>, map: list<midi-assignment>) -> result<_, map-error>
capability:  none (every instance, every format)
```
control:
1. If an assignment names a parameter the instance does not declare, or two name the same
   (channel, source), refuse with the named error; nothing changes. `midimap.set#1`
2. Record the map as wanted (it replaces the whole map; an empty map removes it).
   `midimap.set#2`
3. Publish the effective table (declared table where the host applies it, plus the app's
   map) to the instance's processor holder. `midimap.set#3`
audio:
4. At the head of the next block, take the new table; publish applied (`fund.wanted#3`).
   `midimap.set#4`
control:
5. While no block runs (the instance is not `processing`), the map is applied at once:
   there is no block to wait for. `midimap.set#5`

A read of the map answers `applied` or `pending(wanted, applied)` (`fund.wanted#1`).

### midimap.translate — apply the effective table to incoming MIDI   [draft]

```
tags: [host -> plugin, audio & processing]
```
1. A message a table row maps becomes a parameter change at the message's frame, scaled to
   the parameter's normalized range (pitch bend: -1..1 to 0..1; centre preserved), and is
   removed from the MIDI the plugin receives. `midimap.translate#1`
2. An unmapped message passes through unchanged. `midimap.translate#2`
3. A row the host cannot translate (program change, poly pressure) is counted in
   `midimap.untranslatable`, and the message passes through. `midimap.translate#3`
4. The host translates the app's map for every format. It translates a declared table
   only where the format leaves that to the host (mapping row). `midimap.translate#4`

### midimap.learn — capture the next message for a parameter   [draft]

```
tags:        [app -> host, control]
signature:   learn(plugin: borrow<plugin>, param: param-id)
               -> future<result<option<midi-assignment>, learn-error>>
capability:  none (the host captures; every format)
```
1. If the parameter is not declared, refuse by name. `midimap.learn#1`
2. The next mappable message arriving for the instance completes the answer with the
   proposed assignment (`some`); the message itself still reaches the plugin (or its mapping)
   as usual. `midimap.learn#2`
3. A new learn replaces an outstanding one, which completes with none (a cancelled learn
   is not an error); releasing the answer cancels it. `midimap.learn#3`
4. The app accepts a proposal by writing it into its map (`midimap.set`); learn never
   changes the map itself. `midimap.learn#4`

## 3. Notices

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `midimap.notice#1` | `midimap.changed` | the declared table changed (VST3 `kMidiCCAssignmentChanged`, AU property listener); the app reads the new table with `midimap.declared` | coalesced level (`fund.notice#3`) |

## 4. Hosting

1. The map and the translation run in the plugin's node, on the app's side, in both
   hostings: the app's map does not cross the process edge. A translated message reaches
   the processor, in or out of process, as a parameter point with the block's other
   points. A learn capture completes where the node runs. No operation needs a round-trip
   to the plugin. `midimap.hosting#1`

## 5. Format mapping

| statement | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| declared table (#model1) | N/A (no MIDI mapping call in `clap/`) | Mapped `IMidiMapping::getMidiControllerAssignment` | Mapped `kAudioUnitProperty_AllParameterMIDIMappings` | N/A (no mapping call in aeffect.h, aeffectx.h) |
| who applies a declared table | N/A (no declared table, row above) | host (`IMidiMapping`: "the host will transform incoming MIDI controller data") | the unit (a MIDI unit); for an effect unit the table is a recommendation the host applies (AudioUnitProperties.h) | N/A (no declared table, row above) |
| app's map translated by the host | Mapped | Mapped | Mapped (not written into the unit) | Mapped |
| change notice | N/A (no declared table, row above) | Mapped `kMidiCCAssignmentChanged` | **Missing** listener on `AllParameterMIDIMappings` (property 41) for an added or removed mapping; a hot mapping is announced on `HotMapParameterMIDIMapping` (property 44) only: the host reads it, raises `midimap.changed`, then writes NULL to it (`ext-au-hot-map#3`) | N/A (no declared table, row above) |
| write entries into the unit's own table | N/A (no declared table, row above) | N/A (`IMidiMapping` has a read call only, ivsteditcontroller.h) | **Missing** `tutti.ext.au.parameter-midi-mapping` (`AddParameterMIDIMapping`, `RemoveParameterMIDIMapping`); the app's map above stays the host's | N/A (no table of the plugin's own to write into, rows above) |
| MIDI 2.0 mapping | N/A (no mapping call in `clap/`) | **Missing** `IMidiMapping2` | N/A (`AUParameterMIDIMapping` carries a MIDI 1.0 status byte, AudioUnitProperties.h) | N/A (no mapping call in aeffect.h, aeffectx.h) |

## 6. Format obligations

No format states an obligation of the host here beyond the neutral statements.

## 7. Format text is ambiguous or silent

No format text is ambiguous or silent on a point this chapter decides.

## 8. Counters

| id | counter | counts |
|---|---|---|
| `midimap.counter#1` | `midimap.untranslatable` | messages a row maps that the host cannot translate |

## 9. Differences from the code today

- AU: app entries are written into the unit (`MidiMapApplied::Plugin`, `AppMap`); goes.
- AU: no listener is installed on `AllParameterMIDIMappings` (41) or
  `HotMapParameterMIDIMapping` (44), so `midimap.changed` is never raised for an AU
  (`midimap.notice#1`, `ext-au-hot-map#3`).
- VST3: the plugin's own learn forwards only while the app has armed it
  (`ext-vst3-midi-learn#2`).
- `set_app_midi_map` and `arm_plugin_midi_learn` block; out-of-process errors collapse to
  `Host`/`Lost`. Both become non-blocking with causes kept.
- App-side learn does not exist.
- The session discards `MidiMapApplied`; the read becomes applied/pending.
