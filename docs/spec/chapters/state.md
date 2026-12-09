# State, presets and duplicates

Status: draft. Chapter short name: `state`.
Extensions named: `tutti.ext.vst3.stream-attributes` (the optional `meta` argument of `save` and `load`).

## 1. Model

```wit
enum state-context { project, duplicate, preset }
record plugin-state { plugin: plugin-id, context: state-context, bytes: list<u8>, pending: list<tuple<param-id, normalized>> }
```

1. A plugin's state is bytes the plugin owns, inside an envelope the host versions
   (`fund.state#1`, `#2`). Where a format has several state streams (VST3 component and
   controller), the envelope holds all of them; the spec sees one state. `state.model#1`
2. Unapplied host writes have one reading, `pending`, beside the bytes; no envelope
   carries a second copy. `state.model#2`
3. A state names the plugin it came from; loading it into another plugin is refused by
   name. A version is not part of that identity. `state.model#3`
4. A state the host would carry past its size limit is refused before it is read, as a
   host limit (`fund.error#11`). `state.model#4`
5. A plugin with no state in its format has no state: `save` answers *declined*, and the
   host builds none from the parameters. `state.model#5`
6. In VST2 a state is one program: its chunk where the plugin has chunks, else the values
   of the program, which a plugin without chunks keeps in every program. The bank state
   is **Missing**. `state.model#6`
7. A state carries the plugin it came from and the context it was saved in; `state.save`'s
   `context` argument chooses what is saved and is the one source of the record's
   `context`. A converter's output names the destination plugin as `plugin` (the
   destination descriptor's `plugin-id`, `ext-clap-plugin-state-converter.model#2`, `#4`,
   `#6`) and keeps the input's `context`; a load's initial state is a state of the entry
   being loaded, its `plugin` the entry's own id, else it is refused by name
   (`state.model#3`, `state.initial#1`). Neither carries the source's `plugin` over.
   `state.model#7`

## 2. Operations (on the plugin handle; every format)

### state.save   [draft]
```
tags:      [app -> host, control]
signature: save(plugin: borrow<plugin>, context: state-context, meta: option<stream-meta>) -> future<result<plugin-state, state-error>>
```
1. Never waits for a block; `pending` states what no block has applied (`fund.wanted#7`).
   `state.save#1`
2. The context reaches the instance where the format has one; elsewhere the instance's
   one state is saved. `state.save#2`
3. Releasing the answer changes nothing in the instance. `state.save#3`
4. The optional `meta` is the extension's `stream-meta` (`tutti.ext.vst3.stream-attributes`,
   `extensions/vst3-stream-attributes.md`, `ext-vst3-stream-attributes.model#4`); it names
   the preset a state is for, per call. It reaches the instance where the format has the
   extension; elsewhere it is not used. `state.save#4`

### state.load   [draft]
```
tags:      [app -> host, control]
signature: load(plugin: borrow<plugin>, state: plugin-state, meta: option<stream-meta>) -> future<result<_, state-error>>
```
1. Ends the epoch: writes made before it are stale (`fund.wanted#6`). `state.load#1`
2. After the instance takes the bytes, the host replays `pending` and re-reads the instance's
   parameter values, then completes the answer; a read after the answer sees the loaded
   epoch. `state.load#2`
3. Releasing the answer does not stop the load. `state.load#3`
4. The optional `meta` is the extension's `stream-meta`, as in `state.save#4`; it reaches
   the instance where the format has the extension; elsewhere it is not used.
   (`ext-vst3-stream-attributes.model#4`) `state.load#4`
5. The state's `context` reaches the instance as in `state.save#2`; elsewhere the
   instance's one state is loaded. `state.load#5`

### state.initial   [draft]
```
tags: [app -> host, control]
```
1. A load may carry an initial state; it is given to the instance before activation. An
   instance whose plugin refuses it loads at its defaults, and the load's result says so;
   nothing is replayed then. `state.initial#1`

### state.duplicate   [draft]
```
tags:      [app -> host, control]
signature: duplicate(plugin: borrow<plugin>) -> future<result<duplicate-capture, duplicate-error>>
```
1. Captures what a new instance needs to continue as this one: the state in the
   `duplicate` context, the current preset, the render mode, and the unapplied writes.
   `state.duplicate#1`
2. From the capture's start until the state answers, host writes made after the start
   are held: they reach neither the captured state nor the plugin, and are delivered
   after. A write applied before the start is in the state; one made before it but not
   applied is in `pending`. `state.duplicate#2`
3. Never blocks; a failure says whether the plugin answered or could not be reached.
   `state.duplicate#3`
4. A duplicate carries no live DSP state (voices, tails) and no live MIDI.
   `state.duplicate#4`
