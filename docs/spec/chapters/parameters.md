# Parameters and gestures

Status: draft. Chapter short name: `params`.
One-format parts are extensions: `tutti.ext.clap.per-note-params` (the
per-note automatable flags `IS_AUTOMATABLE_PER_NOTE_ID`, `_PER_KEY`, `_PER_CHANNEL`,
`_PER_PORT` and the modulatable flags `IS_MODULATABLE_PER_NOTE_ID`, `_PER_KEY`,
`_PER_CHANNEL`, `_PER_PORT`), `tutti.ext.clap.remote-controls`,
`tutti.ext.clap.param-indication` (mapping, colour), `tutti.ext.vst3.function-roles`,
`tutti.ext.vst3.param-remap`, `tutti.ext.vst2.param-properties`.

## 1. Model

```wit
record param-info {
  id: param-id, name: string, short-name: option<string>, unit-text: string,
  default: normalized, steps: steps, group: option<group-id>,
  automatable: flag, read-only: flag, hidden: flag, wraps: flag,
  modulatable: flag, needs-processing: flag,
}
enum flag { yes, no, not-reported }
variant steps { unknown, continuous, toggle, stepped(u32) }
record param-reading { base: normalized, pending: bool, played: option<normalized> }
variant edit { begin(param-id), change(change), end(param-id) }
record change { id: param-id, value: normalized, recorded: bool }
enum automation-state { none, present, playing, recording, overriding }
```

1. A parameter's value is normalized, 0 to 1, in the host's own precision. A plain value
   or a text for display is the plugin's conversion, asked of the plugin. Where the
   format takes plain values and leaves normalization to the host (CLAP, AU, VST2 with an
   integer range), the declared range is the one map: it rounds a stepped parameter to
   its nearest step and holds the value to the range, and the delivery mapping and a
   typed read or write use it; no other party computes a plain value. A format whose
   normalization is the plugin's (VST3) has no such map, and a typed target of it is
   refused at the call. `params.model#1`
2. A parameter has a **base** and an **offset**. The base is the value every rule of
   wanted and applied, reading, reporting and saving speaks of. The offset is zero when
   nothing modulates. `params.model#2`
3. A flag the format does not report is `not-reported`, never `no`. `params.model#3`
4. Groups form a tree; a format with flat groups gives a tree one level deep.
   `params.model#4`
5. What the host wanted survives a format's narrower precision: a report equal to the
   narrowing of what the host delivered is an echo, not a change, in every format.
   `params.model#5`

## 2. Reading

### params.list, params.read   [draft]
```
tags: [app -> host, any]
```
1. Both answer from the host's record and ask the plugin nothing. `params.read#1`
2. `base` is wanted, else the last value the plugin reported (`fund.wanted#1`);
   `pending` says the base is not yet applied; `played` is base plus offset as last
   delivered, where the host delivered one. `params.read#2`
3. Between a plugin's own change and its report, a read answers the older value. A host
   write made in that window may replace the plugin's change; that is not an error.
   `params.read#3`

### params.to-text, params.parse, params.to-plain, params.from-plain   [draft]
```
tags:      [app -> host, control]
signature: to-text(plugin: borrow<plugin>, id: param-id, value: normalized)
               -> future<result<string, ask-error>>
           parse(plugin: borrow<plugin>, id: param-id, text: string)
               -> future<result<normalized, ask-error>>
           to-plain(plugin: borrow<plugin>, id: param-id, value: normalized)
               -> future<result<f64, ask-error>>       // the plugin's own plain value
           from-plain(plugin: borrow<plugin>, id: param-id, plain: f64)
               -> future<result<normalized, ask-error>>
           set-from-text(plugin: borrow<plugin>, id: param-id, text: string)
               -> future<result<_, ask-error>>
```
1. Pure: they change no value, except `set-from-text`. `parse` is a facet, absent
   (`not-expressible`) where the format's only parse writes (VST2). `params.text#1`
2. `set-from-text` exists in every format: a parse where the format has a pure one, then
   a write; the format's writing parse otherwise. `params.text#2`
3. Releasing the answer of any of these changes nothing. `params.text#3`

## 3. Host writes

### params.set   [draft]
```
tags:      [app -> host, any]
signature: set(plugin: borrow<plugin>, id: param-id, value: normalized) -> result<_, write-error>
```
1. Sets the base: a level, latest per parameter, never waiting (`fund.wanted#2`).
   Refused by name for an undeclared or read-only parameter. `params.set#1`
