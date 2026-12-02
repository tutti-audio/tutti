# Extension `tutti.ext.au.async-instantiation`

Status: draft. Short name: `ext-au-async-instantiation`. AU only:
`AudioComponentInstantiate`, `+[AUAudioUnit
instantiateWithComponentDescription:options:completionHandler:]`,
`kAudioComponentFlag_RequiresAsyncInstantiation` (8),
`kAudioComponentFlag_CanLoadInProcess` (0x10), `kAudioComponentFlag_IsV3AudioUnit` (4),
`AudioComponentInstantiationOptions` (`LoadOutOfProcess` 1, `LoadInProcess` 2,
`LoadedRemotely` 1<<31), `kAudioUnitProperty_LoadedOutOfProcess` (62),
`AUAudioUnit.isLoadedInProcess`. No other format creates an instance by an asynchronous
call of the OS or has the OS put the instance in a process of its own: `load` §6 rows
"create" and "out of process" are **Missing** for AU only, and CLAP, VST3 and VST2 create
synchronously in the process the host chose. Promoted to `load` if a second format needs
an asynchronous create.

Word: **extension process** is the header's "separate extension service process" in which
the OS may host a version 3 unit. It is not the host's *hosting* (`fund.hosting`: in
process or in a server). A unit loaded by tutti in a server may itself be loaded in the
server's own process or in an extension process, so the two choices combine.

## 1. Model

```wit
enum au-process { default, host-process, extension-process }  // the app's request
enum au-placement { host-process, extension-process }          // what the unit got

record au-instantiation {                // read at describe, from the component flags
  version-3: bool, requires-async: bool, can-load-in-process: bool,
}
// on the load result, for an AU instance: placement: au-placement
// the load takes one more argument for an AU entry: process: au-process
```

1. The description of an AU entry carries `au-instantiation`, read from the component's
   flags without creating an instance (`load.describe#2`). `ext-au-async-instantiation.model#1`
2. A load of an AU entry takes an `au-process` request; `default` passes no option.
   `host-process` asks for in-process loading, `extension-process` for the other; both
   are requests the OS may not grant. For another format the argument does not exist.
   `ext-au-async-instantiation.model#2`
3. The load result of an AU instance says the `au-placement` the unit got. The host reads
   it once, at load, from `LoadedOutOfProcess`, or from `isLoadedInProcess` where the
   property is missing. A request not granted is not an error; the result says what was
   granted. `ext-au-async-instantiation.model#3`
4. An entry that `requires-async` is loaded with the asynchronous call. Any other entry
   is loaded with the synchronous call unless the app asks for the extension process, in
   which case the host uses the asynchronous call, which the header allows for every
   component. `ext-au-async-instantiation.model#4`
5. `host-process` is available on macOS only; on another target the host refuses it by
   name at the call, before the OS is asked (`load.load#1`). The option `LoadedRemotely`
   is never passed. `ext-au-async-instantiation.model#5`

## 2. Operations

```
load (AU entry)   [app -> host, control & out-of-process]   // load.load, with the extra argument of #2
                  [app -> host, main & in-process]
```

The load answers like any load (`load.load`): a `future` in both hostings (`fund.wait#1`),
filled in process at a main pump and out of process by the IPC. For an entry that
`requires-async` both fill it from the OS's completion handler (`op#6`).

control:
1. If the entry's `requires-async` is true, create the instance with the asynchronous
   call, passing the options of #2, and never with the synchronous call.
   `ext-au-async-instantiation.op#1`
2. The completion handler runs on an arbitrary thread. It does nothing but hand the result
   (the instance and its status) to `control`; the load's later steps (`fund.lifecycle#8`)
   run there. `ext-au-async-instantiation.op#2`
3. No host thread waits for the handler (`fund.wait#1`). The thread that started the load
   returns, and the answer is filled when the handler has run. `ext-au-async-instantiation.op#3`