5. Releasing the answer ends the hold; the writes held since the start are delivered.
   `state.duplicate#5`

### state.last   [draft]
```
tags: [app -> host, control]
```
1. The host keeps the last state an instance saved (by the app's save, or by the host's
   own capture at a period the app sets, off by default) and answers it for a lost
   instance, with the time it was taken; the read is allowed when the instance is `lost`
   (`life.lost#1`). A reload may be given it
   (`load.reload#2`). `state.last#1`

## 3. Presets facet

```wit
resource presets {
  list: func() -> future<result<list<preset-info>, preset-error>>;
  load: func(p: borrow<preset-info>) -> future<result<_, preset-error>>;
  load-location: func(path: string) -> future<result<_, preset-error>>;   // facet: CLAP
  current: func() -> future<result<current-preset, preset-error>>;
  from-file-bytes: func(bytes: list<u8>) -> future<result<_, preset-error>>;  // format file
  to-file-bytes: func() -> future<result<list<u8>, preset-error>>;
}
variant current-preset { preset(preset-id), none, cannot-say }
```
1. A listed preset loads only into the instance that listed it; another instance's
   listing is refused by name. `state.presets#1`
2. A preset load ends the epoch and replays as `state.load#1`-`#2`. `state.presets#2`
3. `current` answers a preset, none selected, or that the plugin cannot say; a lost
   instance is the error, not an absent preset. `state.presets#3`
4. Format preset files are converted by the host from and to bytes; the app reads and
   writes the files. `from-file-bytes` and `to-file-bytes` are facets where the format
   defines a preset file. `state.presets#4`
5. Load by location is offered where the format loads presets from a location (CLAP).
   `state.presets#5`
6. Releasing the answer of any presets call changes nothing in the instance beyond what
   the call had already done. `state.presets#6`

## 4. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `state.notice#1` | `state.dirty` | the plugin's state changed and should be saved | coalesced level |
| `state.notice#2` | `state.preset-changed` | the plugin loaded a preset by itself | ordered |
| `state.notice#3` | `state.presets-changed` | the preset list changed | coalesced level |

4. The host raises `state.dirty` when the format tells it the state changed and should be
   saved, `state.preset-changed` once it has re-read the current preset after the plugin
   loaded a preset by itself, and `state.presets-changed` after it has re-read the preset
   list the plugin said changed; a format row marked **Missing** or N/A in §6 raises none.
   `state.notice#4`

This chapter has no counter.

## 5. Hosting

1. Out of process, state crosses beside its message in a shared memory region the receiver
   checks before reading, never in a message; its length is checked before it is read.
   `state.hosting#1`

## 6. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| save/load | Mapped `clap.state` | Mapped `IComponent::get/setState` + `IEditController::get/setState` + `setComponentState` | Mapped `ClassInfo` | Mapped `effGetChunk/effSetChunk` index 1 (the program); a plugin without chunks keeps its values in every program (`state.model#6`) |
| context project | Mapped `state-context` PROJECT | **Missing** `kStateType` "Project" (`tutti.ext.vst3.stream-attributes`) | Mapped `ClassInfoFromDocument`; v3 `fullStateForDocument` | N/A (`aeffect.h`: `effGetChunk` has no context) |
| context duplicate | Mapped DUPLICATE | N/A (`ivstcomponent.h`, `ivsteditcontroller.h` name no duplicate context; the project reading is used) | N/A (`AudioUnitProperties.h` names no duplicate context; the plain class info is used) | N/A (`aeffect.h`: `effGetChunk` has no context) |
| context preset | **Missing** PRESET | **Missing** "TrackPreset" | N/A (`AudioUnitProperties.h` names no preset context) | N/A (`aeffect.h`: `effGetChunk` has no context) |
| context default | N/A (`state-context.h` names preset, duplicate and project only) | **Missing** `kDefault` | N/A (`AudioUnitProperties.h` names no default context) | N/A (`aeffect.h`: `effGetChunk` has no context) |
| preset list | **Missing** preset-discovery factory | Mapped `IUnitInfo` program lists | Mapped `FactoryPresets`; **Missing** user presets | Mapped programs |
| load | Mapped `preset-load.from_location` | Mapped program-change parameter | Mapped `PresentPreset` | Mapped `effSetProgram`, bracketed by `effBeginSetProgram` and `effEndSetProgram` (practice, not in the header); **Missing** `effBeginLoadBank`, `effBeginLoadProgram` (`aeffectx.h`: "-1: bank can't be loaded, 1: bank can be loaded, 0: unsupported"), the plugin's say on whether a chunk can be loaded |
| current | via `preset_load.loaded` | Mapped program parameter / selected unit | Mapped `PresentPreset` | Mapped `effGetProgram`; **Missing** `effGetProgramName`, `effSetProgramName` (`aeffect.h`: "[ptr]: char buffer for current program name, limited to #kVstMaxProgNameLen" and "[ptr]: char* with new program name, limited to #kVstMaxProgNameLen"), the current program's name read and written |
| preset file | location (plugin reads) | **Missing** `.vstpreset` bytes | Mapped `.aupreset` read; **Missing** write | **Missing** `.fxp`/`.fxb` |
| bank chunk | N/A (`state.h`: the plugin saves one stream) | N/A (`ivstcomponent.h`: no bank) | N/A (`AudioUnitProperties.h`: `ClassInfo` is one state) | **Missing** bank (`effGetChunk` index 0) |
| dirty | **Missing** `mark_dirty` notice | **Missing** `setDirty` notice | N/A (`AudioUnitProperties.h` has no dirty call) | N/A (`aeffectx.h` has no dirty opcode) |
| plugin changed preset | **Missing** `preset_load.loaded/on_error` | **Missing** program-list change | listener on `PresentPreset` (practice, not in the header) | N/A (`aeffect.h` has no such call) |