2. A parameter that takes writes only while processing (`needs-processing`) holds the
   write as pending until a block runs while the instance is active; in `loaded` the write
   follows `fund.wanted#9`. `params.set#2`

### params.deliver   [draft]
```
tags: [host -> plugin, audio & processing]
```
1. A block's input per parameter is its base (a level, or timed points and ramps from an
   automation source) and its offset (timed, from a modulation source). The sources hand
   them over separately. The base a read answers is the level; running automation
   overrides what is delivered. `params.deliver#1`
2. A modulatable parameter is given the base as its value and the offset as modulation.
   Any other parameter is given the sum as its value. A declared range on a modulated
   parameter bounds the played value: delivery holds the sum to that range (0..1 where
   none is declared), and for a parameter the plugin sums itself (base plus offset)
   delivery bounds the offset to [lo - base, hi - base] around the base.
   `params.deliver#2`
3. Only changes are sent, compared with what was last delivered, never with the plugin's
   own value. `params.deliver#3`
4. Points are in frame order with the block's other events; points past the block's
   capacity are thinned, grid points before corners, and counted in
   `params.thinned-points`. `params.deliver#4`
5. What a carrier refuses is owed and sent first in the next block (`fund.wanted#2`).
   `params.deliver#5`
6. While idle, a format that takes values without processing (`life` §4, idle flush) is
   given pending values on the thread holding the claim (`life.model#2`); a parameter
   that needs processing waits for a block, stated as pending. `params.deliver#6`
7. A point is a value at a frame with an optional ramp ending there. Each format takes a
   step and a ramp as the mapping rows "step" and "ramp" say. `params.deliver#7`

## 4. Plugin edits

1. A plugin's edits reach the app as one stream. A change is a level, latest per
   parameter; `begin` and `end` are commands, kept in order and never merged, and a change
   between them belongs to the gesture. The stream is bounded by a size fixed at load, with
   a reserve for `begin` and `end` that changes cannot use. A `begin` or `end` the reserve
   refuses is counted in `fund.notices-dropped` and repaired: the host supplies the `end`
   (or `begin`) that makes the app's view of the open gestures agree with the plugin's.
   `params.edit#1`
2. A reported change becomes the base. `recorded: false` marks a change the plugin asks
   not to be recorded. `params.edit#2`
3. Changes lost at a full carrier are counted in `params.edits-lost`; each parameter's
   latest value is still delivered. `params.edit#3`
4. An edit with no gesture is a change outside any gesture, not wrapped by the host.
   `params.edit#4`
5. When an instance leaves `active`, or is lost, the host ends every open gesture toward
   the app. `params.edit#5`
6. A plugin's flush output while the instance is not processing is reported as edits in
   every stage. `params.edit#6`
7. A plugin's parameter event scoped to a note, key, channel or port is not the
   parameter's base; it is reported through `tutti.ext.clap.per-note-params`.
   `params.edit#7`
8. Where the app asks for the stream, several output points of one parameter in one block
   are all reported, in order; the level is the last. `params.edit#8`

## 5. Facets

- `host-gestures` (VST3 `IEditControllerHostEditing`, AU gesture notifications): the app
  tells the plugin it holds a parameter. VST3 offers it only for a parameter that is not
  automatable, not read-only and not hidden. Absent, `not-expressible`, for CLAP and VST2.
  `params.gesture#1`
- `own-bypass`: the plugin's own bypass, a level with wanted and applied. `params.bypass#1`
  It is applied as a parameter's base is (`params.set`, `fund.wanted#3`). `params.bypass#2`
- `automation-state`: per parameter, a level. `params.automation#1`
  It is applied as `params.set` is. `params.automation#2`
  VST2 and VST3 carry four states, off, read, write and read-write. The model's five
  states narrow to them: `none`, `present` and `overriding` give off; `playing` gives
  read; `recording` gives write. `params.automation#3`
  The host never gives read-write to a VST2 or VST3 plugin: the model has no state that
  means both. `params.automation#4`
- `modulation`: present where any parameter is modulatable; without it the offset still
  works (`params.deliver#2`), so the app's behaviour does not depend on it.
  `params.modulation#1`

