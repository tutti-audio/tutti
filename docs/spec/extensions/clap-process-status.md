# Extension `tutti.ext.clap.process-status`

Status: draft. Short name: `ext-clap-process-status`.
Format: CLAP only. It has no `get_extension` id: it is the status `clap_plugin.process`
returns (`process.h`: `CLAP_PROCESS_*`) and the host call `request_process` (`host.h`),
both core and stable in CLAP 1.2.10. No other format has a per-block status or a plugin
wake: VST3's `process` result is a success code, AU and VST2 have none (`timing` §6).
Promoted to a neutral chapter if a second format lets a plugin report idleness.
Related statements: `timing.skip#1`.

## 1. Model

```wit
variant process-status { error, continue, continue-if-not-quiet, tail, sleep }
```

The status is a reading of one block, the plugin's word on that block. It is never a
level and is not stored for the app. It informs only the host's skip rule (`timing.skip#1`).

1. `error` is a failed block: the output is discarded and the block is counted in
   `fund.failed-blocks` (`fund.rt#4`). `ext-clap-process-status.model#1`
2. `continue` says nothing the host uses. `ext-clap-process-status.model#2`
3. `tail` says the host relies on the plugin's tail to decide whether to go on processing
   (process.h: "Rely upon the plugin's tail to determine if the plugin should continue to
   process"): the tail the host reads is `timing.model#2`; the host keeps processing until
   latency plus that tail have passed in quiet input (`timing.skip#1`). (practice, not in
   the header: the header names the tail, not the quiet input)
   `ext-clap-process-status.model#3`
4. `sleep` says no more processing is needed until the next event or a variation in the
   audio input. It is the plugin's idle report: the host may then skip the instance as
   `timing.skip#1` states, an instance with event inputs only after this report.
   `ext-clap-process-status.model#4`
5. `continue-if-not-quiet` says to keep processing while the output is not quiet. It is
   **Missing**: the host treats it as `continue`. `ext-clap-process-status.model#5`
6. A sleep is never believed over sound: the next block with an event for the instance, a
   non-silent input, a pending parameter write that needs processing or a wake
   (`timing.skip#3`) is processed whatever the last status was.
   `ext-clap-process-status.model#6`
7. A status the header does not name is read as `error`. (practice, not in the header)
   `ext-clap-process-status.model#7`

## 2. Operations

```
tags: [host -> plugin, audio & processing]     (the status, returned by process)
      [plugin -> host, any]                    (request_process; CLAP: [thread-safe])
```

1. A skip that begins on `sleep` stops processing (`timing.skip#4`: `stop_processing`
   where the format has it); the wake starts it again (`start_processing`) and the host
   resets where `timing.reset#1` says. `ext-clap-process-status.skip#1`
2. `request_process` is a wake in the sense of `timing.skip#3`: it asks the host to start
   processing a skipped instance. It is kept from any thread, coalesced to one outstanding
   wake, and the instance is processed from the next block. It never waits.
   `ext-clap-process-status.wake#1`
3. A wake for an instance that is not skipped is dropped without effect, except as
   `wake#4` says. `ext-clap-process-status.wake#2`
4. A wake is not an app request and raises no notice, except as `wake#4` says: the app sees
   only the skipped blocks (`timing.skipped-blocks`). `ext-clap-process-status.wake#3`
5. A `request_process` is honoured for an instance whose wanted stage is `active`: an
   instance asleep or stopped by the host is started and processed from the next block
   (`wake#1`). For an instance the app deactivated (stage `loaded`) the host does not
   activate it, because activation is the app's (`life.activate`); it raises the notice
   `ext-clap-process-status.activation-wanted` for the app and drops the request. (host.h:
   `request_process` asks the host to "Request the host to activate and start processing
   the plugin") `ext-clap-process-status.wake#4`

## 3. Format obligations

1. `CLAP_PROCESS_ERROR`: the output buffer is discarded. (process.h)
   `ext-clap-process-status.header#1`
2. `CLAP_PROCESS_SLEEP` "until the next event or variation in audio input": the host
   processes again on either (`model#6`). (process.h) `ext-clap-process-status.header#2`
3. The value of a bypass parameter does not decide whether the host calls `process`: a
   plugin that wants to save cycles in bypass returns `SLEEP` itself. (params.h)
   `ext-clap-process-status.header#3`
4. The steady time given to a processing call: `process.clap#1`, `#2`. (process.h)
   `ext-clap-process-status.header#4`

### Ambiguous or silent

1. *"Variation in audio input".* The header does not define it. The host takes any
   non-silent input block, and any change from silence to non-silence, as a variation; a
   silent input after sleep is not. `ext-clap-process-status.amb#1`
2. *Status in a skipped or idle flush.* A parameter flush returns no status; only a
   `process` call does. `ext-clap-process-status.amb#2`
3. *A `sleep` for an instance with a nonzero tail.* The header lets the plugin say sleep
   while it still has a tail; the host skips only after `timing.skip#1`'s conditions
   hold as well (the plugin's word gives the idle report, not the quiet figures).
   `ext-clap-process-status.amb#3`

## 4. Hosting

1. Out of process the status of each block crosses the process edge with the block's
   result; `request_process` is a notice from the server. The skip rule and the wake are
   the same in both hostings. `ext-clap-process-status.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-process-status.notice#1` | `ext-clap-process-status.activation-wanted` | the plugin's `request_process` arrived for an instance the app deactivated, stage `loaded` (`wake#4`) | coalesced |

Failed blocks are counted in `fund.failed-blocks`, skipped blocks in `timing.skipped-blocks`.

## 6. Differences from the code today

- Wired: the status is read per block; `sleep` and `tail` set the block's status the
  graph narrows on; `request_process` is a callback that raises the host's wake when one
  was bound.
- `continue-if-not-quiet` is read and treated as `continue` (**Missing**, as `model#5`).
- A status the header does not name is read as an unknown value and not as `error`
  (`model#7` differs).
- The host never stops a skipped CLAP instance (`timing` §10): `skip#1` is **Missing**.
