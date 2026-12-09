# Lifecycle operations

Status: draft. Chapter short name: `life`.
Extensions named: `tutti.ext.clap.process-status`.
Fundamentals 1.4 states the stages and their rules; this chapter states the operations
that move an instance between them. `load.load` is in Discovery and loading.

## 1. Model

```wit
// `processor` is declared once, with the other objects (`fund.lifecycle#3`).
record activation { rate: sample-rate, max-block: frames, min-block: frames,
                    width: sample-width, mode: render-mode }
variant activate-error { refused(activate-refused), unreached(unreached),
                         declined(activate-declined), failed(activate-failure) }  // causes: glossary
record activate-declined { part: activation-part, left: rollback }
record activate-failure { cause: activate-failed, left: rollback }
enum activation-part { rate, block-size, width, layout, setting }  // `setting`: the activation as a whole
variant deactivate-error { refused(deactivate-refused), unreached(unreached),
                           declined(deactivate-declined) }  // causes: glossary
record deactivate-declined { processor: processor }          // the instance stays `active & idle`
```

1. An active instance has one **processor**. The **claim** on it is held by one thread at
   a time; the thread holding the claim is that instance's `audio` context, whichever
   OS thread it is (`fund.context#8`). `life.model#1`
2. While a render runs the instance, the render holds the claim. While none does, the
   host holds it on a thread of its own that is not `main`, and makes there every call
   the format confines to the audio thread: a parameter flush (`fund.wanted#8`), a stop
   of processing, a reset. `life.model#2`

## 2. Operations

### life.activate   [draft]
```
tags:      [app -> host, control & loaded]
signature: activate(plugin: borrow<plugin>, with: activation) -> future<result<processor, activate-error>>
```
1. Before the format's activation the host applies what the format takes before it, in
   the order of the format's row (§4): for VST3 the wanted layout (`ports.propose#4`),
   the setup (rate, block sizes, width, render mode), bus activation (each bus active as
   the applied layout wants, the rest not: `ports.active#1`), then activation;
   for the others the wanted layout, bus activation, the rate, block sizes and width,
   the render mode. `life.activate#1`
2. A part the plugin does not take is `declined`, naming the part (`setting` where the
   format refuses in one call that names no part: CLAP `activate`, VST2 `effMainsChanged`),
   and the host goes on as `fund.lifecycle#11` says; the error carries the outcome (`rollback`): *inactive* (the
   host did not activate again; the instance is `loaded` and carries the declined
   activation, `fund.lifecycle#10`), *rolled-back* (the instance is `active & idle` with
   the setting the plugin last accepted, and the error hands its processor), or
   *rollback-declined* (the plugin declined the setting it had last accepted too; the instance is `loaded`, carrying the declined activation).
   Where the format cannot hand the instance back, the instance is `lost` and the
   answer is `unreached(lost)` (`fund.lifecycle#7`). `life.activate#2`

   *Retired: the activation parts `mode` and `start`.* A plugin that declines the render
   mode keeps processing and the activation stands (`timing.mode#3`); processing starts
   at the first block, not in the activation, and a start the format declines leaves the
   instance `active & idle` (`process.block#2`, `fund.lifecycle#9`). Neither can decline
   an activation; their ids in `activation-part` are not reused.
3. On success the instance is `active & idle`; latency and tail are read
   (`timing.read#1`), then pending values are flushed (`fund.wanted#8`).
   `life.activate#3`
4. Releasing the answer before it completes deactivates what was activated.
   `life.activate#4`
5. A failed activation's cause is the format's returned error text or code, kept
   verbatim. `life.activate#5`
6. A VST3 bus is never activated or deactivated while the instance is active.
   `life.activate#6`
7. An activation the plugin or the format answers with an invalid answer or an error
   (`failed`) carries the same outcome as `#2`. `life.activate#7`

### life.deactivate   [draft]
```
tags:      [app -> host, control & active]
signature: deactivate(plugin: borrow<plugin>, processor: own<processor>) -> future<result<_, deactivate-error>>
```
1. The host stops processing where the claim is held, takes the processor back, then
   deactivates (`fund.lifecycle#18`). The instance is `loaded`. `life.deactivate#1`
