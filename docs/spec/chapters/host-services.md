# Host services

Status: draft. Chapter short name: `services`.
Extensions named: `tutti.ext.clap.thread-pool`, `tutti.ext.clap.context-menu`,
`tutti.ext.vst3.context-menu`, `tutti.ext.vst3.message`, `tutti.ext.vst3.data-exchange`,
`tutti.ext.vst3.progress`, `tutti.ext.clap.undo` (draft), `tutti.ext.clap.event-registry`,
`tutti.ext.vst2.file-selector`, and each CLAP draft under its own name.

## 1. The main pump

1. A plugin's request for main-thread service (a callback, a timer, a watched
   descriptor, idle) is recorded without waiting, from any thread it may come from, and
   served on `main` by the host's pump. `services.pump#1`
2. Every instance is serviced, with or without an open editor, in both hostings.
   `services.pump#2`
3. Requests of one kind coalesce. A timer fires once when at least one period has
   elapsed, not once per missed period; a descriptor is level-triggered.
   `services.pump#3`
4. In process, the app runs the pump; out of process, the server runs it. The host serves
   a request as soon as practicable, usually in the next main-thread slice. A figure in a
   format header (CLAP's `request_callback`: "typically within 33ms / 30hz") is typical and
   not a bound a plugin may rely on: under load the wait may be much longer.
   (host.h) `services.pump#4`
5. Work the host itself defers to `main` is held in a capacity fixed at load and counted
   in `services.deferred-dropped` when refused; an app that never pumps cannot grow it
   without limit. `services.pump#5`
6. A timer whose period is 33 ms or longer is never lengthened; a shorter one may be.
   (timer-support.h) `services.pump#6`

## 2. Fixed answers

1. Thread identification: a thread holding an instance's audio claim is the audio
   thread and not the main thread, whatever the OS calls it. `services.thread#1`
2. Log lines are kept in a capacity fixed at load and counted in `services.log-lost` when
   lost; none is written from `audio`. `services.log#1`
3. A service the host does not provide answers the format's "not available"; it is
   never a stub that pretends. `services.absent#1`

## 3. Values from the app

```wit
record host-identity { name: string, vendor: string, url: string, version: string }
record track-info { name: option<string>, color: option<rgba>, kind: option<track-kind> }
```
1. Host identity is given when the host is created and never blank; unset, it is
   the host implementation's own. Each format is given the fields it carries. `services.identity#1`
2. Track info is a per-instance level with wanted and applied; absent fields are told
   as unknown. `services.track#1`
3. Track info is applied after the format's call, made on `main`, returns.
   `services.track#2`

## 4. Thread pool (`tutti.ext.clap.thread-pool`)

1. A plugin's tasks run on the render's own helpers with the caller taking part; the
   request returns when no participant is inside the job. `services.pool#1`
2. Refused, with nothing run: outside the instance's `process`, for another instance,
   or when no helper is free. Never queued, never waited for. `services.pool#2`
3. The same in both hostings. `services.pool#3`
4. A request is also refused, with nothing run, while another request of the instance is
   running (the header: it "can't be called concurrently"). `services.pool#4`
5. A request is also refused, with nothing run, when it is made from inside a task of the
   pool (the header: it can't be called "from the thread pool"). `services.pool#5`

## 5. Format mapping

| service | CLAP | VST3 | AU | VST2 |
|---|---|---|---|---|
| main callback | Mapped `request_callback` | N/A (`ivsthostapplication.h` has no main-thread request) | N/A (`AudioUnitProperties.h` has no such call) | **Missing** `audioMasterIdle` (`aeffect.h`: "no arguments"): a plugin's request for main-thread service |
| display update | Mapped `chapters/parameters.md` §8, row "rescan" | Mapped `chapters/parameters.md` §8, row "rescan" | Mapped `chapters/parameters.md` §8, row "rescan" | Mapped `audioMasterUpdateDisplay` (`aeffectx.h`: "no arguments") as `chapters/parameters.md` §8, row "rescan" |
| offline tasks | N/A (`host.h` has no offline-task call) | N/A (`ivsthostapplication.h` has no offline-task call) | **Missing** `kAudioUnitType_OfflineEffect`, `kAudioOfflineUnitRenderAction_Preflight`, `kAudioOfflineUnitRenderAction_Render` (`AUComponent.h`: an offline effect "is used to process data from a file" with a priming stage) | **Missing** `effOfflineNotify`, `effOfflinePrepare`, `effOfflineRun`, `audioMasterOfflineStart`, `audioMasterOfflineRead`, `audioMasterOfflineWrite`, `audioMasterOfflineGetCurrentPass`, `audioMasterOfflineGetCurrentMetaPass` (`aeffectx.h`: `VstOfflineTask`, `VstAudioFile`) |
| vendor-defined call | **Missing** `clap_host.get_extension` with an id the spec does not define (`host.h`: "Query an extension") | **Missing** `FUnknown::queryInterface` for an interface the spec does not define (`funknown.h`) | **Missing** `AudioUnitGetProperty`, `AudioUnitSetProperty` with a property id the spec does not define (`AUComponent.h`) | **Missing** `audioMasterVendorSpecific` (`aeffectx.h`: "no definition, vendor specific handling") |
| timers | Mapped `timer-support` | Mapped `IRunLoop` (Linux) | N/A (`AudioUnitProperties.h` has no timer call) | N/A (`aeffectx.h` has no timer opcode) |
| descriptors | Mapped `posix-fd-support` (unix) | Mapped `IRunLoop` (Linux) | N/A (`AudioUnitProperties.h` has no descriptor call) | N/A (`aeffectx.h` has no descriptor opcode) |
| thread check | Mapped `thread-check` | N/A (`ivstcomponent.h` tags threads in comments and offers no query) | N/A (`AudioUnitProperties.h` has no such call) | Mapped `audioMasterGetCurrentProcessLevel` (`services.vst2#3`) |
| log | Mapped | N/A (`ivsthostapplication.h` has no log call) | N/A (`AudioUnitProperties.h` has no log call) | N/A (`aeffectx.h` has no log opcode) |
| identity | Mapped, fixed; **Missing** from the app | Mapped name; **Missing** from the app | **Missing** | Mapped; **Missing** from the app |
| track info | Mapped | Mapped `IInfoListener` | **Missing** `ContextName` | N/A (`aeffectx.h` has no track-info opcode) |
| thread pool | Mapped `thread-pool` on the render's helpers (`services.pool#1`-`#5`); the refusal count is **Missing** (`services.counter#3`) | N/A (`ivsthostapplication.h` has no pool call) | N/A (`AudioUnitProperties.h` has no pool call) | N/A (`aeffectx.h` has no pool opcode) |
| context menu | **Missing** | **Missing** `IComponentHandler3` | N/A (`AudioUnitProperties.h` has no menu call) | N/A (`aeffectx.h` has no menu opcode) |
| messages | N/A (`clap/` has no message object) | Mapped `IConnectionPoint` | N/A (`AudioUnitProperties.h` has no message call) | N/A (`aeffectx.h` has no message opcode) |
| data exchange | N/A (`clap/` has no data-exchange call) | **Missing** | N/A (`AudioUnitProperties.h` has no such call) | N/A (`aeffectx.h` has no such opcode) |
| progress | **Missing** (draft) | Mapped | N/A (`AudioUnitProperties.h` has no progress call) | N/A (`aeffectx.h` has no progress opcode) |
| undo, other drafts | **Missing** | N/A (`ivsteditcontroller.h` has no undo call) | N/A (`AudioUnitProperties.h` has no undo call) | N/A (`aeffectx.h` has no undo opcode) |
| file selector | N/A (`clap/` has no file-selector call) | N/A (`ivsthostapplication.h` has no file-selector call) | N/A (`AudioUnitProperties.h` has no file-selector call) | **Missing** |
| which host interfaces exist | N/A (`get_extension` answers per extension, `services.absent#1`) | Mapped `IPlugInterfaceSupport` | N/A (`AudioUnitProperties.h` has no such query) | N/A (`audioMasterCanDo` is the VST2 query: `services.vst2#1`) |
| system time | N/A (`host.h` has no clock call) | **Missing** `IComponentHandlerSystemTime` | N/A (`AudioUnitProperties.h` has no such host call) | N/A (`aeffectx.h` has no such opcode) |
| language, directory | N/A (`host.h` has no such call) | N/A (`ivsthostapplication.h` has no such call) | N/A (`AudioUnitProperties.h` has no such call) | language Mapped `audioMasterGetLanguage`; directory **Missing** `audioMasterGetDirectory` (the header's return is an FSSpec on macOS, else a `char*`) |

## 5a. Hosting

1. The services are the same in both hostings (`fund.hosting#2`); what differs is who runs
   the pump (`services.pump#4`) and where the plugin's tasks run (`services.pool#1`). Out of
   process the server answers a plugin's service call itself, in its own contexts
   (`fund.context#5`). `services.hosting#1`

## 6. Format obligations

A format with no subsection has no obligation here beyond the neutral statements. Each
statement binds the host's mapping of that format only (`00-conventions.md` §0.2).

### CLAP

1. The host answers an extension by its stable id and by its compatibility id alike.
   (audio-ports-activation.h) `services.clap#1`
2. The host's answer to whether a rescan flag is supported is true only for a flag it
   handles when a plugin asks for that rescan. (audio-ports.h) `services.clap#2`
3. The dialects the host reports for note ports are the dialects it speaks.
   (note-ports.h) `services.clap#3`
4. A host callback a CLAP plugin makes is allowed in the context its header tags it
   with (`fund.context#9`): `get_extension`, `request_restart`, `request_process`,
   `request_callback`, `log`, `is_main_thread` and `is_audio_thread` from any thread
   (`[thread-safe]`); the timer, file-descriptor and track-info calls on `main`; and
   `request_exec` of the thread pool on `audio`. (host.h, log.h, thread-check.h,
   timer-support.h, posix-fd-support.h, track-info.h, thread-pool.h) `services.clap#4`

### VST3

1. The host's answer to whether an interface is supported is truthful: it says yes for
   an interface it supports or uses. (ivstpluginterfacesupport.h) `services.vst3#1`
2. The host's instance factory creates messages, and a message gives its attribute list.
   (ivsthostapplication.h, ivstmessage.h) `services.vst3#2`
3. The run loop is available to a plugin before any editor exists. (iplugview.h)
   `services.vst3#3`
4. The context the host passes to a component's and to a controller's `initialize` is not
   null and implements `IHostApplication`; the same context answers `IPlugInterfaceSupport`
   as `services.vst3#1` says; on Linux the context given to
   `IPluginFactory3::setHostContext` provides the run loop.
   (ipluginbase.h, ivstpluginterfacesupport.h, iplugview.h) `services.vst3#4`
5. A host object answers `queryInterface` with `kResultOk` and a counted reference for an
   interface it implements, and `kNoInterface` for one it does not. (funknown.h)
   `services.vst3#5`

### VST2

1. A host `canDo` answer of yes is given only for a behaviour the host implements.
   (aeffectx.h) `services.vst2#1`
2. The host's input and output latency answers are in audio samples. (aeffectx.h)
   `services.vst2#2`
3. The answer to `audioMasterGetCurrentProcessLevel` follows the thread that asks: user
   (1) for a call from `main`, realtime (2) for a call from the thread holding the audio
   claim in a realtime render, offline (4) for that thread in an offline render; sequencer
   (3) is **Missing**. (aeffectx.h) `services.vst2#3`
4. A string asked with `audioMasterCanDo` that has no row `services.cando` is answered 0,
   "don't know". (aeffectx.h) `services.vst2#4`

## 7. Format text is ambiguous or silent

1. *VST2.* What figure the host answers to a latency question: the header gives the
   unit, audio samples, and no figure. The host's answer is the stream's latency, or 0
   named as unknown. (practice, not in the header) `services.amb#1`
2. *VST2.* Which strings the host answers yes to `audioMasterCanDo`: neither header lists
   them. The host answers the strings of the table below and every other string 0, "don't
   know" (`services.vst2#4`, `services.cando#1`-`#14`). (practice, not in the header)
   `services.amb#2`
3. *VST2.* Which side the strings `sendVstEvents`, `sendVstMidiEvent`, `receiveVstEvents`
   and `receiveVstMidiEvent` name when the host answers them: `aeffectx.h` holds no
   `canDo` string table, and its only mention (`audioMasterProcessEvents`, "@see
   AudioEffectX::sendVstEventsToHost") does not say whether `sendVst*` is the plugin sending
   to the host or the host sending to the plugin. The table answers 1 to both pairs, so
   the direction does not change an answer; it is unverified. (practice, not in the
   header) `services.amb#3`

The strings the host answers to `audioMasterCanDo`. The header lists none; each row is
practice, not in the header, and is tied to the statement that implements it. The answer is
1 (yes), or -1 (no) where the row says so. A string the plugin asks the host with
`effCanDo` is the plugin's to answer, not the host's (`fund.capability#6`).

| id | string | answer | implemented by |
|---|---|---|---|
| `services.cando#1` | `sendVstEvents` | 1 | the host's MIDI exchange with the plugin (`notes.deliver#1`, `notes.output#1`; `services.amb#3`) |
| `services.cando#2` | `sendVstMidiEvent` | 1 | the same |
| `services.cando#3` | `sendVstTimeInfo` | 1 | the time info the host fills (`transport.vst2#1`) |
| `services.cando#4` | `sizeWindow` | 1 | the size request (`editor.request#1`) |
| `services.cando#5` | `openFileSelector` | -1 with no handler set | `ext-vst2-file-selector.deliver#7` |
| `services.cando#6` | `closeFileSelector` | -1 with no handler set | `ext-vst2-file-selector.deliver#7` |
| `services.cando#7` | `receiveVstEvents` | 1 | the same exchange (`services.amb#3`) |
| `services.cando#8` | `receiveVstMidiEvent` | 1 | the same |
| `services.cando#9` | `receiveVstSysexEvent` | 1 | a system-exclusive event the plugin emits (`notes.output#1`) |
| `services.cando#10` | `supportShell` | 1 | shell sub-plugins (`loading.md` §6, row "several per file") |
| `services.cando#11` | `shellCategory` | 1 | the current id (`load.id#1`) |
| `services.cando#12` | `acceptIOChanges` | 1 | `audioMasterIOChanged` (`ports.change#1`) |
| `services.cando#13` | `startStopProcess` | 1 | `effStartProcess`, `effStopProcess` (`life.activate#3`, `fund.lifecycle#9`) |
| `services.cando#14` | `supplyIdle` | -1 | `audioMasterIdle` is not served (Appendix C) |

## 8. Notices and counters

This chapter raises no notice. Callbacks that arrive off their allowed context are
counted in `fund.off-context-calls` (`fund.counter#3`).

| id | counter | counts |
|---|---|---|
| `services.counter#1` | `services.deferred-dropped` | host work deferred to `main` and refused at the bound (`services.pump#5`) |
| `services.counter#2` | `services.log-lost` | log lines lost (`services.log#1`) |
| `services.counter#3` | `services.pool-refused` | thread-pool requests refused (`services.pool#2`, `#4`, `#5`) |

## 9. Differences from the code today

- VST2: the host's latency answers are 0 (`services.vst2#2`, `services.amb#1`).
- VST3 progress is Mapped as the spec's target (`tutti.ext.vst3.progress`); only the format
  host's queue receives it today, a queue it shares with the plugin's edits (512 slots,
  the newest dropped), so a `started` or a `finished` can be lost against
  `ext-vst3-progress.model#4`.
- The thread pool in process is the render's helpers; out of process it is the server render lane's own pool, whose helpers park between requests (`services.pool#1`). A refusal is not counted (`services.counter#3`).
- VST2: `audioMasterIdle` is answered and ignored.
- Host identity cannot be set. Deferred main work is unbounded.
- In process, `request_callback` is served for every instance; timers and descriptors are
  served only while an editor is open, so a plugin that uses a timer with no editor is not
  serviced (`services.pump#2`).
