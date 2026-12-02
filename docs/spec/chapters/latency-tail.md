# Latency, tail, render mode and reset

Status: draft. Chapter short name: `timing`.
Extensions named: `tutti.ext.clap.process-status`, `tutti.ext.vst3.prefetch`,
`tutti.ext.vst2.total-samples`, `tutti.ext.au.render-quality`. Presentation latency is a
neutral operation of this chapter (§5a), promoted from `tutti.ext.vst3.presentation-latency`
and `tutti.ext.au.presentation-latency`.

## 1. Model

```wit
record latency-reading { plugin: frames, hosting: frames, compensated: frames, past-limit: bool }
variant tail-reading { none, finite(frames), unbounded, unknown }
enum render-mode { realtime, offline }
```

1. Latency is the plugin's processing delay in frames; the plugin owns it. `hosting` is
   what the hosting adds (`fund.hosting#6`); `compensated` is what the graph compensates
   now. `timing.model#1`
2. A tail the plugin does not state is `unknown`, never `none`. A finite tail past the
   host's limit is `unbounded`. The tail excludes latency. `timing.model#2`
3. A latency past the host's limit is compensated at the limit, said by `past-limit` and
   the notice `timing.latency-past-limit`; never silently. `timing.model#3`

## 2. Latency and tail

1. Both are read after every activation and when the plugin announces a change; a read
   by the app asks nothing. `timing.read#1`
2. Where the format requires a restart to change latency, the host restarts the instance
   itself, in both hostings, as `ports.change#1`; blocks in between are silent and
   counted in `life.restart-silent-blocks`. `timing.latency#1`
3. A change announced while not active is answered by the next activation's read.
   `timing.latency#2`
4. Notices `timing.latency-changed` and `timing.tail-changed` are coalesced levels and
   mean the plugin's figure moved; the graph's compensation follows at its next commit
   and is read as `compensated`. `timing.notice#1`
5. A render planned with one latency fails by name if the latency moved before it ran.
   `timing.latency#3`

## 3. Skipping a quiet instance

1. The host MAY skip processing an instance for a block when its inputs are silent, its last
   output was silent, and latency plus tail have passed in quiet input. An instance with
   event inputs is skipped only after it reported itself quiet. `timing.skip#1`
2. An `unknown` or `unbounded` tail is never skipped. `timing.skip#2`
3. Wakes: any input, a pending parameter write, the plugin's own request where the
   format has one. `timing.skip#3`
4. A skip is told to the plugin in the format's way: where the format has a stop, a
   skip that begins stops processing and the wake starts it; then the host resets the
   instance where `timing.reset#1` says. Where the format has no stop (AU) the sample
   time keeps advancing across skipped blocks (`timing.au#10`); a CLAP instance's
   steady time advances across them as `timing.clap#2` says. Skipped blocks are counted in
   `timing.skipped-blocks`. `timing.skip#4`

## 4. Render mode

1. The render mode follows the render the instance belongs to; the app sets no mode on
   an instance. `timing.mode#1`
2. The host tells the instance as a level with wanted and applied, live where the
   format allows, else by a restart; never by a blocking call. `timing.mode#2`
3. A plugin that declines the mode keeps processing; the decline is counted in
   `timing.mode-declines` and raises the notice `timing.mode-declined`, and the mode is not
   retried until it changes. `timing.mode#3`
4. The mode is applied after the format's call returns, or after the restart that carries
   it has completed. `timing.mode#4`

## 5. Reset

### timing.reset   [draft]
```
tags:      [app -> host, any & active]   and   [host -> plugin, audio & active]
signature: reset(plugin: borrow<plugin>) -> result<_, reset-error>
```
1. The host resets an instance when the host itself breaks its input stream: taking it
   back into the render (un-bypass, un-mute, waking a skipped instance) and starting a
   duplicate's render. `timing.reset#1`
