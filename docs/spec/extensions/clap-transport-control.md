# Extension `tutti.ext.clap.transport-control`

Status: draft. Short name: `ext-clap-transport-control`.
Format: CLAP only (`clap.transport-control/2`, draft in CLAP 1.2.10). Not expressible
in VST3, AU (no plugin-to-host transport request) or VST2 (`audioMasterSetTime` is
deprecated in 2.4). Promoted to a neutral chapter if a second format gains requests.

## 1. Model

A CLAP plugin may ask the host to change playback or the project's timing. The host
delivers each request to the app; the app decides, and may do nothing ("no obligation
to execute", CLAP). The plugin learns the outcome only from the transport of later
blocks.

```wit
variant transport-request {
  start, stop, continue, pause, toggle-play,
  jump(quarter-notes),
  loop-region(tuple<quarter-notes, quarter-notes>),   // start, duration
  toggle-loop, enable-loop(bool),
  record(bool), toggle-record,
  tempo(bpm),                       // CLAP 1.2.10
  time-signature(time-signature),   // CLAP 1.2.10
}

resource transport-control {        // the facet
  next: func() -> option<transport-request>;   // the next request, in the order made
  changed: func() -> future<_>;                 // ready when a request is waiting
}

// on a CLAP instance:
//   clap-transport-control: func() -> result<transport-control, absent>
```

1. The facet exists for every CLAP instance whose host offers the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-transport-control.model#1`
2. Requests reach the app in the order the plugin made them, never merged: toggles and
   jumps are commands. `ext-clap-transport-control.model#2`
3. A request whose value is not a valid value (a non-finite or non-positive tempo, a zero
   numerator or denominator, a non-finite position) is not delivered; it is counted in
   `ext-clap-transport-control.refused`. Never clamped. `ext-clap-transport-control.model#3`
4. Tempo and time-signature requests ask for a change of project data (the tempo map,
   the meter), not of transport state; what they change is the app's decision.
   `ext-clap-transport-control.model#4`
5. Each request means what the header says of its call, and the host passes that meaning
   to the app with the request (transport-control.h):
   `start` jumps back to the start point and starts the transport; `stop` stops the
   transport and jumps to the start point; `continue`, if not playing, starts the
   transport from its current position; `pause`, if playing, stops it at the current
   position; `toggle-play` is what the space bar does in most DAWs; `jump` moves the
   transport to the position and does not start it; `loop-region` sets the loop region
   from a start and a duration; `toggle-loop` toggles looping; `enable-loop` enables or
   disables it; `record` enables or disables recording; `toggle-record` toggles it;
   `tempo` sets the tempo; `time-signature` sets the time signature in the format of
   `clap_event_transport`. `ext-clap-transport-control.model#5`

## 2. Delivery

```
tags: [plugin -> host, main]  (every CLAP call of the extension is [main-thread])
```

1. A request made off the main thread is counted and kept: the host's part is only to
   queue it (`fund.context#9`). `ext-clap-transport-control.deliver#1`
2. Requests wait in a queue whose capacity is fixed when the instance loads. A request
   past it is refused, the newest one, and counted in
   `ext-clap-transport-control.overflow`; the queued ones keep their order.
   `ext-clap-transport-control.deliver#2`
3. The host delivers every request to the app's facet; no layer of the host drops one
   for lack of a handler. `ext-clap-transport-control.deliver#3`
4. Requests from the plugin's editor (the out-of-process editor instance included)
   join the same stream, in the order made. `ext-clap-transport-control.deliver#4`

## 3. Hosting

1. Out of process, requests cross the process edge in order; the queue capacity and
   the overflow rule are the same in both hostings. `ext-clap-transport-control.hosting#1`

## 4. Counters

| id | counter | counts |
|---|---|---|
| `ext-clap-transport-control.counter#1` | `ext-clap-transport-control.overflow` | requests refused at a full queue |
| `ext-clap-transport-control.counter#2` | `ext-clap-transport-control.refused` | requests whose value is not a valid value |
| — | off-thread calls | counted with every `[main-thread]` callback in `fund.off-context-calls` (`fund.counter#3`) |

This extension raises no notice.

## 5. Differences from the code today

- The facet is the app's one way to the requests, in both hostings: one ordered queue of
  64 per handle, the newest refused and counted (`overflow`), one taker (`Taken`).
- `deliver#1` is open: the 13 CLAP trampolines are not yet all under the panic guard, and
  a request off the main thread is refused by the callback's thread check and counted with
  the off-context calls, not queued and kept.
- `model#3` and `counter#2` are open: an invalid value is logged as the plugin
  misbehaving and never delivered, but it is not counted in `refused`.
- The out-of-process editor instance's requests join the app's queue in the order made
  (`deliver#4`), but that instance holds a queue of its own, apart: a request it refuses
  at 64 is counted nowhere.