4. A non-zero status in the handler fails the load at stage `instantiation`
   (`load.load#4`): the status is kept verbatim as the cause. `kAudioUnitErr_ExtensionNotFound`
   is *unreached: unavailable*; every other status is *declined*.
   `ext-au-async-instantiation.op#4`
5. Releasing the answer before the handler has run ends the load: the host disposes the
   instance when the handler delivers it (`load.load#5`). `ext-au-async-instantiation.op#5`

6. In process, a load of an entry that `requires-async` stays work the app runs on `main`
   (`fund.hosting#5`). Its answer is the `future` of the load, completed at the next main
   pump after the handler has run (`fund.wait#3`); the host never blocks `main` for the
   handler. (AudioComponent.h: blocking for the completion "can deadlock")
   `ext-au-async-instantiation.op#6`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. A component whose flags carry `RequiresAsyncInstantiation` is created with
   `AudioComponentInstantiate` (or the `AUAudioUnit` class method), never
   `AudioComponentInstanceNew`; the call may be used for others. (AudioComponent.h)
   `ext-au-async-instantiation.au#1`
2. The main thread never waits for the completion handler. (AudioComponent.h, AUAudioUnit.h)
   `ext-au-async-instantiation.au#2`
3. The handler is called "in an arbitrary thread context"; for the `AUAudioUnit` form the
   host retains the unit it is given. (AudioComponent.h, AUAudioUnit.h)
   `ext-au-async-instantiation.au#3`
4. A version 3 unit loads in an extension process by default; loading in process needs the
   unit packaged apart from its extension, and the system sets `CanLoadInProcess`
   accordingly. (AudioComponent.h) `ext-au-async-instantiation.au#4`
5. The options are requests: instantiation "may fail and fall back to the default"; an
   in-process request on a unit not packaged for it is silently loaded in the extension
   process, and `LoadedOutOfProcess` or `isLoadedInProcess` tells which happened.
   (AudioComponent.h, AUAudioUnit.h, AudioUnitProperties.h)
   `ext-au-async-instantiation.au#5`
6. With the unit in process, rendering happens in the host process; other work that is not
   essential to rendering may still be done in the extension process, so the presence of
   an extension process does not show a failed in-process load. (AUAudioUnit.h)
   `ext-au-async-instantiation.au#6`
7. An instance-invalidation notification ends the instance (`life.au#1`).
   (AUComponent.h) `ext-au-async-instantiation.au#7`

### Format text is ambiguous or silent

1. *`LoadedRemotely`:* the header lists the bit, unavailable on macOS, and says no more.
   The host never passes it. (practice, not in the header)
   `ext-au-async-instantiation.amb#1`
2. *Which status is which cause:* the header lists OSStatus values and does not map them
   to this spec's classes. `op#4` is the host's choice. (practice, not in the header)
   `ext-au-async-instantiation.amb#2`
3. *In-process request for a unit without `CanLoadInProcess`:* the header says the request
   falls back. The host passes the request anyway and reports the placement it got
   (`model#3`); the app decides whether to keep the instance.
   `ext-au-async-instantiation.amb#3`

## 4. Hosting

1. The request and the asynchronous call apply in the process where tutti instantiates
   the unit: the app's, or the server's. `host-process` then means the server's process.
   `ext-au-async-instantiation.hosting#1`
2. Out of process, `au-instantiation` crosses with the description and `au-placement`
   with the load result. `ext-au-async-instantiation.hosting#2`

## 5. Notices and counters

No notice and no counter. A load that fails names its stage and cause (`load.load#4`).

## 6. Differences from the code today

- Asynchronous instantiation is **Missing**: tutti-au-host calls only
  `AudioComponentInstanceNew`. It keeps the component flags and refuses an entry that
  requires async instantiation by name (`RequiresAsyncInstantiation`, at load; the spec says
  at describe).
- The options are **absent**: no `LoadInProcess`, `LoadOutOfProcess`, `LoadedOutOfProcess`
  or `isLoadedInProcess` is bound or read.
- Instance invalidation is `life.au#1`, not this file.