2. A seek is told as the format defines (§6): a reset where the format asks the host
   for one, the transport's jump elsewhere. A loop wrap and a stop are transport in
   every format. `timing.reset#2`
3. The app may reset an instance; it runs between blocks and never waits.
   `timing.reset#3`
4. A reset changes no parameter. The host drops what it holds for the stream: an open
   system-exclusive message, per-note state. `timing.reset#4`
5. A reset is carried out on the thread holding the claim, between blocks
   (`life.model#2`), except where the format forbids the realtime thread (AU): there the
   host takes the claim on a thread of its own for the reset. It is refused as
   `reset-error` when the instance is not active, and is *unreached* when the instance
   could not be reached. `timing.reset#5`
6. After a reset the host starts processing only where the reset stopped it. A reset that
   stops processing (VST3 `setProcessing(false)`, VST2 `effStopProcess`) is followed by one
   start; a reset that leaves the instance processing (CLAP `reset`, AU `AudioUnitReset`)
   is followed by none; an instance that is processing is never started a second time.
   `timing.reset#6`

## 5a. Presentation latency

Presentation latency is a neutral operation by `fund.capability#19`: VST3
(`IAudioPresentationLatency`) and AU (`PresentationLatency`) carry the same fact, and CLAP
and VST2 have none.

```wit
resource presentation-latency {      // the facet
  // the delay between the moment a bus's audio is made and the moment it arrives at the
  // bus (an input bus), or between the bus and the moment it is presented (an output bus)
  latency: func(direction: direction, bus: u32) -> result<reading<frames>, latency-error>;
}
variant latency-error { refused(latency-refused), unreached(unreached), declined }
enum latency-refused { no-such-bus, bus-inactive, lost }
```

### timing.presentation   [draft]
```
tags:        [app -> host, any]                                  // latency: reads the host's record
             [host -> plugin, control]                           // the host tells the figure (VST3, AU)
             [host -> plugin, audio & processing]                // CLAP: the figure rides in each block
capability:  presentation-latency (instance, learned at load; AU certainty `unknown`)
```
1. The facet is offered for an instance whose plugin answers the format's call; for a
   plugin that does not it is absent as `declined`, and for VST2 as `not-expressible`. CLAP
   has a field in each audio buffer and no call, so the facet is offered for every CLAP
   instance (`timing.clap#3`). `timing.presentation#1`
2. For an input bus the figure is the time from the moment the signal was made or acquired
   until it arrives at the bus; for an output bus it is the time from the bus until the
   signal is presented. An event bus has none. `timing.presentation#2`
3. A figure is a level per (direction, bus index), with wanted and applied
   (`fund.wanted#1`). `timing.presentation#3`
4. The host derives the figure from the render's graph: an input bus's is the input
   presentation latency of the bus's source plus the source's delay on the path, zero where
   the source is a file; an output bus's is the output presentation latency of its
   destination plus the destination's delay on the path, ending at the output device's
   presentation latency. A delay on the path is the plugin's processing latency
   (`timing.model#1`) and what the graph and the hosting add (`timing.amb#7`). The two figures at the chain's ends are
   those of `timing.presentation#14`. `timing.presentation#4`
5. Zero means no latency or an unknown latency, which the model does not tell apart; the
   host tells 0 where it does not know. `timing.presentation#5`
6. The figure is not the instance's own latency: that is the instance's reading
   (`timing.model#1`); this is what the host tells the instance about the chain around it.
   `timing.presentation#6`
7. The figure is in frames, converted at the activation's rate where the format takes another
   unit. `timing.presentation#7`
8. A figure the host's derivation depends on moves with the graph's compensation at its
   next commit (`timing.notice#1`); the new figure becomes wanted and is told as the format
   allows. `timing.presentation#8`
9. A bus that is not active is refused as `bus-inactive`; a wanted figure is told when the
   bus becomes active, after a reload and after a restart. `timing.presentation#9`
10. Applied is published after the format's call returns (`fund.wanted#3`). A plugin that
    declines a figure raises `fund.level-declined` once; the figure is given up.
    `timing.presentation#10`