## 6. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `params.notice#1` | `params.rescanned { values, text, info, all }` | the host has re-read what is named, before the notice is published; ends the epoch for `info` and `all` | coalesced level |
| `params.notice#2` | `params.cleared(id)` | the plugin asks that automation and modulation of a parameter be removed (CLAP `clear`) | ordered |

| id | counter | counts |
|---|---|---|
| `params.counter#1` | `params.thinned-points` | points thinned past the block's capacity (`params.deliver#4`) |
| `params.counter#2` | `params.edits-lost` | plugin changes lost at a full carrier (`params.edit#3`) |
| `params.counter#3` | `params.rescan-refused` | CLAP rescans of everything refused because the instance was active (`params.clap#6`) |

## 7. State

1. A save lists, in the state's unapplied list, the base of each parameter whose
   delivered value was a sum; a load ends on the base (`state.model#2`). `params.state#1`

## 8. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| id | `clap_id` | `ParamID` | scope, element and id; global scope Mapped, **Missing** other scopes (`params.au#2`) | index |
| value | plain min/max, normalized by the host | normalized | min/max f32, normalized by the host | 0..1 f32 |
| steps | `IS_STEPPED`, `IS_ENUM` | `stepCount`, `kIsList` | indexed, boolean units | switch, integer min/max |
| automatable, read-only, hidden | flags | `kCanAutomate`, `kIsReadOnly`, `kIsHidden` | writable/readable; automatable not-reported | `effCanBeAutomated`; others not-reported |
| wraps | `IS_PERIODIC` | `kIsWrapAround` | not-reported | not-reported |
| groups | `module` path | units tree | clumps (`HasClump`); the name by `ParameterClumpName` | category |
| short name | `name` field | `shortTitle` | `ParameterIDName` (the host asks a length; -1 asks the full name) | `shortLabel` |
| value names of a stepped parameter | `to-text` per step | `to-text` per step | `ParameterValueStrings`, every step in one read | `to-text` per step |
| text, parse | pure | pure | pure | text pure; parse writes |
| step | Mapped `PARAM_VALUE` at its frame | Mapped two points (`params.vst3#1`) | Mapped `AUParameterSet` at its frame (`params.au#5`) | Mapped `setParameter` at the piece's first frame |
| ramp | N/A (no ramp event in events.h; the points are grid points, `params.deliver#4`) | Mapped a linear section to its point | Mapped a ramped event scheduled each render for a parameter flagged `CanRamp`; any other parameter gets each point as an immediate event (`params.au#3`, `#4`, `params.deliver#7`) | N/A (no ramp call in aeffect.h; steps at the pieces) |
| base delivery | `PARAM_VALUE` events; `flush` idle | `IParameterChanges` points; `setParamNormalized` to the controller | `AUParameterSet` with the host as sender (`params.au#1`, `#5`), scheduled immediate or ramped (`AudioUnitScheduleParameters`, `params.au#3`) | `setParameter` at the piece's first frame |
| offset | `PARAM_MOD` where `IS_MODULATABLE` | summed | summed | summed |
| plugin edits | output events, gesture begin/end | `performEdit`, `beginEdit/endEdit`, output changes | event listener | `audioMasterAutomate`, begin/end |
| reports when | next block or flush | controller at once, processor next block | at once | any thread, at once |
| host gestures | N/A (no host gesture call in params.h) | Mapped | Mapped | N/A (no host gesture opcode in aeffectx.h) |
| automation state | Mapped `param-indication.set_automation` | Mapped `IAutomationState`, global, derived; four states (`params.automation#3`, `#4`) | N/A (no such property in the AU headers) | Mapped `audioMasterGetAutomationState` and the automation flags of `VstTimeInfo`; four states (`params.automation#3`, `#4`) |
| rescan | Mapped; **Missing** `clear` | Mapped restart flags | Mapped | Mapped |
| group edit | N/A (no group edit call in params.h) | **Missing** `startGroupEdit` | N/A (no such call in the AU headers) | N/A (no such opcode in aeffectx.h) |
| own bypass | `IS_BYPASS` parameter | `kIsBypass` parameter | `BypassEffect` property | Mapped `effSetBypass`, write only: wanted, applied when the call returns, and a read answers wanted, else the last value the host set (`params.bypass#2`) |
| cleared | **Missing** `rescan` + `clear` with `CLEAR_AUTOMATIONS`, `CLEAR_MODULATIONS` (and `CLEAR_ALL`) | N/A (no such call in ivsteditcontroller.h) | N/A (no such call in the AU headers) | N/A (no such opcode in aeffectx.h) |
| write-time and resolution hints | N/A (no such flag in params.h) | N/A (no such flag in `ParameterInfo`, ivsteditcontroller.h) | Mapped `NonRealTime` (`params.au#7`); **Missing** `IsHighResolution` (a hint for the resolution of MIDI control) | N/A (no such flag in aeffectx.h) |
| plugin callback: allowed context (`fund.context#9`) | `rescan`, `clear`: `main` ([main-thread]); `request_flush`: `any` except `audio` ([thread-safe,!audio-thread]); `request_restart`: `any` ([thread-safe]) (params.h, host.h) | `performEdit`, `beginEdit`, `endEdit`, `restartComponent`: `main` ([UI-thread], ivsteditcontroller.h) | listener notifications: the thread of the change, or the listener's run loop (AudioUnitUtilities.h) | `audioMasterAutomate`: any (the header names no thread) |

