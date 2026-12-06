# Extension `tutti.ext.vst3.routing-info`

Status: draft. Short name:
`ext-vst3-routing-info`. Format: VST3 (`IComponent::getRoutingInfo`, `RoutingInfo`,
`kRoutingInfoChanged`, `IComponent::setIoMode`, `IoModes`, `kSimpleModeSupported`;
ivstcomponent.h, ivstaudioprocessor.h, ivsteditcontroller.h). No other format says which
input channel feeds which output bus: CLAP's in-place pairs are a buffer fact, not a routing
(`ports` §5), AU and VST2 have one bus. Promoted to `ports` if a second format relates its
event or audio inputs to its outputs.
Related statements: `life.vst3#10`.

## 1. Model

```wit
enum media { audio, events }
record route-end { media: media, bus: u32, channel: option<u32> }   // none: all channels
record route { input: route-end, output: route-end }
enum io-mode { simple, advanced, offline-processing }   // the host sets only offline-processing (io#3)
// on a VST3 instance with more than one regular input or output bus:
//   vst3-routing-info: func() -> result<routing, absent>
resource routing { list: func() -> list<route>; }
```

1. The facet is offered when the component has more than one regular input or output bus;
   otherwise absent as `declined`; other formats `not-expressible`. (ivstcomponent.h)
   `ext-vst3-routing-info.model#1`
2. A route relates an input (always an input bus) to an output (always an output bus), for
   one channel of the input or for all. Its purpose is to relate the event input channel of
   a track to the audio output bus it plays. (ivstcomponent.h) `ext-vst3-routing-info.model#2`
3. `list` is a reading the plugin gives: the host asks `getRoutingInfo` for each input bus
   and each of its channels and for all of them, after the layout is known, after every
   activation, and again after `kRoutingInfoChanged` (`life.vst3#10`). The answer is the
   host's record; it asks nothing at the call. `ext-vst3-routing-info.model#3`
4. A change of routing restarts nothing, raises `ext-vst3-routing-info.changed`, coalesced.
   `ext-vst3-routing-info.model#4`

## 2. I/O mode

```
tags: [host -> plugin, main]        // setIoMode, header: created, before initialisation
```
1. `setIoMode` is optional, is made once, before `initialize`, and states how the component
   will be used: `simple` (one to one inputs and outputs, instruments only), `advanced` (n to
   m, instruments only) or `offline-processing` (an offline processing context).
   (ivstcomponent.h) `ext-vst3-routing-info.io#1`
2. A class says by `kSimpleModeSupported` in its class flags that it supports the simple
   mode or works in it anyway; the host reads the flag at describe. (ivstaudioprocessor.h)
   `ext-vst3-routing-info.io#2`
3. The host calls `setIoMode` with `offline-processing` only for a load of a class whose
   sub-categories say `OnlyOfflineProcess` (`load.vst3#1`), the offline-processing use the
   header names ("used for plug-in offline processing"), and does not call it otherwise.
   An offline render of an insert (`timing.vst3#2`) is a realtime-class instance run in
   the offline process mode and is no such load. The app sets no other mode. (ivstcomponent.h:
   made once, before `initialize`; ivstaudioprocessor.h) `ext-vst3-routing-info.io#3`

## 3. Format obligations

1. `getRoutingInfo` is implemented by the plugin when it has more than one regular input or
   output bus; an input given to it always names an input bus and the answer an output bus.
   (ivstcomponent.h) `ext-vst3-routing-info.vst3#1`
2. After `kRoutingInfoChanged` the host asks the plugin for its new routing. (ivsteditcontroller.h)
   `ext-vst3-routing-info.vst3#2`

*Ambiguous or silent.*
1. How a host enumerates the question: the header gives the call and no list call. The host
   asks for each input bus of each media type, with the channel -1 and with each channel of
   an event bus (its channel count). (practice, not in the header) `ext-vst3-routing-info.amb#1`
2. What the answer for an input with no route is: no result code is given. `kResultFalse` is
   taken as no route. (practice, not in the header) `ext-vst3-routing-info.amb#2`
3. Whether `setIoMode` may follow `initialize`: the header says "before 'initialize'" and
   tags it `Created`. It never does. `ext-vst3-routing-info.amb#3`

## 4. Hosting

1. The same in both hostings; the list crosses as a reading and the mode with the load.
   `ext-vst3-routing-info.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-routing-info.notice#1` | `ext-vst3-routing-info.changed` | the host re-read the routes after `kRoutingInfoChanged` | coalesced level |

This extension has no counter.

## 6. Differences from the code today

- Absent: the host never calls `getRoutingInfo` or `setIoMode`; both appear only in the
  format crate's test plugin. `kRoutingInfoChanged` reaches the handler's flag word and
  raises nothing (`life` §8).
- `kSimpleModeSupported` is not read.