11. The figures cross the process edge as levels per bus; replay and refusal are the same
    in both hostings. `timing.presentation#11`
12. After an activation the host tells every bus's figure before the first block; where
    the format carries the figure in each block (CLAP), every block carries the current
    one. `timing.presentation#12`

13. Where the format tells the figure only in a stage (VST3: `timing.vst3#3`), a figure that
    changes while the instance is processing stays wanted and is owed until the next time the
    instance is in that stage (an activation, a restart, a skip that stopped it), when it is
    told; processing is never stopped to tell it. Where the format names no stage (AU,
    `timing.amb#9`) the figure is told at once, and CLAP's next block carries it.
    `timing.presentation#13`
14. The two figures at the ends of the chain come from the host's own device layer: where
    the input comes from a device, the initial input figure is the device's latency as the
    format words it, and likewise the final output figure (`timing.vst3#5`, `timing.au#8`).
    Where there is no device the figure is zero, which states "not known"
    (`timing.presentation#5`). The app writes neither. `timing.presentation#14`

## 6. Format mapping

| concept | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| latency read | `latency.get`, `[main-thread & (being-activated \| active)]`; the host has no stage `being-activated`: it is mapped to `loaded` | `getLatencySamples` | `Latency` property, seconds | `initialDelay` |
| latency change | restart (`request_restart`, from `latency.changed`; `timing.clap#4`) | restart (`kLatencyChanged`) | re-read on a listener (practice, not in the header: no property of `AudioUnitProperties.h` names a latency change) | restart on `audioMasterIOChanged` (that it means a changed latency is practice, not in the header: `aeffectx.h` says "1 if supported") |
| tail read | `tail.get`; >= INT32_MAX unbounded; no extension unknown | 0 none; `kInfiniteTail` | `TailTime` seconds; refused unknown | `effGetTailSize`: 0 is the default (the host reads it as unknown), 1 none; the unit is samples (practice, not in the header: `timing.amb#13`) |
| tail change | `tail.changed`, on `audio` (`timing.clap#4`) | N/A (`ivstaudioprocessor.h` has no tail-changed call; the tail is read after a restart) | re-read on a listener (practice, not in the header) | `audioMasterIOChanged` (practice, not in the header) |
| idle report | `SLEEP` (ext) | N/A (`ivstaudioprocessor.h` has no sleep status) | N/A (`AUComponent.h` has no sleep status) | N/A (`aeffectx.h` has no sleep status) |
| plugin wake | `request_process` (ext) | N/A (`ivstaudioprocessor.h` has no wake request) | N/A (`AUComponent.h` has no wake request) | N/A (`aeffectx.h` has no wake request) |
| render mode | `render.set`, live; `[main-thread]`, no stage bound in the header | `processMode` in setup, restart | `OfflineRender`, set before the render resources are allocated, so by a restart | answer to `GetCurrentProcessLevel`, live |
| refuses offline | **Missing** `has_hard_realtime_requirement` (`timing.amb#11`) | Mapped as the class sub-category `OnlyRT` (`load.vst3#2`; a sub-category in `ivstaudioprocessor.h`, not a call); `NoOfflineProcess` is a reading and refuses nothing | N/A (`AudioUnitProperties.h` has no such flag) | N/A (`aeffectx.h` has no such flag) |
| skip (`timing.skip#4`) | `stop_processing`, then `start_processing` at the wake | `setProcessing(false)`, then `(true)` | N/A (`AUComponent.h` has no stop: the sample time keeps advancing) | `effStopProcess`, then `effStartProcess` |
| presentation latency (`timing.presentation`) | Mapped `clap_audio_buffer.latency`, per bus, in every block (`timing.clap#3`) | Mapped `IAudioPresentationLatency::setAudioPresentationLatencySamples`, per bus, samples | Mapped `kAudioUnitProperty_PresentationLatency` (40), per scope and element, seconds; v3 `contextPresentationLatency` | N/A (no opcode in `aeffectx.h`) |
| reset | `reset` (no start follows: `timing.reset#6`) | `setProcessing(false)` then `(true)` | `AudioUnitReset` with scope Global and element 0 (`timing.au#9`), on the host's own thread holding the claim, never beside a render | `effStopProcess`, `effMainsChanged` 0, `effMainsChanged` 1, then `effStartProcess` (practice, not in the header: `timing.amb#14`) |
| seek | transport event | `ProcessContext` | **Missing** reset ("Hosts should call this ... when seeking") | `kVstTransportChanged` |
| prefetch | N/A (`clap/` has no prefetch mode) | **Missing** `IPrefetchableSupport` (ext) | N/A (`AudioUnitProperties.h` has no prefetch mode) | **Missing** process level Prefetch (3), distinct from Offline (4) |
| `CONTINUE_IF_NOT_QUIET` | **Missing** (ext) | N/A (`ivstaudioprocessor.h` has no such status) | N/A (`AUComponent.h` has no such status) | N/A (`aeffectx.h` has no such status) |