2. Wanted values, the wanted layout and the app's levels are kept. `life.deactivate#2`
3. Where the format's deactivate returns a result (§4) and the plugin declines it, the
   answer is `declined` and carries the processor back; the instance stays `active &
   idle` (it was stopped by `#1`), and the wanted values are as before
   (`fund.lifecycle#13`). Where the format's deactivate cannot fail (CLAP), no such
   answer exists. `life.deactivate#3`

### life.restart (the host's own)   [draft]
```
tags: [host -> plugin, control & active]
```
1. A restart is a deactivate and an activate with the same activation, made by the host
   when a plugin's change requires one (`ports.change#1`, `timing.latency#1`) or a
   level can only be given by one (`timing.mode#2`). `life.restart#1`
2. From the request until the instance processes again its output is silent, and the
   blocks are counted in `life.restart-silent-blocks` and not in `fund.silent-blocks`:
   a block is counted once. `life.restart#2`
3. A restart whose activation is declined ends as `fund.lifecycle#11` says (`loaded`
   carrying the declined activation, or rolled back), and raises
   `life.restart-declined`, naming the outcome. `life.restart#3`
4. Requests arriving during a restart are folded into it, not queued behind it.
   `life.restart#4`

### life.close   [draft]
```
tags: [app -> host, control]
```
1. Releasing an instance deactivates it if active, closes its editor, destroys it on
   `main` (or ends its server), and runs its module's exit when it was the last
   (`load.module#1`). `life.close#1`

## 3. Loss

1. An instance becomes `lost` with a cause (`fund.failure`). Its processor renders
   silence; every operation on it is refused as lost (`fund.error#13`), except reading
   its last state (`state.last#1`) and its counters, and `life.close`. `life.lost#1`
2. A lost instance stays lost, in either hosting; a new load replaces it with a new
   instance (`load.reload#1`, `fund.failure#7`). `life.lost#2`

## 4. Format mapping

| step | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| activate | `activate(rate, min, max)` `[main]` | `setBusArrangements`, `setupProcessing`, `activateBus`, `setActive(true)` | `MaximumFramesPerSlice`, stream formats, `AudioUnitInitialize` | rate, block size, `effMainsChanged(1)` |
| start | `start_processing` `[audio]`, at the first block | `setProcessing(true)` | N/A (no call starts processing on a hosted unit: "Input/output units add an additional notion of Start and Stop", AUComponent.h) | `effStartProcess` |
| stop | `stop_processing` `[audio]` | `setProcessing(false)` | N/A (no call stops processing on a hosted unit: AUComponent.h) | `effStopProcess` |
| deactivate | `deactivate` `[main]`: N/A as a refusal (returns `void`: plugin.h) | `setActive(false)`; a failed result is the plugin's no | `AudioUnitUninitialize`; an error status is the unit's no | `effMainsChanged(0)`: N/A as a refusal (the header gives the opcode no result: aeffect.h) |
| changes needing a restart | rate, block sizes, ports, latency | rate, block sizes, width, mode, buses, latency | rate, maximum frames, formats, render mode | rate, block size, pins |
| destroy | `destroy` `[main]` | `terminate`, then release | `AudioComponentInstanceDispose` | Mapped `effClose` (`aeffect.h`: "no arguments"), sent once when the instance owner drops, after `effMainsChanged(0)` if the effect was resumed; a drop off the loading thread hands the close to the main thread's next main-work run |
| idle flush | `params.flush` on the claim's thread | a `process` call with `numChannels` 0 on every bus, between `setProcessing(true)` and `setProcessing(false)` (`life.vst3#17`) | `AUParameterSet` (`AudioUnitUtilities.h`) | `setParameter` |

## 5. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. If `init` returns false the host destroys the plugin instance, and calls no other
   method of it first. (plugin.h) `life.clap#1`
