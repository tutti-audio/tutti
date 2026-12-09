# Ports and buses

Status: draft. Chapter short name: `ports`.
Extensions named: `tutti.ext.clap.extensible-audio-ports`,
`tutti.ext.clap.live-port-activation`,
`tutti.ext.au.buffer-allocation`. Presentation latency is `timing.presentation`
(promoted from `tutti.ext.vst3.presentation-latency`).

## 1. Model

```wit
enum direction { input, output }
enum bus-role { main, aux }
variant bus-kind { audio(channel-set), events }
record bus { kind: bus-kind, role: bus-role, name: string, optional: bool, active: bool,
             control-voltage: bool }
record buses { inputs: list<bus>, outputs: list<bus> }
record channel-set { channels: u16, topology: option<topology> }
variant topology { speakers(list<speaker>), ambisonic(ambisonic-format) }
variant layout-answer { accepted, countered(buses) }
```

1. A bus is addressed by direction and index. `ports.model#1`
2. A role is main or aux. No format declares what an aux bus is for; that is the app's
   wiring. `ports.model#2`
3. A topology is present only where every channel is named; otherwise the bus has a
   count alone. `ports.model#3`
4. An event bus is one Group (`notes.model#2`). `ports.model#4`
5. The widest direction an instance may have is a host limit, refused at load by name
   (`fund.error#11`). `ports.model#5`
6. A control-voltage bus carries control data, not audio. The host refuses to connect a
   control-voltage output to an audio destination unless the app says so by name.
   `ports.model#6`

## 2. Operations

### ports.read   [draft]
```
tags: [app -> host, any]
```
1. Answers from the host's record, read at load and after every restart; asks nothing.
   `ports.read#1`

### ports.propose   [draft]
```
tags:      [app -> host, control & loaded]
signature: propose(wanted: buses-proposal) -> future<result<layout-answer, layout-error>>
```
1. The layout is a level with wanted and applied. Wanted is the app's proposal;
   applied is what the plugin reports after it. `ports.propose#1`
2. The host gives the format the proposal, then reads the buses back. Equal to the
   proposal: `accepted`. Otherwise `countered` with what the plugin has; that is an
   answer, not an error. `ports.propose#2`
3. Refused by name: a proposal the format cannot be given (a topology it cannot write, a
   bus that does not exist), or an instance that is not `loaded`. `ports.propose#3`
4. A load, a reload and a restart the plugin did not ask for replay the wanted layout
   before activation. `ports.propose#4`
5. The layout is applied when the read-back after the format's call has completed; the
   answer is filled then. `ports.propose#5`
6. Releasing the answer does not stop the proposal: it still lands, and the wanted
   layout is recorded. `ports.propose#6`
7. Where the instance has the facet `tutti.ext.clap.extensible-audio-ports`
   (`extensions/clap-extensible-audio-ports.md`), a proposal may change the bus count of a
   direction; otherwise a proposal of a different bus count is refused by name
   (`ports.propose#3`). `ports.propose#7`

### ports.set-active   [draft]
```
tags: [app -> host, control]
```
1. A per-bus level with wanted and applied, written in any stage of a loaded instance
   (`ports.active#3` says when it lands). A bus starts as the format's start says: active in
   CLAP; in VST3 as the plugin flags it (`kDefaultActive`), where a main bus is not special.
   Activation is not part of a plugin's state, and a configuration select or a list
   rescan returns every bus to the format's start. `ports.active#1`
2. An inactive input bus is given silence; an inactive output bus is not read.
   `ports.active#2`
3. A bus's activation is applied after the format's call returns. While the instance is
   active the wanted activation is held and applied only by a restart (`life.restart`) or,
   in CLAP, by `tutti.ext.clap.live-port-activation`. `ports.active#3`

### Facet `port-configs`
1. A plugin's predefined configurations: `list`, `current`, `select` (loaded only).
   Selecting one is a layout change: the buses are re-read and bus activation is
   re-applied. `ports.configs#1`

## 3. Change by the plugin

1. When a plugin asks to change its buses, the host deactivates the instance, reads the
   buses the plugin reports, replays the wanted bus activation, and activates, in both
   hostings. The reported buses are the applied layout: the app's wanted layout is
   superseded, not replayed. `ports.change#1`
2. It then publishes one notice, `ports.changed`, with the new buses, the wires whose
   port no longer exists, and that the wanted layout was superseded. `ports.change#2`
3. The instance's output is silent from the request until it processes again; blocks in
   between are counted in `life.restart-silent-blocks`. `ports.change#3`
4. A change of names alone restarts nothing and is the same notice with no lost wires.
   `ports.change#4`

## 4. Audio buffers (host rules, not app-visible)

1. Sample width: the instance states the widths it takes; the host picks one for the
   whole activation and never converts for the plugin (`fund.capability#18`). Where the
   format states support per port (CLAP), the host picks a width every port takes; if
   none exists the instance cannot be activated at any width and says why. An
   out-of-process instance answers every width it could process (`fund.hosting#8`).
   `ports.width#1`