## 7. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. *Retired:* the refusal of an offline render for a plugin with a hard real-time
   requirement is the host's choice, now `timing.amb#11`. `timing.clap#1`
2. `steady_time` is not lost across a skip: the value of a woken instance's first block is
   at least the previous value plus the frames of every block in between, skipped blocks
   included, so the difference of two calls is the time slept. (process.h)
   `timing.clap#2`
3. Each audio buffer carries in `latency` the presentation latency of its bus: for an input
   buffer the time since the audio was acquired, for an output buffer the time until it is
   presented. (audio-buffer.h) `timing.clap#3`
4. A host callback that moves a figure is allowed in the context its header tags it with
   (`fund.context#9`): `latency.changed` on `main` and only while the plugin is being
   activated (the host maps that to `loaded`); `tail.changed` on `audio`; `request_restart`
   and `request_process` from any thread. (latency.h, tail.h, host.h) `timing.clap#4`

### VST3

1. A switch between the realtime and prefetch process modes is made per block, without
   a restart. (ivstaudioprocessor.h) `timing.vst3#1`
2. A switch between realtime or prefetch and offline is made by a restart through
   `setupProcessing`. (ivstaudioprocessor.h) `timing.vst3#2`
3. A presentation latency is told on `main`, and only while the instance is active and not
   processing: the header tags it `[UI-thread & Activated]`, a stage it lists apart from
   `Processing`. (ivstaudioprocessor.h) `timing.vst3#3`
4. Each plugin that adds latency (a non-zero `getLatencySamples`) raises the input
   presentation latency of the plugins after it and the output presentation latency of the
   plugins before it in the routing graph; the host's figures follow. (ivstaudioprocessor.h)
   `timing.vst3#4`
5. Where the signal is read from a file the first plugin's input figure is 0; where it is
   written to a file the last plugin's output figure is 0. Where the input comes from a
   device the initial input figure is the device's input latency; where the output goes to a
   device the initial output figure is the device's output latency. (ivstaudioprocessor.h)
   `timing.vst3#5`

### AU

1. The offline render level and the longest block (`maximumFramesToRender`) are set before
   the unit is asked to allocate its render resources, and the longest block is not changed
   while they are allocated. (AUAudioUnit.h) `timing.au#1`
2. A reset never overlaps a render. (AUComponent.h) `timing.au#2`
3. A reset is not made from a realtime thread: the header says it should "generally" not
   be, and the host never does (the host's choice, stronger than the header).
   (AUComponent.h) `timing.au#3`
4. No render asks for more frames than the maximum frames per slice the unit was given.
   (AudioUnitProperties.h) `timing.au#4`
5. The host tells each active input and output bus its presentation latency, in seconds.
   (AudioUnitProperties.h, AUAudioUnit.h) `timing.au#5`
6. A bus's figure accounts for the units chained before it (an input) or after it (an
   output): a chained unit's input presentation latency is the previous unit's input
   latency plus its processing latency; an output's is the next unit's presentation latency
   plus its processing latency. (AUAudioUnit.h) `timing.au#6`