2. `request_restart` is the neutral restart (`life.restart#1`): the host deactivates and
   then reactivates the instance, on `main`. A `rescan` a plugin makes for a change that
   cannot apply while active (note ports; audio ports; parameters, `RESCAN_ALL`) arrives
   when the host calls `deactivate`, or after it; the host serves it there, so that the
   plugin's flags that need `!active` are legal, and then activates. The request may be
   delayed and arrives on any thread (`[thread-safe]`); it is recorded where it arrives and
   acted on at the main pump. (host.h, note-ports.h, params.h, audio-ports.h) `life.clap#2`
3. `request_process` ("Request the host to activate and start processing the plugin") is
   honoured: an instance whose wanted stage is `active`, asleep or stopped by the host, is
   started at the next block; an instance the app deactivated is not activated by the
   host, and the notice `ext-clap-process-status.activation-wanted` tells the app. The
   request arrives on any thread (`[thread-safe]`). (host.h) `life.clap#3`
4. The host calls `get_extension` on a plugin only after `init` has been called. (plugin.h)
   `life.clap#4`

### VST3

1. Restart flags arrive combined, and the host honours every bit set, each as the
   statements below say. (ivsteditcontroller.h) `life.vst3#1`
2. `kReloadComponent`: the host closes the instance and loads it again; it unloads
   controller and processor completely. The new instance is given a state only where the
   app's policy says so (`load.reload#2`). (ivsteditcontroller.h) `life.vst3#2`
3. `kIoChanged`: the host deactivates, asks the plugin for its wanted bus
   configurations, adapts, and reactivates (`ports.change#1`). (ivsteditcontroller.h)
   `life.vst3#3`
4. `kLatencyChanged`: the host deactivates and reactivates, then reads the latency.
   (ivsteditcontroller.h) `life.vst3#4`
5. `kPrefetchableSupportChanged`: the host deactivates, reads the prefetch support, and
   reactivates. (ivsteditcontroller.h) `life.vst3#5`
6. `kParamValuesChanged` and `kParamTitlesChanged`: the host invalidates its caches,
   re-reads the values or the infos, and raises `params.rescanned`; nothing restarts.
   (ivsteditcontroller.h) `life.vst3#6`
7. `kMidiCCAssignmentChanged`: the host rebuilds the declared table, re-reads the
   program-change parameters (`stepCount` and `unitId`), and raises `midimap.changed` and
   `params.rescanned`; nothing restarts. (ivsteditcontroller.h) `life.vst3#7`
8. `kNoteExpressionChanged` and `kKeyswitchChanged`: the host re-reads the note
   expression and key switch information and raises `notes.names-changed`; nothing
   restarts. (ivsteditcontroller.h) `life.vst3#8`
9. `kIoTitlesChanged`: the host re-reads the bus titles and raises `ports.changed`
   without lost wires (`ports.change#4`); nothing restarts. (ivsteditcontroller.h)
   `life.vst3#9`
10. `kRoutingInfoChanged`: the host re-reads the routing information (**Missing**).
    (ivsteditcontroller.h) `life.vst3#10`
11. A refused `initialize` is followed by no `terminate`; the host releases the object.
    (ipluginbase.h) `life.vst3#11`
12. *Retired: the claim that host objects outlive `terminate` is the host's choice, not the
    header's (it asks the plugin to release them); it is `life.amb#5`.* `life.vst3#12`
13. The component handler is set on the controller; it is mandatory when the host uses
    the controller. (ivsteditcontroller.h) `life.vst3#13`
14. The component and the controller are each connected to the other, and a
    disconnection needs the connected state. (ivstmessage.h) `life.vst3#14`
