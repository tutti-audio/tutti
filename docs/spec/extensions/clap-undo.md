# Extension `tutti.ext.clap.undo`

Status: draft. Short name:
`ext-clap-undo`.
Format: CLAP only: three ids, all draft in CLAP 1.2.10 (`ext/draft/undo.h`):
`clap.undo/4` (the host side), `clap.undo_context/4` and `clap.undo_delta/4` (both the
plugin's). No other format merges a plugin's undo history into the host's: VST3, AU and
VST2 have no undo interface (`services` §5, row "undo, other drafts"). Promoted to a
neutral chapter if a second format gains one, and then only when the format feature
leaves draft.

## 1. Model

The app owns one history. The plugin reports the changes it makes; the app decides how
they join its history and asks the instance to undo or redo. The host keeps no history.

```wit
record plugin-change {
  name: string,                         // shown to the user
  delta: option<list<u8>>,              // opaque; none: the host's state snapshot instead
  delta-can-undo: bool,
}
variant undo-event {
  begin, cancel, made(plugin-change), request-undo, request-redo,
  wants-context(bool),
}
record undo-context { can-undo: bool, can-redo: bool, undo-name: option<string>,
                      redo-name: option<string> }
record delta-properties { has-delta: bool, persistent: bool, format-version: option<u32> }

// facet of a CLAP instance:
resource undo {
  next: func() -> option<undo-event>;                  // in the order made
  changed: func() -> future<_>;
  delta-properties: func() -> option<delta-properties>;   // read at load; none: no delta
  undo: func(step: plugin-change, version: option<u32>)
        -> future<result<_, undo-error>>;
  redo: func(step: plugin-change, version: option<u32>)
        -> future<result<_, undo-error>>;
  set-context: func(context: undo-context);            // a level, sent while subscribed
}
```

`undo-error` is a variant over the four classes (`fund.error#4`-`#7`). `format-version`
none is `CLAP_INVALID_ID`.

1. The facet exists for a CLAP instance whose host side was asked for by the plugin
   (the plugin queried `clap.undo`); for any other format it is absent as
   `not-expressible`. `ext-clap-undo.model#1`
2. The plugin's changes reach the app as one ordered stream of commands: `begin`,
   `cancel` and `made` are never merged or dropped silently by the host. Grouping them
   into one step ("the host may group changes together", "may merge them into a single
   undo step") is the app's. `ext-clap-undo.model#2`
3. While a long running change is open (`begin` with no `cancel` or `made`), the app is
   told by reading the stream; the host refuses `undo` and `redo` of that instance by
   name (*change open*), as the header says it is impossible to call them then.
   `ext-clap-undo.model#3`
4. A `request-undo` or `request-redo` is the plugin's request, "equivalent to clicking
   undo/redo within the host's GUI". The app may ignore it. `ext-clap-undo.model#4`
5. With a delta, a redo hands the delta to the plugin, and so does an undo when
   `delta-can-undo` is true; without a delta, or for an undo whose `delta-can-undo` is
   false, the host loads the state snapshot taken at the change (`model#6`), and hands no
   delta to `undo` then (undo.h: "the undo operation is only possible if delta_can_undo
   is true"). `ext-clap-undo.model#5`
6. A change with no delta, or with a delta that cannot undo, needs a state snapshot taken
   at the moment of the call, since
   `state.save` "would include the current change" at that moment. The snapshot is taken
   by the host inside the callback on `main`, before the callback returns, bounded by the
   host's state limit (`state.model#4`); a snapshot that fails is a `made` carried with
   the failure, never a silent loss. `ext-clap-undo.model#6`
7. `set-context` is a level (`fund.wanted#1`), sent to the plugin only while it has
   subscribed with `wants-context(true)`; unsubscribed is the initial state. A change of
   subscription is carried to the app as `wants-context` in the stream.
   `ext-clap-undo.model#7`
8. A plugin that subscribes to the context without implementing `clap.undo_context` has
   its subscription ignored and counted in `ext-clap-undo.misuse`.
   `ext-clap-undo.model#8`
9. While the plugin has asked for the undo interface, its `mark_dirty` raises
   `state.dirty` (`state.notice#1`) and creates no step of its own.
   `ext-clap-undo.model#9`

10. Out of process, the snapshot of `model#6` is taken by the server inside its callback:
    the call returns after the save, bounded by the state limit. (undo.h: "At the moment
    of this function call, plugin_state->save() would include the current change")
    `ext-clap-undo.model#10`

## 2. Delivery

```
tags: [plugin -> host, main]               (begin_change, cancel_change, change_made,
                                            request_undo, request_redo,
                                            set_wants_context_updates)
      [host -> plugin, main & loaded]      (undo, redo, can_use_delta_format_version,
                                            get_delta_properties)
      [host -> plugin, main & loaded]      (set_can_undo, set_can_redo, set_undo_name,
                                            set_redo_name; only while subscribed)
```

1. `begin_change` while a change is open and `cancel_change` with none open are the
   plugin's misuse: counted in `ext-clap-undo.misuse`, the call has no effect and a
   second `begin` does not start a new change. `ext-clap-undo.deliver#1`
2. Before it hands a persisted delta back, the host asks `can_use_delta_format_version`
   with the version stored with it; a false answer is *declined*. The error carries the
   cause so that the app notifies the user, and the host restores the latest saved state
   as a best effort (`header#11`). `ext-clap-undo.deliver#2`
3. The result of `undo` and `redo` is the plugin's answer. Delta calls that return false
   are *declined*. `ext-clap-undo.deliver#3`
4. Stream events are queued in a capacity fixed at load; a `made` that does not fit is
   refused and counted in `ext-clap-undo.overflow`, never dropped silently.
   `ext-clap-undo.deliver#4`
5. A call made off `main` is counted in `fund.off-context-calls`; `begin` and `cancel`
   only record and are kept, a `made` is refused (it needs a snapshot on `main`).
   `ext-clap-undo.deliver#5`

## 3. Format obligations

1. A plugin must not call `begin_change` twice without a `cancel_change` or `change_made`
   between them, and must not call `cancel_change` without a `begin_change`. (undo.h)
   `ext-clap-undo.header#1`
2. A change that starts and is never ended is very bad: while it runs no undo or redo can
   be called. (undo.h) `ext-clap-undo.header#2`
3. A `change_made` name is a mandatory null-terminated string shown to the user.
   (undo.h) `ext-clap-undo.header#3`
4. When no delta is given the host saves the plugin state and uses its load to undo and
   redo (`model#5`). (undo.h) `ext-clap-undo.header#4`
5. The host may use a delta for incremental state saving and crash recovery: it stores
   `format-version` and `persistent` with it and checks `can_use_delta_format_version`
   before applying (`deliver#2`). (undo.h) `ext-clap-undo.header#5`
6. Changes of shared and synchronized state, a parameter change among them, are not
   reported by the plugin as `change_made`. (undo.h) `ext-clap-undo.header#6`
7. If the plugin asked for this interface, `mark_dirty` makes no implicit undo step
   (`model#9`). (undo.h) `ext-clap-undo.header#7`
8. A large change such as a preset load may be reported without a delta, and the host
   makes a state snapshot. (undo.h) `ext-clap-undo.header#8`
9. `request_undo` and `request_redo` may be ignored when there is no step or the host
   cannot undo at that time, a running long change included; they can complete after
   they return. (undo.h) `ext-clap-undo.header#9`
10. `set_wants_context_updates` starts unsubscribed; it is mandatory for the plugin to
    implement `clap.undo_context` when it uses the method (`model#7`, `model#8`).
    (undo.h) `ext-clap-undo.header#10`
11. If the plugin is unable to use a delta, "a notification should be provided to the
    user and the crash recovery should perform a best effort job, at least restoring the
    latest saved state". (undo.h) `ext-clap-undo.header#11`

### Ambiguous or silent

1. *On subscribing.* The header does not say whether the host sends the current context
   when the plugin subscribes. The host sends the latest `set-context` at once, so the
   plugin never shows a stale state. (practice, not in the header)
   `ext-clap-undo.amb#1`
2. *Stage.* The header names none for the plugin's calls. The host calls the delta and
   context entries in `loaded` and `active` alike. `ext-clap-undo.amb#2`
3. *Delta limits.* No size is named. A delta past the host's state limit is refused as the
   state is (`state.model#4`). `ext-clap-undo.amb#3`

## 4. Hosting

1. Out of process the stream and the answers cross the process edge in order; the
   snapshot of `model#6` is taken in the server. `ext-clap-undo.hosting#1`

## 5. Notices and counters

This extension raises no notice beyond the stream; `state.dirty` follows `model#9`.

| id | counter | counts |
|---|---|---|
| `ext-clap-undo.counter#1` | `ext-clap-undo.misuse` | repeated `begin`, `cancel` with none open, a context subscription with no context entry |
| `ext-clap-undo.counter#2` | `ext-clap-undo.overflow` | `made` events refused at a full queue |

## 6. Differences from the code today

- Absent. None of the three ids is queried or offered; a plugin asking is answered null
  (`services.absent#1`). The app's own undo history is the edit log of values in the
  session, which knows nothing of a plugin's changes. **Missing**.
