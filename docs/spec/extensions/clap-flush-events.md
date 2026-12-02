# Extension `tutti.ext.clap.flush-events`

Status: draft. Short name: `ext-clap-flush-events`.
Format: CLAP only (`clap.flush-events/1`; draft in CLAP 1.2.10, `ext/draft/`). It is the
event twin of `clap.params.flush`, which `fund.wanted#8` and `params.deliver#6` already
use for parameters. VST3's zero-length process flushes parameters only (`timing.amb#2`);
AU and VST2 take no events outside a render. Promoted to the Notes chapter if a second
format exchanges events while not processing.

## 1. Model

There is no facet: the app has no call to flush events (`model#6`).

1. There is no facet for this extension in any format and no app call for an event flush.
   `ext-clap-flush-events.model#1`
2. The events are those of `notes.model#1`: UMP and the host events beside it. The input
   of a flush is the events the host holds for the instance; the output is the plugin's,
   reported as `notes.output#1` reports it. `ext-clap-flush-events.model#2`
3. A flush is not a block: it has no frame offsets. Every input event is sent at time
   0 and every output event is read as time 0. The time of an event in a block is the
   block's (`fund.rt#9`). `ext-clap-flush-events.model#3`
4. Events of one flush keep the order given; two flushes are never merged.
   `ext-clap-flush-events.model#4`
5. While the instance is processing, the host makes no flush call: the block carries the
   events (`notes.deliver#1`). The plugin's own `request_flush` is served by the next
   block. `ext-clap-flush-events.model#5`
6. The extension is the host's own use only: the host flushes a plugin's pending events
   when the plugin asks (`request_flush`), and the app has no call. The app's writes already
   reach an idle plugin through wanted and applied (`fund.wanted#8`). (flush-events.h:
   "MIDI 2.0 non realtime communication on the main-thread before activating the plugin")
   `ext-clap-flush-events.model#6`

## 2. Delivery

```
tags: [host -> plugin, main & loaded]
      [host -> plugin, audio & active & !processing]       (CLAP: [active ? audio-thread : main-thread])
      [plugin -> host, control]                            (request_flush; CLAP: [thread-safe,!audio-thread])
```

1. In `loaded` the call is made on `main`; in `active & idle` it is made on the thread
   holding the claim (`life.model#2`), between blocks. `ext-clap-flush-events.deliver#1`
2. Applied is published after the plugin's call returns (`fund.wanted#3`).
   `ext-clap-flush-events.deliver#2`
3. A `request_flush` is a request kept from any thread but the audio thread (`control`),
   whether or not the instance is processing, coalesced to one outstanding request. The host serves it by a block when the instance is processing and
   by a flush call otherwise, as `fund.wanted#8` does for parameters.
   `ext-clap-flush-events.deliver#3`
4. A `request_flush` made on the audio thread is not served: the plugin is already inside
   `process` or `flush`; it is counted in `fund.off-context-calls`.
   `ext-clap-flush-events.deliver#4`
5. Output events past the capacity fixed at load are refused and counted in
   `notes.dropped-out`. `ext-clap-flush-events.deliver#5`

## 3. Format obligations

1. `flush` is never called concurrently with `process`. (flush-events.h)
   `ext-clap-flush-events.header#1`
2. While the plugin is processing a flush is not required: `process` already exchanges
   events. (flush-events.h) `ext-clap-flush-events.header#2`
3. A flush loses the sample offsets that `process` carries. (flush-events.h)
   `ext-clap-flush-events.header#3`
4. `request_flush` makes the host schedule a call to `process` or to `flush`; it is always
   safe to use and is not called from the audio thread. (flush-events.h)
   `ext-clap-flush-events.header#4`

### Ambiguous or silent

1. *Both flushes.* A plugin may implement `clap.params.flush` and this one. The host calls
   each for its own kind: parameter values go through the params entry
   (`fund.wanted#8`), events through this one; a single idle pass makes both.
   `ext-clap-flush-events.amb#1`
2. *Before activation.* The header says MIDI 2.0 exchange "on the main-thread before
   activating" and tags the call `[active ? audio-thread : main-thread]`. The host reads
   that as `loaded` or `active & idle`, as in `deliver#1`. `ext-clap-flush-events.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the server makes the flush call.
   `ext-clap-flush-events.hosting#1`

## 5. Notices and counters

This extension raises no notice. Refused output events are counted in `notes.dropped-out`.

## 6. Differences from the code today

- Absent. The extension is not queried and the host's `request_flush` is not offered. The
  parameter flush (`params.request_flush`) exists and is separate. **Missing**.