15. Every call the header tags `UI-thread` (the methods of the component, the processor
    except `process`, the controller and the interfaces beside it) is made on `main`
    (out of process, the server's main thread), one at a time; a call asked for from
    another context waits for the pump (`fund.context#6`). `setProcessing` may also be
    made by the thread that holds the claim, and `process` only there.
    (ivstcomponent.h, ivstaudioprocessor.h, ivsteditcontroller.h) `life.vst3#15`
16. The context passed to a component's and to a controller's `initialize` is the host
    application object, which implements `IHostApplication` and `IPlugInterfaceSupport`
    (and, on Linux, `IRunLoop`); every host object answers `queryInterface` with a
    counted reference for an interface it implements and `kNoInterface` for any other.
    (ipluginbase.h, ivstpluginterfacesupport.h, iplugview.h, funknown.h) `life.vst3#16`
17. An idle flush (`fund.wanted#8`) is a `process` call in which every
    `AudioBusBuffers.numChannels` is 0 (the header: "when the host wants to flush the
    parameters (when the plug-in is not processed)"); because `process` is tagged
    `[processing-thread & Processing]`, the host calls `setProcessing(true)` before it and
    `setProcessing(false)` after it, on the thread that holds the claim, and the stage
    stays `active & idle`. (ivstaudioprocessor.h) `life.vst3#17`

### AU

1. An instance-invalidation notification makes the instance lost, with that cause.
   (AUComponent.h) `life.au#1`
2. A call into the unit that returns `kAudioComponentErr_InstanceInvalidated` ("The
   component instance's implementation is not available, most likely because the process
   that published it is no longer running") makes the instance lost, with that cause, as
   `#1` does. (AUComponent.h) `life.au#2`

## 6. Format text is ambiguous or silent

1. *VST3.* Whether a component may be its own controller: no header says so; the
   header gives `getControllerClassId`. The host uses one object for both roles when
   the object implements both. (practice, not in the header) `life.amb#1`
2. *VST3.* Whether the component handler is set before any other controller call, and
   whether both connection ends are disconnected before `terminate`: the header gives
   each call's stage only. The host sets the handler first and disconnects first.
   (practice, not in the header) `life.amb#2`
3. *VST2.* The order of activation: the header lists `effSetSampleRate`, `effSetBlockSize`
   and `effMainsChanged` and gives no order. The host sends the rate and the block size
   before `effMainsChanged(1)`. (practice, not in the header) `life.amb#3`
4. *VST3.* The numbers of frames of an idle flush: the header gives the channel count (0)
   and says nothing of `numSamples`. The host sets `numSamples` to 0 in a flush.
   (practice, not in the header) `life.amb#4`
5. *VST3.* The host objects handed to a plugin outlive `terminate`: the header asks the
   plugin to release its references to them ("You have to release all references to any
   host application interfaces") and says nothing of the host's side. The host keeps them
   alive until after `terminate` has returned. (practice, not in the header) `life.amb#5`

## 7. Counters and notices

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `life.notice#1` | `life.restart-declined` | a host restart's activation was declined: the outcome of `fund.lifecycle#11` | ordered |
| `life.notice#2` | `life.lost` | the instance is lost, with its cause | ordered |

| id | counter | counts |
|---|---|---|
| `life.counter#1` | `life.restart-silent-blocks` | blocks rendered silent across a restart |

## 8. Differences from the code today

- VST3: `kIoTitlesChanged`, `kRoutingInfoChanged` and `kKeyswitchChanged` raise nothing
  (`life.vst3#9`, `#10`, `#8`).
- AU: no handling of an instance-invalidation notification was found (`life.au#1`).
- While no render runs, out of process the server's render lane holds the processor and
  flushes on its own thread; in process no thread of the host's own exists: `main` holds
  the processor, a CLAP stop waits for the next deactivation, and a reset is owed
  (`life.model#2`).
- VST3: an idle flush calls `process` without `setProcessing(true)` before it
  (`life.vst3#17`).

## 9. Hosting

1. Every operation in this chapter is the same in both hostings. `life.hosting#1`
2. `life.activate` and `life.deactivate` answer by a `future` in both (`fund.wait#1`); in
   process the plugin's calls run on the thread that makes them (on `main` where the
   format confines them), out of process they cross to the server and the answer may be
   *unreached* (`fund.error#5`): *stalled* when its deadline passes (`fund.wait#3`),
   *lost* when the server ends. `life.hosting#2`
3. A loss in process by a crash takes the app's process (`fund.failure#4`); out of process
   it makes the instance `lost` (`life.lost#1`) and no other instance (`fund.hosting#7`).
   `life.hosting#3`
4. Closing an out-of-process instance ends its server (`fund.hosting#5`). `life.hosting#4`