7. The property is written and never read back: the host's record is the only reading
   of the figure. (AudioUnitProperties.h) `timing.au#7`
8. Where the input comes from a device, the initial input figure is the device's
   presentation latency, its safety offset and its latency; where the output goes to a
   device, the initial output figure is the device's latency, which is its I/O buffer size,
   its safety offset and its latency. Where the signal is read from a file the first unit's
   input figure is 0, and where it is written to a file the last unit's output figure is 0.
   (AudioUnitProperties.h) `timing.au#8`
9. `AudioUnitReset` is called with scope Global and element 0, which the header calls
   "typically" the scope and the element. (AUComponent.h) `timing.au#9`
10. Each render is stamped with a valid sample time that rises by the frames of the previous
    render; a skipped block makes the next stamp jump, which the unit reads as a
    discontinuity in its timeline, so the reset of a woken instance is made once
    (`timing.reset#1`). (AUComponent.h) `timing.au#10`

### VST2

1. The plugin's delay is read after the plugin is turned on. (aeffect.h)
   `timing.vst2#1`
2. The block size given is the maximum: no block is longer. (aeffect.h) `timing.vst2#2`

## 8. Format text is ambiguous or silent

1. *VST3.* The stage at which latency and tail are read: `getLatencySamples` and
   `getTailSamples` are tagged "Setup Done" and `kLatencyChanged` says latency is read
   "after setActive (true)". The host reads both after activation, a state later than the one
   the tag lists. (practice, not in the header) `timing.amb#1`
2. *VST3.* The idle flush: the header says a bus buffer's `numChannels` "could be set to
   value '0' when the host wants to flush the parameters (when the plug-in is not
   processed)", while `process` is tagged `[processing-thread & Processing]`. The host's
   flush is a `process` call with `numSamples` 0 and `numChannels` 0 in every
   `AudioBusBuffers` (`numInputs` and `numOutputs` stay the bus counts), the parameter
   changes as for a block, made while the instance is in `Processing` (`setProcessing(true)`
   was called before it), as the tag requires. (practice, not in the header, except the
   `numChannels` sentence) `timing.amb#2`
3. *VST3.* Whether a tail includes latency: the header says "x * sampleRate when x Sec
   tail" and nothing of latency. The tail excludes latency (`timing.model#2`).
   `timing.amb#3`
4. *AU.* What a reset clears: the header says "any render state". The host takes it to
   clear render state only, not parameters or properties. `timing.amb#4`
5. *AU.* How seconds become frames: the header says latency and tail are seconds and
   "a conservative estimate". The host converts latency by rounding to the nearest frame
   and the tail by rounding up, at the activation's rate. (practice, not in the header)
   `timing.amb#5`
6. *AU.* Which call allocates render resources in the version 2 calls: the header names
   `allocateRenderResources` of `AUAudioUnit` (`timing.au#1`). The host takes
   `AudioUnitInitialize` to be it and sets both values before it. (practice, not in the
   header) `timing.amb#6`
7. *VST3.* What a presentation latency counts: the header names the plugins' reported
   latencies and the endpoints' device latencies and defines the figure as the time until
   the signal arrives or is presented. The host counts every delay on that path: the
   plugins' reported latencies, the delay the graph adds to compensate, and the hosting's.
   (practice, not in the header) `timing.amb#7`
8. *AU.* How frames become seconds for a presentation latency: the host divides by the
   activation's rate and does not round. (practice, not in the header) `timing.amb#8`
9. *AU.* When a presentation latency is written: the header names no stage and says it
   "should be set". The host writes after load and again at a change
   (`timing.presentation#8`). (practice, not in the header) `timing.amb#9`