## 7. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. The host's stream answers the number of bytes it actually read or wrote, which may be
   fewer than asked. (stream.h) `state.clap#1`
2. A read at the end of the state answers 0, and a failed read or write answers -1.
   (stream.h) `state.clap#2`

### VST3

1. The component's stream goes to the component. (ivstcomponent.h) `state.vst3#1`
2. The component's state is given to the controller as component state.
   (ivsteditcontroller.h) `state.vst3#2`
3. The controller's own stream goes to the controller. (ivsteditcontroller.h)
   `state.vst3#3`
4. The component's save and load are legal in every stage from initialized to
   processing. (ivstcomponent.h) `state.vst3#4`
5. A state stream has one position for reading and writing. (ibstream.h) `state.vst3#5`
6. A read answers in `numBytesRead` and a write in `numBytesWritten` how many bytes moved;
   `seek` takes `kIBSeekSet`, `kIBSeekCur` or `kIBSeekEnd` and answers the new position;
   `tell` answers the current position. (ibstream.h) `state.vst3#6`

### AU

1. After the host sets the class info it notifies the parameter listeners.
   (AudioUnitProperties.h) `state.au#1`
2. A document state is tried first; where the unit has none or refuses it, the plain
   class info is used. (AudioUnitProperties.h) `state.au#2`

### VST2

1. A chunk is addressed by index: 0 is the bank and 1 is the program. (aeffect.h)
   `state.vst2#1`

## 8. Format text is ambiguous or silent

1. *CLAP.* Which state context equals a plain `state.save`: the header names the
   contexts and none as the plain one. The host's plain save is the project context.
   `state.amb#1`
2. *VST3.* Whether the controller is given the component's stream from its start: the
   header says only that the controller "receives the component state". The host gives
   it a fresh stream of the same bytes from the start. (practice, not in the header)
   `state.amb#2`
3. *AU.* What the host re-reads after a state load: the header names the parameter
   listeners only. The host also re-reads latency, tail and the parameter list. (practice,
   not in the header) `state.amb#3`
4. *VST2.* Chunk pointer validity: the header does not say how long the pointer
   `effGetChunk` returns stays valid. The host copies it before the next call. (practice,
   not in the header) `state.amb#4`
5. *VST3.* A read of fewer bytes than asked, and a read at the end: the header gives the
   result fields and no result code. The host's stream answers `kResultOk` with
   `numBytesRead` the bytes moved, 0 at the end, as CLAP's stream does (`state.clap#2`).
   (practice, not in the header) `state.amb#5`
6. *VST3.* A write past the end of a state stream: the header gives no result code. The
   host's stream extends and answers `kResultOk` with `numBytesWritten` the bytes written.
   (practice, not in the header) `state.amb#6`
7. *VST3.* The position of a fresh state stream: the header does not say. The stream of
   each of the two halves (`state.vst3#1`, `#3`) is its own and starts at position 0.
   (practice, not in the header) `state.amb#7`

## 9. Differences from the code today

- VST2: the state is the current program only; the bank state is missing
  (`state.model#6`).
- Replay waits for the app's next update; the answer completes before it.
- AU: a preset file is read and written by path (`save_preset_file`, `load_preset_file`),
  not as bytes (`state.presets#4`).
- `current_preset` blocks; its `None` joins three causes.
- Preset list read once, no change notice; `PresetSupport` from feature bits.
- A served fork's capture is queued at the gather and never waits; the build blocks its own
  thread on the answers. A fork is not phrased as a duplicate operation
  (`state.duplicate#1`).