2. An input channel is flagged silent or constant only when the host knows it is, and a
   channel so flagged is still filled with that value: its pointers are valid whatever
   the flag. The host clears the output flags before each call. A plugin's output flag
   is never trusted over the buffer: it is never acted on, and the buffer is emitted whatever
   the flag says. `ports.silence#1`
3. Whether input and output share a buffer is the host's choice where the format allows
   it. `ports.inplace#1`
4. A bus the app does not feed is given silence, flagged. `ports.unfed#1`

## 5. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| buses | Mapped `audio-ports` | Mapped `getBusInfo` | Mapped element 0; **Missing** other elements | Mapped pins as one bus |
| control voltage | N/A (`audio-ports.h` has no control-voltage flag) | Mapped `kIsControlVoltage` | N/A (`AudioUnitProperties.h` has no control-voltage flag) | N/A (`aeffect.h` has no bus flags) |
| activation at the start | Mapped active | Mapped buses flagged `kDefaultActive`; every bus wanted active is activated and the rest deactivated before `setActive` (`activateBus`, `ports.vst3#3`) | N/A (the host drives a unit through the version 2 calls, which have no bus enable: AUComponent.h, AudioUnitProperties.h; `ports.au#3`) | N/A (`aeffect.h` has pins and no activation call) |
| role | `IS_MAIN` | `kMain`/`kAux` | main only | main only |
| topology | Mapped surround; **Missing** ambisonic | Mapped speaker bits; **Missing** ACN | Mapped tags; **Missing** ambisonic | Mapped arrangement types |
| names | Mapped | Mapped | **Missing** `ElementName` | **Missing** pin labels |
| propose | **Missing** `configurable-audio-ports` | Mapped `setBusArrangements` + read back; **Missing** from the app | **Missing** stream format + layout tag from the app | **Missing** from the app (`effSetSpeakerArrangement`); the arrangement read back is **Missing** `effGetSpeakerArrangement` (`aeffectx.h`: "[value]: input #VstSpeakerArrangement* [ptr]: output #VstSpeakerArrangement*") |
| pan law | N/A (`audio-ports.h` has no pan-law call) | N/A (`ivstaudioprocessor.h` has no pan-law call) | N/A (`AudioUnitProperties.h` has no pan-law call) | **Missing** `effSetPanLaw` (`aeffectx.h`: "[value]: pan law [opt]: gain"), the host telling the plugin its pan law |
| port-configs | **Missing** `audio-ports-config` | N/A (`ivstcomponent.h`, `ivstaudioprocessor.h`: no list of configurations; the arrangement is set by `setBusArrangements`) | **Missing** `SupportedNumChannels`, layout tags | N/A (`aeffect.h` has no list of configurations) |
| set-active | **Missing** `audio-ports-activation` | **Missing** after load (`activateBus`) | N/A (the version 2 calls have no bus enable: AUComponent.h, AudioUnitProperties.h; `ports.au#3`) | N/A (`aeffect.h` has no activation call) |
| event buses | Mapped note ports | Mapped event buses | one, implicit (`MusicDevice.h`: MIDI goes to the unit, not through a bus) | one, implicit (`effProcessEvents` takes one event list) |
| change request | Mapped rescan flags `NAMES`, `FLAGS`, `CHANNEL_COUNT`, `PORT_TYPE`, `IN_PLACE_PAIR`, `LIST`; `NAMES` alone restarts nothing (`ports.change#4`); an active plugin asks with `request_restart` and rescans inside `deactivate` (`life.clap#2`) | Mapped `kIoChanged` | Mapped re-read | Mapped `audioMasterIOChanged` (that it means "pins changed" is practice, not in the header: `aeffectx.h` says only "1 if supported") |
| f64 | every port `SUPPORTS_64BITS` | `canProcessSampleSize` | **Missing** (the stream format is an `AudioStreamBasicDescription`; `AudioUnitProperties.h` names Float32 and no other width) | `effFlagsCanDoubleReplacing` + `effSetProcessPrecision` |
| silence flags | Mapped input `constant_mask`, set for an unfed channel (a paired input's too) and never for the caller's; the output mask is never acted on | Mapped input `silenceFlags`; the output flag is never acted on | Mapped (`OutputIsSilence` is never acted on: the buffer is emitted) | N/A (`aeffect.h` has no silence flag on a buffer) |
| in-place | Mapped `in_place_pair`: a mutual pair of equal width shares one buffer, filled from the caller's input first | host's buffers | **Missing** `InPlaceProcessing` (`tutti.ext.au.buffer-allocation`; read by tutti-au-host and used by nothing, §9) | separate buffers; in-place is not offered (`process.amb#3`) |
| bus activation asked by the plugin | N/A (`audio-ports.h` has no such call) | **Missing** `IComponentHandlerBusActivation` | N/A (`AudioUnitProperties.h` has no such call) | N/A (`aeffectx.h` has no such opcode) |
| routing info | N/A (`audio-ports.h` has no routing call) | **Missing** `getRoutingInfo`, `kRoutingInfoChanged` | N/A (`AudioUnitProperties.h` has no routing call) | N/A (`aeffectx.h` has no routing opcode) |

## 6. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. The buffer of a deactivated port is still provided, filled with 0, and its constant
   mask is set. (audio-ports-activation.h) `ports.clap#1`
2. Of each audio buffer exactly one of `data32` and `data64` is set. (audio-buffer.h)
   `ports.clap#2`
3. The audio buffers a block gets are as many as the plugin's `count` of ports for that
   direction, and the index of a buffer is the index of its port. (process.h)
   `ports.clap#3`

### VST3

1. A channel-buffer array is supplied for every audio bus, whether the bus is active or
   not. (ivstaudioprocessor.h) `ports.vst3#1`
2. A plugin's request to activate or deactivate a bus is honoured through
   `ports.set-active` or refused by name (**Missing**). (ivsteditcontroller.h)
   `ports.vst3#2`
3. All buses are initially inactive: before `setActive` the host calls `activateBus` for
   every bus the wanted activation has on and deactivates every other bus. (ivstcomponent.h)
   `ports.vst3#3`

### AU

1. A unit with several output buses is rendered once per output bus, with one time stamp
   for the whole render. (AUComponent.h) `ports.au#1`
2. A unit asked to render with no input to gather from answers `NoConnection`: the host
   gives every active input element a render callback (or a connection), and where the
   callback has no data it writes silence. (AUComponent.h, AudioUnitProperties.h)
   `ports.au#2`
3. The host drives a unit through the version 2 calls, which bridge a version 3 unit; it
   makes no call of `AUAudioUnit` itself. The duties `AUAudioUnit.h` states for a host
   that drives a unit through `AUAudioUnit` are met by the version 2 calls: the render
   callback or connection of an input element is the host's enabling of that bus
   (`kAudioUnitProperty_SetRenderCallback`, `kAudioUnitProperty_MakeConnection`), the
   render, parameter-schedule and MIDI paths are the version 2 render and schedule calls,
   and the end of rendering is followed by `AudioUnitUninitialize`. (AUAudioUnit.h,
   AUComponent.h) `ports.au#3`

## 7. Format text is ambiguous or silent

1. *VST3.* Whether buffers are given for inactive buses: the header says the host
   prepares them "regardless of the bus activation state", and that the host "could
   provide less" when last buses are not activated. The host gives a buffer array for
   every bus. `ports.amb#1`
2. *AU.* Whether the host drives a unit through the version 2 calls or through
   `AUAudioUnit`: the header bridges the two and the spec's mapping names the version 2
   calls, and the host drives it through the version 2 calls only (`ports.au#3`). (practice,
   not in the header) `ports.amb#2`
3. *AU.* When the render callbacks are installed: the header says "major state of an audio
   unit (such as its I/O formats, memory allocations) cannot be changed while an audio unit
   is initialized" and says nothing of callbacks. The host installs them before
   `AudioUnitInitialize` and does not change them while the unit is initialized. (practice,
   not in the header) `ports.amb#3`

## 8. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ports.notice#1` | `ports.changed` | the host re-read the buses after a plugin's request (`ports.change#2`); carries the new buses and the lost wires | ordered |

Blocks silenced by a restart for a port change are counted in `life.restart-silent-blocks`
(`life.counter#1`); this chapter has no counter of its own.

## 8a. Hosting

1. The same in both hostings (`fund.hosting#2`): out of process the server reads the buses,
   the host keeps the record `ports.read` answers, and a proposal, an activation and a
   plugin's change of its buses behave as in `ports.propose`, `ports.set-active` and
   `ports.change#1`; the sample width is chosen as `ports.width#1` says, in both hostings.
   `ports.hosting#1`

## 9. Differences from the code today

- VST3: whether the layout the plugin reports after `kIoChanged` is the one applied is
  unverified (`ports.change#1`). A control-voltage bus is read and not
  guarded (`ports.model#6`).
- The app cannot propose a layout, choose a configuration or activate a bus.
- A plugin's port change is handled differently in the two hostings; neither replays a
  wanted layout.
- AU: the `InPlaceProcessing` answer is read (`supports_in_place_processing` in
  tutti-au-host) and nothing above it calls it; the render does not use it.
- AU: `OutputIsSilence` is never acted on, so the unit's buffer is emitted whatever the flag
  says; `element_name` is read and carried nowhere (`bus.name` stays empty).
- CLAP: `ambisonic_config` is bound and read and feeds no bus topology.
- VST3: `requestBusActivation` is answered `kResultOk` and nothing reads the request
  (`ports.vst3#2`).
- `BusRole::Sidechain` is set by nothing.
- Note ports are not in the bus list.