10. *AU.* How one value is per bus in version 3: `contextPresentationLatency` is one
    property on the unit, "set on each active bus", and the header does not say how one
    value is per bus. The host uses the version 2 property per scope and element.
    (practice, not in the header) `timing.amb#10`
11. *CLAP.* Whether a plugin with a hard real-time requirement is rendered offline:
    `has_hard_realtime_requirement` is "especially useful for plugin acting as a proxy to
    an hardware device" and the header binds no host duty to it. The host does not render
    such a plugin offline and refuses the render by name. (practice, not in the header)
    `timing.amb#11`
12. *CLAP.* The unit and the unknown value of `clap_audio_buffer.latency`: the header says
    "latency from/to the audio interface". The host writes frames, and 0 where it does not
    know. (practice, not in the header) `timing.amb#12`
13. *VST2.* What the tail and `audioMasterIOChanged` mean: the header gives the tail as
    "tail size" with "0 is default (return 1 for 'no tail')" and no unit, and
    `audioMasterIOChanged` as "1 if supported" with no meaning. The host reads the tail in
    samples, and takes an `IOChanged` from the plugin to mean that its latency, tail or
    pins changed. (practice, not in the header) `timing.amb#13`
14. *VST2.* What a reset is: the header has `effStopProcess`, `effStartProcess` and
    `effMainsChanged` and no reset opcode, and plugins commonly clear their delay lines in
    `resume` (`effMainsChanged` 1). The host's reset is `effStopProcess`, then
    `effMainsChanged` 0, then `effMainsChanged` 1, then `effStartProcess`, in that order.
    The two process calls are made only where the instance was processing and
    `timing.reset#6` allows them; the two `effMainsChanged` calls are always made. The
    plugin may allocate in them: they are made on the thread holding the claim, between
    blocks (`timing.reset#5`). (practice, not in the header) `timing.amb#14`

## 9. Notices and counters

The latency and tail notices are stated by `timing.notice#1`.

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `timing.notice#2` | `timing.latency-past-limit` | a latency past the host's limit is compensated at the limit (`timing.model#3`) | coalesced level |
| `timing.notice#3` | `timing.mode-declined` | the plugin declined the render mode (`timing.mode#3`) | ordered, once per mode |

| id | counter | counts |
|---|---|---|
| `timing.counter#1` | `timing.skipped-blocks` | blocks skipped for a quiet instance (`timing.skip#4`) |
| `timing.counter#2` | `timing.mode-declines` | declines of the render mode (`timing.mode#3`) |

Blocks silenced by a restart are counted in `life.restart-silent-blocks`
(`life.counter#1`).

## 9a. Hosting

1. The same in both hostings (`fund.hosting#2`): the host reads latency and tail from the
   instance wherever it runs, a restart for a latency change is made by the host in both
   (`timing.latency#1`), and the presentation figures cross the process edge as levels per
   bus (`timing.presentation#11`). The latency the hosting itself adds is the `hosting` field
   of the reading (`fund.hosting#6`). `timing.hosting#1`

## 10. Differences from the code today

- CLAP: a skipped instance is never stopped (`timing.skip#4`).
- AU: a reset runs on the realtime thread, serialized with the render (`timing.reset#5`).
- A latency past the limit is clamped without a notice.
- Waking a skipped instance does not reset it; skipped blocks are not counted.
- An AU is not reset at a seek; the app has no reset operation.
- The render-mode tell waits in process, off `main`: it runs on the main thread's next tick and
  answers `false` when that does not come within the deadline. Out of process it is queued as a
  setting and waits for nothing.
- The app-facing latency notice is the graph's, not the plugin's; the two figures are
  not read apart.
- Presentation latency (`timing.presentation`): VST3's call (`set_audio_presentation_latency`
  in tutti-vst3-ffi) and AU's property (`set_presentation_latency` in tutti-au-ffi and
  tutti-au-host, per direction and bus) are bound and unused above the format hosts; the
  graph computes no figure: **Missing**. No contract case.
