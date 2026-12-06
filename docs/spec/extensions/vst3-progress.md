# Extension `tutti.ext.vst3.progress`

Status: draft. Short name:
`ext-vst3-progress`. Format: VST3 (`IProgress`; ivsteditcontroller.h). CLAP's progress is a
draft extension (`background-progress`, appendix B), so a second format carries the concept:
the shape below (a progress with an id, a kind, an optional description and a value in 0 to 1)
is its neutral form, and this file is promoted to a neutral `services` section when CLAP's
draft is placed.

## 1. Model

```wit
enum progress-kind { async-state-restoration, ui-background-task }
variant progress-event {
  started(started),         // record started { id: u64, kind: progress-kind, description: option<string> }
  updated(tuple<u64, normalized>),
  finished(u64),
}
// on a VST3 instance whose host offers IProgress:
//   vst3-progress: func() -> result<progress, absent>
resource progress { next: func() -> option<progress-event>; changed: func() -> future<_>; }
```

1. The facet exists for every VST3 instance; for another format it is absent as
   `not-expressible`. `ext-vst3-progress.model#1`
2. A progress is a task the plugin runs for some time, for example loading samples in a
   background thread after a project loads, with a value in 0 to 1. The host may show it as a
   read-only element; it has no effect on the instance. (ivsteditcontroller.h)
   `ext-vst3-progress.model#2`
3. `async-state-restoration` is the plugin restoring its state in a background thread;
   `ui-background-task` is a task started by a user action in the editor. The kinds are
   readings, not a promise about `state.load`'s answer, which is the state chapter's.
   (ivsteditcontroller.h) `ext-vst3-progress.model#3`
4. Its source is the plugin; the app only reads. `started` and `finished` are commands,
   ordered and never merged; `updated` is a level, latest per id, coalesced.
   `ext-vst3-progress.model#4`
5. The id is the host's: a 64-bit value minted at `start`, unique among the instance's
   progresses, never reused in the instance's life. (ivsteditcontroller.h)
   `ext-vst3-progress.model#5`

## 2. Delivery

```
tags: [plugin -> host, main]              // start, update, finish (header: connected)
      [app -> host, control]                // next, changed
```
1. `start(kind, description, &id)` mints the id, copies the optional UTF-16 description, writes
   the id and records `started`. A call whose open progresses are at the host's capacity
   (fixed at load) writes the id 0, answers the format's failure result and is counted in
   `ext-vst3-progress.refused`. (ivsteditcontroller.h) `ext-vst3-progress.deliver#1`
2. `update(id, value)` records the value held to 0 to 1; `finish(id)` records `finished`.
   An id that is not open (never started, or finished) answers the format's invalid-argument
   result and is counted in `ext-vst3-progress.unknown`. `ext-vst3-progress.deliver#2`
3. A call that arrives off `main` is kept: it only records (`fund.context#9`), and is
   counted in `fund.off-context-calls`. `ext-vst3-progress.deliver#3`
4. When the instance leaves `active`, is closed or is lost, the host finishes every open
   progress toward the app, in the order started. The plugin can be unloaded at any time
   during a progress. (ivsteditcontroller.h) `ext-vst3-progress.deliver#4`
5. The description is a copy of at most the host's bound; a longer one is cut at a character
   boundary and counted in `ext-vst3-progress.text-cut`. `ext-vst3-progress.deliver#5`

## 3. Format obligations

1. `start` writes the id for the plugin to use in `update` and `finish`.
   (ivsteditcontroller.h) `ext-vst3-progress.vst3#1`
2. The plugin supports being unloaded while a progress is open. (ivsteditcontroller.h)
   `ext-vst3-progress.vst3#2`

*Ambiguous or silent.*
1. Whether a value may go backward or past 1: the header says "between [0, 1]". The host
   holds it to the range and keeps the latest. (practice, not in the header)
   `ext-vst3-progress.amb#1`
2. Whether ids are per plugin or per host: the header says the host creates the id to
   identify the progress. The host's ids are per instance. `ext-vst3-progress.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the events cross in order and `updated`
   crosses as a level. `ext-vst3-progress.hosting#1`

## 5. Counters and notices

This extension raises no notice of its own (every event is read from `next`).

| id | counter | counts |
|---|---|---|
| `ext-vst3-progress.counter#1` | `ext-vst3-progress.refused` | `start` calls refused at the capacity (`deliver#1`) |
| `ext-vst3-progress.counter#2` | `ext-vst3-progress.unknown` | `update` or `finish` calls for an id not open (`deliver#2`) |
| `ext-vst3-progress.counter#3` | `ext-vst3-progress.text-cut` | descriptions cut to the bound (`deliver#5`) |

## 6. Differences from the code today

- Wired to the format host's queue, no further: `IProgress` is implemented on the component
  handler with host-minted ids; each call is queued with the plugin's edits and unit news
  (`PluginNotification::Progress`, capacity 512, the newest dropped and counted as one
  `dropped_notifications`), and the description is held inline and cut.
- Nothing above the format host reads a progress: every reader of the queue
  (`take_reported_edits`, the editor's drain, the server's `discard_notifications`) drops
  progress after popping it, so a `started` popped by the edit pass is gone. There is no
  app surface, no `finish` at deactivation or loss (`deliver#4`), and an unknown id is not
  refused.
- The queue shares its bound with edits, so a full queue can lose a `started` or `finished`,
  which `model#4` forbids.