## 9. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. A parameter cookie is given only as issued for the current declaration, else null.
   (params.h) `params.clap#1`
2. A rescan of everything voids every cookie. (params.h) `params.clap#2`
3. The value of a bypass parameter does not decide whether the host calls the plugin's
   process: a bypassed plugin is still processed. (params.h) `params.clap#3`
4. A rescan of values is read into the host's record and is not recorded as automation.
   (params.h) `params.clap#4`
5. The host serves a rescan of everything only while the instance is not active. When an
   active plugin asks for a restart, the host deactivates it, serves the rescan the plugin
   makes inside `deactivate`, and activates it again (`life.restart`, `fund.context#11`).
   (params.h, host.h) `params.clap#5`
6. A rescan of everything that arrives while the instance is active is refused by name
   (*rescan-while-active*), counted in `params.rescan-refused`, and not served; the
   plugin restarts as the header tells it (`params.clap#5`). (params.h) `params.clap#6`

### VST3

1. A jump to a new value at frame f is two points: the old value at frame f - 1 and the
   new value at frame f; at frame 0 the first point is at offset 0 with the old value,
   followed by the new value's point at the next sample position. The point at the
   block's first frame of a curve that is not a jump is omitted (an implicit point), and
   the old-value point of a jump never is. (ivstparameterchanges.h) `params.vst3#1`
2. The points of one queue are in frame order. (ivstparameterchanges.h) `params.vst3#2`
3. A controller edit is forwarded into the processor's next input changes.
   (ivsteditcontroller.h) `params.vst3#3`
4. A value the host sets on the controller is never reported as an edit.
   (ivsteditcontroller.h) `params.vst3#4`
5. A parameter-id remap notice remaps the host's records and the app's saved ids through
   the plugin's remap interface (**Missing**). (ivsteditcontroller.h) `params.vst3#5`
6. A write made from outside the plugin to a parameter that is not automatable, not
   read-only and not hidden, on a controller that implements the host-editing interface,
   is bracketed by `beginEditFromHost` and `endEditFromHost`, and the app's gesture over
   such a parameter (`params.gesture#1`) is one bracket. (ivsteditcontroller.h)
   `params.vst3#6`

### AU

1. A host write names the host as its sender, so it is not reported back as an edit.
   (AudioUnitUtilities.h) `params.au#1`
2. A parameter is identified by scope, element and id; the mapping reads the global
   scope, and the others are **Missing**. (AUComponent.h) `params.au#2`
3. A ramp is scheduled from the pre-render notification of the render it applies to
   (`AudioUnitAddRenderNotify`), on the render thread, before each render and for that
   render's span only. (AUComponent.h) `params.au#3`
4. A ramp is scheduled only for a parameter flagged `kAudioUnitParameterFlag_CanRamp`:
   a segment of such a parameter is scheduled as a ramped event, and a parameter
   without the flag gets each point as an immediate event at its frame
   (`params.deliver#7`), since a ramp of another parameter changes nothing.
   (AUComponent.h, AUAudioUnit.h, AudioUnitProperties.h) `params.au#4`
5. A host write goes through the call that notifies the unit's listeners
   (`AUParameterSet`, the host as sender), never the plain set call, which notifies none.
   (AudioUnitUtilities.h) `params.au#5`
