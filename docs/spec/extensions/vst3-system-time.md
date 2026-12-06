# Extension `tutti.ext.vst3.system-time`

Status: draft. Short name: `ext-vst3-system-time`. Format: VST3
(`IComponentHandlerSystemTime`, ivsteditcontroller.h). The same figure reaches a plugin in
the process context of each block (`transport.model`, field `system-time`, mapped for VST3 as
`systemTime` and for VST2 as `nanoSeconds`); only VST3 lets the controller ask for it between
blocks, on `main`, and no other format has a plugin-to-host clock call (`services` §5).
Promoted to `services` if a second format gains one. The app sees none of it: this extension
states what the host owes the plugin.

## 1. Model

1. The host answers `getSystemTime` with the host clock's present reading in nanoseconds, on
   the clock whose reading is the process context's `systemTime`: one clock, so a figure the
   controller reads and one a block carries are comparable. (ivsteditcontroller.h)
   `ext-vst3-system-time.model#1`
2. The reading is a point of the host's own clock (the `nanoseconds` unit), never the wall
   clock. `ext-vst3-system-time.model#2`
3. Where the block's transport has no system time (an offline render, `transport.model`),
   the host has no reading to give and answers the format's "not available" result and
   writes nothing. `ext-vst3-system-time.model#3`
4. The host offers the interface through the component handler and says so in
   `isPlugInterfaceSupported` only once it answers (`services.vst3#1`).
   `ext-vst3-system-time.model#4`

## 2. Operations

```
tags: [plugin -> host, main]        // header: UI-thread & Connected
```
1. The call is answered at once on the calling thread, without waiting for the app
   (`fund.wait#1`). `ext-vst3-system-time.op#1`
2. A call made off `main` answers the format's "not available" result and is counted in
   `fund.off-context-calls` (`fund.context#9`: it answers a value on the calling thread).
   `ext-vst3-system-time.op#2`

3. `fund.context#9` stands for this call: a pure read of a host-owned value is not an
   exception, and the read is refused off `main` as `op#2` says. (ivsteditcontroller.h:
   the call is tagged `[UI-thread & Connected]`) `ext-vst3-system-time.op#3`

## 3. Format obligations

1. The value is the same one `ProcessContext::systemTime` carries. (ivsteditcontroller.h)
   `ext-vst3-system-time.vst3#1`

*Ambiguous or silent.*
1. The result code when no reading exists: the header names none. It is `kResultFalse` with
   the out value untouched. (practice, not in the header) `ext-vst3-system-time.amb#1`
2. The epoch of the reading: the header names none. It is the host clock's own, the same for
   every instance of the host. (practice, not in the header) `ext-vst3-system-time.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the server answers from its own clock, and the
   figure the blocks carry is the one the client's clock gave, converted by the process edge
   to the server's, so that `model#1` holds. `ext-vst3-system-time.hosting#1`

## 5. Counters and notices

This extension raises no notice and has no counter beyond `fund.off-context-calls`.

## 6. Differences from the code today

- Absent: `IComponentHandlerSystemTime` is not implemented on the component handler and is
  not claimed. The process context's `systemTime` is filled from the transport when present.
- Whether the server's clock and the client's agree (`hosting#1`) was not traced.