6. A ramped parameter's listeners are notified (`AUParameterListenerNotify`) during
   playback, each render, so that the unit's views follow it. (AudioUnitUtilities.h)
   `params.au#6`
7. A write to a parameter flagged `kAudioUnitParameterFlag_NonRealTime` is not made from
   the render thread: it is held pending while the instance is processing and applied
   through the non-processing path when it is not (`params.deliver#6`). (AudioUnitProperties.h)
   `params.au#7`
8. A name the unit gives in a parameter's info (`cfNameString`, and `unitName` for a custom
   unit) is released by the host only when the flag `kAudioUnitParameterFlag_CFNameRelease`
   is set, and left alone otherwise; a string the unit gives for a value
   (`kAudioUnitProperty_ParameterStringFromValue`) is released by the host.
   (AudioUnitProperties.h) `params.au#8`

### VST2

1. A string buffer the host gives for `effGetParamName`, `effGetParamLabel` or
   `effGetParamDisplay` holds at least the limit the header names (`kVstMaxParamStrLen`,
   8 characters) and a zero byte, and the host reads it to the first zero byte within it.
   (aeffect.h) `params.vst2#1`

## 10. Format text is ambiguous or silent

1. *VST2.* The thread of `setParameter`: the header does not say. The host calls it on
   the thread holding the claim while the instance is active. (practice, not in the
   header) `params.amb#1`
2. *AU.* A ramp of a parameter that cannot ramp: the header says only that it changes
   nothing. The host sets the value at the ramp's end. (practice, not in the header)
   `params.amb#2`
3. *VST2.* Real plugins write past `kVstMaxParamStrLen`: the host gives a buffer larger
   than the limit and reads only up to the first zero byte within the limit plus one.
   (practice, not in the header) `params.amb#3`
4. *CLAP.* A rescan of everything made while the instance is active: the header says it
   can be used only while the plugin is deactivated, and gives no reaction for a call
   made while active. The host refuses it by name and counts it (`params.clap#6`); it
   does not turn it into a restart. (practice, not in the header) `params.amb#4`

## 11. Hosting

1. The record a read answers from (`params.read#1`) is the host's in both hostings and a
   read never asks the plugin. A write is a level carried to the instance (`fund.wanted#2`),
   its applied mark published when the server reports the block or flush that handed
   it over (`fund.wanted#3`). A plugin's edits cross in order as the one stream of
   `params.edit#1`, with the counters of `params.edit#3`. The answers of `params.to-text`
   and its kin are filled later and may be unreached when the server is lost
   (`fund.hosting#2`). `params.hosting#1`

## 12. Differences from the code today

- CLAP: a flush called directly on an active instance (the loaded plugin's `flush_params`
  or `set_plain_value`, not a block's or the Processor's) consumes the plugin's output
  queue and reports none of it (`params.edit#6`); the end of open gestures when an
  instance leaves `active` is unverified (`params.edit#5`).
- VST3: the old-value point of a jump is not written: one point is emitted
  (`params.vst3#1`); only the last output point of a queue is read, and note-expression
  output is not read back (`params.edit#8`); a parameter-id remap is folded into an info
  rescan (`params.vst3#5`); an echo of a host-set value is unverified (`params.vst3#4`).
- VST2: the neutral automation mode has four states, not the model's five, and read-write
  is passed to the plugin as read-write (`params.automation#3`, `#4`).
- The plugin's edits ride a ring that drops the newest when full (`Overflow::DropNewest`):
  a `begin` or `end` can be lost (`params.edit#1`, `#3`).
- CLAP: a plugin's `PARAM_VALUE` with a note address reaches the app as the parameter's own
  value (`params.edit#7`, `ext-clap-per-note-params.model#4`).
- This chapter assumes a lane supplies only the offset; a lane supplies the base (its
  knob, which a host write reaches), the offset and the range.

- CLAP `PARAM_MOD` is never produced.
- The base is in three places (mirror, session table, lane knob).
- The echo rule covers VST2 and AU only.
- A save does not state the base of a modulated parameter.
- CLAP-only flags and VST3 roles sit in the neutral parameter type.
- `EditOutcome::NotDefined`; a global automation mode whose result is dropped.
- The out-of-process editor mirror drops edits at 256 slots.
